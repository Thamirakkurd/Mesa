package com.thamir.mesa

import android.app.Activity
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.PixelCopy
import android.view.View
import android.webkit.WebView
import kotlin.math.abs

/**
 * Android can throw away the drawn page while Mesa is in the background. A page on which nothing
 * moves sends no new picture afterwards, and the window stays empty until it is touched. So the
 * page has to draw again when the user comes back, and Mesa looks whether it did.
 *
 * [page] is null until the page has loaded: before that, an empty window is right.
 */
class PageAwake(private val activity: Activity, private val page: () -> WebView?) {
    private val main = Handler(Looper.getMainLooper())

    /** The user can see Mesa again. */
    fun back() {
        away()
        drawAgain(page() ?: return)
        main.postDelayed({ look(0) }, FIRST_LOOK_MS)
    }

    fun away() = main.removeCallbacksAndMessages(null)

    private fun drawAgain(view: WebView) {
        view.invalidate()
        view.evaluateJavascript("window.mesaDrawAgain && window.mesaDrawAgain()", null)
    }

    private fun look(repairs: Int) {
        val view = page()?.takeIf { it.isAttachedToWindow && it.width > 0 } ?: return
        val small = Bitmap.createBitmap(WIDE, TALL, Bitmap.Config.ARGB_8888)
        val seen = { result: Int ->
            if (result == PixelCopy.SUCCESS && isEmpty(small)) repair(view, repairs)
            small.recycle()
        }
        try {
            PixelCopy.request(activity.window, small, seen, main)
        } catch (err: IllegalArgumentException) {
            // The window has no surface: Mesa is on its way out again.
            Log.d(TAG, "nothing to look at: ${err.message}")
        }
    }

    /**
     * Hiding the page and showing it again makes WebView set up its drawing anew. The page also
     * has a process of its own, and a phone can leave that one frozen when Mesa comes back.
     * Letting it go and asking for it again tells Android that it is needed.
     */
    private fun repair(view: WebView, repairs: Int) {
        Log.w(TAG, "the window is empty, repair ${repairs + 1}")
        if (repairs >= REPAIRS) return
        view.visibility = View.INVISIBLE
        view.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_WAIVED, false)
        main.postDelayed({
            view.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, false)
            view.visibility = View.VISIBLE
            drawAgain(view)
            main.postDelayed({ look(repairs + 1) }, NEXT_LOOK_MS)
        }, HIDDEN_MS)
    }

    /** One colour everywhere. Mesa's page always has some text and buttons. */
    private fun isEmpty(picture: Bitmap): Boolean {
        val dots = IntArray(WIDE * TALL)
        picture.getPixels(dots, 0, WIDE, 0, 0, WIDE, TALL)
        val one = dots[0]
        return dots.all { dot ->
            abs(Color.red(dot) - Color.red(one)) <= NEAR &&
                abs(Color.green(dot) - Color.green(one)) <= NEAR &&
                abs(Color.blue(dot) - Color.blue(one)) <= NEAR
        }
    }

    private companion object {
        const val TAG = "mesa-page"
        const val FIRST_LOOK_MS = 250L
        const val NEXT_LOOK_MS = 600L
        const val HIDDEN_MS = 60L
        const val REPAIRS = 4
        const val WIDE = 48
        const val TALL = 96
        const val NEAR = 2
    }
}
