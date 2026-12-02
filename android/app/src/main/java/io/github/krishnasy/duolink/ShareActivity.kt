package io.github.krishnasy.duolink

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.widget.Toast

/** "Share > Duolink": sends files, links or text to the connected computer. */
class ShareActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val core = Core.instance
        val dev = core?.firstReady()
        if (core == null || dev == null) {
            DuolinkService.start(this)
            Toast.makeText(this, R.string.no_computer, Toast.LENGTH_LONG).show()
            finish()
            return
        }
        val uris = streams(intent)
        if (uris.isNotEmpty()) {
            // Open each file now, while this screen holds the permission to read it.
            for (uri in uris) {
                var name = "file"
                var size = -1L
                contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { c ->
                    if (c.moveToFirst()) {
                        name = c.getString(0) ?: name
                        if (!c.isNull(1)) size = c.getLong(1)
                    }
                }
                val stream = runCatching { contentResolver.openInputStream(uri) }.getOrNull()
                if (stream == null || size < 0) continue
                core.sendStream(dev, name, size, stream)
            }
        } else {
            intent.getStringExtra(Intent.EXTRA_TEXT)?.takeIf { it.isNotBlank() }?.let { core.shareText(dev, it) }
        }
        Toast.makeText(this, getString(R.string.sending_to, dev.name), Toast.LENGTH_SHORT).show()
        finish()
    }

    @Suppress("DEPRECATION")
    private fun streams(i: Intent): List<Uri> = when (i.action) {
        Intent.ACTION_SEND -> listOfNotNull(
            if (Build.VERSION.SDK_INT >= 33) i.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
            else i.getParcelableExtra(Intent.EXTRA_STREAM)
        )
        Intent.ACTION_SEND_MULTIPLE ->
            (if (Build.VERSION.SDK_INT >= 33) i.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java)
            else i.getParcelableArrayListExtra(Intent.EXTRA_STREAM)).orEmpty()
        else -> emptyList()
    }
}
