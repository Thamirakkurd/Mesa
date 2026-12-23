package com.thamir.mesa

import android.content.Context
import android.graphics.PixelFormat
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView

/**
 * Optional floating pilot pill (`TYPE_APPLICATION_OVERLAY`).
 *
 * Pure rendering shim: Rust sends the step text, this object draws a
 * compact draggable dark pill at the top edge with Stop / Mesa targets.
 * The pill only exists while the user opted in (Settings → Shizuku/Pilot)
 * and the overlay permission is granted, and Rust hides it around every
 * screenshot/burst so it never lands in a captured frame.
 */
object PilotOverlay {
    @Volatile
    var enabled: Boolean = false
        private set

    @Volatile
    private var lastStep: String = ""

    /**
     * Whether a pilot session is live. Set by a step update and cleared by
     * [hide], so a capture resume can never resurrect the pill after
     * `pilot_clear`.
     */
    @Volatile
    private var active: Boolean = false

    @Volatile
    private var suppressed: Boolean = false

    /**
     * The assistant dock owns the same screen corner; while it is up the
     * pilot pill stays down so the two never overlap.
     */
    @Volatile
    private var dockSuppressed: Boolean = false

    /** Suppress (or release) the pill because the assistant dock is showing. */
    fun suppressForDock(context: Context, suppressedByDock: Boolean) {
        if (dockSuppressed == suppressedByDock) return
        dockSuppressed = suppressedByDock
        if (suppressedByDock) {
            postToMain { hideOnMain(context) }
        } else if (active) {
            showIfEnabled(context)
        }
    }

    /** Overlapping captures: the pill returns only when the last one ends. */
    private var captureDepth: Int = 0
    private val captureLock = Any()

    private val mainHandler = Handler(Looper.getMainLooper())
    private var windowManager: WindowManager? = null
    private var pill: LinearLayout? = null
    private var label: TextView? = null
    private var params: WindowManager.LayoutParams? = null
    private var attached: Boolean = false

    /**
     * Record the opt-in toggle. Returns whether drawing is currently
     * allowed, so the caller can route the user to the overlay settings
     * screen when permission is missing.
     */
    fun setEnabled(context: Context, on: Boolean): Boolean {
        enabled = on
        if (!on) {
            hide(context)
            return false
        }
        return Settings.canDrawOverlays(context)
    }

    /** Show (or refresh) the pill with the latest Rust step text. */
    fun showIfEnabled(context: Context, step: String? = null) {
        if (step != null) {
            lastStep = step
            active = true
        }
        if (!enabled || !active || suppressed || dockSuppressed || !Settings.canDrawOverlays(context)) {
            return
        }
        postToMain { showOnMain(context) }
    }

    /** Hide the pill and keep it suppressed until [resumeAfterCapture] runs. */
    fun suppressForCapture(context: Context) {
        synchronized(captureLock) {
            captureDepth += 1
            suppressed = true
        }
        // Drop queued show/refresh work, then hide on the main thread (inline
        // when already there). Rust waits out the frame commit before capture.
        mainHandler.removeCallbacksAndMessages(null)
        postToMain { hideOnMain(context) }
    }

    /** Lift capture suppression and restore the pill if still enabled. */
    fun resumeAfterCapture(context: Context) {
        val stillCapturing = synchronized(captureLock) {
            if (captureDepth > 0) captureDepth -= 1
            suppressed = captureDepth > 0
            suppressed
        }
        if (!stillCapturing && active && !dockSuppressed) showIfEnabled(context)
    }

    /** Remove the pill if it is up; safe to call from any thread. */
    fun hide(context: Context) {
        synchronized(captureLock) {
            active = false
            lastStep = ""
            captureDepth = 0
            suppressed = false
        }
        // Pilot cleanup must never hide an active Assistant dock.
        postToMain { hideOnMain(context) }
    }

    private fun postToMain(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            block()
        } else {
            mainHandler.post(block)
        }
    }

    private fun showOnMain(context: Context) {
        if (!enabled || !active || suppressed || dockSuppressed || !Settings.canDrawOverlays(context)) {
            return
        }
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            if (pill == null || !attached) {
                pill = buildPill(context.applicationContext, manager)
            }
            label?.text = lastStep.ifEmpty { "Pilot: Working" }
            val layout = params ?: return
            val view = pill ?: return
            view.visibility = View.VISIBLE
            if (attached) {
                manager.updateViewLayout(view, layout)
            } else {
                manager.addView(view, layout)
                attached = true
            }
        } catch (err: Exception) {
            Log.w(TAG, "cannot show pilot pill: ${err.javaClass.simpleName}")
        }
    }

    private fun hideOnMain(context: Context) {
        try {
            val view = pill ?: return
            // Synchronous: GONE first, and no animation may bring it back.
            view.animate().cancel()
            view.visibility = View.GONE
            if (attached) {
                val manager = windowManager
                    ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                        .also { windowManager = it }
                try {
                    manager.removeViewImmediate(view)
                } catch (_: Exception) {
                    manager.removeView(view)
                }
                attached = false
            }
        } catch (err: Exception) {
            Log.w(TAG, "cannot hide pilot pill: ${err.javaClass.simpleName}")
            attached = false
        }
    }

    /** Built anew each time it appears, in the colours of that moment. */
    private fun buildPill(
        context: Context,
        manager: WindowManager,
    ): LinearLayout {
        val density = context.resources.displayMetrics.density
        val look = MesaLook.palette(context)
        val edge = context.dpi(6f)
        val root = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(context.dpi(16f), edge, edge, edge)
            background = round(look.glass, context.dp(28f)).apply { setStroke(context.dpi(1f), look.line) }
        }
        val text = TextView(context).apply {
            typeface = MesaLook.face(context, 600)
            textSize = 15f
            setTextColor(look.on)
            maxLines = 1
            maxWidth = context.dpi(180f)
            ellipsize = android.text.TextUtils.TruncateAt.END
        }
        label = text
        root.addView(text)
        root.addView(pillButton(context, look, "Mesa", "back_to_mesa"), buttonPlace(context))
        root.addView(pillButton(context, look, "Stop", "stop"), buttonPlace(context))

        val layout = WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL
            y = (44 * density).toInt()
        }
        params = layout
        enableDrag(root, manager, layout)
        return root
    }

    private fun buttonPlace(context: Context) =
        LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, context.dpi(44f))
            .apply { marginStart = context.dpi(6f) }

    private fun pillButton(
        context: Context,
        look: MesaLook.Palette,
        title: String,
        action: String,
    ) = WordButton(context, strong = action == "stop").apply {
        text = title
        corners(context.dp(22f))
        look(look)
        setOnClickListener { MesaNative.nativePilotAction(action) }
    }

    /** Drag by the pill body; button taps keep working (children win). */
    private fun enableDrag(
        root: LinearLayout,
        manager: WindowManager,
        layout: WindowManager.LayoutParams,
    ) {
        var startX = 0f
        var startY = 0f
        var startRawX = 0f
        var startRawY = 0f
        var dragging = false
        root.setOnTouchListener { _, event ->
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    startX = layout.x.toFloat()
                    startY = layout.y.toFloat()
                    startRawX = event.rawX
                    startRawY = event.rawY
                    dragging = false
                    true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - startRawX
                    val dy = event.rawY - startRawY
                    if (!dragging && kotlin.math.abs(dx) + kotlin.math.abs(dy) > 12f) {
                        dragging = true
                    }
                    if (dragging) {
                        layout.x = startX.toInt() + dx.toInt()
                        layout.y = startY.toInt() + dy.toInt()
                        try {
                            if (attached) manager.updateViewLayout(root, layout)
                        } catch (err: Exception) {
                            Log.w(TAG, "pilot pill drag failed: ${err.javaClass.simpleName}")
                        }
                        true
                    } else {
                        false
                    }
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    dragging = false
                    false
                }
                else -> false
            }
        }
    }

    private const val TAG = "MesaPilot"
}
