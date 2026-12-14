package com.thamir.mesa

import android.app.Activity
import android.app.ActivityManager
import android.app.ApplicationExitInfo
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import android.util.Log

/** Battery-optimization state and OS-level exit telemetry for the Spike 2 HUD. */
object HostStatusProbe {
    fun isBatteryExempt(ctx: Context): Boolean =
        (ctx.getSystemService(PowerManager::class.java) as PowerManager)
            .isIgnoringBatteryOptimizations(ctx.packageName)

    fun requestBatteryExemption(activity: Activity) {
        try {
            activity.startActivity(
                Intent(
                    Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                    Uri.parse("package:${activity.packageName}"),
                ),
            )
        } catch (err: ActivityNotFoundException) {
            Log.i(TAG, "per-package exemption intent unavailable: ${err.message}")
            try {
                activity.startActivity(
                    Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS),
                )
            } catch (fallback: ActivityNotFoundException) {
                Log.w(TAG, "battery settings unavailable")
            } catch (fallback: SecurityException) {
                Log.w(TAG, "battery settings blocked")
            }
        } catch (err: SecurityException) {
            Log.w(TAG, "battery exemption request blocked")
        }
    }

    /** Forward the most recent OS kill reason recorded for this package. */
    fun forwardLatestExitReason(ctx: Context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        val info = (ctx.getSystemService(ActivityManager::class.java) as ActivityManager)
            .getHistoricalProcessExitReasons(ctx.packageName, 0, 1)
            .firstOrNull() ?: return
        val label = "${reasonName(info.reason)}: ${info.description ?: ""}"
        MesaNative.nativeRecordExitReason(info.reason, info.status, info.timestamp, label)
        Log.i(TAG, "last process exit: $label status=${info.status}")
    }

    private fun reasonName(code: Int): String = when (code) {
        ApplicationExitInfo.REASON_SIGNALED -> "SIGNALED"
        ApplicationExitInfo.REASON_LOW_MEMORY -> "LOW_MEMORY"
        ApplicationExitInfo.REASON_EXCESSIVE_RESOURCE_USAGE -> "EXCESSIVE_RESOURCE_USAGE"
        ApplicationExitInfo.REASON_CRASH -> "CRASH"
        ApplicationExitInfo.REASON_CRASH_NATIVE -> "CRASH_NATIVE"
        ApplicationExitInfo.REASON_ANR -> "ANR"
        ApplicationExitInfo.REASON_USER_REQUESTED -> "USER_REQUESTED"
        ApplicationExitInfo.REASON_USER_STOPPED -> "USER_STOPPED"
        ApplicationExitInfo.REASON_EXIT_SELF -> "EXIT_SELF"
        ApplicationExitInfo.REASON_OTHER -> "OTHER"
        else -> "REASON_$code"
    }

    private const val TAG = "MesaSpike"
}
