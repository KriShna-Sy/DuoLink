package io.github.krishnasy.duolink

import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.security.MessageDigest

/** KDE Connect protocol v8 constants and helpers (same rules as duolink-proto). */
object Proto {
    const val VERSION = 8
    const val UDP_PORT = 1716
    const val TCP_MIN = 1716
    const val TCP_MAX = 1764
    const val PAYLOAD_MIN = 1739
    const val PAYLOAD_MAX = 1764
    const val MAX_IDENTITY = 8 * 1024
    const val MAX_PACKET = 4 * 1024 * 1024
    const val MAX_TEXT = 1024 * 1024

    const val IDENTITY = "kdeconnect.identity"
    const val PAIR = "kdeconnect.pair"
    const val PING = "kdeconnect.ping"
    const val BATTERY = "kdeconnect.battery"
    const val NOTIFICATION = "kdeconnect.notification"
    const val NOTIFICATION_REQUEST = "kdeconnect.notification.request"
    const val NOTIFICATION_REPLY = "kdeconnect.notification.reply"
    const val CLIPBOARD = "kdeconnect.clipboard"
    const val CLIPBOARD_CONNECT = "kdeconnect.clipboard.connect"
    const val SHARE = "kdeconnect.share.request"
    const val TELEPHONY = "kdeconnect.telephony"
    const val TELEPHONY_MUTE = "kdeconnect.telephony.request_mute"
    const val SMS_MESSAGES = "kdeconnect.sms.messages"
    const val SMS_REQUEST = "kdeconnect.sms.request"
    const val SMS_REQUEST_CONVERSATIONS = "kdeconnect.sms.request_conversations"
    const val SMS_REQUEST_CONVERSATION = "kdeconnect.sms.request_conversation"

    private val INCOMING = listOf(PING, NOTIFICATION_REQUEST, NOTIFICATION_REPLY, CLIPBOARD, CLIPBOARD_CONNECT, SHARE,
        TELEPHONY_MUTE, SMS_REQUEST, SMS_REQUEST_CONVERSATIONS, SMS_REQUEST_CONVERSATION)
    private val OUTGOING = listOf(PING, BATTERY, NOTIFICATION, CLIPBOARD, CLIPBOARD_CONNECT, SHARE, TELEPHONY, SMS_MESSAGES)

    fun packet(type: String, body: JSONObject = JSONObject()): JSONObject =
        JSONObject().put("id", System.currentTimeMillis()).put("type", type).put("body", body)

    fun identity(id: String, name: String, tcpPort: Int?): JSONObject {
        val body = JSONObject()
            .put("deviceId", id)
            .put("deviceName", name)
            .put("deviceType", "phone")
            .put("protocolVersion", VERSION)
            .put("incomingCapabilities", JSONArray(INCOMING))
            .put("outgoingCapabilities", JSONArray(OUTGOING))
        if (tcpPort != null) body.put("tcpPort", tcpPort)
        return packet(IDENTITY, body)
    }

    fun bytes(p: JSONObject): ByteArray = (p.toString() + "\n").toByteArray(Charsets.UTF_8)

    /** A validated peer identity. */
    class Peer(val id: String, val name: String, val type: String, val version: Int, val tcpPort: Int?)

    fun parseIdentity(p: JSONObject): Peer? {
        if (p.optString("type") != IDENTITY) return null
        val b = p.optJSONObject("body") ?: return null
        val id = b.optString("deviceId")
        if (!validId(id)) return null
        val name = cleanName(b.optString("deviceName"))
        if (name.isEmpty()) return null
        val type = b.optString("deviceType").takeIf { it in setOf("desktop", "laptop", "phone", "tablet", "tv") } ?: "desktop"
        val port = b.optInt("tcpPort", 0).takeIf { it in 1..65535 }
        return Peer(id, name, type, b.optInt("protocolVersion", 0), port)
    }

    private val ID_RE = Regex("^[A-Za-z0-9_-]{8,64}$")
    fun validId(id: String) = ID_RE.matches(id)

    fun cleanName(s: String): String =
        s.filter { !it.isISOControl() && it !in "\"'<>&\\" }.take(32).trim()

    fun safeFilename(name: String): String {
        val base = name.substringAfterLast('/').substringAfterLast('\\')
        val out = base.filter { !it.isISOControl() && it !in "/\\:*?\"<>|" }.trim().trimStart('.').take(200)
        return out.ifEmpty { "received-file" }
    }

    private fun compareUnsigned(a: ByteArray, b: ByteArray): Int {
        for (i in 0 until minOf(a.size, b.size)) {
            val d = (a[i].toInt() and 0xff) - (b[i].toInt() and 0xff)
            if (d != 0) return d
        }
        return a.size - b.size
    }

    /** SHA-256 over both public keys (larger first) and the request timestamp; 8 hex digits. */
    fun verificationKey(ours: ByteArray, theirs: ByteArray, timestamp: Long): String {
        val (a, b) = if (compareUnsigned(ours, theirs) >= 0) ours to theirs else theirs to ours
        val md = MessageDigest.getInstance("SHA-256")
        md.update(a)
        md.update(b)
        md.update(timestamp.toString().toByteArray())
        return md.digest().take(4).joinToString("") { "%02X".format(it) }
    }

    /** Reads one newline-terminated line of at most [max] bytes; null at end of stream. */
    fun readLine(input: InputStream, max: Int): String? {
        val out = ByteArrayOutputStream()
        while (true) {
            val c = input.read()
            if (c < 0) {
                if (out.size() == 0) return null
                throw IOException("stream ended mid-packet")
            }
            if (c == '\n'.code) return out.toString("UTF-8")
            out.write(c)
            if (out.size() > max) throw IOException("packet too large")
        }
    }
}
