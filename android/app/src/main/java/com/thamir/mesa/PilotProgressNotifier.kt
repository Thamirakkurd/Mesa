package com.thamir.mesa

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.drawable.Icon
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat

/**
 * Thin Android 16 Live Update shim for live `mesa-pilot` progress.
 *
 * Rust owns every label and number: the daemon sends one tab-separated
 * payload (`active \t current \t total \t step`) and this class only
 * renders it — a promoted `Notification.ProgressStyle` chip on API 36+
 * with Stop / Back to Mesa actions, or an ordinary ongoing progress
 * notification below API 36. No parsing beyond the tab split, no logic.
 */
class PilotProgressNotifier(private val context: Context) {

    fun ensureChannel() {
        val channel = NotificationChannelCompat
            .Builder(CHANNEL_ID, NotificationManagerCompat.IMPORTANCE_DEFAULT)
            .setName("Mesa Pilot")
            .setSound(null, null)
            .setVibrationEnabled(false)
            .build()
        NotificationManagerCompat.from(context).createNotificationChannel(channel)
    }

    /** Render one Rust status payload (already split by the caller). */
    fun show(step: String, current: Int, total: Int) {
        if (Build.VERSION.SDK_INT >= 33 &&
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        try {
            if (Build.VERSION.SDK_INT >= 36) {
                showLive(step, current, total)
            } else {
                showCompat(step, current, total)
            }
        } catch (err: SecurityException) {
            Log.w(TAG, "cannot post pilot progress: ${err.javaClass.simpleName}")
        }
    }

    fun clear() {
        NotificationManagerCompat.from(context).cancel(NOTIFICATION_ID)
    }

    /** API 36+: promoted Live Update with progress segments and chip text. */
    @SuppressLint("NewApi")
    private fun showLive(step: String, current: Int, total: Int) {
        val segTotal = if (total > 0) total else 1
        val segDone = if (total > 0) current.coerceIn(0, total) else 0
        val segment = Notification.ProgressStyle.Segment(segTotal)
        val style = Notification.ProgressStyle()
        style.addProgressSegment(segment)
        if (total > 0) {
            style.setProgress(segDone)
        } else {
            style.setProgressIndeterminate(true)
        }
        val builder = Notification.Builder(context, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle(step)
            .setContentText(shortTitle(step))
            .setShortCriticalText(shortTitle(step))
            .setContentIntent(openMesa())
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setStyle(style)
        // Promoted Live Update chip: only when the system allows posting
        // promoted notifications; otherwise the style still renders as a
        // normal ongoing notification.
        val manager = context.getSystemService(NotificationManager::class.java)
        if (manager.canPostPromotedNotifications()) {
            builder.setFlag(Notification.FLAG_PROMOTED_ONGOING, true)
        }
        val notice = builder
            .addAction(pilotAction(Icon.createWithResource(context, STOP_ICON), "Stop", true))
            .addAction(
                pilotAction(Icon.createWithResource(context, BACK_ICON), "Back to Mesa", false),
            )
            .build()
        NotificationManagerCompat.from(context).notify(NOTIFICATION_ID, notice)
    }

    /** Below API 36: an ordinary ongoing notification with setProgress. */
    private fun showCompat(step: String, current: Int, total: Int) {
        val builder = NotificationCompat.Builder(context, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle(step)
            .setContentText(shortTitle(step))
            .setContentIntent(openMesa())
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .addAction(
                NotificationCompat.Action.Builder(STOP_ICON, "Stop", stopPendingIntent()).build(),
            )
            .addAction(
                NotificationCompat.Action.Builder(BACK_ICON, "Back to Mesa", backPendingIntent())
                    .build(),
            )
        if (total > 0) builder.setProgress(total, current.coerceIn(0, total), false)
        else builder.setProgress(0, 0, true)
        NotificationManagerCompat.from(context).notify(NOTIFICATION_ID, builder.build())
    }

    private fun pilotAction(icon: Icon, title: String, stop: Boolean): Notification.Action {
        val pending = if (stop) stopPendingIntent() else backPendingIntent()
        return Notification.Action.Builder(icon, title, pending).build()
    }

    private fun stopPendingIntent(): PendingIntent =
        serviceActionPendingIntent(REQUEST_STOP, MesaService.ACTION_PILOT_STOP)

    private fun backPendingIntent(): PendingIntent =
        serviceActionPendingIntent(REQUEST_BACK, MesaService.ACTION_PILOT_BACK)

    private fun serviceActionPendingIntent(requestCode: Int, action: String): PendingIntent {
        val intent = Intent(context, MesaService::class.java).setAction(action)
        val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            PendingIntent.getForegroundService(context, requestCode, intent, flags)
        } else {
            PendingIntent.getService(context, requestCode, intent, flags)
        }
    }

    private fun openMesa(): PendingIntent = PendingIntent.getActivity(
        context,
        0,
        Intent(context, MainActivity::class.java),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun shortTitle(step: String): String {
        val short = step.removePrefix("Pilot: ").trim()
        return (short.ifEmpty { step }).take(MAX_SHORT_TITLE)
    }

    companion object {
        const val CHANNEL_ID = "mesa_pilot_live"
        private const val TAG = "MesaPilot"
        private const val NOTIFICATION_ID = 3
        private const val REQUEST_STOP = 4101
        private const val REQUEST_BACK = 4102
        private const val MAX_SHORT_TITLE = 28
        private const val STOP_ICON = android.R.drawable.ic_menu_close_clear_cancel
        private const val BACK_ICON = android.R.drawable.ic_media_previous
    }
}
