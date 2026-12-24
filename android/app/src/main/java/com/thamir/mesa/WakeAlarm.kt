package com.thamir.mesa

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.PowerManager
import android.util.Log
import androidx.core.content.ContextCompat

/**
 * Models can ask to be woken later. The engine looks at the time itself while it runs. For the
 * time when it does not, or the phone sleeps, Android keeps the next moment here.
 */
object WakeAlarm {
    private const val TAG = "WakeAlarm"
    private const val STORE = "wake"
    private const val AT = "at_ms"
    private const val SOON_MS = 2_000L
    private const val LATER_MS = 15 * 60_000L

    /** So long the phone stays awake for a check, or until an answer keeps it awake itself. */
    private const val AWAKE_MS = 2 * 60_000L

    /** 0: nothing waits any more. */
    fun set(ctx: Context, atMs: Long) {
        ctx.getSharedPreferences(STORE, Context.MODE_PRIVATE).edit().putLong(AT, atMs).apply()
        arm(ctx, atMs)
    }

    /** Android forgets alarms when the phone is switched off. */
    fun again(ctx: Context) =
        arm(ctx, ctx.getSharedPreferences(STORE, Context.MODE_PRIVATE).getLong(AT, 0))

    private fun arm(ctx: Context, atMs: Long) {
        val alarms = ctx.getSystemService(AlarmManager::class.java)
        val intent = Intent(ctx, WakeReceiver::class.java)
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        val wake = PendingIntent.getBroadcast(ctx, 0, intent, flags)
        if (atMs == 0L) return alarms.cancel(wake)
        val at = maxOf(atMs, System.currentTimeMillis() + SOON_MS)
        // Without an exact alarm Android may be some minutes late.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || alarms.canScheduleExactAlarms()) {
            alarms.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, wake)
        } else {
            alarms.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, wake)
        }
    }

    /** It is time. */
    fun wake(ctx: Context) {
        ctx.getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "mesa:wake")
            .acquire(AWAKE_MS)
        if (MesaService.running && MesaService.keysLoaded) return tell()
        MesaService.wokenByAlarm = true
        try {
            ContextCompat.startForegroundService(ctx, Intent(ctx, MesaService::class.java))
        } catch (err: RuntimeException) {
            Log.w(TAG, "Android did not let Mesa start: ${err.javaClass.simpleName}")
            MesaService.wokenByAlarm = false
            arm(ctx, System.currentTimeMillis() + LATER_MS)
        }
    }

    /** The engine runs and has its keys: it looks now what is due. */
    fun tell() {
        MesaNative.nativeReportHostNotice("own_tasks", true, "")
    }
}

class WakeReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED -> WakeAlarm.again(context)
            else -> WakeAlarm.wake(context)
        }
    }
}
