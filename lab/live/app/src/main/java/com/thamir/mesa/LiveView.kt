package com.thamir.mesa

import android.content.Context
import android.os.IBinder
import android.os.Parcel
import android.util.Log
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView

/** The screen of another app. Its picture comes straight from Android, never through Mesa. */
class LiveView(context: Context, private val app: String) : SurfaceView(context), SurfaceHolder.Callback {
    var display = 0
        private set

    init { holder.addCallback(this) }

    override fun surfaceCreated(holder: SurfaceHolder) = Unit

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = open()

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        send(DETACH, IBinder.FLAG_ONEWAY) { it.writeInt(display) }
    }

    fun open() {
        val surface = holder.surface
        if (!surface.isValid || LiveLink.screens == null) return
        val id = send(SHOW, 0) {
            it.writeInt(display)
            surface.writeToParcel(it, 0)
            it.writeInt(width); it.writeInt(height); it.writeInt(resources.displayMetrics.densityDpi)
            it.writeString(app)
        }
        if (id > 0) display = id
        Log.i("LIVE", "display $display for $app, ${width}x$height")
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        send(TOUCH, IBinder.FLAG_ONEWAY) { it.writeInt(display); event.writeToParcel(it, 0) }
        return true
    }

    private fun send(what: Int, flags: Int, write: (Parcel) -> Unit): Int {
        val screens = LiveLink.screens ?: return 0
        val data = Parcel.obtain()
        val reply = Parcel.obtain()
        return try {
            data.writeInterfaceToken(NAME)
            write(data)
            screens.transact(what, data, reply, flags)
            if (flags == 0) { reply.readException(); reply.readInt() } else 0
        } catch (err: Exception) {
            Log.w("LIVE", "the helper did not answer", err); 0
        } finally { data.recycle(); reply.recycle() }
    }

    companion object {
        const val NAME = "com.thamir.mesa.live"
        const val SHOW = 1
        const val TOUCH = 2
        const val DETACH = 3
    }
}
