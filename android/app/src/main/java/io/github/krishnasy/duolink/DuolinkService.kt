package io.github.krishnasy.duolink

import android.app.Notification
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiManager
import android.os.BatteryManager
import android.os.Build
import android.os.IBinder

/**
 * Keeps the link alive in the background. Android requires a visible
 * notification for this; it uses the lowest importance so it stays out of the way.
 */
class DuolinkService : Service() {
    private lateinit var core: Core
    private var multicast: WifiManager.MulticastLock? = null

    private val battery = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) {
            val level = i.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
            val scale = i.getIntExtra(BatteryManager.EXTRA_SCALE, 100)
            if (level < 0 || scale <= 0) return
            val status = i.getIntExtra(BatteryManager.EXTRA_STATUS, -1)
            val charging = status == BatteryManager.BATTERY_STATUS_CHARGING || status == BatteryManager.BATTERY_STATUS_FULL
            val pct = level * 100 / scale
            core.setBattery(pct, charging, !charging && pct <= 15)
        }
    }

    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(n: Network) = core.announce()
    }

    /** Any network change (mobile data, a VPN such as Tailscale coming up): try paired computers again. */
    private val anyNetwork = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(n: Network) = core.redialNow()
    }

    companion object {
        fun start(ctx: Context) {
            ctx.startForegroundService(Intent(ctx, DuolinkService::class.java))
        }
    }

    override fun onCreate() {
        super.onCreate()
        core = Core(this)
        Core.instance = core
        val n = Notification.Builder(this, Core.CH_LINK)
            .setSmallIcon(R.drawable.ic_link)
            .setContentTitle(getString(R.string.running))
            .setContentIntent(core.activityIntent())
            .setOngoing(true)
            .build()
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(1, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } else {
            startForeground(1, n)
        }
        multicast = getSystemService(WifiManager::class.java)?.createMulticastLock("duolink")?.apply {
            setReferenceCounted(false)
            acquire()
        }
        core.start()
        registerReceiver(battery, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val req = NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI).build()
        getSystemService(ConnectivityManager::class.java)?.apply {
            registerNetworkCallback(req, network)
            registerDefaultNetworkCallback(anyNetwork)
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val dev = intent?.getStringExtra(Core.EXTRA_DEVICE)?.let { core.devices[it] }
        if (dev != null) {
            when (intent.action) {
                Core.ACTION_ACCEPT -> core.acceptPair(dev)
                Core.ACTION_REJECT -> core.rejectPair(dev)
            }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        runCatching { unregisterReceiver(battery) }
        runCatching { getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(network) }
        runCatching { getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(anyNetwork) }
        multicast?.release()
        core.stop()
        Core.instance = null
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}

/** Starts the service after the phone boots, if the user has paired a computer. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED) return
        val anyPaired = ctx.getSharedPreferences("trusted", Context.MODE_PRIVATE).all.isNotEmpty()
        if (anyPaired) DuolinkService.start(ctx)
    }
}
