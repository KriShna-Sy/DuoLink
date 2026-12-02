package io.github.krishnasy.duolink

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothServerSocket
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import java.util.UUID
import java.util.concurrent.ExecutorService

/**
 * Bluetooth fallback: an RFCOMM service that paired computers connect to
 * when there is no Wi-Fi in common. The computer dials (like an incoming TCP
 * connection), so the phone only listens. Bluetooth carries messages only;
 * files wait for Wi-Fi.
 */
class Bluetooth(private val ctx: Context, private val core: Core, private val pool: ExecutorService) {
    companion object {
        /** Duolink's RFCOMM service. The computer looks for this UUID. */
        val SERVICE: UUID = UUID.fromString("1b6c3f6e-2f0a-4d3e-9c8d-5d0e1a7b2c41")
        private const val TAG = "Duolink"

        fun permitted(ctx: Context) = Build.VERSION.SDK_INT < 31 ||
            ctx.checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED
    }

    @Volatile private var server: BluetoothServerSocket? = null
    @Volatile private var stopped = false

    private val stateChanged = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) {
            when (i.getIntExtra(BluetoothAdapter.EXTRA_STATE, -1)) {
                BluetoothAdapter.STATE_ON -> listen()
                BluetoothAdapter.STATE_TURNING_OFF, BluetoothAdapter.STATE_OFF -> closeServer()
            }
        }
    }

    fun start() {
        ctx.registerReceiver(stateChanged, IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED))
        listen()
    }

    fun stop() {
        stopped = true
        runCatching { ctx.unregisterReceiver(stateChanged) }
        closeServer()
    }

    /** Starts listening if Bluetooth is on, allowed and not already listening. Safe to call again. */
    // The permission is checked by permitted() just below; lint cannot see through the helper.
    @SuppressLint("MissingPermission")
    @Synchronized
    fun listen() {
        if (stopped || server != null || !permitted(ctx)) return
        val adapter = ctx.getSystemService(BluetoothManager::class.java)?.adapter ?: return
        val s = try {
            if (!adapter.isEnabled) return
            adapter.listenUsingRfcommWithServiceRecord("Duolink", SERVICE)
        } catch (e: Exception) {
            // SecurityException if the permission was revoked, IOException if Bluetooth went away.
            Log.d(TAG, "bluetooth listen: $e")
            return
        }
        server = s
        pool.execute { acceptLoop(s) }
    }

    private fun acceptLoop(s: BluetoothServerSocket) {
        try {
            while (true) {
                val sock = s.accept()
                pool.execute {
                    core.acceptStream(sock.inputStream, sock.outputStream) { runCatching { sock.close() } }
                }
            }
        } catch (e: Exception) {
            Log.d(TAG, "bluetooth server closed: $e")
        } finally {
            synchronized(this) { if (server === s) server = null }
            runCatching { s.close() }
        }
    }

    private fun closeServer() {
        val s = synchronized(this) { server.also { server = null } }
        runCatching { s?.close() }
    }
}
