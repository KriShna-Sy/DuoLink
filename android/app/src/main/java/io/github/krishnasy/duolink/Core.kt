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
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import javax.net.ssl.SSLSocket

private const val TAG = "Duolink"
private const val PAIR_TIMEOUT_MS = 30_000L
private const val HANDSHAKE_TIMEOUT_MS = 10_000

enum class PairState { IDLE, REQUESTED, INCOMING }

class Device(val id: String, @Volatile var name: String, @Volatile var type: String) {
    @Volatile var link: Link? = null
    @Volatile var trustedCert: ByteArray? = null
    @Volatile var pair = PairState.IDLE
    @Volatile var pairTs = 0L
    @Volatile var pairAt = 0L
    val paired get() = trustedCert != null
    val connected get() = link != null
}

class Link(val device: Device, private val socket: SSLSocket, val cert: ByteArray, val addr: InetAddress) {
    private val out = BufferedOutputStream(socket.outputStream)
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
        runCatching { socket.close() }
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
    }

    fun stop() {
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
            if (peer.id == keys.deviceId || devices[peer.id]?.connected == true || !connecting.add(peer.id)) continue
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
        if (pre.id == keys.deviceId || devices[pre.id]?.connected == true) return sock.close()
        val ssl = keys.ssl.socketFactory.createSocket(sock, sock.inetAddress.hostAddress, sock.port, true) as SSLSocket
        ssl.useClientMode = true
        ssl.startHandshake()
        run(ssl, pre, sock.inetAddress)
    }

    /** We heard a computer: we send our identity, then we are the TLS server. */
    private fun connect(addr: InetAddress, port: Int, hint: Proto.Peer?) {
        val sock = Socket()
        sock.connect(InetSocketAddress(addr, port), 5000)
        sock.soTimeout = HANDSHAKE_TIMEOUT_MS
        sock.getOutputStream().write(Proto.bytes(Proto.identity(keys.deviceId, myName, server?.localPort)))
        val ssl = keys.ssl.socketFactory.createSocket(sock, addr.hostAddress, port, true) as SSLSocket
        ssl.useClientMode = false
        ssl.needClientAuth = true
        ssl.startHandshake()
        run(ssl, hint, addr)
    }

    private fun run(ssl: SSLSocket, hint: Proto.Peer?, addr: InetAddress) {
        val cert = ssl.session.peerCertificates.first().encoded
        val input = BufferedInputStream(ssl.inputStream)
        ssl.outputStream.apply { write(Proto.bytes(Proto.identity(keys.deviceId, myName, server?.localPort))); flush() }
        val peer = readIdentity(input)
        if (hint != null && hint.id != peer.id) throw IOException("device id changed")
        if (peer.id == keys.deviceId) return ssl.close()

        val dev = devices.getOrPut(peer.id) { Device(peer.id, peer.name, peer.type) }
        val link: Link
        synchronized(dev) {
            val pinned = dev.trustedCert
            if (dev.link != null || (pinned != null && !pinned.contentEquals(cert))) {
                if (pinned != null && !pinned.contentEquals(cert)) Log.w(TAG, "${peer.name}: certificate changed, refusing")
                return ssl.close()
            }
            dev.name = peer.name
            dev.type = peer.type
            link = Link(dev, ssl, cert, addr)
            dev.link = link
        }
        ssl.soTimeout = 0
        ssl.keepAlive = true
        Log.i(TAG, "${peer.name} connected")
        changed()
        if (dev.paired) onPairedLink(dev)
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

    fun requestPair(dev: Device) {
        val link = dev.link ?: return
        if (dev.paired || dev.pair == PairState.INCOMING) return
        dev.pairTs = System.currentTimeMillis() / 1000
        dev.pairAt = System.currentTimeMillis()
        dev.pair = PairState.REQUESTED
        link.send(Proto.packet(Proto.PAIR, JSONObject().put("pair", true).put("timestamp", dev.pairTs)))
        changed()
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
        trusted.edit().putString(dev.id, JSONObject()
            .put("name", dev.name).put("type", dev.type)
            .put("cert", Base64.encodeToString(link.cert, Base64.NO_WRAP)).toString()).apply()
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
            body.has("filename") && port in 1..65535 && size >= 0 ->
                pool.execute { download(dev, link, port, size, Proto.safeFilename(body.optString("filename"))) }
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

    private fun download(dev: Device, link: Link, port: Int, size: Long, name: String) {
        try {
            val sock = Socket().apply { connect(InetSocketAddress(link.addr, port), 10_000) }
            val ssl = keys.ssl.socketFactory.createSocket(sock, link.addr.hostAddress, port, true) as SSLSocket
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
