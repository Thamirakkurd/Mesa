package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Parcel
import android.util.Log
import android.view.MotionEvent
import android.view.PixelCopy
import android.view.SurfaceHolder
import android.view.SurfaceView
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.roundToInt

/**
 * The screen of a project's app in Mesa's window. Its picture comes straight from Android, and
 * touches go straight back: `driver/LiveScreen.java` is the other end.
 */
class LiveApp(context: Context, private val component: String) :
    SurfaceView(context), SurfaceHolder.Callback {
    init {
        holder.addCallback(this)
        // The page has to know when the keyboard is not there for its own text box.
        isFocusableInTouchMode = true
        defaultFocusHighlightEnabled = false
    }

    override fun surfaceCreated(holder: SurfaceHolder) = Unit

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = open()

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        send(DETACH, IBinder.FLAG_ONEWAY) {}
    }

    /** Ask the helper to draw the app here. Also when there is a new helper. */
    fun open() {
        val surface = holder.surface
        if (surface == null || !surface.isValid || width == 0) return
        // The app gets as much room as on the whole screen, only a little smaller.
        val whole = resources.displayMetrics
        val dpi = (whole.densityDpi * width.toFloat() / whole.widthPixels).roundToInt()
        send(SHOW, 0) {
            surface.writeToParcel(it, 0)
            it.writeInt(width)
            it.writeInt(height)
            it.writeInt(dpi)
            it.writeString(component)
        }
    }

    // Every touch belongs to the app behind it.
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        send(TOUCH, IBinder.FLAG_ONEWAY) { event.writeToParcel(it, 0) }
        return true
    }

    private fun send(what: Int, flags: Int, write: (Parcel) -> Unit) {
        val screen = LiveLink.screen ?: return
        val data = Parcel.obtain()
        val reply = Parcel.obtain()
        try {
            data.writeInterfaceToken(NAME)
            write(data)
            screen.transact(what, data, reply, flags)
            if (flags == 0) reply.readException()
        } catch (err: Exception) {
            Log.w(TAG, "the helper did not answer: ${err.javaClass.simpleName}")
        } finally {
            data.recycle()
            reply.recycle()
        }
    }

    /** A small picture of the app as it is now. Never call it on the main thread. */
    fun picture(wide: Int): Bitmap? {
        if (width == 0 || !holder.surface.isValid) return null
        val small = Bitmap.createBitmap(wide, wide * height / width, Bitmap.Config.ARGB_8888)
        val done = CountDownLatch(1)
        var result = PixelCopy.ERROR_UNKNOWN
        return try {
            val main = Handler(Looper.getMainLooper())
            PixelCopy.request(this, small, { result = it; done.countDown() }, main)
            val isThere = done.await(PICTURE_MS, TimeUnit.MILLISECONDS) && result == PixelCopy.SUCCESS
            small.takeIf { isThere }
        } catch (err: IllegalArgumentException) {
            // The window has no surface: Mesa is on its way out.
            Log.d(TAG, "no picture: ${err.message}")
            null
        }
    }

    private companion object {
        const val TAG = "mesa-live"

        /** The same words and numbers stand in `LiveScreen.java`. */
        const val NAME = "com.thamir.mesa.live"
        const val SHOW = 1
        const val TOUCH = 2
        const val DETACH = 3
        const val PICTURE_MS = 1_500L
    }
}
