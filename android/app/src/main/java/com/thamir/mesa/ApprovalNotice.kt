package com.thamir.mesa

import android.Manifest
import android.app.Notification
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat

/**
 * The approval card as a notification with the same two buttons.
 *
 * Android's own settings and many banking apps hide floating windows. The question of
 * the floating assistant cannot be seen there, and nobody could answer it.
 */
object ApprovalNotice {
    /** Sent to [MesaService] by the buttons. */
    const val ACTION_ANSWER = "com.thamir.mesa.APPROVAL_ANSWER"
    private const val EXTRA_ID = "id"
    private const val EXTRA_APPROVED = "approved"
    private const val CHANNEL = "mesa_approval"
    private const val NOTICE = 41

    /** Show the card in `payload` (id, seconds, step and reason, split by tabs), or clear it. */
    fun apply(ctx: Context, payload: String, mesaInFront: Boolean) {
        val fields = payload.split('\t')
        val manager = NotificationManagerCompat.from(ctx)
        if (fields.size < 3 || mesaInFront || !allowed(ctx)) {
            manager.cancel(NOTICE)
            return
        }
        val (id, seconds, step) = fields
        manager.createNotificationChannel(
            NotificationChannelCompat.Builder(CHANNEL, NotificationManagerCompat.IMPORTANCE_HIGH)
                .setName("Approvals")
                .build(),
        )
        val approve = NotificationCompat.Action.Builder(0, "Yes", answer(ctx, id, true))
            // Nobody may approve something on a locked phone.
            .setAuthenticationRequired(true)
            .build()
        val notice: Notification = NotificationCompat.Builder(ctx, CHANNEL)
            .setSmallIcon(R.drawable.ic_launcher_mono)
            .setContentTitle("$step?")
            .setContentText("Mesa Assistant waits for your yes. ${fields.getOrElse(3) { "" }}".trim())
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setTimeoutAfter((seconds.toLongOrNull() ?: 60L) * 1000L)
            .addAction(0, "No", answer(ctx, id, false))
            .addAction(approve)
            .build()
        try {
            manager.notify(NOTICE, notice)
        } catch (_: SecurityException) {
            // The permission was taken away a moment ago.
        }
    }

    /** Pass on the answer behind a pressed button. */
    fun answered(ctx: Context, intent: Intent) {
        NotificationManagerCompat.from(ctx).cancel(NOTICE)
        val id = intent.getStringExtra(EXTRA_ID) ?: return
        MesaNative.nativeAssistantConfirm(id, intent.getBooleanExtra(EXTRA_APPROVED, false))
    }

    private fun answer(ctx: Context, id: String, approved: Boolean): PendingIntent =
        PendingIntent.getService(
            ctx,
            if (approved) 1 else 0,
            Intent(ctx, MesaService::class.java)
                .setAction(ACTION_ANSWER)
                .putExtra(EXTRA_ID, id)
                .putExtra(EXTRA_APPROVED, approved),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )

    private fun allowed(ctx: Context): Boolean =
        Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ctx.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
}
