// The computers' pushes on Android: Firebase hands each one here (data
// only: `e`, the RFC 8291 message; `t`, its topic). It is opened with the
// key the app gave that computer, worded in the phone's language and shown;
// one that no key opens (a computer removed from the app) is dropped.

package app.codeg.nativeshell

import android.annotation.SuppressLint
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/** The extras a notification's tap opens the app with. */
const val EXTRA_PUSH_HOST = "app.codeg.push.host"
const val EXTRA_PUSH_CONVERSATION = "app.codeg.push.conversation"

/** The one channel of the computers' notifications. */
private const val CHANNEL_ID = "codeg_push"

/** Notifications of one conversation and kind replace each other (`tag`). */
private const val NOTIFICATION_ID = 1

class CodegMessagingService : FirebaseMessagingService() {
  override fun onRegistered(installationId: String) {
    PushState.setInstallationId(applicationContext, installationId)
  }

  override fun onMessageReceived(message: RemoteMessage) {
    val sealed = message.data["e"] ?: return
    val body = PushCrypto.decodeBase64(sealed) ?: return
    val opened = PushCrypto.openPush(body, PushState.keys(applicationContext)) ?: return
    val payload = opened.payload
    // The page of that computer on screen tells of it itself, so the rest
    // stays quiet there; what waits for the person is shown all the same,
    // and so is a test push, which the person just asked for. A quiet one
    // sent HIGH (a turn's end) is still posted, silently: a HIGH message that
    // shows nothing would have Firebase lower the app's priority.
    val onScreen = PushState.foreground && PushState.openHost == opened.hostId
    val quiet = onScreen && !payload.urgent && payload.kind != "test"
    if (quiet && message.originalPriority != RemoteMessage.PRIORITY_HIGH) return
    show(opened, message.data["t"], quiet)
  }

  // Checked: `areNotificationsEnabled` is false without the permission.
  @SuppressLint("MissingPermission")
  private fun show(opened: OpenedPush, topic: String?, silent: Boolean) {
    val manager = NotificationManagerCompat.from(this)
    if (!manager.areNotificationsEnabled()) return
    manager.createNotificationChannel(
      NotificationChannel(
        CHANNEL_ID, getString(R.string.push_channel_name), NotificationManager.IMPORTANCE_HIGH
      ).apply { description = getString(R.string.push_channel_description) }
    )
    val payload = opened.payload
    val text = text(payload)
    val tag = topic?.takeIf { it.isNotEmpty() }
      ?: "${opened.hostId}:${payload.kind}:${payload.conversationId ?: 0}"
    val builder = NotificationCompat.Builder(this, CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_stat_codeg)
      .setContentTitle(opened.key.name)
      .setContentText(text)
      .setStyle(NotificationCompat.BigTextStyle().bigText(text))
      .setAutoCancel(true)
      .setPriority(NotificationCompat.PRIORITY_HIGH)
      .setSilent(silent)
      .setCategory(
        if (payload.urgent) NotificationCompat.CATEGORY_REMINDER
        else NotificationCompat.CATEGORY_MESSAGE
      )
    if (payload.kind != "test") {
      payload.title?.let { builder.setSubText(it) }
    }
    tapIntent(opened, tag)?.let { builder.setContentIntent(it) }
    try {
      manager.notify(tag, NOTIFICATION_ID, builder.build())
    } catch (ex: SecurityException) {
      // The permission was taken back meanwhile.
    }
  }

  private fun text(payload: PushPayload): String {
    if (payload.kind == "question_request" && payload.reason != null) {
      return stopText(payload.reason, payload.source)
    }
    val agent = payload.agent
    return when (payload.kind) {
      "turn_complete" -> agent?.let { getString(R.string.push_turn_complete, it) }
        ?: getString(R.string.push_turn_complete_generic)
      "permission_request" -> agent?.let { getString(R.string.push_permission_request, it) }
        ?: getString(R.string.push_permission_request_generic)
      "question_request" -> agent?.let { getString(R.string.push_question_request, it) }
        ?: getString(R.string.push_question_request_generic)
      "error" -> agent?.let { getString(R.string.push_error, it) }
        ?: getString(R.string.push_error_generic)
      else -> getString(R.string.push_test)
    }
  }

  private fun stopText(reason: String, source: String?): String {
    if (source == null) return getString(R.string.push_stop_generic)
    val text = when (reason) {
      "usage_limit" -> R.string.push_stop_limit
      "no_balance" -> R.string.push_stop_balance
      "signed_out" -> R.string.push_stop_sign_in
      // One newer than this app too.
      else -> R.string.push_stop_unusable
    }
    return getString(text, source)
  }

  /** Opens the app (its activity), which hands the tap to the app's Rust. */
  private fun tapIntent(opened: OpenedPush, tag: String): PendingIntent? {
    val launch = packageManager.getLaunchIntentForPackage(packageName) ?: return null
    launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
    launch.putExtra(EXTRA_PUSH_HOST, opened.hostId)
    opened.payload.conversationId?.let { launch.putExtra(EXTRA_PUSH_CONVERSATION, it) }
    return PendingIntent.getActivity(
      this,
      tag.hashCode(),
      launch,
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
  }
}
