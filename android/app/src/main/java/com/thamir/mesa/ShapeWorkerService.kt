package com.thamir.mesa

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.Process
import java.util.concurrent.atomic.AtomicBoolean

/**
 * The helper of the 3D maker. It has a process of its own (`:shape`), because it needs some
 * gigabytes for a few minutes, and only an app's process reaches the maker's AI chip driver
 * (see `uses-native-library`). The process ends with the work, and gives everything back.
 */
class ShapeWorkerService : Service() {
    private val started = AtomicBoolean(false)

    override fun onBind(intent: Intent?): IBinder {
        val socket = intent?.getStringExtra(EXTRA_SOCKET).orEmpty()
        val dir = intent?.getStringExtra(EXTRA_DIR).orEmpty()
        if (socket.isEmpty() || dir.isEmpty() || !started.compareAndSet(false, true)) {
            end()
        } else {
            val work = {
                try {
                    ShapeNative.nativeServe(socket, dir)
                } finally {
                    end()
                }
            }
            Thread({ work() }, "mesa-shape").start()
        }
        return Binder()
    }

    override fun onUnbind(intent: Intent?): Boolean {
        end()
        return false
    }

    private fun end() {
        stopSelf()
        Process.killProcess(Process.myPid())
    }

    companion object {
        const val EXTRA_SOCKET = "socket"
        const val EXTRA_DIR = "dir"
    }
}
