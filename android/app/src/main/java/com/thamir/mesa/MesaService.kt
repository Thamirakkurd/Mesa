package com.thamir.mesa

import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import java.io.File

/** Bridge from the native daemon's outbound pump to the current renderer. */
interface FrameSink {
    fun onFrame(frame: ByteArray)
    fun onCrashRequested()
    fun onHostEvent(kind: Int, value: Int)
    fun onHostRequest(kind: String, payload: String)
}

class MesaService : Service() {
    private lateinit var keeper: SessionKeeper

    override fun onCreate() {
        super.onCreate()
        val channel = NotificationChannelCompat
            .Builder(CHANNEL_ID, NotificationManagerCompat.IMPORTANCE_LOW)
            .setName("Mesa runtime")
            .build()
        NotificationManagerCompat.from(this).createNotificationChannel(channel)

        keeper = SessionKeeper(this, CHANNEL_ID)
        val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        } else {
            0
        }
        ServiceCompat.startForeground(this, NOTIFICATION_ID, keeper.buildNotification(0), type)

        MesaNative.nativeStart(this, File(filesDir, "mesa.db").absolutePath)
        MesaNative.nativeSetAppId(BuildConfig.APPLICATION_ID)
        running = true
        // Keys are decrypted by AndroidKeyStore on the host and loaded into the
        // daemon's in-memory vault; they never enter SQLite or a daemon frame.
        ProviderKeyStore.loadAll(this).forEach { (id, key) ->
            MesaNative.nativeSetProviderKey(id, key)
        }
        // Best-effort removal of a stale OAuth entry left by an older build.
        try {
            if (ProviderKeyStore.loadAll(this).containsKey("gemini_oauth")) {
                ProviderKeyStore.put(this, "gemini_oauth", "")
                MesaNative.nativeSetProviderKey("gemini_oauth", "")
            }
        } catch (err: Exception) {
            Log.w(TAG, "stale OAuth key cleanup failed: ${err.javaClass.simpleName}")
        }
        // nativeStart creates the daemon; report lifecycle flags now, because
        // the Activity's earlier onStart/onResume reports were dropped while
        // global::current() was still None.
        MesaNative.nativeReportHostStatus(true, HostStatusProbe.isBatteryExempt(this), true)
        RootfsInstaller.installAsync(this)
        HostStatusProbe.forwardLatestExitReason(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            // Teardown blocks until the process group is reaped; never on main.
            Thread { MesaNative.nativeStopSessions(); stopSelf() }.start()
        }
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        if (activeSessions == 0) stopSelf()
        super.onTaskRemoved(rootIntent)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        keeper.release()
        running = false
        MesaNative.nativeStop()
        super.onDestroy()
    }

    /** Called from a permanently attached native JVM daemon thread. */
    fun onDaemonFrame(frame: ByteArray) {
        sink?.onFrame(frame)
    }

    /** Called from the daemon when the UI requests a synthetic renderer crash. */
    fun onRendererCrashRequested() {
        sink?.onCrashRequested()
    }

    /** Called from the native daemon when a host side-effect is requested. */
    fun onHostRequest(kind: String, payload: String) {
        sink?.onHostRequest(kind, payload)
    }

    /** Called from a permanently attached native JVM daemon thread. */
    fun onHostEvent(kind: Int, value: Int) {
        when (kind) {
            HOST_EVENT_SESSIONS -> onSessions(value)
            HOST_EVENT_REQUEST_BATTERY_EXEMPTION -> sink?.onHostEvent(kind, value)
            else -> Log.i(TAG, "unhandled host event $kind=$value")
        }
    }

    /** Persist a key change requested by the daemon; never log the value. */
    fun onPersistProviderKey(providerId: String, apiKey: String) {
        try {
            ProviderKeyStore.put(this, providerId, apiKey)
        } catch (err: Exception) {
            Log.w(TAG, "onPersistProviderKey failed: ${err.javaClass.simpleName}")
        }
    }

    private fun onSessions(count: Int) {
        activeSessions = count
        keeper.update(count)
        try {
            NotificationManagerCompat.from(this)
                .notify(NOTIFICATION_ID, keeper.buildNotification(count))
        } catch (err: SecurityException) {
            // Notifications may be denied; the FGS itself stays alive.
            Log.w(TAG, "cannot update notification: ${err.message}")
        }
    }

    companion object {
        @Volatile
        var sink: FrameSink? = null

        @Volatile
        var activeSessions = 0

        @Volatile
        var running = false

        const val ACTION_STOP = "com.thamir.mesa.STOP_SESSIONS"
        const val HOST_EVENT_SESSIONS = 1
        const val HOST_EVENT_REQUEST_BATTERY_EXEMPTION = 2
        // 3 reserved (removed Google OAuth)

        private const val TAG = "MesaSpike"
        private const val CHANNEL_ID = "mesa-runtime"
        private const val NOTIFICATION_ID = 1
    }
}
