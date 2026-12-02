package io.github.krishnasy.duolink

import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import javax.net.ssl.SSLEngine
import javax.net.ssl.SSLEngineResult.HandshakeStatus
import javax.net.ssl.SSLEngineResult.Status

/**
 * TLS over any pair of byte streams, for transports that are not
 * java.net.Socket (Bluetooth RFCOMM). Blocking; one reader thread and any
 * number of writer threads may use it at the same time.
 */
class EngineTls(private val engine: SSLEngine, private val rawIn: InputStream, private val rawOut: OutputStream) {
    private val readLock = Any()
    private val writeLock = Any()
    private var netIn: ByteBuffer = ByteBuffer.allocate(engine.session.packetBufferSize)
    private var appIn: ByteBuffer = ByteBuffer.allocate(engine.session.applicationBufferSize).apply { flip() }
    private var netOut: ByteBuffer = ByteBuffer.allocate(engine.session.packetBufferSize)
    private val empty: ByteBuffer = ByteBuffer.allocate(0)

    private fun runTasks() {
        while (true) (engine.delegatedTask ?: return).run()
    }

    /** Wraps once and sends whatever the engine produced. Caller holds writeLock. */
    private fun wrapOnce(src: ByteBuffer): Status {
        while (true) {
            netOut.clear()
            val r = engine.wrap(src, netOut)
            runTasks()
            when (r.status) {
                Status.BUFFER_OVERFLOW -> netOut = ByteBuffer.allocate(netOut.capacity() * 2)
                else -> {
                    netOut.flip()
                    if (netOut.hasRemaining()) rawOut.write(netOut.array(), 0, netOut.limit())
                    return r.status
                }
            }
        }
    }

    private fun sendEmpty() = synchronized(writeLock) {
        wrapOnce(empty)
        rawOut.flush()
    }

    /** Unwraps until the engine makes progress, reading from the network as needed. Caller holds readLock. */
    private fun unwrapOnce(): Status {
        while (true) {
            netIn.flip()
            appIn.compact()
            val r = try {
                engine.unwrap(netIn, appIn)
            } finally {
                netIn.compact()
                appIn.flip()
            }
            runTasks()
            when (r.status) {
                Status.OK, Status.CLOSED -> return r.status
                Status.BUFFER_OVERFLOW -> {
                    val bigger = ByteBuffer.allocate(appIn.capacity() * 2)
                    bigger.put(appIn).flip()
                    appIn = bigger
                }
                Status.BUFFER_UNDERFLOW -> {
                    if (!netIn.hasRemaining()) {
                        val bigger = ByteBuffer.allocate(netIn.capacity() * 2)
                        netIn.flip()
                        bigger.put(netIn)
                        netIn = bigger
                    }
                    val n = rawIn.read(netIn.array(), netIn.arrayOffset() + netIn.position(), netIn.remaining())
                    if (n < 0) throw IOException("connection closed during TLS")
                    netIn.position(netIn.position() + n)
                }
                null -> throw IOException("TLS engine error")
            }
        }
    }

    fun handshake() {
        engine.beginHandshake()
        while (true) {
            when (engine.handshakeStatus) {
                HandshakeStatus.NEED_WRAP -> sendEmpty()
                HandshakeStatus.NEED_TASK -> runTasks()
                HandshakeStatus.FINISHED, HandshakeStatus.NOT_HANDSHAKING, null -> return
                // NEED_UNWRAP (and NEED_UNWRAP_AGAIN on desktop Java; Android has no such value).
                else -> synchronized(readLock) {
                    if (unwrapOnce() == Status.CLOSED) throw IOException("TLS closed during handshake")
                }
            }
        }
    }

    val peerCertificate: ByteArray get() = engine.session.peerCertificates.first().encoded

    val input: InputStream = object : InputStream() {
        override fun read(): Int {
            val one = ByteArray(1)
            return if (read(one, 0, 1) < 0) -1 else one[0].toInt() and 0xff
        }

        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (len == 0) return 0
            synchronized(readLock) {
                while (!appIn.hasRemaining()) {
                    if (unwrapOnce() == Status.CLOSED) return -1
                    // TLS 1.3 may ask us to answer (key update) while reading.
                    if (engine.handshakeStatus == HandshakeStatus.NEED_WRAP) sendEmpty()
                }
                val n = minOf(len, appIn.remaining())
                appIn.get(b, off, n)
                return n
            }
        }
    }

    val output: OutputStream = object : OutputStream() {
        override fun write(b: Int) = write(byteArrayOf(b.toByte()), 0, 1)

        override fun write(b: ByteArray, off: Int, len: Int) {
            synchronized(writeLock) {
                val src = ByteBuffer.wrap(b, off, len)
                while (src.hasRemaining()) {
                    if (wrapOnce(src) == Status.CLOSED) throw IOException("TLS closed")
                }
            }
        }

        override fun flush() = synchronized(writeLock) { rawOut.flush() }
    }

    fun close() {
        runCatching {
            engine.closeOutbound()
            synchronized(writeLock) { wrapOnce(empty); rawOut.flush() }
        }
        runCatching { rawOut.close() }
        runCatching { rawIn.close() }
    }
}
