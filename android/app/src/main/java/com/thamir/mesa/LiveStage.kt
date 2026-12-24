package com.thamir.mesa

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Rect
import android.util.Log
import android.view.MotionEvent
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.widget.FrameLayout
import java.io.ByteArrayOutputStream
import kotlin.math.max
import kotlin.math.roundToInt

/**
 * Mesa's window: the page, and below it, in a gap of the page, what Draft UI shows live. That is
 * the app of a project ([LiveApp]) or its website ([LiveSite]).
 *
 * The page says where the gap is and what lies above it. Rust says what is shown there.
 */
class LiveStage(private val activity: Activity, private val page: () -> WebView?) : FrameLayout(activity) {
    private var shown: View? = null
    private var gap = Rect()

    /** Parts of the page that lie above the gap, such as a menu. */
    private var above: List<Rect> = emptyList()

    /** The finger came down on what is shown, and belongs to it until it leaves. */
    private var isBelow = false
    private val door = LiveDoor(this) { event ->
        if (event.actionMasked == MotionEvent.ACTION_DOWN) shown?.let(::touched)
        shown?.dispatchTouchEvent(event)
    }

    private val onScreen = { activity.runOnUiThread { (shown as? LiveApp)?.open() } }

    /** The helper waits until the picture is taken, and goes on to the next page then. */
    private val onNews = { what: String, text: String, number: Int ->
        val app = (shown as? LiveApp)?.takeIf { what == "page" }
        tell(what, text, number, app?.picture(PICTURE_WIDE))
    }

    init {
        LiveLink.onScreen = onScreen
        LiveLink.onNews = onNews
    }

    /** The window goes away, and with it what is shown. */
    fun close() {
        // A new window may be there before the old one goes.
        if (LiveLink.onNews === onNews) {
            LiveLink.onScreen = null
            LiveLink.onNews = null
        }
        show(null)
    }

    /** What the page may call, as `MesaStage`. */
    inner class Bridge {
        /** Where the gap is, in the page's own pixels. [above] is `left,top,right,bottom;…`. */
        @JavascriptInterface
        fun place(left: Float, top: Float, right: Float, bottom: Float, above: String) {
            val density = resources.displayMetrics.density
            val rect = { edges: List<Float> ->
                val (l, t, r, b) = edges.map { (it * density).roundToInt() }
                Rect(l, t, r, b)
            }
            val covers = above.split(';').mapNotNull { one ->
                one.split(',').mapNotNull(String::toFloatOrNull).takeIf { it.size == 4 }?.let(rect)
            }
            val place = rect(listOf(left, top, right, bottom))
            activity.runOnUiThread {
                gap = place
                this@LiveStage.above = covers
                shown?.let(::lay)
                layDoor()
            }
        }
    }

    /** Do what Rust asks for: a word and what belongs to it, with tabs between them. */
    fun follow(payload: String) {
        val words = payload.split('\t')
        val site = shown as? LiveSite
        when (words[0]) {
            "app" -> {
                val start = activity.packageManager.getLaunchIntentForPackage(words[1])?.component
                if (start == null) {
                    tell("failed", "The app is not on this phone")
                } else {
                    val app = LiveApp(activity, start.flattenToShortString())
                    show(app)
                }
            }
            "site" -> {
                val next = site ?: LiveSite(activity, ::tell).also(::show)
                next.open(words[2], ports(words[1]))
            }
            "ports" -> site?.allow(ports(words[1]))
            "go" -> site?.let {
                it.stopWalk()
                it.loadUrl(words[1])
            }
            "reload" -> site?.reload()
            "back" -> if (site?.back() != true) tell("left")
            "walk" -> site?.walk()
            "stay" -> site?.stopWalk()
            "words" -> site?.words { tell("words", it) }
            "end" -> show(null)
            else -> Log.w(TAG, "unknown: ${words[0]}")
        }
    }

    private fun ports(list: String) = list.split(',').mapNotNull(String::toIntOrNull).toSet()

    private fun show(next: View?) {
        shown?.let { old ->
            removeView(old)
            (old as? WebView)?.destroy()
        }
        shown = next
        isBelow = false
        // Where the page paints nothing, one can see what lies below it.
        page()?.setBackgroundColor(if (next == null) MesaLook.palette(context).bg else Color.TRANSPARENT)
        next?.let {
            addView(it, 0)
            lay(it)
        }
        layDoor()
    }

    /** Something of the page above the app has to get its own touches, and so do both around it. */
    private fun layDoor() = door.lay(gap.takeIf { shown is LiveApp && above.isEmpty() })

    override fun onDetachedFromWindow() {
        door.lay(null)
        super.onDetachedFromWindow()
    }

    private fun lay(view: View) {
        // A keyboard that leaves little room must not turn the app on its side.
        val tall = if (view is LiveApp) max(gap.height(), gap.width() * 11 / 10) else gap.height()
        val now = view.layoutParams as LayoutParams
        if (now.leftMargin == gap.left && now.topMargin == gap.top &&
            now.width == gap.width() && now.height == tall
        ) {
            return
        }
        view.layoutParams = LayoutParams(gap.width(), tall).apply {
            leftMargin = gap.left
            topMargin = gap.top
        }
    }

    /** The page lies above everything, so touches would never get below it by themselves. */
    @SuppressLint("ClickableViewAccessibility")
    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        val view = shown
        if (event.actionMasked == MotionEvent.ACTION_DOWN) {
            val (x, y) = event.x.toInt() to event.y.toInt()
            isBelow = view != null && gap.contains(x, y) && above.none { it.contains(x, y) }
            if (isBelow) {
                view?.let(::touched)
            } else if (view?.hasFocus() == true) {
                page()?.requestFocus()
            }
        }
        if (view == null || !isBelow) return super.dispatchTouchEvent(event)
        val own = MotionEvent.obtain(event)
        own.offsetLocation(-view.left.toFloat(), -view.top.toFloat())
        view.dispatchTouchEvent(own)
        own.recycle()
        return true
    }

    /** The keyboard types where the finger was last. */
    private fun touched(view: View) {
        view.requestFocus()
        page()?.evaluateJavascript("window.mesaStage && mesaStage.touched()", null)
    }

    /** Tell Rust what has happened. Without the engine there is nobody to tell. */
    private fun tell(what: String, text: String = "", number: Int = 0, picture: Bitmap? = null) {
        val jpeg = ByteArrayOutputStream()
        picture?.compress(Bitmap.CompressFormat.JPEG, QUALITY, jpeg)
        picture?.recycle()
        try {
            MesaNative.nativeLiveNews(what, text, number, jpeg.toByteArray())
        } catch (err: Exception) {
            Log.w(TAG, "news were lost: ${err.javaClass.simpleName}")
        }
    }

    private companion object {
        const val TAG = "mesa-live"
        const val PICTURE_WIDE = 360
        const val QUALITY = 80
    }
}
