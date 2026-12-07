package io.github.krishnasy.duolink

import android.Manifest
import android.app.Activity
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.InputType
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast

/** One plain screen: setup steps, then the computers this phone knows. */
class MainActivity : Activity() {
    private lateinit var list: LinearLayout
    private val main = Handler(Looper.getMainLooper())
    private val dp get() = resources.displayMetrics.density

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        DuolinkService.start(this)
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        list = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val pad = (16 * dp).toInt()
            setPadding(pad, pad, pad, pad)
        }
        val scroll = ScrollView(this).apply { addView(list) }
        // Android 15 draws apps edge to edge: keep content clear of the system bars.
        scroll.setOnApplyWindowInsetsListener { v, insets ->
            @Suppress("DEPRECATION")
            v.setPadding(insets.systemWindowInsetLeft, insets.systemWindowInsetTop, insets.systemWindowInsetRight, insets.systemWindowInsetBottom)
            insets
        }
        setContentView(scroll)
        handleLink(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handleLink(intent)
    }

    /** A duolink://pair link, opened from the phone's own camera app or a browser. */
    private fun handleLink(i: Intent?) {
        val data = i?.data?.toString() ?: return
        val q = QrLink.parse(data) ?: return Toast.makeText(this, R.string.scan_not_duolink, Toast.LENGTH_SHORT).show()
        main.post(object : Runnable {
            override fun run() {
                // The service may still be starting.
                val core = Core.instance ?: return run { main.postDelayed(this, 300) }
                core.pairByQr(q)
                Toast.makeText(this@MainActivity, getString(R.string.scan_pairing, q.name), Toast.LENGTH_LONG).show()
            }
        })
    }

    override fun onRequestPermissionsResult(code: Int, permissions: Array<out String>, results: IntArray) {
        if (code == 2) Core.instance?.bt?.listen()
        if (code == 3) Core.instance?.phone?.permissionsChanged()
        render()
    }

    override fun onResume() {
        super.onResume()
        render()
    }

    override fun onPause() {
        Core.instance?.onChange = null
        super.onPause()
    }

    private fun text(s: String, size: Float = 15f, bold: Boolean = false) = TextView(this).apply {
        text = s
        textSize = size
        if (bold) setTypeface(typeface, Typeface.BOLD)
        setPadding(0, (6 * dp).toInt(), 0, (2 * dp).toInt())
    }

    private fun button(label: String, onClick: () -> Unit) = Button(this).apply {
        text = label
        setOnClickListener { onClick() }
    }

    private fun row(vararg views: View) = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        views.forEach { addView(it) }
    }

    private fun listenerEnabled(): Boolean {
        val flat = Settings.Secure.getString(contentResolver, "enabled_notification_listeners") ?: return false
        return flat.split(':').any { ComponentName.unflattenFromString(it)?.packageName == packageName }
    }

    private fun render() {
        val core = Core.instance
        list.removeAllViews()
        list.addView(text(getString(R.string.app_name), 24f, bold = true))
        if (core == null) {
            list.addView(text(getString(R.string.starting)))
            main.postDelayed(::render, 300)
            return
        }
        core.onChange = ::render
        list.addView(text(getString(R.string.this_phone, core.myName)))

        if (BuildConfig.LITE) {
            list.addView(text(getString(R.string.lite_note)))
        } else if (!listenerEnabled()) {
            list.addView(text(getString(R.string.need_listener)))
            list.addView(button(getString(R.string.open_settings)) {
                startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
            })
        }

        if (!Bluetooth.permitted(this)) {
            list.addView(text(getString(R.string.need_bluetooth)))
            list.addView(button(getString(R.string.allow_bluetooth)) {
                requestPermissions(arrayOf(Manifest.permission.BLUETOOTH_CONNECT), 2)
            })
        }

        val missing = Phone.missing(this)
        if (missing.isNotEmpty()) {
            list.addView(text(getString(R.string.need_phone)))
            list.addView(button(getString(R.string.allow_phone)) { requestPermissions(missing.toTypedArray(), 3) })
        }

        list.addView(text(getString(R.string.computers), 18f, bold = true))
        val devices = core.devices.values.sortedBy { it.name }
        if (devices.isEmpty()) list.addView(text(getString(R.string.none_found)))
        for (d in devices) {
            val state = when {
                d.paired && d.link?.bluetooth == true -> getString(R.string.state_bluetooth)
                d.paired && d.connected -> getString(R.string.state_connected)
                d.paired -> getString(R.string.state_offline)
                else -> getString(R.string.state_unpaired)
            }
            list.addView(text("${d.name} · $state", 16f, bold = true))
            when {
                d.pair == PairState.INCOMING -> {
                    list.addView(text(getString(R.string.pair_code, core.code(d) ?: "?")))
                    list.addView(row(button(getString(R.string.accept)) { core.acceptPair(d) },
                        button(getString(R.string.reject)) { core.rejectPair(d) }))
                }
                d.pair == PairState.REQUESTED ->
                    list.addView(text(getString(R.string.pair_waiting, core.code(d) ?: "?")))
                !d.paired && d.connected ->
                    list.addView(button(getString(R.string.pair)) { core.requestPair(d) })
                d.paired && d.connected -> list.addView(row(
                    button(getString(R.string.ping)) { core.ping(d) },
                    button(getString(R.string.send_clipboard)) { sendClipboard(core, d) },
                ))
            }
            if (d.paired) list.addView(button(getString(R.string.unpair)) { core.unpair(d) })
        }

        list.addView(button(getString(R.string.scan_qr)) { startActivity(Intent(this, ScanActivity::class.java)) })

        list.addView(text(getString(R.string.add_by_ip), 18f, bold = true))
        val ip = EditText(this).apply {
            hint = "192.168.1.20"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
        }
        list.addView(ip)
        list.addView(row(
            button(getString(R.string.connect)) { if (ip.text.isNotBlank()) core.connectTo(ip.text.toString().trim()) },
            button(getString(R.string.refresh)) { core.announce() },
        ))
    }

    /** Android only lets an app read the clipboard while it is on screen, so this is a button. */
    private fun sendClipboard(core: Core, d: Device) {
        val clip = getSystemService(ClipboardManager::class.java)?.primaryClip
        val t = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString()
        if (t.isNullOrEmpty()) {
            Toast.makeText(this, R.string.clipboard_empty, Toast.LENGTH_SHORT).show()
        } else {
            core.sendClipboard(d, t)
            Toast.makeText(this, R.string.sent, Toast.LENGTH_SHORT).show()
        }
    }
}
