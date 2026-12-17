package dev.otherworld.otherlook

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager

/**
 * Debug builds only: runs the background mail check now, as WorkManager won't run a periodic
 * job early even when forced through JobScheduler.
 *
 *   adb shell am broadcast -n dev.otherworld.otherlook/.DebugCheckNow
 */
class DebugCheckNow : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    WorkManager.getInstance(context).enqueue(OneTimeWorkRequestBuilder<MailCheckWorker>().build())
  }
}