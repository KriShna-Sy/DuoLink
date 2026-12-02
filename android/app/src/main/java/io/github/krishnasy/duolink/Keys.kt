package io.github.krishnasy.duolink

import android.content.Context
import android.util.Base64
import java.io.ByteArrayOutputStream
import java.math.BigInteger
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.Signature
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import java.security.spec.PKCS8EncodedKeySpec
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.UUID
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.TrustManager
import javax.net.ssl.X509TrustManager

/** Minimal DER writer, enough to build one self-signed certificate. */
private object Der {
    private fun tlv(tag: Int, body: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        out.write(tag)
        val n = body.size
        when {
            n < 0x80 -> out.write(n)
            n < 0x100 -> { out.write(0x81); out.write(n) }
            n < 0x10000 -> { out.write(0x82); out.write(n shr 8); out.write(n and 0xff) }
            else -> { out.write(0x83); out.write(n shr 16); out.write((n shr 8) and 0xff); out.write(n and 0xff) }
        }
        out.write(body)
        return out.toByteArray()
    }

    fun seq(vararg parts: ByteArray) = tlv(0x30, parts.fold(ByteArray(0)) { a, b -> a + b })
    fun set(vararg parts: ByteArray) = tlv(0x31, parts.fold(ByteArray(0)) { a, b -> a + b })
    fun int(v: Long) = tlv(0x02, BigInteger.valueOf(v).toByteArray())
    fun utf8(s: String) = tlv(0x0c, s.toByteArray())
    fun utcTime(d: Date): ByteArray {
        val f = SimpleDateFormat("yyMMddHHmmss'Z'", Locale.US).apply { timeZone = TimeZone.getTimeZone("UTC") }
        return tlv(0x17, f.format(d).toByteArray())
    }
    fun bits(b: ByteArray) = tlv(0x03, byteArrayOf(0) + b)
    fun explicit0(b: ByteArray) = tlv(0xa0, b)
    fun oid(vararg arcs: Int): ByteArray {
        val out = ByteArrayOutputStream()
        out.write(arcs[0] * 40 + arcs[1])
        for (arc in arcs.drop(2)) {
            var v = arc
            val stack = mutableListOf(v and 0x7f)
            v = v shr 7
            while (v > 0) { stack.add((v and 0x7f) or 0x80); v = v shr 7 }
            stack.reversed().forEach { out.write(it) }
        }
        return tlv(0x06, out.toByteArray())
    }
}

/** Key material that needs no Android context (shared with the interop test). */
object KeyMaker {
    class Material(val id: String, val key: ByteArray, val cert: ByteArray)

    fun generate(): Material {
        val id = UUID.randomUUID().toString().replace("-", "")
        val kp = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1")) }.generateKeyPair()
        val ecdsaSha256 = Der.seq(Der.oid(1, 2, 840, 10045, 4, 3, 2))
        val name = Der.seq(
            Der.set(Der.seq(Der.oid(2, 5, 4, 3), Der.utf8(id))),
            Der.set(Der.seq(Der.oid(2, 5, 4, 10), Der.utf8("KDE"))),
            Der.set(Der.seq(Der.oid(2, 5, 4, 11), Der.utf8("Kde connect"))),
        )
        val now = System.currentTimeMillis()
        val day = 86_400_000L
        val tbs = Der.seq(
            Der.explicit0(Der.int(2)),
            Der.int(10),
            ecdsaSha256,
            name,
            Der.seq(Der.utcTime(Date(now - day)), Der.utcTime(Date(now + 3650 * day))),
            name,
            kp.public.encoded,
        )
        val sig = Signature.getInstance("SHA256withECDSA").run { initSign(kp.private); update(tbs); sign() }
        return Material(id, kp.private.encoded, Der.seq(tbs, ecdsaSha256, Der.bits(sig)))
    }

    fun certificate(der: ByteArray): X509Certificate =
        CertificateFactory.getInstance("X.509").generateCertificate(der.inputStream()) as X509Certificate

    fun ssl(cert: X509Certificate, keyPkcs8: ByteArray): SSLContext {
        val key: PrivateKey = KeyFactory.getInstance("EC").generatePrivate(PKCS8EncodedKeySpec(keyPkcs8))
        val ks = KeyStore.getInstance(KeyStore.getDefaultType()).apply {
            load(null, null)
            setKeyEntry("me", key, CharArray(0), arrayOf(cert))
        }
        val kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm()).apply { init(ks, CharArray(0)) }
        return SSLContext.getInstance("TLS").apply { init(kmf.keyManagers, arrayOf<TrustManager>(PinLater), null) }
    }
}

/**
 * This phone's device id, key pair and self-signed certificate (CN = device id,
 * O = KDE, OU = Kde connect, as KDE Connect expects). Kept in app-private storage.
 */
class Keys(ctx: Context) {
    val deviceId: String
    val cert: X509Certificate
    val ssl: SSLContext

    init {
        val prefs = ctx.getSharedPreferences("keys", Context.MODE_PRIVATE)
        if (!prefs.contains("cert")) {
            val m = KeyMaker.generate()
            prefs.edit()
                .putString("id", m.id)
                .putString("key", Base64.encodeToString(m.key, Base64.NO_WRAP))
                .putString("cert", Base64.encodeToString(m.cert, Base64.NO_WRAP))
                .apply()
        }
        deviceId = prefs.getString("id", "")!!
        cert = KeyMaker.certificate(Base64.decode(prefs.getString("cert", ""), Base64.NO_WRAP))
        ssl = KeyMaker.ssl(cert, Base64.decode(prefs.getString("key", ""), Base64.NO_WRAP))
    }

    /** Public key (SubjectPublicKeyInfo DER), used for the pairing code. */
    val spki: ByteArray get() = cert.publicKey.encoded
}

/**
 * Devices use self-signed certificates, so the handshake accepts any of them;
 * trust comes from pinning the certificate when the user pairs (see Core).
 */
private object PinLater : X509TrustManager {
    override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) {}
    override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {}
    override fun getAcceptedIssuers(): Array<X509Certificate> = arrayOf()
}
