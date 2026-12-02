package io.github.krishnasy.duolink

import android.app.Notification
import android.app.RemoteInput
import android.content.Intent
import android.os.Bundle
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import android.util.Log
import org.json.JSONObject
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Mirrors this phone's notifications to paired computers. Android only runs
 * it after the user turns on notification access for Duolink in Settings.
 */
class Mirror : NotificationListenerService() {
    companion object {
        @Volatile var instance: Mirror? = null
    }

    /** requestReplyId -> the notification action that takes a typed reply. */
    private val replies = ConcurrentHashMap<String, Notification.Action>()

    override fun onListenerConnected() {
        instance = this
    }

    override fun onListenerDisconnected() {
        instance = null
    }

    override fun onNotificationPosted(sbn: StatusBarNotification) {
        val p = toPacket(sbn, silent = false) ?: return
        Core.instance?.broadcast(p)
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification) {
        if (sbn.packageName == packageName) return
        val body = JSONObject().put("id", sbn.key).put("isCancel", true)
        Core.instance?.broadcast(Proto.packet(Proto.NOTIFICATION, body))
    }

    /** Sends everything currently shown, marked silent so the computer lists but does not pop them. */
    fun sendAll(dev: Device) {
        val active = runCatching { activeNotifications }.getOrNull() ?: return
        for (sbn in active) toPacket(sbn, silent = true)?.let { dev.link?.send(it) }
    }

    fun dismiss(key: String) {
        runCatching { cancelNotification(key) }
    }

    fun reply(id: String, message: String) {
        val action = replies.remove(id) ?: return
        val inputs = action.remoteInputs ?: return
        val results = Bundle()
        for (ri in inputs) results.putCharSequence(ri.resultKey, message)
        val intent = Intent()
        RemoteInput.addResultsToIntent(inputs, intent, results)
        runCatching { action.actionIntent.send(this, 0, intent) }.onFailure { Log.w("Duolink", "reply: $it") }
    }

    private fun toPacket(sbn: StatusBarNotification, silent: Boolean): org.json.JSONObject? {
        if (sbn.packageName == packageName || sbn.isOngoing) return null
        val n = sbn.notification
        if (n.flags and Notification.FLAG_GROUP_SUMMARY != 0) return null
        val ex = n.extras
        val title = ex.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty()
        val text = (ex.getCharSequence(Notification.EXTRA_BIG_TEXT) ?: ex.getCharSequence(Notification.EXTRA_TEXT))?.toString().orEmpty()
        if (title.isEmpty() && text.isEmpty()) return null
        val appName = runCatching {
            packageManager.getApplicationLabel(packageManager.getApplicationInfo(sbn.packageName, 0)).toString()
        }.getOrDefault(sbn.packageName)
        val body = JSONObject()
            .put("id", sbn.key)
            .put("appName", appName)
            .put("title", title)
            .put("text", text.take(4000))
            .put("ticker", n.tickerText?.toString().orEmpty())
            .put("isClearable", sbn.isClearable)
            .put("silent", silent)
        n.actions?.firstOrNull { !it.remoteInputs.isNullOrEmpty() }?.let { action ->
            if (replies.size > 200) replies.clear()
            val id = UUID.randomUUID().toString()
            replies[id] = action
            body.put("requestReplyId", id)
        }
        return Proto.packet(Proto.NOTIFICATION, body)
    }
}
