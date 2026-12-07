package io.github.krishnasy.duolink

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.ImageFormat
import android.graphics.SurfaceTexture
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.ImageReader
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.view.Gravity
import android.view.Surface
import android.view.TextureView
import android.widget.FrameLayout
import android.widget.TextView
import android.widget.Toast
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean

/** What a Duolink pairing QR code carries: `duolink://pair?v=1&id=…&name=…&fp=…&token=…&addr=ip:port,…`. */
class QrLink(val id: String, val name: String, val fingerprint: String, val token: String, val addrs: List<Pair<String, Int>>) {
    /** True when [cert] (DER) is the certificate the QR code was made for. */
    fun matches(cert: ByteArray): Boolean {
        val got = MessageDigest.getInstance("SHA-256").digest(cert).joinToString("") { "%02x".format(it) }
        return MessageDigest.isEqual(got.toByteArray(), fingerprint.lowercase().toByteArray())
    }

    companion object {
        private val HEX64 = Regex("^[0-9a-fA-F]{64}$")
        private val TOKEN = Regex("^[A-Za-z0-9_-]{16,64}$")
        private val HOST = Regex("^[0-9A-Za-z.:\\[\\]-]{1,64}$")

        fun parse(text: String): QrLink? {
            val u = runCatching { Uri.parse(text.trim()) }.getOrNull() ?: return null
            if (u.scheme != "duolink" || u.host != "pair") return null
            val id = u.getQueryParameter("id")?.takeIf(Proto::validId) ?: return null
            val fp = u.getQueryParameter("fp")?.takeIf { HEX64.matches(it) } ?: return null
            val token = u.getQueryParameter("token")?.takeIf { TOKEN.matches(it) } ?: return null
            val name = Proto.cleanName(u.getQueryParameter("name").orEmpty()).ifEmpty { "Computer" }
            val addrs = u.getQueryParameter("addr").orEmpty().split(',').mapNotNull { a ->
                val i = a.lastIndexOf(':')
                if (i <= 0) return@mapNotNull null
                val host = a.substring(0, i).trim('[', ']')
                val port = a.substring(i + 1).toIntOrNull()?.takeIf { it in 1..65535 } ?: return@mapNotNull null
                if (HOST.matches(host)) host to port else null
            }.take(4)
            return QrLink(id, name, fp, token, addrs)
        }
    }
}

/**
 * Scans a pairing QR code with the camera (camera2 + ZXing, no Play
 * Services). The camera frames never leave the phone.
 */
class ScanActivity : Activity() {
    private lateinit var preview: TextureView
    private var camera: CameraDevice? = null
    private var reader: ImageReader? = null
    private var thread: HandlerThread? = null
    private val busy = AtomicBoolean(false)
    @Volatile private var done = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        preview = TextureView(this)
        val hint = TextView(this).apply {
            text = getString(R.string.scan_hint)
            setTextColor(Color.WHITE)
            setBackgroundColor(0x99000000.toInt())
            val pad = (16 * resources.displayMetrics.density).toInt()
            setPadding(pad, pad, pad, pad)
        }
        setContentView(FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            addView(preview)
            addView(hint, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM))
        })
    }

    override fun onResume() {
        super.onResume()
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(arrayOf(Manifest.permission.CAMERA), 1)
            return
        }
        if (preview.isAvailable) open() else preview.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(t: SurfaceTexture, w: Int, h: Int) = open()
            override fun onSurfaceTextureSizeChanged(t: SurfaceTexture, w: Int, h: Int) {}
            override fun onSurfaceTextureDestroyed(t: SurfaceTexture) = true
            override fun onSurfaceTextureUpdated(t: SurfaceTexture) {}
        }
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (results.firstOrNull() != PackageManager.PERMISSION_GRANTED) {
            Toast.makeText(this, R.string.scan_need_camera, Toast.LENGTH_LONG).show()
            finish()
        }
        // Otherwise onResume runs again and opens the camera.
    }

    override fun onPause() {
        close()
        super.onPause()
    }

    private fun close() {
        runCatching { camera?.close() }
        runCatching { reader?.close() }
        thread?.quitSafely()
        camera = null; reader = null; thread = null
    }

    @Suppress("DEPRECATION", "MissingPermission")
    private fun open() {
        if (camera != null || done) return
        val manager = getSystemService(CameraManager::class.java) ?: return finish()
        val id = runCatching {
            manager.cameraIdList.firstOrNull {
                manager.getCameraCharacteristics(it).get(CameraCharacteristics.LENS_FACING) == CameraCharacteristics.LENS_FACING_BACK
            } ?: manager.cameraIdList.firstOrNull()
        }.getOrNull() ?: run {
            Toast.makeText(this, R.string.scan_no_camera, Toast.LENGTH_LONG).show()
            return finish()
        }
        val map = manager.getCameraCharacteristics(id).get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP) ?: return finish()
        // About 720p: sharp enough for a QR code on a screen, cheap to decode.
        val size = map.getOutputSizes(ImageFormat.YUV_420_888)
            .filter { it.width <= 1920 }
            .minByOrNull { Math.abs(it.width * it.height - 1280 * 720) } ?: return finish()
        val t = HandlerThread("scan").apply { start() }
        thread = t
        val bg = Handler(t.looper)
        val r = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
        reader = r
        r.setOnImageAvailableListener({ ir ->
            val img = runCatching { ir.acquireLatestImage() }.getOrNull() ?: return@setOnImageAvailableListener
            if (done || !busy.compareAndSet(false, true)) { img.close(); return@setOnImageAvailableListener }
            val (w, h) = img.width to img.height
            val plane = img.planes[0]
            val lum = ByteArray(w * h)
            val buf = plane.buffer
            for (row in 0 until h) {
                buf.position(row * plane.rowStride)
                buf.get(lum, row * w, w)
            }
            img.close()
            decode(lum, w, h)?.let(::found)
            busy.set(false)
        }, bg)
        try {
            manager.openCamera(id, object : CameraDevice.StateCallback() {
                override fun onOpened(cam: CameraDevice) {
                    camera = cam
                    val texture = preview.surfaceTexture ?: return cam.close()
                    texture.setDefaultBufferSize(size.width, size.height)
                    val surface = Surface(texture)
                    val req = cam.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                        addTarget(surface)
                        addTarget(r.surface)
                        set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE)
                    }
                    cam.createCaptureSession(listOf(surface, r.surface), object : CameraCaptureSession.StateCallback() {
                        override fun onConfigured(s: CameraCaptureSession) {
                            runCatching { s.setRepeatingRequest(req.build(), null, bg) }
                        }
                        override fun onConfigureFailed(s: CameraCaptureSession) = runOnUiThread { finish() }
                    }, bg)
                }
                override fun onDisconnected(cam: CameraDevice) = cam.close()
                override fun onError(cam: CameraDevice, error: Int) {
                    cam.close()
                    runOnUiThread { finish() }
                }
            }, bg)
        } catch (e: Exception) {
            Log.w("Duolink", "camera: $e")
            finish()
        }
    }

    private fun decode(lum: ByteArray, w: Int, h: Int): String? = try {
        val src = PlanarYUVLuminanceSource(lum, w, h, 0, 0, w, h, false)
        QRCodeReader().decode(BinaryBitmap(HybridBinarizer(src)), mapOf(DecodeHintType.TRY_HARDER to true)).text
    } catch (e: Exception) {
        null
    }

    private fun found(text: String) {
        val q = QrLink.parse(text) ?: return runOnUiThread {
            Toast.makeText(this, R.string.scan_not_duolink, Toast.LENGTH_SHORT).show()
        }
        done = true
        runOnUiThread {
            Core.instance?.pairByQr(q)
            Toast.makeText(this, getString(R.string.scan_pairing, q.name), Toast.LENGTH_LONG).show()
            finish()
        }
    }
}
