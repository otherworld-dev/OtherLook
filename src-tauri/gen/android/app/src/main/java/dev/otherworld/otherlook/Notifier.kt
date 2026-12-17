package dev.otherworld.otherlook

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat

/**
 * Notifications for new mail and reminders, posted from Rust through JNI (any thread), and
 * what a tapped one asked to open, kept until the UI takes it.
 */
object Notifier {
  const val MAIL_CHANNEL = "mail"
  const val REMINDER_CHANNEL = "reminders"
  private const val ACTION_OPEN = "dev.otherworld.otherlook.OPEN"
  private const val EXTRA_TARGET = "dev.otherworld.otherlook.TARGET"

  /** The main activity is started and showing (set by MainActivity). */
  @Volatile
  var visible = false

  /** "message:12", "event:3" or "task:5", from the last tapped notification. */
  @Volatile
  private var launchTarget: String? = null

  fun createChannels(context: Context) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
    val manager = context.getSystemService(NotificationManager::class.java) ?: return
    manager.createNotificationChannel(
      NotificationChannel(MAIL_CHANNEL, "New mail", NotificationManager.IMPORTANCE_DEFAULT).apply {
        description = "Mail that arrives in your Inbox."
      }
    )
    manager.createNotificationChannel(
      NotificationChannel(REMINDER_CHANNEL, "Reminders", NotificationManager.IMPORTANCE_HIGH).apply {
        description = "Reminders for appointments and tasks."
      }
    )
  }

  /**
   * Posts a notification that opens `kind` `id` when tapped. Left out while the app is on
   * screen, or if notifications aren't allowed. Returns whether it was posted.
   */
  @JvmStatic
  fun show(context: Context, id: Int, channel: String, title: String, body: String, kind: String, target: Long): Boolean {
    if (visible) return false
    val manager = NotificationManagerCompat.from(context)
    if (!manager.areNotificationsEnabled()) return false
    createChannels(context)
    val open = Intent(context, MainActivity::class.java).apply {
      action = ACTION_OPEN
      // A distinct URI so each target gets a PendingIntent of its own.
      data = Uri.parse("otherlook://open/$kind/$target")
      putExtra(EXTRA_TARGET, "$kind:$target")
      flags = Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
    }
    val pending = PendingIntent.getActivity(
      context, id, open, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
    val notification = NotificationCompat.Builder(context, channel)
      .setSmallIcon(R.drawable.ic_stat_otherlook)
      .setColor(0xFF0F6CBD.toInt())
      .setContentTitle(title)
      .setContentText(body)
      .setStyle(NotificationCompat.BigTextStyle().bigText(body))
      .setCategory(if (channel == REMINDER_CHANNEL) NotificationCompat.CATEGORY_REMINDER else NotificationCompat.CATEGORY_EMAIL)
      .setPriority(if (channel == REMINDER_CHANNEL) NotificationCompat.PRIORITY_HIGH else NotificationCompat.PRIORITY_DEFAULT)
      .setContentIntent(pending)
      .setAutoCancel(true)
      .build()
    return try {
      manager.notify(id, notification)
      true
    } catch (e: SecurityException) {
      false
    }
  }

  /** "granted", "ask" (Android 13 and later, not granted yet) or "off" (turned off). */
  @JvmStatic
  fun permissionState(context: Context): String {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
      ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
    ) {
      return "ask"
    }
    return if (NotificationManagerCompat.from(context).areNotificationsEnabled()) "granted" else "off"
  }

  /** Keeps what a tapped notification asks to open (from the intent that started us). */
  fun remember(intent: Intent?) {
    val target = intent?.getStringExtra(EXTRA_TARGET) ?: return
    intent.removeExtra(EXTRA_TARGET)
    launchTarget = target
    try {
      NativeMail.launchTargetChanged()
    } catch (e: Throwable) {
      // The UI takes it when it starts.
    }
  }

  @JvmStatic
  fun takeLaunchTarget(): String? {
    val target = launchTarget
    launchTarget = null
    return target
  }
}

/** The Rust side (src-tauri/src/android.rs). */
object NativeMail {
  init {
    System.loadLibrary("otherlook_lib")
  }

  /** A background check for new mail; returns a line for the log. */
  @JvmStatic
  external fun checkMail(context: Context, dataDir: String): String

  /** Tells the UI a notification was tapped. */
  @JvmStatic
  external fun launchTargetChanged()
}