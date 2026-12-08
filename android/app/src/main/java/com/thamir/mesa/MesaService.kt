package com.thamir.mesa

import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import java.io.File

/** Bridge from the native daemon's outbound pump to the current renderer. */
interface FrameSink {
    fun onFrame(frame: ByteArray)
    fun onCrashRequested()
}

class MesaService : Service() {
    override fun onCreate() {
        super.onCreate()
        System.loadLibrary("mesa_daemon")

        val channel = NotificationChannelCompat
            .Builder(CHANNEL_ID, NotificationManagerCompat.IMPORTANCE_LOW)
            .setName("Mesa runtime")
            .build()
        NotificationManagerCompat.from(this).createNotificationChannel(channel)

        val notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle("Mesa")
            .setContentText("Local coding agent runtime")
            .setOngoing(true)
            .build()
        val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        } else {
            0
        }
        ServiceCompat.startForeground(this, 1, notification, type)
        MesaNative.nativeStart(this, File(filesDir, "mesa.db").absolutePath)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        return START_NOT_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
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

    /**
     * Called from a permanently attached native JVM daemon thread for Spike 2
     * host lifecycle events. The real behaviour is wired up in a later section.
     */
    fun onHostEvent(kind: Int, value: Int) {
        Log.i("MesaSpike", "host event $kind=$value")
    }

    companion object {
        @Volatile
        var sink: FrameSink? = null

        private const val CHANNEL_ID = "mesa-runtime"
    }
}
