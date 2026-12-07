package io.github.krishnasy.duolink

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.provider.Settings
import android.util.Base64
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.NetworkInterface
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import javax.net.ssl.SSLSocket

private const val TAG = "Duolink"
private const val PAIR_TIMEOUT_MS = 30_000L
private const val REDIAL_MS = 60_000L
private const val MAX_ADDRS = 6
private const val HANDSHAKE_TIMEOUT_MS = 10_000

enum class PairState { IDLE, REQUESTED, INCOMING }

class Device(val id: String, @Volatile var name: String, @Volatile var type: String) {
    @Volatile var link: Link? = null
    @Volatile var trustedCert: ByteArray? = null
    @Volatile var pair = PairState.IDLE
    @Volatile var pairTs = 0L
    @Volatile var pairAt = 0L
    /** Where the computer's listener was last reached, newest first (for redialing from anywhere). */
    @Volatile var addrs: List<InetSocketAddress> = emptyList()
    val paired get() = trustedCert != null
    val connected get() = link != null
    /** Linked over Wi-Fi; a Bluetooth link still lets a Wi-Fi one replace it. */
    val onWifi get() = link?.bluetooth == false
}

/** An encrypted connection, over TCP (Wi-Fi) or Bluetooth. */
class Conn(
    val input: InputStream,
    val output: OutputStream,
    val peerCert: ByteArray,
    /** Network address for file transfers; null on Bluetooth, which carries no files. */
    val addr: InetAddress?,
    val close: () -> Unit,
    /** Called once the handshake is done: lift handshake timeouts. */
    val ready: () -> Unit = {},
) {
    val bluetooth get() = addr == null

    companion object {
        fun of(ssl: SSLSocket) = Conn(
            BufferedInputStream(ssl.inputStream), ssl.outputStream,
            ssl.session.peerCertificates.first().encoded, ssl.inetAddress, { runCatching { ssl.close() } },
            { ssl.soTimeout = 0; ssl.keepAlive = true },
        )

        fun of(tls: EngineTls, close: () -> Unit, ready: () -> Unit) =
            Conn(BufferedInputStream(tls.input), tls.output, tls.peerCertificate, null, { tls.close(); close() }, ready)
    }
}

class Link(val device: Device, private val conn: Conn) {
    val cert get() = conn.peerCert
    val addr get() = conn.addr
    val bluetooth get() = conn.bluetooth
    private val out = BufferedOutputStream(conn.output)
    private val writer = Executors.newSingleThreadExecutor()

    fun send(p: JSONObject) {
        if (writer.isShutdown) return
        writer.execute {
            try {
                out.write(Proto.bytes(p))
                out.flush()
            } catch (e: IOException) {
                close()
            }
        }
    }

    fun close() {
        conn.close()
        writer.shutdown()
    }
}

/**
 * The phone side of Duolink: discovery, links, pairing and the features.
 * Lives as long as [DuolinkService]; activities reach it through [Core.instance].
 */
class Core(private val ctx: Context) {
    companion object {
        @Volatile var instance: Core? = null
        const val CH_LINK = "link"
        const val CH_EVENTS = "events"
        const val ACTION_ACCEPT = "io.github.krishnasy.duolink.ACCEPT"
        const val ACTION_REJECT = "io.github.krishnasy.duolink.REJECT"
        const val EXTRA_DEVICE = "device"
    }

    val keys = Keys(ctx)
    val myName: String = Proto.cleanName(
        Settings.Global.getString(ctx.contentResolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL
    ).ifEmpty { "Android phone" }
    val devices = ConcurrentHashMap<String, Device>()
    private val trusted = ctx.getSharedPreferences("trusted", Context.MODE_PRIVATE)
    private val pool = Executors.newCachedThreadPool()
    private val main = Handler(Looper.getMainLooper())
    private val connecting = ConcurrentHashMap.newKeySet<String>()
    private val nm: NotificationManager = ctx.getSystemService(NotificationManager::class.java)!!
    @Volatile private var server: ServerSocket? = null
    val bt = Bluetooth(ctx, this, pool)
    val phone = Phone(ctx, this, pool)
    @Volatile private var udp: DatagramSocket? = null
    @Volatile var lastBattery: JSONObject? = null
    /** Called on the main thread whenever device state changes. */
    @Volatile var onChange: (() -> Unit)? = null

    init {
        for ((id, v) in trusted.all) {
            val j = runCatching { JSONObject(v as String) }.getOrNull() ?: continue
            if (!Proto.validId(id)) continue
            devices[id] = Device(id, j.optString("name"), j.optString("type")).apply {
                trustedCert = Base64.decode(j.optString("cert"), Base64.NO_WRAP)
                addrs = parseAddrs(j.optJSONArray("addresses"))
            }
        }
        nm.createNotificationChannel(NotificationChannel(CH_LINK, ctx.getString(R.string.channel_link), NotificationManager.IMPORTANCE_MIN))
        nm.createNotificationChannel(NotificationChannel(CH_EVENTS, ctx.getString(R.string.channel_events), NotificationManager.IMPORTANCE_DEFAULT))
    }

    private fun changed() = main.post { onChange?.invoke() }

    // ---------------- lifecycle and discovery ----------------

    fun start() {
        pool.execute(::serveTcp)
        pool.execute(::listenUdp)
        bt.start()
        phone.start()
        main.postDelayed(redialTick, REDIAL_MS)
    }

    private val redialTick = object : Runnable {
        override fun run() {
            redialNow()
            main.postDelayed(this, REDIAL_MS)
        }
    }

    /**
     * Dials paired computers that have no link at the addresses they were last
     * reached at. Broadcast only finds computers on this Wi-Fi; this is what
     * reconnects over Tailscale (or any routed network) from anywhere.
     */
    fun redialNow() {
        for (dev in devices.values) {
            if (!dev.paired || dev.connected || dev.addrs.isEmpty() || !connecting.add(dev.id)) continue
            val hint = Proto.Peer(dev.id, dev.name, dev.type, Proto.VERSION, null)
            pool.execute {
                try {
                    for (a in dev.addrs) {
                        if (dev.connected) break
                        try { connect(a.address, a.port, hint); break }
                        catch (e: Exception) { Log.d(TAG, "redial ${dev.name} at $a: $e") }
                    }
                } finally { connecting.remove(dev.id) }
            }
        }
    }

    /** This phone's addresses that a computer could dial back: Wi-Fi and Tailscale ones. */
    private fun myAddresses(): List<String> = runCatching {
        NetworkInterface.getNetworkInterfaces().toList()
            .filter { it.isUp && !it.isLoopback }
            .flatMap { it.inetAddresses.toList() }
            .filter { Proto.redialable(it) }
            .mapNotNull { it.hostAddress?.substringBefore('%') }
            .distinct().take(8)
    }.getOrDefault(emptyList())

    private fun parseAddrs(a: JSONArray?): List<InetSocketAddress> = a?.let {
        (0 until it.length()).mapNotNull { i ->
            val s = it.optString(i)
            val host = s.substringBeforeLast(':').removePrefix("[").removeSuffix("]")
            val port = s.substringAfterLast(':').toIntOrNull()?.takeIf { p -> p in 1..65535 } ?: return@mapNotNull null
            // Literals only (stored by us), so this never does a DNS lookup.
            runCatching { InetSocketAddress(InetAddress.getByName(host), port) }.getOrNull()
        }
    }.orEmpty().take(MAX_ADDRS)

    /** Remembers where a computer can be reached: where we see it now, then what it says it has. */
    private fun learnAddrs(dev: Device, seen: InetAddress?, peer: Proto.Peer) {
        val port = peer.tcpPort ?: return
        val told = peer.addresses.mapNotNull { runCatching { InetAddress.getByName(it) }.getOrNull() }.filter { Proto.redialable(it) }
        val fresh = (listOfNotNull(seen) + told).map { InetSocketAddress(it, port) }
        val all = (fresh + dev.addrs).distinct().take(MAX_ADDRS)
        if (all == dev.addrs) return
        dev.addrs = all
        if (dev.paired) save(dev)
    }

    private fun save(dev: Device) {
        val cert = dev.trustedCert ?: return
        val addrs = JSONArray(dev.addrs.map { a ->
            val h = a.address.hostAddress.orEmpty().substringBefore('%')
            if (':' in h) "[$h]:${a.port}" else "$h:${a.port}"
        })
        trusted.edit().putString(dev.id, JSONObject()
            .put("name", dev.name).put("type", dev.type)
            .put("cert", Base64.encodeToString(cert, Base64.NO_WRAP))
            .put("addresses", addrs).toString()).apply()
    }

    fun stop() {
        main.removeCallbacks(redialTick)
        bt.stop()
        phone.stop()
        runCatching { server?.close() }
        runCatching { udp?.close() }
        devices.values.forEach { it.link?.close() }
        pool.shutdownNow()
    }

    private fun serveTcp() {
        val s = (Proto.TCP_MIN..Proto.TCP_MAX).firstNotNullOfOrNull { port ->
            runCatching { ServerSocket().apply { reuseAddress = true; bind(InetSocketAddress(port)) } }.getOrNull()
        } ?: run { Log.w(TAG, "no free TCP port"); return }
        server = s
        announce()
        while (!s.isClosed) {
            val sock = runCatching { s.accept() }.getOrNull() ?: break
            pool.execute { runCatching { accept(sock) }.onFailure { Log.d(TAG, "incoming: $it"); runCatching { sock.close() } } }
        }
    }

    private fun listenUdp() {
        val sock = runCatching {
            DatagramSocket(null).apply { reuseAddress = true; broadcast = true; bind(InetSocketAddress(Proto.UDP_PORT)) }
        }.getOrElse { Log.w(TAG, "UDP $it"); return }
        udp = sock
        val buf = ByteArray(Proto.MAX_IDENTITY)
        while (!sock.isClosed) {
            val dp = DatagramPacket(buf, buf.size)
            if (runCatching { sock.receive(dp) }.isFailure) break
            val peer = runCatching { Proto.parseIdentity(JSONObject(String(dp.data, 0, dp.length))) }.getOrNull() ?: continue
            val port = peer.tcpPort ?: continue
            if (peer.id == keys.deviceId || devices[peer.id]?.onWifi == true || !connecting.add(peer.id)) continue
            val addr = dp.address
            pool.execute {
                try { connect(addr, port, peer) } catch (e: Exception) { Log.d(TAG, "connect ${peer.name}: $e") }
                finally { connecting.remove(peer.id) }
            }
        }
    }

    /** Tells the network we are here (also after Wi-Fi reconnects). */
    fun announce() {
        val port = server?.localPort ?: return
        pool.execute {
            runCatching {
                DatagramSocket().use { s ->
                    s.broadcast = true
                    val data = Proto.bytes(Proto.identity(keys.deviceId, myName, port))
                    s.send(DatagramPacket(data, data.size, InetAddress.getByName("255.255.255.255"), Proto.UDP_PORT))
                }
            }.onFailure { Log.d(TAG, "announce: $it") }
        }
    }

    /** Connects to a computer by address, for networks that block broadcast. */
    fun connectTo(host: String) = pool.execute {
        runCatching { connect(InetAddress.getByName(host), Proto.TCP_MIN, null) }.onFailure { Log.d(TAG, "connect $host: $it") }
    }

    // ---------------- handshake ----------------

    private fun readIdentity(input: InputStream): Proto.Peer {
        while (true) {
            val line = Proto.readLine(input, Proto.MAX_IDENTITY) ?: throw IOException("closed before identity")
            if (line.isBlank()) continue
            val peer = Proto.parseIdentity(JSONObject(line)) ?: throw IOException("bad identity")
            if (peer.version < Proto.VERSION) throw IOException("${peer.name} uses protocol ${peer.version}; update it")
            return peer
        }
    }

    /** A computer connected to us: it sends its identity, then we are the TLS client. */
    private fun accept(sock: Socket) {
        sock.soTimeout = HANDSHAKE_TIMEOUT_MS
        val pre = readIdentity(sock.getInputStream())
        if (pre.id == keys.deviceId || devices[pre.id]?.onWifi == true) return sock.close()
        val ssl = keys.ssl.socketFactory.createSocket(sock, sock.inetAddress.hostAddress, sock.port, true) as SSLSocket
        ssl.useClientMode = true
        ssl.startHandshake()
        run(Conn.of(ssl), pre)
    }

    /**
     * A computer opened a Bluetooth connection to us. Same handshake as an
     * incoming TCP connection: its identity in plaintext, then we are the TLS client.
     */
    fun acceptStream(rawIn: InputStream, rawOut: OutputStream, close: () -> Unit) {
        // Bluetooth sockets have no read timeout: close a stalled handshake from outside.
        val watchdog = Runnable { Log.d(TAG, "bluetooth handshake timed out"); close() }
        main.postDelayed(watchdog, HANDSHAKE_TIMEOUT_MS.toLong())
        try {
            val pre = readIdentity(rawIn)
            if (pre.id == keys.deviceId || devices[pre.id]?.connected == true) return close()
            val tls = EngineTls(keys.ssl.createSSLEngine().apply { useClientMode = true }, rawIn, rawOut)
            tls.handshake()
            run(Conn.of(tls, close) { main.removeCallbacks(watchdog) }, pre)
        } catch (e: Exception) {
            Log.d(TAG, "bluetooth link: $e")
            close()
        } finally {
            main.removeCallbacks(watchdog)
        }
    }

    /** We heard a computer: we send our identity, then we are the TLS server. */
    private fun connect(addr: InetAddress, port: Int, hint: Proto.Peer?) {
        val sock = Socket()
        sock.connect(InetSocketAddress(addr, port), 5000)
        sock.soTimeout = HANDSHAKE_TIMEOUT_MS
        sock.getOutputStream().write(Proto.bytes(Proto.identity(keys.deviceId, myName, server?.localPort, myAddresses())))
        val ssl = keys.ssl.socketFactory.createSocket(sock, addr.hostAddress, port, true) as SSLSocket
        ssl.useClientMode = false
        ssl.needClientAuth = true
        ssl.startHandshake()
        run(Conn.of(ssl), hint)
    }

    private fun run(conn: Conn, hint: Proto.Peer?) {
        val cert = conn.peerCert
        val input = conn.input
        conn.output.apply { write(Proto.bytes(Proto.identity(keys.deviceId, myName, server?.localPort, myAddresses()))); flush() }
        val peer = readIdentity(input)
        if (hint != null && hint.id != peer.id) throw IOException("device id changed")
        if (peer.id == keys.deviceId) return conn.close()

        val dev = devices.getOrPut(peer.id) { Device(peer.id, peer.name, peer.type) }
        val link: Link
        synchronized(dev) {
            val pinned = dev.trustedCert
            if (pinned != null && !pinned.contentEquals(cert)) {
                Log.w(TAG, "${peer.name}: certificate changed, refusing")
                return conn.close()
            }
            val old = dev.link
            // Wi-Fi replaces Bluetooth (faster, carries files); otherwise keep the first link.
            if (old != null && !(old.bluetooth && !conn.bluetooth)) return conn.close()
            old?.close()
            dev.name = peer.name
            dev.type = peer.type
            link = Link(dev, conn)
            dev.link = link
        }
        conn.ready()
        learnAddrs(dev, conn.addr, peer)
        Log.i(TAG, "${peer.name} connected")
        changed()
        if (dev.paired) onPairedLink(dev)
        checkQr(dev)
        try {
            while (true) {
                val line = Proto.readLine(input, Proto.MAX_PACKET) ?: break
                if (line.isBlank()) continue
                val p = runCatching { JSONObject(line) }.getOrNull() ?: continue
                runCatching { onPacket(dev, p) }.onFailure { Log.w(TAG, "packet ${p.optString("type")}: $it") }
            }
        } catch (e: IOException) {
            Log.d(TAG, "${dev.name}: $e")
        } finally {
            synchronized(dev) { if (dev.link === link) { dev.link = null; dev.pair = PairState.IDLE } }
            link.close()
            if (!dev.paired) devices.remove(dev.id, dev)
            changed()
        }
    }

    // ---------------- pairing ----------------

    fun code(dev: Device): String? {
        val link = dev.link ?: return null
        if (dev.pair == PairState.IDLE) return null
        val theirs = runCatching {
            java.security.cert.CertificateFactory.getInstance("X.509")
                .generateCertificate(link.cert.inputStream()).publicKey.encoded
        }.getOrNull() ?: return null
        return Proto.verificationKey(keys.spki, theirs, dev.pairTs)
    }

    fun requestPair(dev: Device, qrToken: String? = null) {
        val link = dev.link ?: return
        if (dev.paired || (dev.pair == PairState.INCOMING && qrToken == null)) return
        dev.pairTs = System.currentTimeMillis() / 1000
        dev.pairAt = System.currentTimeMillis()
        dev.pair = PairState.REQUESTED
        val body = JSONObject().put("pair", true).put("timestamp", dev.pairTs)
        if (qrToken != null) body.put("duolinkToken", qrToken)
        link.send(Proto.packet(Proto.PAIR, body))
        changed()
    }

    // ---------------- QR pairing ----------------

    /** The computer whose QR code was scanned last; pairing waits for its link. */
    @Volatile private var pendingQr: QrLink? = null

    /** Connects to the computer from a scanned QR code and pairs with it. */
    fun pairByQr(q: QrLink) {
        pendingQr = q
        devices[q.id]?.takeIf { it.connected }?.let { return checkQr(it) }
        for ((host, port) in q.addrs) pool.execute {
            runCatching { connect(InetAddress.getByName(host), port, null) }.onFailure { Log.d(TAG, "qr connect $host: $it") }
        }
        announce()
    }

    /** The link is up: pair only if its certificate is the one the QR code named. */
    private fun checkQr(dev: Device) {
        val q = pendingQr?.takeIf { it.id == dev.id } ?: return
        val cert = dev.link?.cert ?: return
        pendingQr = null
        if (!q.matches(cert)) {
            Log.w(TAG, "${dev.name}: certificate does not match the scanned QR code")
            return notifyText(ctx.getString(R.string.qr_mismatch))
        }
        if (dev.paired) return notifyText(ctx.getString(R.string.qr_already, dev.name))
        requestPair(dev, q.token)
    }

    fun acceptPair(dev: Device) {
        val link = dev.link ?: return
        if (dev.pair != PairState.INCOMING) return
        link.send(Proto.packet(Proto.PAIR, JSONObject().put("pair", true)))
        trust(dev)
    }

    fun rejectPair(dev: Device) {
        dev.link?.send(Proto.packet(Proto.PAIR, JSONObject().put("pair", false)))
        dev.pair = PairState.IDLE
        nm.cancel(dev.id.hashCode())
        changed()
    }

    fun unpair(dev: Device) {
        dev.link?.send(Proto.packet(Proto.PAIR, JSONObject().put("pair", false)))
        untrust(dev)
    }

    private fun trust(dev: Device) {
        val link = dev.link ?: return
        dev.trustedCert = link.cert
        dev.pair = PairState.IDLE
        save(dev)
        nm.cancel(dev.id.hashCode())
        changed()
        onPairedLink(dev)
    }

    private fun untrust(dev: Device) {
        dev.trustedCert = null
        dev.pair = PairState.IDLE
        trusted.edit().remove(dev.id).apply()
        if (!dev.connected) devices.remove(dev.id)
        changed()
    }

    private fun handlePair(dev: Device, body: JSONObject) {
        if (!body.optBoolean("pair")) {
            if (dev.paired) untrust(dev) else { dev.pair = PairState.IDLE; nm.cancel(dev.id.hashCode()); changed() }
            return
        }
        if (dev.paired) {
            dev.link?.send(Proto.packet(Proto.PAIR, JSONObject().put("pair", true)))
            return
        }
        if (dev.pair == PairState.REQUESTED && System.currentTimeMillis() - dev.pairAt < PAIR_TIMEOUT_MS) {
            trust(dev)
            return
        }
        dev.pairTs = body.optLong("timestamp", System.currentTimeMillis() / 1000)
        dev.pair = PairState.INCOMING
        changed()
        val accept = serviceIntent(ACTION_ACCEPT, dev.id, 1)
        val reject = serviceIntent(ACTION_REJECT, dev.id, 2)
        notify(dev.id.hashCode(), ctx.getString(R.string.pair_request, dev.name),
            ctx.getString(R.string.pair_code, code(dev) ?: "?")) {
            addAction(Notification.Action.Builder(null, ctx.getString(R.string.accept), accept).build())
            addAction(Notification.Action.Builder(null, ctx.getString(R.string.reject), reject).build())
            setContentIntent(activityIntent())
        }
    }

    private fun onPairedLink(dev: Device) {
        lastBattery?.let { dev.link?.send(Proto.packet(Proto.BATTERY, it)) }
    }

    // ---------------- features ----------------

    /** Sends to every paired, connected computer. */
    fun broadcast(p: JSONObject) = devices.values.filter { it.paired }.forEach { it.link?.send(p) }

    fun firstReady(): Device? = devices.values.firstOrNull { it.paired && it.connected }

    private fun onPacket(dev: Device, p: JSONObject) {
        val body = p.optJSONObject("body") ?: JSONObject()
        val type = p.optString("type")
        if (type == Proto.PAIR) return handlePair(dev, body)
        if (!dev.paired) return
        when (type) {
            Proto.PING -> notify(("ping" + dev.id).hashCode(), ctx.getString(R.string.ping_from, dev.name),
                Proto.cleanName(body.optString("message", ctx.getString(R.string.ping))))
            Proto.NOTIFICATION_REQUEST -> {
                if (body.has("cancel")) Mirror.instance?.dismiss(body.optString("cancel"))
                if (body.optBoolean("request")) Mirror.instance?.sendAll(dev)
            }
            Proto.NOTIFICATION_REPLY -> Mirror.instance?.reply(body.optString("requestReplyId"), body.optString("message"))
            Proto.CLIPBOARD, Proto.CLIPBOARD_CONNECT -> {
                val text = body.optString("content")
                if (type == Proto.CLIPBOARD_CONNECT && body.optLong("timestamp", 0) == 0L) return
                if (text.isNotEmpty() && text.length <= Proto.MAX_TEXT) setClipboard(text)
            }
            Proto.SHARE -> receiveShare(dev, p, body)
            Proto.TELEPHONY_MUTE -> phone.muteRinger()
            Proto.SMS_REQUEST_CONVERSATIONS -> phone.sendConversations(dev)
            Proto.SMS_REQUEST_CONVERSATION ->
                phone.sendConversation(dev, body.optLong("threadID"), body.optInt("numberToRequest", 50))
            Proto.SMS_REQUEST -> phone.sendSms(body)
        }
    }

    private fun setClipboard(text: String) = main.post {
        ctx.getSystemService(ClipboardManager::class.java)?.setPrimaryClip(ClipData.newPlainText("Duolink", text))
    }

    fun ping(dev: Device) = dev.link?.send(Proto.packet(Proto.PING))

    fun sendClipboard(dev: Device, text: String) =
        dev.link?.send(Proto.packet(Proto.CLIPBOARD, JSONObject().put("content", text)))

    fun shareText(dev: Device, text: String) {
        val t = text.trim()
        val body = if (t.startsWith("http://") || t.startsWith("https://")) JSONObject().put("url", t) else JSONObject().put("text", text)
        dev.link?.send(Proto.packet(Proto.SHARE, body))
    }

    fun setBattery(charge: Int, charging: Boolean, low: Boolean) {
        val b = JSONObject().put("currentCharge", charge).put("isCharging", charging).put("thresholdEvent", if (low) 1 else 0)
        if (b.toString() == lastBattery?.toString()) return
        lastBattery = b
        broadcast(Proto.packet(Proto.BATTERY, b))
    }

    // ---------------- files ----------------

    private fun copyExact(input: InputStream, out: OutputStream, size: Long) {
        val buf = ByteArray(64 * 1024)
        var left = size
        while (left > 0) {
            val n = input.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
            if (n < 0) throw IOException("transfer ended early")
            out.write(buf, 0, n)
            left -= n
        }
        out.flush()
    }

    /**
     * Offers a file to a computer; it connects to us and we are the TLS server.
     * The stream is opened by the caller (the share screen) while it still holds
     * the permission to read the file.
     */
    fun sendStream(dev: Device, name: String, size: Long, stream: InputStream) = pool.execute {
        val link = dev.link
        try {
            if (link == null) throw IOException(ctx.getString(R.string.no_computer))
            if (link.addr == null) throw IOException(ctx.getString(R.string.files_need_wifi))
            val ss = (Proto.PAYLOAD_MIN..Proto.PAYLOAD_MAX).firstNotNullOfOrNull { port ->
                runCatching { ServerSocket(port) }.getOrNull()
            } ?: ServerSocket(0)
            ss.use {
                ss.soTimeout = 60_000
                val info = JSONObject().put("port", ss.localPort)
                val body = JSONObject().put("filename", Proto.safeFilename(name)).put("numberOfFiles", 1).put("totalPayloadSize", size)
                link.send(Proto.packet(Proto.SHARE, body).put("payloadSize", size).put("payloadTransferInfo", info))
                val sock = ss.accept()
                val ssl = keys.ssl.socketFactory.createSocket(sock, sock.inetAddress.hostAddress, sock.port, true) as SSLSocket
                ssl.useClientMode = false
                ssl.needClientAuth = true
                ssl.soTimeout = 30_000
                ssl.use {
                    ssl.startHandshake()
                    if (!ssl.session.peerCertificates.first().encoded.contentEquals(link.cert)) throw IOException("certificate mismatch")
                    copyExact(stream, BufferedOutputStream(ssl.outputStream), size)
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "send $name: $e")
            notify(("send" + name).hashCode(), ctx.getString(R.string.send_failed, name), e.message ?: "")
        } finally {
            runCatching { stream.close() }
        }
    }

    private fun receiveShare(dev: Device, p: JSONObject, body: JSONObject) {
        val link = dev.link ?: return
        val port = p.optJSONObject("payloadTransferInfo")?.optInt("port", 0) ?: 0
        val size = p.optLong("payloadSize", -1)
        when {
            body.has("filename") && port in 1..65535 && size >= 0 && link.addr != null ->
                pool.execute { download(dev, link, link.addr!!, port, size, Proto.safeFilename(body.optString("filename"))) }
            body.has("url") -> {
                val url = body.optString("url")
                if (!(url.startsWith("http://") || url.startsWith("https://"))) return
                val open = PendingIntent.getActivity(ctx, url.hashCode(), Intent(Intent.ACTION_VIEW, Uri.parse(url)), PendingIntent.FLAG_IMMUTABLE)
                notify(url.hashCode(), ctx.getString(R.string.link_from, dev.name), url) { setContentIntent(open) }
            }
            body.has("text") -> {
                val text = body.optString("text").take(Proto.MAX_TEXT)
                setClipboard(text)
                notify(("text" + dev.id).hashCode(), ctx.getString(R.string.text_from, dev.name), text.take(200))
            }
        }
    }

    private fun download(dev: Device, link: Link, addr: InetAddress, port: Int, size: Long, name: String) {
        try {
            val sock = Socket().apply { connect(InetSocketAddress(addr, port), 10_000) }
            val ssl = keys.ssl.socketFactory.createSocket(sock, addr.hostAddress, port, true) as SSLSocket
            ssl.useClientMode = true
            ssl.soTimeout = 30_000
            ssl.use {
                ssl.startHandshake()
                if (!ssl.session.peerCertificates.first().encoded.contentEquals(link.cert)) throw IOException("certificate mismatch")
                val input = BufferedInputStream(ssl.inputStream)
                if (Build.VERSION.SDK_INT >= 29) {
                    val values = ContentValues().apply {
                        put(MediaStore.Downloads.DISPLAY_NAME, name)
                        put(MediaStore.Downloads.IS_PENDING, 1)
                    }
                    val resolver = ctx.contentResolver
                    val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: throw IOException("cannot create file")
                    try {
                        resolver.openOutputStream(uri)!!.use { copyExact(input, it, size) }
                        resolver.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
                    } catch (e: Exception) {
                        resolver.delete(uri, null, null)
                        throw e
                    }
                } else {
                    val dir = ctx.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: throw IOException("no storage")
                    val stem = name.substringBeforeLast('.', name)
                    val ext = if ('.' in name) "." + name.substringAfterLast('.') else ""
                    var f = File(dir, name)
                    var i = 2
                    while (f.exists()) f = File(dir, "$stem (${i++})$ext")
                    f.outputStream().use { copyExact(input, it, size) }
                }
            }
            notify(("recv" + name).hashCode(), ctx.getString(R.string.received_from, name, dev.name), ctx.getString(R.string.in_downloads))
        } catch (e: Exception) {
            Log.w(TAG, "receive $name: $e")
            notify(("recv" + name).hashCode(), ctx.getString(R.string.receive_failed, name), e.message ?: "")
        }
    }

    // ---------------- local notifications ----------------

    private fun serviceIntent(action: String, device: String, req: Int): PendingIntent =
        PendingIntent.getService(ctx, device.hashCode() * 4 + req,
            Intent(ctx, DuolinkService::class.java).setAction(action).putExtra(EXTRA_DEVICE, device),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)

    fun activityIntent(): PendingIntent =
        PendingIntent.getActivity(ctx, 0, Intent(ctx, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)

    /** A one-line note from Duolink itself (a text could not be sent...). */
    fun notifyText(text: String) = notify(text.hashCode(), ctx.getString(R.string.app_name), text)

    private fun notify(id: Int, title: String, text: String, extra: Notification.Builder.() -> Unit = {}) {
        val n = Notification.Builder(ctx, CH_EVENTS)
            .setSmallIcon(R.drawable.ic_link)
            .setContentTitle(title)
            .setContentText(text)
            .setAutoCancel(true)
            .apply(extra)
            .build()
        runCatching { nm.notify(id, n) }
    }
}
