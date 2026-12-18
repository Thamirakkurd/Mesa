package com.thamir.mesa

import android.content.ComponentCallbacks
import android.content.Context
import android.content.SharedPreferences
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.WindowInsets
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import org.json.JSONObject
import kotlin.math.hypot
import kotlin.math.roundToInt

/**
 * The small draggable mic over other apps. It is independent of the Pill and of
 * the assistant role, and it never records: a tap opens the visible command
 * surface, which asks for the microphone itself. It shows what Rust reports (the
 * real level while the recorder runs, a short result and Stop) and decides
 * nothing. A drag only moves it. It hides while a Pilot surface owns the overlay.
 *
 * Where it sits is saved as an edge and a fraction of the height, so rotation,
 * a different display and right-to-left layouts put it back in the same place.
 * It holds no wake lock and keeps no timer while idle.
 */
object FloatingMic {
    private const val TAG = "MesaAssistant"
    private const val PREFS = "mesa_assistant"
    private const val KEY_ENABLED = "floating"
    private const val KEY_END = "edge_end"
    private const val KEY_Y = "y_fraction"
    private const val CIRCLE_DP = 40
    private const val TOUCH_DP = 48
    private const val MARGIN_DP = 8
    private const val LONG_PRESS_MS = 600L
    private const val RESULT_MS = 3_000L
    private const val ANSWER_MS = 10_000L

    // One Handler for the life of the process. A new one per access would never
    // find the callbacks it was asked to cancel.
    private val main = Handler(Looper.getMainLooper())
    private var overlay: Overlay? = null
    private var lastInvocation = ""
    private var active = false

    private fun prefs(context: Context): SharedPreferences =
        context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** Whether the person turned the floating mic on. It keeps the service alive. */
    fun wanted(context: Context): Boolean = prefs(context).getBoolean(KEY_ENABLED, false)

    /** Turn it on or off. Missing permission leaves it hidden, and Settings says so. */
    fun setEnabled(context: Context, on: Boolean) {
        prefs(context).edit().putBoolean(KEY_ENABLED, on).apply()
        main.post { evaluate(context.applicationContext) }
        AssistantEnv.report(context.applicationContext)
    }

    /** Show it again after the service restarts, if it was left on. */
    fun restore(context: Context) {
        main.post { evaluate(context.applicationContext) }
    }

    /**
     * The assistant has work running: show the mic with a note and Stop even when
     * the person did not turn the floating mic on, as long as Android allows the
     * overlay. When it clears, the mic goes back to what the person chose.
     */
    fun setActive(context: Context, on: Boolean) {
        val app = context.applicationContext
        active = on
        evaluate(app)
        overlay?.working(on)
    }

    /** Remove it. The saved choice is kept unless [setEnabled] changes it. */
    fun hide(context: Context) {
        main.post { overlay?.detach(); overlay = null }
    }

    /**
     * Show or hide it now: on when wanted, permitted and no Pilot surface owns the
     * overlay. Main thread only. Safe to call as often as state changes.
     */
    fun evaluate(context: Context) {
        val app = context.applicationContext
        val show = (wanted(app) || active) &&
            Settings.canDrawOverlays(app) &&
            !PilotOverlay.ownsOverlay()
        if (!show) {
            overlay?.detach()
            overlay = null
            return
        }
        val current = overlay ?: Overlay(app).also { overlay = it }
        current.attach()
    }

    /** Draw one state from Rust on the mic: the level, a short result and Stop. */
    fun render(context: Context, state: JSONObject) {
        val shown = overlay ?: return
        lastInvocation = state.optString("invocation")
        shown.render(
            state.optString("phase"),
            state.optString("text"),
            state.optInt("level", 0),
        )
    }

    private class Overlay(private val context: Context) {
        private val manager = context.getSystemService(Context.WINDOW_SERVICE) as WindowManager
        private val density = context.resources.displayMetrics.density
        private val slop = ViewConfiguration.get(context).scaledTouchSlop
        private val params = WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            PixelFormat.TRANSLUCENT,
        ).apply { gravity = Gravity.TOP or Gravity.LEFT }
        private val root = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        private val note = TextView(context).apply {
            setTextColor(Color.WHITE)
            textSize = 13f
            maxLines = 3
            maxWidth = dp(180)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            background = round(0xE62A2B29.toInt(), 12)
            setPadding(dp(10), dp(6), dp(10), dp(6))
            visibility = View.GONE
        }
        private val meter = ProgressBar(context, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 5
            visibility = View.GONE
        }
        private val stop = TextView(context).apply {
            text = "Stop"
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            minHeight = dp(TOUCH_DP)
            minWidth = dp(TOUCH_DP)
            setPadding(dp(8), 0, dp(8), 0)
            background = round(0xE6B3261E.toInt(), 24)
            contentDescription = "Stop the assistant"
            visibility = View.GONE
            // Works with or without an open surface: Rust stops the model call,
            // the phone tools, the project turn, the recorder and the speech.
            setOnClickListener {
                context.assistantHost().native.event("stop_agent", lastInvocation, "")
            }
        }
        private val close = TextView(context).apply {
            text = "×"
            textSize = 22f
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            minHeight = dp(TOUCH_DP)
            minWidth = dp(TOUCH_DP)
            background = round(0xE62A2B29.toInt(), 24)
            contentDescription = "Remove the floating mic"
            visibility = View.GONE
            setOnClickListener { remove() }
        }
        private val box = FrameLayout(context).apply {
            minimumWidth = dp(TOUCH_DP)
            minimumHeight = dp(TOUCH_DP)
            contentDescription = "Mesa mic. Tap to give a command."
        }
        private var attached = false
        private var expanded = false
        private var downX = 0f
        private var downY = 0f
        private var startX = 0
        private var startY = 0
        private var dragging = false
        private var longPressed = false
        private val longPress = Runnable {
            longPressed = true
            close.visibility = View.VISIBLE
            place()
        }
        private val collapse = Runnable { setExpanded(false) }
        private val config = object : ComponentCallbacks {
            override fun onConfigurationChanged(newConfig: Configuration) {
                main.post { place() }
            }

            override fun onLowMemory() {}
        }

        init {
            val circle = ImageView(context).apply {
                setImageResource(android.R.drawable.ic_btn_speak_now)
                setColorFilter(Color.WHITE)
                background = round(0xFF2A2B29.toInt(), CIRCLE_DP / 2)
                setPadding(dp(8), dp(8), dp(8), dp(8))
            }
            box.addView(
                circle,
                FrameLayout.LayoutParams(dp(CIRCLE_DP), dp(CIRCLE_DP), Gravity.CENTER),
            )
            box.setOnTouchListener { _, event -> touch(event) }
            root.addView(note)
            root.addView(meter, LinearLayout.LayoutParams(dp(48), dp(8)))
            root.addView(stop)
            root.addView(close)
            root.addView(box, LinearLayout.LayoutParams(dp(TOUCH_DP), dp(TOUCH_DP)))
        }

        fun attach() {
            if (attached) {
                place()
                return
            }
            try {
                manager.addView(root, params)
                attached = true
                context.registerComponentCallbacks(config)
                place()
            } catch (err: Exception) {
                Log.w(TAG, "cannot show the floating mic: ${err.javaClass.simpleName}")
            }
        }

        fun detach() {
            main.removeCallbacks(longPress)
            main.removeCallbacks(collapse)
            if (!attached) return
            attached = false
            try {
                context.unregisterComponentCallbacks(config)
                manager.removeViewImmediate(root)
            } catch (err: Exception) {
                Log.w(TAG, "cannot remove the floating mic: ${err.javaClass.simpleName}")
            }
        }

        /** The close action: stop showing it and remember that choice. */
        private fun remove() {
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                .edit().putBoolean(KEY_ENABLED, false).apply()
            context.assistantHost().native.event("floating_off", "", "")
            detach()
            overlay = null
            AssistantEnv.report(context)
        }

        /** The assistant is working (or done): the note and Stop stay while it is. */
        fun working(on: Boolean) {
            if (on) {
                stop.visibility = View.VISIBLE
                showNote("Mesa is working")
                setExpanded(true)
                main.removeCallbacks(collapse)
            } else {
                stop.visibility = View.GONE
                setExpanded(false)
            }
        }

        fun render(phase: String, text: String, level: Int) {
            when (phase) {
                "listening", "speaking", "working", "opening", "heard" -> {
                    meter.progress = level
                    meter.visibility = if (phase == "listening" || phase == "speaking") View.VISIBLE else View.GONE
                    stop.visibility = View.VISIBLE
                    showNote(text)
                    setExpanded(true)
                    main.removeCallbacks(collapse)
                }
                // The answer or question stays long enough to read while the assistant
                // is still listening for a follow-up or working on the next step.
                "answer", "ask", "paused", "choose" -> {
                    meter.visibility = View.GONE
                    stop.visibility = if (active) View.VISIBLE else View.GONE
                    showNote(text)
                    setExpanded(text.isNotEmpty())
                    main.removeCallbacks(collapse)
                    if (text.isNotEmpty() && !active) main.postDelayed(collapse, ANSWER_MS)
                }
                "dispatched", "idle", "error", "blocked" -> {
                    meter.visibility = View.GONE
                    stop.visibility = if (active) View.VISIBLE else View.GONE
                    showNote(text)
                    setExpanded(text.isNotEmpty())
                    main.removeCallbacks(collapse)
                    if (text.isNotEmpty() && !active) main.postDelayed(collapse, RESULT_MS)
                }
                else -> {}
            }
        }

        private fun showNote(text: String) {
            note.text = text
            note.visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
        }

        private fun setExpanded(on: Boolean) {
            expanded = on
            if (!on) {
                note.visibility = View.GONE
                meter.visibility = View.GONE
                stop.visibility = View.GONE
                close.visibility = View.GONE
                longPressed = false
            } else {
                close.visibility = View.VISIBLE
            }
            place()
        }

        private fun touch(event: MotionEvent): Boolean {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX
                    downY = event.rawY
                    startX = params.x
                    startY = params.y
                    dragging = false
                    longPressed = false
                    main.postDelayed(longPress, LONG_PRESS_MS)
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downX
                    val dy = event.rawY - downY
                    if (!dragging && hypot(dx, dy) > slop) {
                        dragging = true
                        main.removeCallbacks(longPress)
                    }
                    if (dragging) {
                        params.x = startX + dx.roundToInt()
                        params.y = startY + dy.roundToInt()
                        update()
                    }
                }
                MotionEvent.ACTION_UP -> {
                    main.removeCallbacks(longPress)
                    if (dragging) {
                        snapAndSave()
                    } else if (!longPressed) {
                        AssistantHostRequests.open(context, startMic = true)
                    }
                }
                MotionEvent.ACTION_CANCEL -> {
                    main.removeCallbacks(longPress)
                    if (dragging) snapAndSave()
                }
            }
            return true
        }

        private fun rtl(): Boolean =
            context.resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL

        private fun screen(): IntArray {
            val metrics = context.resources.displayMetrics
            var left = 0
            var top = 0
            var right = 0
            var bottom = 0
            if (Build.VERSION.SDK_INT >= 30) {
                val insets = manager.currentWindowMetrics.windowInsets.getInsetsIgnoringVisibility(
                    WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout(),
                )
                left = insets.left
                top = insets.top
                right = insets.right
                bottom = insets.bottom
            }
            return intArrayOf(metrics.widthPixels, metrics.heightPixels, left, top, right, bottom)
        }

        private fun size(): IntArray {
            root.measure(
                View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED),
                View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED),
            )
            return intArrayOf(root.measuredWidth, root.measuredHeight)
        }

        /** Put it at its saved edge and height, inside the safe area, growing inward. */
        private fun place() {
            if (!attached) return
            val area = screen()
            val (w, h) = area[0] to area[1]
            val (left, top, right, bottom) = listOf(area[2], area[3], area[4], area[5])
            val (viewW, viewH) = size().let { it[0] to it[1] }
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            val end = prefs.getBoolean(KEY_END, true)
            val onRight = if (rtl()) !end else end
            val margin = dp(MARGIN_DP)
            params.x = if (onRight) w - right - viewW - margin else left + margin
            val wanted = (prefs.getFloat(KEY_Y, 0.4f) * h).roundToInt()
            params.y = wanted.coerceIn(top, maxOf(top, h - bottom - viewH))
            update()
        }

        /** After a drag: snap to the nearer edge and save the edge and height. */
        private fun snapAndSave() {
            val (w, h) = screen().let { it[0] to it[1] }
            val centre = params.x + size()[0] / 2
            val onRight = centre > w / 2
            val end = if (rtl()) !onRight else onRight
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
                .putBoolean(KEY_END, end)
                .putFloat(KEY_Y, (params.y.toFloat() / h).coerceIn(0f, 1f))
                .apply()
            place()
        }

        private fun update() {
            try {
                manager.updateViewLayout(root, params)
            } catch (err: Exception) {
                Log.w(TAG, "cannot move the floating mic: ${err.javaClass.simpleName}")
            }
        }

        private fun dp(value: Int): Int = (value * density).roundToInt()

        private fun round(color: Int, radiusDp: Int): GradientDrawable =
            GradientDrawable().apply {
                setColor(color)
                cornerRadius = radiusDp * density
            }
    }
}
