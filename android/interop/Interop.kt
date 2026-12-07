// Interop check between the Android app's protocol code and duolinkd, run on
// a plain JVM (no device needed). It plays the phone using the app's own
// Proto and KeyMaker code. See android/interop/README.md.
import io.github.krishnasy.duolink.EngineTls
import io.github.krishnasy.duolink.KeyMaker
import io.github.krishnasy.duolink.Proto
import io.github.krishnasy.duolink.QrLink
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.BufferedOutputStream
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.StandardProtocolFamily
import java.net.UnixDomainSocketAddress
import java.nio.ByteBuffer
import java.nio.channels.Channels
import java.nio.channels.SocketChannel
import javax.net.ssl.SSLSocket
import java.net.UnixDomainSocketAddress as UnixAddr
import java.nio.channels.ServerSocketChannel
import java.security.cert.X509Certificate
import javax.net.ssl.SSLContext
import kotlin.system.exitProcess

fun control(sock: String, req: JSONObject): JSONObject {
    SocketChannel.open(StandardProtocolFamily.UNIX).use { ch ->
        ch.connect(UnixDomainSocketAddress.of(sock))
        ch.write(ByteBuffer.wrap((req.toString() + "\n").toByteArray()))
        val line = Proto.readLine(Channels.newInputStream(ch), 1 shl 20)!!
        return JSONObject(line)
    }
}

fun check(ok: Boolean, what: String) {
    if (!ok) { System.err.println("FAIL: $what"); exitProcess(1) }
    println("ok: $what")
}

fun waitFor(what: String, f: () -> Boolean) {
    val end = System.currentTimeMillis() + 10_000
    while (System.currentTimeMillis() < end) { if (f()) return check(true, what); Thread.sleep(50) }
    check(false, what)
}

fun main(args: Array<String>) {
    val (ctl, daemonPort, mode) = Triple(args[0], args[1].toInt(), args[2])
    val m = KeyMaker.generate()
    val cert = KeyMaker.certificate(m.cert)
    val ssl = KeyMaker.ssl(cert, m.key)
    if (mode == "bluetooth") return bluetooth(ctl, daemonPort, m, cert, ssl)
    if (mode == "qr") return qr(ctl, m, ssl)
    val myListen = ServerSocket(0)
    val identity = Proto.identity(m.id, "InteropPhone", myListen.localPort)

    // (peer certificate, decrypted input, encrypted output)
    val (pcCert, rawTlsIn, rawTlsOut) = when (mode) {
        "phone-dials" -> {
            // Like Core.connect: we open TCP, send identity, then we are the TLS server.
            val s = Socket().apply { connect(InetSocketAddress("127.0.0.1", daemonPort), 5000) }
            s.getOutputStream().write(Proto.bytes(identity))
            val t = (ssl.socketFactory.createSocket(s, "127.0.0.1", daemonPort, true) as SSLSocket).apply {
                useClientMode = false; needClientAuth = true; startHandshake()
            }
            Triple(t.session.peerCertificates.first().encoded, t.inputStream, t.outputStream)
        }
        "pc-dials", "pc-dials-stream" -> {
            // Like Core.accept: the computer dials us, sends identity, we are the TLS client.
            control(ctl, JSONObject().put("cmd", "connect").put("addr", "127.0.0.1:${myListen.localPort}"))
            val s = myListen.accept()
            s.soTimeout = 10_000
            val pre = Proto.parseIdentity(JSONObject(Proto.readLine(s.getInputStream(), Proto.MAX_IDENTITY)!!))
            check(pre != null && pre.version == 8, "computer sent a v8 identity before TLS")
            if (mode == "pc-dials") {
                val t = (ssl.socketFactory.createSocket(s, "127.0.0.1", s.port, true) as SSLSocket).apply {
                    useClientMode = true; startHandshake()
                }
                Triple(t.session.peerCertificates.first().encoded, t.inputStream, t.outputStream)
            } else {
                // Like Core.acceptStream (Bluetooth): TLS over plain streams via SSLEngine.
                val t = EngineTls(ssl.createSSLEngine().apply { useClientMode = true }, s.getInputStream(), s.getOutputStream())
                t.handshake()
                Triple(t.peerCertificate, t.input, t.output)
            }
        }
        else -> error("unknown mode $mode")
    }
    val input = BufferedInputStream(rawTlsIn)
    val out = BufferedOutputStream(rawTlsOut)
    fun send(p: JSONObject) { out.write(Proto.bytes(p)); out.flush() }
    fun recv(type: String): JSONObject {
        while (true) {
            val p = JSONObject(Proto.readLine(input, Proto.MAX_PACKET) ?: error("closed"))
            if (p.optString("type") == type) return p
        }
    }
    send(identity)
    val pcId = Proto.parseIdentity(recv(Proto.IDENTITY))!!.id
    check(true, "TLS up and identities exchanged ($mode)")

    fun dev(): JSONObject? {
        val d = control(ctl, JSONObject().put("cmd", "devices")).getJSONObject("result").getJSONArray("devices")
        return (0 until d.length()).map { d.getJSONObject(it) }.firstOrNull { it.getString("id") == m.id }
    }
    waitFor("computer lists the phone as connected") { dev()?.optBoolean("connected") == true }

    // The computer asks to pair; both sides must compute the same code.
    val r = control(ctl, JSONObject().put("cmd", "pair").put("id", m.id))
    check(r.optBoolean("ok"), "pair request accepted by duolinkd: $r")
    val pcCode = r.getJSONObject("result").getString("code")
    val req = recv(Proto.PAIR).getJSONObject("body")
    val pcSpki = KeyMaker.certificate(pcCert).publicKey.encoded
    val myCode = Proto.verificationKey(cert.publicKey.encoded, pcSpki, req.getLong("timestamp"))
    check(myCode == pcCode, "pairing code matches ($myCode)")
    send(Proto.packet(Proto.PAIR, JSONObject().put("pair", true)))
    waitFor("paired on the computer") { dev()?.optBoolean("paired") == true }
    check(recv(Proto.NOTIFICATION_REQUEST).getJSONObject("body").optBoolean("request"), "computer asked for existing notifications")

    send(Proto.packet(Proto.NOTIFICATION, JSONObject().put("id", "k1").put("appName", "Chat").put("title", "Asha")
        .put("text", "Lunch?").put("isClearable", true).put("requestReplyId", "r1")))
    waitFor("notification shown on the computer") { dev()?.optInt("notifications") == 1 }
    control(ctl, JSONObject().put("cmd", "reply").put("id", m.id).put("notification", "k1").put("message", "Yes"))
    val reply = recv(Proto.NOTIFICATION_REPLY).getJSONObject("body")
    check(reply.getString("requestReplyId") == "r1" && reply.getString("message") == "Yes", "reply reaches the phone")
    send(Proto.packet(Proto.BATTERY, JSONObject().put("currentCharge", 64).put("isCharging", true).put("thresholdEvent", 0)))
    waitFor("battery shown on the computer") { dev()?.optJSONObject("battery")?.optInt("charge") == 64 }

    // Computer -> phone file: like Core.download (phone is TLS client).
    val tmp = java.io.File.createTempFile("duolink", ".bin").apply { writeBytes(ByteArray(200_000) { (it % 251).toByte() }) }
    control(ctl, JSONObject().put("cmd", "share").put("id", m.id).put("path", tmp.absolutePath))
    val share = recv(Proto.SHARE)
    val port = share.getJSONObject("payloadTransferInfo").getInt("port")
    val size = share.getLong("payloadSize")
    val dl = (ssl.socketFactory.createSocket(Socket("127.0.0.1", port), "127.0.0.1", port, true) as SSLSocket).apply {
        useClientMode = true; startHandshake()
    }
    check(dl.session.peerCertificates.first().encoded.contentEquals(pcCert), "file transfer uses the link certificate")
    val got = dl.inputStream.readNBytes(size.toInt())
    check(got.contentEquals(tmp.readBytes()), "computer to phone file arrives intact")
    dl.close()

    // Phone -> computer file: like Core.sendStream (phone is TLS server).
    val ss = ServerSocket(0)
    val data = ByteArray(150_000) { (it * 7 % 256).toByte() }
    send(Proto.packet(Proto.SHARE, JSONObject().put("filename", "../from-phone.txt"))
        .put("payloadSize", data.size).put("payloadTransferInfo", JSONObject().put("port", ss.localPort)))
    val up = (ssl.socketFactory.createSocket(ss.accept(), "127.0.0.1", 0, true) as SSLSocket).apply {
        useClientMode = false; needClientAuth = true; startHandshake()
    }
    check(up.session.peerCertificates.first().encoded.contentEquals(pcCert), "computer fetches with the link certificate")
    up.outputStream.write(data); up.outputStream.flush(); up.close()
    waitFor("phone to computer file recorded") {
        dev()?.optJSONArray("received")?.let { a -> (0 until a.length()).any { a.getString(it).endsWith("/from-phone.txt") } } == true
    }
    println("ALL OK")
    exitProcess(0)
}

/**
 * Bluetooth path, with a Unix socket standing in for RFCOMM: the computer
 * dials (as BlueZ would), the phone answers like Core.acceptStream. Messages
 * work, files are refused, and a later Wi-Fi link takes over.
 */
fun bluetooth(ctl: String, daemonPort: Int, m: KeyMaker.Material, cert: X509Certificate, ssl: SSLContext) {
    val path = java.nio.file.Files.createTempDirectory("duolink-bt").resolve("rfcomm")
    val server = ServerSocketChannel.open(StandardProtocolFamily.UNIX).apply { bind(UnixAddr.of(path)) }
    val r = control(ctl, JSONObject().put("cmd", "connect").put("addr", "unix:$path"))
    check(r.optBoolean("ok"), "computer dials the stand-in Bluetooth socket: $r")
    val ch = server.accept()
    val rawIn = Channels.newInputStream(ch)
    val rawOut = Channels.newOutputStream(ch)
    val pre = Proto.parseIdentity(JSONObject(Proto.readLine(rawIn, Proto.MAX_IDENTITY)!!))
    check(pre != null && pre.version == 8, "computer sent a v8 identity before TLS")
    val t = EngineTls(ssl.createSSLEngine().apply { useClientMode = true }, rawIn, rawOut)
    t.handshake()
    val pcCert = t.peerCertificate
    val input = BufferedInputStream(t.input)
    val out = BufferedOutputStream(t.output)
    fun send(p: JSONObject) { out.write(Proto.bytes(p)); out.flush() }
    fun recv(type: String): JSONObject {
        while (true) {
            val p = JSONObject(Proto.readLine(input, Proto.MAX_PACKET) ?: error("closed"))
            if (p.optString("type") == type) return p
        }
    }
    val identity = Proto.identity(m.id, "InteropPhone", null)
    send(identity)
    recv(Proto.IDENTITY)
    fun dev(): JSONObject? {
        val d = control(ctl, JSONObject().put("cmd", "devices")).getJSONObject("result").getJSONArray("devices")
        return (0 until d.length()).map { d.getJSONObject(it) }.firstOrNull { it.getString("id") == m.id }
    }
    waitFor("computer lists the phone as connected over Bluetooth") { dev()?.optString("transport") == "bluetooth" }

    val pr = control(ctl, JSONObject().put("cmd", "pair").put("id", m.id))
    val req = recv(Proto.PAIR).getJSONObject("body")
    val myCode = Proto.verificationKey(cert.publicKey.encoded, KeyMaker.certificate(pcCert).publicKey.encoded, req.getLong("timestamp"))
    check(myCode == pr.getJSONObject("result").getString("code"), "pairing code matches over Bluetooth ($myCode)")
    send(Proto.packet(Proto.PAIR, JSONObject().put("pair", true)))
    waitFor("paired over Bluetooth") { dev()?.optBoolean("paired") == true }
    send(Proto.packet(Proto.NOTIFICATION, JSONObject().put("id", "k1").put("appName", "Chat").put("title", "Asha")
        .put("text", "Lunch?").put("isClearable", true).put("requestReplyId", "r1")))
    waitFor("notification arrives over Bluetooth") { dev()?.optInt("notifications") == 1 }
    control(ctl, JSONObject().put("cmd", "reply").put("id", m.id).put("notification", "k1").put("message", "Yes"))
    check(recv(Proto.NOTIFICATION_REPLY).getJSONObject("body").getString("message") == "Yes", "reply goes back over Bluetooth")

    val tmp = java.io.File.createTempFile("duolink", ".bin").apply { writeText("x") }
    val share = control(ctl, JSONObject().put("cmd", "share").put("id", m.id).put("path", tmp.absolutePath))
    check(!share.optBoolean("ok") && share.optString("error").contains("Wi-Fi"), "files are refused over Bluetooth: $share")

    // Wi-Fi shows up: the phone dials TCP (Core.connect); that link replaces Bluetooth.
    val s = Socket().apply { connect(InetSocketAddress("127.0.0.1", daemonPort), 5000) }
    s.getOutputStream().write(Proto.bytes(identity))
    val lan = (ssl.socketFactory.createSocket(s, "127.0.0.1", daemonPort, true) as SSLSocket).apply {
        useClientMode = false; needClientAuth = true; startHandshake()
    }
    lan.outputStream.apply { write(Proto.bytes(identity)); flush() }
    waitFor("Wi-Fi link replaces Bluetooth") { dev()?.optString("transport") == "lan" }
    // Returns (or throws) once the computer closes the old link; hangs otherwise.
    runCatching { while (Proto.readLine(input, Proto.MAX_PACKET) != null) Unit }
    check(true, "old Bluetooth link closed")
    check(dev()?.optBoolean("paired") == true, "still paired after switching")
    println("ALL OK")
    exitProcess(0)
}

/**
 * QR pairing as ScanActivity + Core.pairByQr do it: parse the computer's QR
 * link, dial an address from it, check the certificate fingerprint, and pair
 * with the one-time token, with no code to compare.
 */
fun qr(ctl: String, m: KeyMaker.Material, ssl: SSLContext) {
    val uri = control(ctl, JSONObject().put("cmd", "qr")).getJSONObject("result").getString("uri")
    val q = QrLink.parse(uri)
    check(q != null && q.addrs.isNotEmpty(), "phone parses the QR link: $uri")
    check(QrLink.parse(uri.replace("duolink://", "https://")) == null, "other links are not taken for pairing codes")
    val (host, port) = q!!.addrs.first()
    val identity = Proto.identity(m.id, "InteropPhone", null)
    val s = Socket().apply { connect(InetSocketAddress(host, port), 5000) }
    s.getOutputStream().write(Proto.bytes(identity))
    val t = (ssl.socketFactory.createSocket(s, host, port, true) as SSLSocket).apply {
        useClientMode = false; needClientAuth = true; startHandshake()
    }
    check(q.matches(t.session.peerCertificates.first().encoded), "certificate matches the QR fingerprint")
    check(!q.matches(ByteArray(10)), "a different certificate does not match")
    val input = BufferedInputStream(t.inputStream)
    val out = BufferedOutputStream(t.outputStream)
    fun send(p: JSONObject) { out.write(Proto.bytes(p)); out.flush() }
    send(identity)
    while (JSONObject(Proto.readLine(input, Proto.MAX_PACKET)!!).optString("type") != Proto.IDENTITY) Unit
    check(q.id == JSONObject(control(ctl, JSONObject().put("cmd", "devices")).toString())
        .getJSONObject("result").getJSONObject("self").getString("id"), "QR names this computer")
    send(Proto.packet(Proto.PAIR, JSONObject().put("pair", true).put("timestamp", 1).put("duolinkToken", q.token)))
    while (true) {
        val p = JSONObject(Proto.readLine(input, Proto.MAX_PACKET) ?: error("closed"))
        if (p.optString("type") == Proto.PAIR) { check(p.getJSONObject("body").optBoolean("pair"), "computer accepts the QR token"); break }
    }
    println("ALL OK")
    exitProcess(0)
}
