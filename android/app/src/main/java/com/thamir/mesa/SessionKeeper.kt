package com.thamir.mesa

import android.app.Notification
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.wifi.WifiManager
import android.os.Build
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat

/**
 * Owns the partial WakeLock and the ongoing notification for [MesaService].
 * The lock is non-reference-counted so it follows the active-session count
 * exactly: one acquire for a non-zero count, one release when it hits zero.
 * A live agent/pilot run ([pilotActive], reported by Rust) holds the lock
 * the same way, so background turns keep the daemon scheduled between
 * iterations even with no PTY session alive.
 */
class SessionKeeper(private val ctx: Context, private val channelId: String) {
    private val wakeLock = (ctx.getSystemService(PowerManager::class.java) as PowerManager)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKE_LOCK_TAG)
        .apply { setReferenceCounted(false) }

    // Wi-Fi sleep can stall active SSE/CLI sockets even with the CPU awake.
    // The lock is optional: OEM builds without Wi-Fi or restricted implementations
    // must never take down the service.
    private val wifiLock: WifiManager.WifiLock? = try {
        val manager = ctx.applicationContext.getSystemService(WifiManager::class.java)
        val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            WifiManager.WIFI_MODE_FULL_LOW_LATENCY
        } else {
            @Suppress("DEPRECATION")
            WifiManager.WIFI_MODE_FULL_HIGH_PERF
        }
        manager?.createWifiLock(mode, WIFI_LOCK_TAG)?.apply { setReferenceCounted(false) }
    } catch (err: Exception) {
        Log.w(TAG, "Unable to create Wi-Fi lock: ${err.message}")
        null
    }

    private var held = false
    private var activeCount = 0

    /**
     * Whether an agent/pilot run is live. Written on the daemon's
     * host-event thread, read from the service thread (`onTaskRemoved`).
     */
    @Volatile
    var pilotActive: Boolean = false
        private set

    /** Called from the daemon's host-event thread as sessions start and stop. */
    @Synchronized
    fun update(count: Int) {
        activeCount = count
        refreshLock()
    }

    /** Called from the daemon's host-event thread as agent runs start/stop. */
    @Synchronized
    fun setPilotActive(on: Boolean) {
        pilotActive = on
        refreshLock()
    }

    /** Hold the lock iff a PTY session or an agent/pilot run is live. */
    private fun refreshLock() {
        val shouldHold = activeCount > 0 || pilotActive
        if (shouldHold && !held) {
            wakeLock.acquire()
            held = true
            acquireWifiLock()
        } else if (!shouldHold && held) {
            releaseWifiLock()
            wakeLock.release()
            held = false
        }
    }

    private fun acquireWifiLock() {
        try {
            wifiLock?.acquire()
        } catch (err: Exception) {
            Log.w(TAG, "Unable to acquire Wi-Fi lock: ${err.message}")
        }
    }

    private fun releaseWifiLock() {
        try {
            if (wifiLock?.isHeld == true) wifiLock.release()
        } catch (err: Exception) {
            Log.w(TAG, "Unable to release Wi-Fi lock: ${err.message}")
        }
    }

    /** Last-resort release when the service is destroyed. */
    @Synchronized
    fun release() {
        if (!held) return
        releaseWifiLock()
        wakeLock.release()
        held = false
    }

    /** Rebuilt on every session change so the count and Stop action stay live. */
    fun buildNotification(count: Int): Notification {
        val stopIntent = Intent(ctx, MesaService::class.java).setAction(MesaService.ACTION_STOP)
        val stopFlags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        val stop = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            PendingIntent.getForegroundService(ctx, STOP_REQUEST, stopIntent, stopFlags)
        } else {
            PendingIntent.getService(ctx, STOP_REQUEST, stopIntent, stopFlags)
        }
        val open = PendingIntent.getActivity(
            ctx,
            OPEN_REQUEST,
            Intent(ctx, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val text = when {
            count > 0 -> "$count active PTY session(s)"
            pilotActive -> "Agent running"
            else -> "Idle"
        }
        return NotificationCompat.Builder(ctx, channelId)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle("Mesa")
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .addAction(android.R.drawable.ic_menu_close_clear_cancel, "Stop", stop)
            .build()
    }

    private companion object {
        const val TAG = "SessionKeeper"
        const val WAKE_LOCK_TAG = "mesa:pty"
        const val WIFI_LOCK_TAG = "mesa:socket"
        const val STOP_REQUEST = 1
        const val OPEN_REQUEST = 0
    }
}
