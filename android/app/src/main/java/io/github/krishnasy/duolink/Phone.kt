package io.github.krishnasy.duolink

import android.Manifest
import android.annotation.SuppressLint
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.database.ContentObserver
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.ContactsContract
import android.provider.Telephony
import android.telephony.SmsManager
import android.telephony.TelephonyManager
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.ExecutorService

/**
 * Calls and text messages: tells paired computers when the phone rings,
 * mutes the ringer on request, and reads and sends SMS for the Messages view.
 * MMS (pictures, group chats) is not covered yet.
 */
class Phone(private val ctx: Context, private val core: Core, private val pool: ExecutorService) {
    companion object {
        private const val TAG = "Duolink"
        /** Threads listed in the Messages view, and messages per batch packet. */
        private const val MAX_THREADS = 300
        private const val SCAN_ROWS = 5000
        private const val BATCH = 50
        private const val MAX_PAGE = 200

        val CALL_PERMISSIONS = arrayOf(
            Manifest.permission.READ_PHONE_STATE,
            Manifest.permission.READ_CALL_LOG,
            Manifest.permission.READ_CONTACTS,
        )
        val SMS_PERMISSIONS = arrayOf(Manifest.permission.READ_SMS, Manifest.permission.SEND_SMS)

        fun has(ctx: Context, p: String) = ctx.checkSelfPermission(p) == PackageManager.PERMISSION_GRANTED
        /** The lite build has no SMS or call-log permissions in its manifest. */
        private val wanted get() = if (BuildConfig.LITE) arrayOf(Manifest.permission.READ_PHONE_STATE, Manifest.permission.READ_CONTACTS)
            else CALL_PERMISSIONS + SMS_PERMISSIONS
        fun missing(ctx: Context) = wanted.filter { !has(ctx, it) }
    }

    private val main = Handler(Looper.getMainLooper())
    @Volatile private var lastState = TelephonyManager.EXTRA_STATE_IDLE
    @Volatile private var lastNumber = ""
    @Volatile private var mutedByUs = false
    @Volatile private var newestSms = 0L
    @Volatile private var observing = false

    private val callReceiver = object : BroadcastReceiver() {
        override fun onReceive(c: Context, i: Intent) {
            val state = i.getStringExtra(TelephonyManager.EXTRA_STATE) ?: return
            // Android sends this twice; only the second copy has the number (with READ_CALL_LOG).
            @Suppress("DEPRECATION")
            val number = i.getStringExtra(TelephonyManager.EXTRA_INCOMING_NUMBER).orEmpty()
            onCallState(state, number)
        }
    }

    private val smsObserver = object : ContentObserver(main) {
        override fun onChange(selfChange: Boolean) {
            pool.execute { runCatching { sendNewMessages() }.onFailure { Log.d(TAG, "sms: $it") } }
        }
    }

    fun start() {
        ctx.registerReceiver(callReceiver, IntentFilter(TelephonyManager.ACTION_PHONE_STATE_CHANGED))
        permissionsChanged()
    }

    fun stop() {
        runCatching { ctx.unregisterReceiver(callReceiver) }
        if (observing) runCatching { ctx.contentResolver.unregisterContentObserver(smsObserver) }
        observing = false
    }

    /** Call after the user grants permissions: starts watching for new texts. */
    @Synchronized
    fun permissionsChanged() {
        if (observing || !has(ctx, Manifest.permission.READ_SMS)) return
        pool.execute {
            newestSms = runCatching { query(null, null, 1).firstOrNull()?.optLong("date") }.getOrNull() ?: 0L
        }
        ctx.contentResolver.registerContentObserver(Telephony.Sms.CONTENT_URI, true, smsObserver)
        observing = true
    }

    // ---------------- calls ----------------

    private fun onCallState(state: String, rawNumber: String) {
        val number = rawNumber.ifEmpty { lastNumber }
        if (state == lastState && number == lastNumber) return
        val before = lastState
        lastState = state
        lastNumber = number
        val body = JSONObject().put("phoneNumber", number).put("contactName", contactName(number))
        when (state) {
            TelephonyManager.EXTRA_STATE_RINGING -> send(JSONObject(body.toString()).put("event", "ringing"))
            TelephonyManager.EXTRA_STATE_OFFHOOK -> {
                if (before == TelephonyManager.EXTRA_STATE_RINGING) send(JSONObject(body.toString()).put("event", "ringing").put("isCancel", true))
                send(JSONObject(body.toString()).put("event", "talking"))
            }
            TelephonyManager.EXTRA_STATE_IDLE -> {
                when (before) {
                    TelephonyManager.EXTRA_STATE_RINGING -> {
                        send(JSONObject(body.toString()).put("event", "ringing").put("isCancel", true))
                        send(JSONObject(body.toString()).put("event", "missedCall"))
                    }
                    TelephonyManager.EXTRA_STATE_OFFHOOK -> send(JSONObject(body.toString()).put("event", "talking").put("isCancel", true))
                }
                lastNumber = ""
                if (mutedByUs) {
                    mutedByUs = false
                    runCatching { audio()?.adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_UNMUTE, 0) }
                }
            }
        }
    }

    private fun send(body: JSONObject) = core.broadcast(Proto.packet(Proto.TELEPHONY, body))

    private fun audio() = ctx.getSystemService(AudioManager::class.java)

    /** The computer asked to silence the ringing phone. Restored when the call ends. */
    fun muteRinger() {
        if (lastState != TelephonyManager.EXTRA_STATE_RINGING) return
        runCatching {
            audio()?.adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_MUTE, 0)
            mutedByUs = true
        }.onFailure { Log.d(TAG, "mute: $it") }
    }

    private fun contactName(number: String): String {
        if (number.isEmpty() || !has(ctx, Manifest.permission.READ_CONTACTS)) return ""
        return runCatching {
            val uri = Uri.withAppendedPath(ContactsContract.PhoneLookup.CONTENT_FILTER_URI, Uri.encode(number))
            ctx.contentResolver.query(uri, arrayOf(ContactsContract.PhoneLookup.DISPLAY_NAME), null, null, null)?.use {
                if (it.moveToFirst()) it.getString(0) else null
            }
        }.getOrNull().orEmpty().let(Proto::cleanName)
    }

    // ---------------- text messages ----------------

    /**
     * Reads SMS rows, newest first. Every row becomes a KDE Connect style
     * message object, with the contact name added to the address.
     */
    private fun query(selection: String?, args: Array<String>?, limit: Int, take: (JSONObject) -> Boolean = { true }): List<JSONObject> {
        if (!has(ctx, Manifest.permission.READ_SMS)) return emptyList()
        val out = ArrayList<JSONObject>()
        val names = HashMap<String, String>()
        val cols = arrayOf(Telephony.Sms._ID, Telephony.Sms.THREAD_ID, Telephony.Sms.ADDRESS, Telephony.Sms.BODY,
            Telephony.Sms.DATE, Telephony.Sms.TYPE, Telephony.Sms.READ)
        ctx.contentResolver.query(Telephony.Sms.CONTENT_URI, cols, selection, args, "${Telephony.Sms.DATE} DESC")?.use { c ->
            var scanned = 0
            while (c.moveToNext() && out.size < limit && scanned++ < SCAN_ROWS) {
                val address = c.getString(2).orEmpty()
                val name = names.getOrPut(address) { contactName(address) }
                val m = JSONObject()
                    .put("_id", c.getLong(0))
                    .put("thread_id", c.getLong(1))
                    .put("body", c.getString(3).orEmpty().take(Proto.MAX_TEXT / 4))
                    .put("date", c.getLong(4))
                    .put("type", c.getInt(5))
                    .put("read", c.getInt(6))
                    .put("event", 1)
                    .put("addresses", JSONArray().put(JSONObject().put("address", address).apply { if (name.isNotEmpty()) put("name", name) }))
                if (take(m)) out.add(m)
            }
        }
        return out
    }

    private fun sendMessages(dev: Device?, msgs: List<JSONObject>) {
        for (chunk in msgs.chunked(BATCH)) {
            val p = Proto.packet(Proto.SMS_MESSAGES, JSONObject().put("messages", JSONArray(chunk)).put("version", 2))
            if (dev != null) dev.link?.send(p) else core.broadcast(p)
        }
    }

    /** The newest message of every thread. */
    fun sendConversations(dev: Device) = pool.execute {
        runCatching {
            val seen = HashSet<Long>()
            sendMessages(dev, query(null, null, MAX_THREADS) { seen.add(it.getLong("thread_id")) })
        }.onFailure { Log.d(TAG, "conversations: $it") }
    }

    fun sendConversation(dev: Device, thread: Long, count: Int) = pool.execute {
        runCatching {
            sendMessages(dev, query("${Telephony.Sms.THREAD_ID} = ?", arrayOf(thread.toString()), count.coerceIn(1, MAX_PAGE)))
        }.onFailure { Log.d(TAG, "conversation: $it") }
    }

    /** New or changed messages since we last looked (a text came in, or one was sent). */
    private fun sendNewMessages() {
        val since = newestSms
        val fresh = query("${Telephony.Sms.DATE} > ?", arrayOf(since.toString()), BATCH)
        if (fresh.isEmpty()) return
        newestSms = fresh.maxOf { it.getLong("date") }
        sendMessages(null, fresh)
    }

    @SuppressLint("MissingPermission")
    fun sendSms(body: JSONObject) {
        val text = body.optString("messageBody")
        val to = body.optJSONArray("addresses")?.let { a -> (0 until a.length()).mapNotNull { a.optJSONObject(it)?.optString("address") } }
            .orEmpty().filter { it.isNotBlank() }
        if (text.isBlank() || to.isEmpty()) return
        if (!has(ctx, Manifest.permission.SEND_SMS)) return core.notifyText(ctx.getString(R.string.sms_not_allowed))
        // A group text needs MMS, which Duolink cannot send yet.
        if (to.size > 1) return core.notifyText(ctx.getString(R.string.sms_group_unsupported))
        runCatching {
            val sms = if (Build.VERSION.SDK_INT >= 31) ctx.getSystemService(SmsManager::class.java) else @Suppress("DEPRECATION") SmsManager.getDefault()
            sms ?: error("no SMS on this device")
            val parts = sms.divideMessage(text)
            // Android files messages sent by apps into the SMS store, so the observer reports them back.
            sms.sendMultipartTextMessage(to[0], null, parts, null, null)
        }.onFailure {
            Log.w(TAG, "send sms: $it")
            core.notifyText(ctx.getString(R.string.sms_failed))
        }
    }
}
