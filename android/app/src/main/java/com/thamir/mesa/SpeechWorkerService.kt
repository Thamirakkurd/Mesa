package com.thamir.mesa

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.Process
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Isolated bound service (`:speech`) that runs the English sherpa-onnx worker
 * inside an Android app class-loader namespace so vendor FastRPC
 * (`libcdsprpc.so`) resolves via `<uses-native-library>`. Terminates its own
 * process when done so DSP state is released deterministically.
 */
class SpeechWorkerService : Service() {
    private val started = AtomicBoolean(false)

    override fun onBind(intent: Intent?): IBinder {
        if (intent != null && started.compareAndSet(false, true)) {
            val socket = intent.getStringExtra(EXTRA_SOCKET).orEmpty()
            val dir = intent.getStringExtra(EXTRA_DIR).orEmpty()
            val backend = intent.getStringExtra(EXTRA_BACKEND).orEmpty()
            val test = intent.getBooleanExtra(EXTRA_TEST, false)
            Thread(
                {
                    try {
                        if (socket.isNotEmpty() && dir.isNotEmpty() && backend.isNotEmpty()) {
                            SpeechNative.nativeServe(socket, dir, backend, test)
                        }
                    } finally {
                        stopSelf()
                        Process.killProcess(Process.myPid())
                    }
                },
                "mesa-speech-worker",
            ).start()
        } else if (intent != null) {
            // A fresh bind landed on a dying worker instance: terminate now so
            // BIND_AUTO_CREATE spawns a clean :speech process immediately.
            stopSelf()
            Process.killProcess(Process.myPid())
        }
        return Binder()
    }

    override fun onUnbind(intent: Intent?): Boolean {
        stopSelf()
        Process.killProcess(Process.myPid())
        return false
    }

    companion object {
        const val EXTRA_SOCKET = "socket"
        const val EXTRA_DIR = "dir"
        const val EXTRA_BACKEND = "backend"
        const val EXTRA_TEST = "test"
    }
}
