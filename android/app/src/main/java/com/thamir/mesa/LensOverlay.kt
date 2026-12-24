package com.thamir.mesa

import android.content.Context
import android.content.res.Configuration
import android.graphics.PixelFormat
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.TextPaint
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import com.thamir.mesa.driver.ScreenState
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/**
 * A window that covers the screen and still lets every touch through to the app below.
 * Android allows that only to an accessibility service and to the phone's assistant.
 */
internal object ClearPane {
    /** What it shows. A new session takes it. */
    var view: View? = null
        private set
    var session: MesaSession? = null
    private var manager: WindowManager? = null

    /** When Android was asked for the assistant's window, which takes it a moment. */
    private var askedAt = 0L

    /** Show [next] in it. False: Mesa is neither of the two. */
    fun open(next: View): Boolean {
        val now = SystemClock.uptimeMillis()
        if (view === next && (manager != null || session != null || now - askedAt < PATIENCE_MS)) return true
        close()
        val service = MesaAccessibilityService.context()
        if (service != null) {
            val windows = service.getSystemService(WindowManager::class.java)
            try {
                windows.addView(next, wholeScreen(WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY, clear = true))
                manager = windows
                view = next
                return true
            } catch (err: RuntimeException) {
                Log.w("ClearPane", "refused: ${err.javaClass.simpleName}")
            }
        }
        val assistant = MesaInteractionService.ready ?: return false
        view = next
        askedAt = now
        assistant.showSession(Bundle().apply { putBoolean(MesaSession.PANE, true) }, 0)
        return true
    }

    fun close() {
        val old = view ?: return
        view = null
        manager?.let {
            try {
                it.removeViewImmediate(old)
            } catch (_: RuntimeException) {
                // The service has gone, and its windows with it.
            }
        }
        manager = null
        askedAt = 0L
        session?.hide()
    }

    /** The accessibility service was turned off. */
    fun serviceGone() {
        if (manager != null) close()
    }

    private const val PATIENCE_MS = 2000L

    fun wholeScreen(type: Int, clear: Boolean): WindowManager.LayoutParams {
        val flags = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
            WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
            WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
            WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED or
            if (clear) WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE else 0
        val match = WindowManager.LayoutParams.MATCH_PARENT
        return WindowManager.LayoutParams(match, match, type, flags, PixelFormat.TRANSLUCENT).apply {
            gravity = Gravity.TOP or Gravity.LEFT
            // The same name as the floating assistant, so that Mesa never reads its own words.
            title = ScreenState.OWN_GLASS
            layoutInDisplayCutoutMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                fitInsetsTypes = 0
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
            } else {
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
            }
        }
    }
}

/**
 * The translation on top of an app, and the marking of words.
 *
 * The translation lies in a [ClearPane]. Without one it lies in Mesa's own window, a little
 * see-through: Android passes touches through only then. For marking, Mesa's own window takes
 * the touches, and stands under the floating assistant.
 */
internal class LensOverlay(private val ctx: Context, private val host: Host) {
    interface Host : LensLayer.Host {
        /** A translation lies on the page, or it does not any more. */
        fun translating(to: String, from: String, busy: Boolean, problem: String)
        fun translationEnded()
        fun markingChanged(on: Boolean)
    }

    private val main = Handler(Looper.getMainLooper())
    private val manager = ctx.getSystemService(Context.WINDOW_SERVICE) as WindowManager
    private val own = LensLayer(ctx, host)
    private val clear = LensLayer(ctx, host)
    private var standing = false
    private var shown: List<LensPatch> = emptyList()
    private var laidPlaces: List<Rect> = emptyList()
    private val free = Rect()
    private var corner = 0f

    /** The user looks at the original. */
    var original = false
        private set

    /** The page moves, and the next patches will be for its new place. */
    private var moving = false
    var on = false
        private set
    val marking: Boolean
        get() = own.marking

    private var inPane = false

    /** Put Mesa's own window on the screen, still hidden. What comes later stands above it. */
    fun stand() {
        if (standing) return
        own.visibility = View.GONE
        try {
            manager.addView(own, ClearPane.wholeScreen(OVERLAY, clear = true))
            standing = true
        } catch (err: RuntimeException) {
            Log.w(TAG, "window refused: ${err.javaClass.simpleName}")
        }
    }

    fun remove() {
        hide()
        endMarking()
        if (!standing) return
        standing = false
        try {
            manager.removeViewImmediate(own)
        } catch (err: RuntimeException) {
            Log.w(TAG, "window already gone: ${err.javaClass.simpleName}")
        }
    }

    fun look() {
        own.look()
        clear.look()
    }

    /** The engine's `lens_show`: the translation of what is on the screen now. */
    fun show(payload: String) {
        val told = try {
            JSONObject(payload)
        } catch (err: JSONException) {
            Log.w(TAG, "unreadable translation: ${err.message}")
            return
        }
        if (!on) original = false
        on = true
        moving = false
        shown = build(told)
        host.translating(
            told.optString("to"),
            told.optString("from"),
            told.optBoolean("busy"),
            told.optString("problem"),
        )
        lay()
    }

    private fun build(told: JSONObject): List<LensPatch> {
        val all = told.getJSONArray("patches")
        val blocks = List(all.length()) { all.getJSONObject(it) }.map { LensBlock(it) to it.getString("to") }
        val rest = told.optJSONArray("others") ?: JSONArray()
        val places = blocks.map { it.first.words } +
            List(rest.length()) { LensBlock.rect(rest.getJSONArray(it)) }
        // The phone's own typeface, as most pages have it: the same words need the same room.
        val paint = TextPaint(android.graphics.Paint.ANTI_ALIAS_FLAG)
        val size = Rect()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            size.set(manager.maximumWindowMetrics.bounds)
        } else {
            size.set(0, 0, ctx.resources.displayMetrics.widthPixels, ctx.resources.displayMetrics.heightPixels)
        }
        // A page is told again with every new line of its translation. Laying text out is
        // slow, so what is in its place already stays.
        val same = places == laidPlaces
        laidPlaces = places
        val before = if (same) shown.associateBy { it.block.text to it.block.words } else emptyMap()
        return blocks.map { (block, words) ->
            before[block.text to block.words]?.takeIf { it.words == words } ?: LensPatch(
                block,
                words,
                paint,
                ctx.letters(16f),
                places.filter { it !== block.words && it != block.words },
                size,
                ctx.dp(6f),
            )
        }
    }

    private fun lay() {
        inPane = ClearPane.open(clear)
        clear.visibility = if (inPane && !own.marking) View.VISIBLE else View.GONE
        clear.show(shown)
        clear.leaveFree(free, corner)
        own.show(shown)
        settle()
        if (original) fade()
    }

    /** What Mesa's own window is needed for now. */
    private fun settle() {
        if (!standing) return
        val needed = own.marking || (on && !inPane)
        own.visibility = if (needed) View.VISIBLE else View.GONE
        clear.visibility = if (on && inPane && !own.marking) View.VISIBLE else View.GONE
        val params = own.layoutParams as? WindowManager.LayoutParams ?: return
        val still = WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
        val flags = if (own.marking) params.flags and still.inv() else params.flags or still
        val alpha = if (own.marking) 1f else SEE_THROUGH
        if (flags == params.flags && alpha == params.alpha) return
        params.flags = flags
        params.alpha = alpha
        try {
            manager.updateViewLayout(own, params)
        } catch (err: RuntimeException) {
            Log.w(TAG, "window not changed: ${err.javaClass.simpleName}")
        }
    }

    private fun fade() {
        clear.fade()
        if (!own.marking) own.fade()
    }

    /** The engine's `lens_moving`: the page is being scrolled. */
    fun moving() {
        if (!on) return
        moving = true
        main.removeCallbacks(still)
        fade()
    }

    /** A finger went down beside the assistant. Most fingers want to scroll. */
    fun touched() {
        if (!on || own.marking || original) return
        fade()
        main.removeCallbacks(still)
        main.postDelayed(still, STILL_MS)
    }

    /** It was only a touch: the page has not moved. */
    private val still = Runnable {
        if (on && !moving && !original) {
            clear.comeBack()
            own.comeBack()
        }
    }

    /** Look at the original, or at the translation again. */
    fun turn() {
        if (!on) return
        original = !original
        if (original) {
            fade()
        } else if (!moving) {
            clear.comeBack()
            own.comeBack()
        }
    }

    fun hide() {
        main.removeCallbacks(still)
        if (!on) return
        on = false
        original = false
        moving = false
        shown = emptyList()
        ClearPane.close()
        inPane = false
        clear.show(shown)
        own.show(shown)
        settle()
        host.translationEnded()
    }

    /** The engine's `lens_select`: the words that can be marked, or nothing to end it. */
    fun mark(payload: String) {
        java.io.File(ctx.filesDir, "lab_marks.json").writeText(payload)
        if (payload.isEmpty()) return endMarking()
        val blocks = try {
            val all = JSONArray(payload)
            List(all.length()) { LensBlock(all.getJSONObject(it)) }
        } catch (err: JSONException) {
            Log.w(TAG, "unreadable words: ${err.message}")
            return
        }
        own.show(if (original) emptyList() else shown)
        own.beginMarking(blocks)
        own.leaveFree(free, corner)
        settle()
        host.markingChanged(true)
    }

    fun endMarking() {
        if (!own.marking) return
        own.endMarking()
        settle()
        host.markingChanged(false)
    }

    /** The assistant's glass is here. The windows above it must leave it free. */
    fun leaveFree(place: Rect?, round: Float) {
        if (place == null) free.setEmpty() else free.set(place)
        corner = round
        clear.leaveFree(place, round)
        // Its own window is under the glass. It only has to know where not to put a menu.
        own.leaveFree(place, round)
    }

    private companion object {
        const val TAG = "LensOverlay"
        const val OVERLAY = WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY

        /** Android lets touches through a window of another app only up to this strength. */
        const val SEE_THROUGH = 0.8f

        /** Android tells of a scroll up to this long after it began. */
        const val STILL_MS = 420L
    }
}

/** Whether the phone, and with it most apps, is dark now. */
internal fun Context.isNight(): Boolean =
    (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
