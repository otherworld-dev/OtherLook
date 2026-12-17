package dev.otherworld.otherlook

import android.content.Context
import android.util.Log
import androidx.work.Constraints
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.Worker
import androidx.work.WorkerParameters
import java.util.concurrent.TimeUnit

/**
 * "Check for new mail in the background": every 15 minutes (the shortest period WorkManager
 * allows), when there's a network, the Rust engine checks each account's Inbox and posts a
 * notification for new mail (src-tauri/src/android/background.rs). If the app is running it
 * just syncs; otherwise the engine is opened without the app for the check and closed again.
 * Android may run it later than asked (Doze, battery saver, app standby buckets).
 *
 * The same check also runs once at the time of the next reminder (scheduleReminder), so a
 * reminder isn't left waiting for the next 15-minute check while the app is closed.
 */
class MailCheckWorker(context: Context, params: WorkerParameters) : Worker(context, params) {
  override fun doWork(): Result {
    return try {
      val outcome = NativeMail.checkMail(applicationContext, applicationContext.dataDir.absolutePath)
      Log.i(TAG, "background mail check: $outcome")
      Result.success()
    } catch (e: Throwable) {
      Log.w(TAG, "background mail check failed", e)
      Result.success()
    }
  }

  companion object {
    private const val TAG = "OtherLook"
    const val NAME = "otherlook-mail-check"

    /** Schedules the check (keeping an existing schedule), or cancels it. */
    @JvmStatic
    fun schedule(context: Context, enabled: Boolean) {
      val work = WorkManager.getInstance(context)
      if (!enabled) {
        work.cancelUniqueWork(NAME)
        return
      }
      val request = PeriodicWorkRequestBuilder<MailCheckWorker>(15, TimeUnit.MINUTES)
        .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
        .build()
      work.enqueueUniquePeriodicWork(NAME, ExistingPeriodicWorkPolicy.UPDATE, request)
    }

    const val REMINDER = "otherlook-reminder"

    /** Runs the check once in `delayMs` (the next reminder), or cancels it if negative. */
    @JvmStatic
    fun scheduleReminder(context: Context, delayMs: Long) {
      val work = WorkManager.getInstance(context)
      if (delayMs < 0) {
        work.cancelUniqueWork(REMINDER)
        return
      }
      val request = OneTimeWorkRequestBuilder<MailCheckWorker>()
        .setInitialDelay(delayMs, TimeUnit.MILLISECONDS)
        .build()
      work.enqueueUniqueWork(REMINDER, ExistingWorkPolicy.REPLACE, request)
    }
  }
}