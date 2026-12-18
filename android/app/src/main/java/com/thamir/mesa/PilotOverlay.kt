package com.thamir.mesa

import android.content.BroadcastReceiver
import android.content.ComponentCallbacks
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.LayerDrawable
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewTreeObserver
import android.view.WindowManager
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import androidx.core.content.ContextCompat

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

    @Volatile
    private var suppressed: Boolean = false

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
            // Pill Off also ends a Pilot Live pill and its outline.
            hideAllLive(context)
            hide(context)
            return false
        }
        return Settings.canDrawOverlays(context)
    }

    /** Show (or refresh) the pill with the latest Rust step text. */
    fun showIfEnabled(context: Context, step: String? = null) {
        if (step != null) {
            lastStep = step
        }
        if (!enabled || suppressed || !Settings.canDrawOverlays(context)) {
            return
        }
        postToMain {
            showOnMain(context)
            FloatingMic.evaluate(context)
        }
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
        postToMain {
            hideOnMain(context)
            FloatingMic.evaluate(context)
        }
    }

    /** Lift capture suppression and restore the pill if still enabled. */
    fun resumeAfterCapture(context: Context) {
        val stillCapturing = synchronized(captureLock) {
            if (captureDepth > 0) captureDepth -= 1
            suppressed = captureDepth > 0
            suppressed
        }
        if (!stillCapturing) showIfEnabled(context)
    }

    /** Remove the pill if it is up; safe to call from any thread. */
    fun hide(context: Context) {
        synchronized(captureLock) {
            captureDepth = 0
            suppressed = false
        }
        postToMain {
            hideOnMain(context)
            FloatingMic.evaluate(context)
        }
    }

    /**
     * Whether any Pilot surface (the pill, a Preview pill or a session pill) holds
     * the overlay now. The floating mic stays hidden while one does. Main thread.
     */
    fun ownsOverlay(): Boolean = attached || liveAttached || sessionAttached

    private fun postToMain(block: () -> Unit) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            block()
        } else {
            mainHandler.post(block)
        }
    }

    private fun showOnMain(context: Context) {
        if (!enabled || suppressed || !Settings.canDrawOverlays(context)) {
            return
        }
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            if (pill == null) {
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

    private fun buildPill(
        context: Context,
        manager: WindowManager,
    ): LinearLayout {
        val density = context.resources.displayMetrics.density
        val padX = (10 * density).toInt()
        val padY = (6 * density).toInt()
        val root = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(padX, padY, padX, padY)
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = 40 * density
                setColor(Color.argb(230, 22, 24, 28))
                setStroke((1 * density).toInt(), Color.argb(120, 255, 255, 255))
            }
        }
        val text = TextView(context).apply {
            textSize = 13f
            setTextColor(Color.WHITE)
            maxLines = 1
            ellipsize = android.text.TextUtils.TruncateAt.END
        }
        label = text
        root.addView(text)
        root.addView(pillButton(context, "Stop", MesaService.ACTION_PILOT_STOP))
        root.addView(pillButton(context, "Mesa", MesaService.ACTION_PILOT_BACK))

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
        enableDrag(root, manager, layout) { attached }
        return root
    }

    private fun pillButton(context: Context, title: String, action: String): TextView {
        val density = context.resources.displayMetrics.density
        return TextView(context).apply {
            text = title
            textSize = 13f
            setTextColor(Color.WHITE)
            setPadding(
                (10 * density).toInt(),
                (4 * density).toInt(),
                (10 * density).toInt(),
                (4 * density).toInt(),
            )
            setOnClickListener {
                try {
                    // Each action is named explicitly: Stop and Back never share
                    // a fall-through.
                    when (action) {
                        MesaService.ACTION_PILOT_STOP -> MesaNative.nativePilotAction("stop")
                        MesaService.ACTION_PILOT_BACK ->
                            MesaNative.nativePilotAction("back_to_mesa")
                        else -> Log.w(TAG, "unknown pilot pill action")
                    }
                } catch (err: Exception) {
                    Log.w(TAG, "pilot pill action failed: ${err.javaClass.simpleName}")
                }
            }
        }
    }

    /**
     * Report where the session pill sits, as `left,top,right,bottom` in screen
     * pixels. Rust keeps the pill off the next tap; nothing else is sent.
     */
    private fun reportSessionPill(view: View) {
        val run = sessionRunId
        if (run.isEmpty() || !view.isAttachedToWindow) return
        val where = IntArray(2)
        view.getLocationOnScreen(where)
        val left = where[0]
        val top = where[1]
        sendLive("session_pill_rect:$run:$left,$top,${left + view.width},${top + view.height}")
    }

    /** Drag by the pill body; button taps keep working (children win). */
    private fun enableDrag(
        root: LinearLayout,
        manager: WindowManager,
        layout: WindowManager.LayoutParams,
        onMoved: () -> Unit = {},
        isAttached: () -> Boolean,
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
                            if (isAttached()) manager.updateViewLayout(root, layout)
                        } catch (err: Exception) {
                            Log.w(TAG, "pilot pill drag failed: ${err.javaClass.simpleName}")
                        }
                        true
                    } else {
                        false
                    }
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    val moved = dragging
                    dragging = false
                    if (moved) onMoved()
                    false
                }
                else -> false
            }
        }
    }

    // ---- Pilot Live (Preview) ---------------------------------------------
    //
    // A second pill (Point here / Stop) and one outline. Rust owns the run:
    // every request names its run id, and a request for any other run is
    // refused here. This shim only draws, forwards presses and reports what
    // it drew, and it never reads the screen.

    /** The run that owns the live pill and outline; empty when none is up. */
    @Volatile
    private var liveRunId: String = ""

    /** The run whose pill was first shown: its `live_shown` is sent once, ever. */
    private var liveAcknowledgedRun: String = ""

    private var livePill: LinearLayout? = null
    private var liveLabel: TextView? = null
    private var livePoint: TextView? = null
    private var liveParams: WindowManager.LayoutParams? = null
    private var liveAttached: Boolean = false
    private var outlineView: View? = null
    private var outlineParams: WindowManager.LayoutParams? = null
    private var outlineAttached: Boolean = false
    private var liveOrientation: Int = Configuration.ORIENTATION_UNDEFINED
    private var liveWatching: Boolean = false

    /** Payload is `runId` newline `message`. */
    fun showLive(context: Context, payload: String) {
        val runId = payload.substringBefore('\n')
        val message = payload.substringAfter('\n', "")
        if (!isRunId(runId)) return
        val app = context.applicationContext
        postToMain {
            showLiveOnMain(app, runId, message)
            FloatingMic.evaluate(app)
        }
    }

    /** Hide the live pill and outline, but only for `runId`. */
    fun hideLive(context: Context, runId: String) {
        val app = context.applicationContext
        postToMain {
            hideLiveOnMain(app, runId)
            FloatingMic.evaluate(app)
        }
    }

    /** Hide whichever run is up, on teardown. */
    fun hideAllLive(context: Context) {
        val app = context.applicationContext
        postToMain {
            if (liveRunId.isNotEmpty()) hideLiveOnMain(app, liveRunId)
            FloatingMic.evaluate(app)
        }
    }

    /** Payload is `runId` newline `left top right bottom` in device pixels. */
    fun drawLiveOutline(context: Context, payload: String) {
        val runId = payload.substringBefore('\n')
        val rect = payload.substringAfter('\n', "").split(' ').mapNotNull { it.toIntOrNull() }
        if (!isRunId(runId) || rect.size != 4) return
        val app = context.applicationContext
        postToMain { drawOutlineOnMain(app, runId, rect) }
    }

    /**
     * A touch-through outline owned by the assistant, drawn for about a second
     * and then cleared. It reuses the session outline's ring and layout but has
     * its own view: it never touches the session pill or its outline.
     */
    fun drawAssistantOutline(context: Context, payload: String) {
        val runId = payload.substringBefore('\n')
        val rect = payload.substringAfter('\n', "").split(' ').mapNotNull { it.toIntOrNull() }
        if (!isRunId(runId) || rect.size != 4) return
        val app = context.applicationContext
        postToMain { drawAssistantOutlineOnMain(app, runId, rect) }
    }

    fun clearAssistantOutline(context: Context, runId: String) {
        val app = context.applicationContext
        postToMain { clearAssistantOutlineOnMain(app, runId) }
    }

    private fun drawAssistantOutlineOnMain(context: Context, runId: String, rect: List<Int>) {
        // A newer run owns the outline; an old one may not paint over it.
        if (assistantOutlineRun.isNotEmpty() && runId != assistantOutlineRun) return
        val (left, top, right, bottom) = rect
        if (right <= left || bottom <= top) return
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            val density = context.resources.displayMetrics.density
            val view = assistantOutline ?: View(context).also { assistantOutline = it }
            view.background = outlineRing(density)
            val layout = assistantOutlineParams
                ?: outlineLayout().also { assistantOutlineParams = it }
            layout.width = right - left
            layout.height = bottom - top
            layout.gravity = Gravity.TOP or Gravity.START
            layout.x = left
            layout.y = top
            if (assistantOutlineAttached) {
                manager.updateViewLayout(view, layout)
            } else {
                manager.addView(view, layout)
                assistantOutlineAttached = true
            }
            assistantOutlineRun = runId
        } catch (err: Exception) {
            Log.w(TAG, "cannot draw assistant outline: ${err.javaClass.simpleName}")
        }
    }

    private fun clearAssistantOutlineOnMain(context: Context, runId: String) {
        if (runId.isNotEmpty() && runId != assistantOutlineRun) return
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            if (assistantOutlineAttached) assistantOutline?.let { removeFrom(manager, it) }
        } catch (err: Exception) {
            Log.w(TAG, "cannot clear assistant outline: ${err.javaClass.simpleName}")
        }
        assistantOutlineAttached = false
        assistantOutlineRun = ""
    }

    private fun showLiveOnMain(context: Context, runId: String, message: String) {
        try {
            if (!Settings.canDrawOverlays(context)) {
                sendLive("live_failed:$runId")
                return
            }
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            if (liveRunId.isNotEmpty() && liveRunId != runId) {
                // A newer run replaces the older pill; nothing of the old run stays.
                hideLiveOnMain(context, liveRunId)
            }
            liveRunId = runId
            val pill = livePill ?: buildLivePill(context, manager).also { livePill = it }
            // Text changes (the Reading hint) only update the label. Only the first
            // show of a run is acknowledged and arms Point here; nothing re-arms it.
            liveLabel?.text = message
            val layout = liveParams ?: return
            if (liveAttached) {
                manager.updateViewLayout(pill, layout)
            } else {
                manager.addView(pill, layout)
                liveAttached = true
            }
            pill.visibility = View.VISIBLE
            watchLive(context)
            if (liveAcknowledgedRun != runId) {
                liveAcknowledgedRun = runId
                livePoint?.isEnabled = true
                livePoint?.alpha = 1f
                // Rust waits for this acknowledgement before it accepts Point here.
                sendLive("live_shown:$runId")
            }
        } catch (err: Exception) {
            Log.w(TAG, "cannot show live pill: ${err.javaClass.simpleName}")
            liveRunId = ""
            sendLive("live_failed:$runId")
        }
    }

    private fun hideLiveOnMain(context: Context, runId: String) {
        if (runId != liveRunId) return
        liveRunId = ""
        liveAcknowledgedRun = ""
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            livePill?.let { pill ->
                // Synchronous: GONE first, and no animation may bring it back.
                pill.animate().cancel()
                pill.visibility = View.GONE
                if (liveAttached) removeFrom(manager, pill)
            }
            if (outlineAttached) outlineView?.let { removeFrom(manager, it) }
        } catch (err: Exception) {
            Log.w(TAG, "cannot hide live pill: ${err.javaClass.simpleName}")
        }
        liveAttached = false
        outlineAttached = false
        unwatchLive(context)
    }

    private fun drawOutlineOnMain(context: Context, runId: String, rect: List<Int>) {
        // Render-time check: only the run that owns the pill may paint.
        if (runId != liveRunId) return
        val (left, top, right, bottom) = rect
        if (right <= left || bottom <= top) {
            sendLive("live_draw_failed:$runId")
            return
        }
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            val density = context.resources.displayMetrics.density
            val view = outlineView ?: View(context).also { outlineView = it }
            view.background = outlineRing(density)
            val layout = outlineParams ?: outlineLayout().also { outlineParams = it }
            layout.width = right - left
            layout.height = bottom - top
            layout.gravity = Gravity.TOP or Gravity.START
            layout.x = left
            layout.y = top
            if (outlineAttached) {
                manager.updateViewLayout(view, layout)
            } else {
                manager.addView(view, layout)
                outlineAttached = true
            }
            // Acknowledged on the first draw pass, not when the view was added.
            awaitFirstDraw(view, runId)
        } catch (err: Exception) {
            Log.w(TAG, "cannot draw outline: ${err.javaClass.simpleName}")
            sendLive("live_draw_failed:$runId")
        }
    }

    /**
     * Send `live_drawn` once, after the outline's first draw. A view that never
     * draws never acknowledges, and Rust then reports the outline as unavailable.
     */
    private fun awaitFirstDraw(view: View, runId: String) {
        view.viewTreeObserver.addOnPreDrawListener(object : ViewTreeObserver.OnPreDrawListener {
            private var done = false

            override fun onPreDraw(): Boolean {
                if (!done) {
                    done = true
                    view.viewTreeObserver.removeOnPreDrawListener(this)
                    // Posted, so the acknowledgement follows the frame being drawn.
                    view.post {
                        if (runId == liveRunId && outlineAttached) sendLive("live_drawn:$runId")
                    }
                }
                return true
            }
        })
    }

    /** Non-focusable, non-touchable, absolute screen coordinates, opacity <= 0.8. */
    private fun outlineLayout(): WindowManager.LayoutParams =
        WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
            PixelFormat.TRANSLUCENT,
        ).apply { alpha = 0.8f }

    /** A yellow ring with a dark inner edge, readable on light and dark content. */
    private fun outlineRing(density: Float): Drawable {
        val outer = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = 8 * density
            setColor(Color.TRANSPARENT)
            setStroke((4 * density).toInt(), Color.rgb(255, 214, 10))
        }
        val inner = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = 6 * density
            setColor(Color.TRANSPARENT)
            setStroke((1 * density).toInt().coerceAtLeast(1), Color.BLACK)
        }
        return LayerDrawable(arrayOf<Drawable>(outer, inner))
    }

    private fun buildLivePill(context: Context, manager: WindowManager): LinearLayout {
        val density = context.resources.displayMetrics.density
        val padX = (10 * density).toInt()
        val padY = (6 * density).toInt()
        val root = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(padX, padY, padX, padY)
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = 40 * density
                setColor(Color.argb(230, 22, 24, 28))
                setStroke((1 * density).toInt(), Color.argb(120, 255, 255, 255))
            }
        }
        val text = TextView(context).apply {
            textSize = 13f
            setTextColor(Color.WHITE)
            maxLines = 2
            ellipsize = android.text.TextUtils.TruncateAt.END
            // Half the screen at most, so both buttons stay reachable at narrow widths.
            maxWidth = (context.resources.displayMetrics.widthPixels * 0.5f).toInt()
        }
        liveLabel = text
        root.addView(text)
        val point = liveButton(context, "Point here") { pressLivePoint() }
        livePoint = point
        root.addView(point)
        root.addView(liveButton(context, "Stop") { stopLivePill() })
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
        liveParams = layout
        enableDrag(root, manager, layout) { liveAttached }
        return root
    }

    private fun liveButton(context: Context, title: String, onTap: () -> Unit): TextView {
        val density = context.resources.displayMetrics.density
        return TextView(context).apply {
            text = title
            textSize = 13f
            setTextColor(Color.WHITE)
            setPadding(
                (10 * density).toInt(),
                (4 * density).toInt(),
                (10 * density).toInt(),
                (4 * density).toInt(),
            )
            setOnClickListener {
                try {
                    onTap()
                } catch (err: Exception) {
                    Log.w(TAG, "pilot live button failed: ${err.javaClass.simpleName}")
                }
            }
        }
    }

    /** Point here carries the run it was pressed for; Rust rejects a stale one. */
    private fun pressLivePoint() {
        val runId = liveRunId
        if (runId.isEmpty()) return
        // One press per run: the button stays disabled until a new run arms it.
        livePoint?.isEnabled = false
        livePoint?.alpha = 0.4f
        sendLive("live_point:$runId")
    }

    /** The pill's Stop ends only the run it shows, and hides that run at once. */
    private fun stopLivePill() {
        val runId = liveRunId
        if (runId.isEmpty()) return
        livePill?.context?.applicationContext?.let { hideLiveOnMain(it, runId) }
        sendLive("live_cancel:$runId")
    }

    private val liveScreenOff = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF) cancelLive()
        }
    }

    private val liveConfig = object : ComponentCallbacks {
        override fun onConfigurationChanged(newConfig: Configuration) {
            if (liveRunId.isNotEmpty() && newConfig.orientation != liveOrientation) {
                cancelLive()
            }
        }

        override fun onLowMemory() {}
    }

    /** Lock and rotation end the run: Rust is told, and the marker goes with it. */
    private fun watchLive(context: Context) {
        if (liveWatching) return
        liveWatching = true
        liveOrientation = context.resources.configuration.orientation
        ContextCompat.registerReceiver(
            context,
            liveScreenOff,
            IntentFilter(Intent.ACTION_SCREEN_OFF),
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        context.registerComponentCallbacks(liveConfig)
    }

    private fun unwatchLive(context: Context) {
        if (!liveWatching) return
        liveWatching = false
        try {
            context.unregisterReceiver(liveScreenOff)
        } catch (_: IllegalArgumentException) {
            // Already unregistered.
        }
        try {
            context.unregisterComponentCallbacks(liveConfig)
        } catch (_: IllegalArgumentException) {
            // Already unregistered.
        }
    }

    private fun cancelLive() {
        stopLivePill()
    }

    private fun removeFrom(manager: WindowManager, view: View) {
        try {
            manager.removeViewImmediate(view)
        } catch (err: Exception) {
            Log.w(TAG, "cannot remove live view: ${err.javaClass.simpleName}")
        }
    }

    /** Callbacks to Rust carry names and run ids only, never labels or screen text. */
    private fun sendLive(action: String) {
        try {
            MesaNative.nativePilotAction(action)
        } catch (err: Exception) {
            Log.w(TAG, "pilot live callback failed: ${err.javaClass.simpleName}")
        }
    }

    // Pilot Live session (Mesa 15.1). Rust owns the run, its steps and its
    // presses; this draws the pill, the outline and the buttons only, and sends
    // each press back as `session_<verb>:<run>:<press>`, where `<press>` is the
    // payload's `press` line. `stop` and `pill_failed` need no press id. The
    // buttons sit in a strip that
    // scrolls sideways, so Pause and Stop stay reachable on a narrow screen.
    private var sessionRunId: String = ""
    private var sessionPill: LinearLayout? = null
    private var sessionTitle: TextView? = null
    private var sessionSteps: LinearLayout? = null
    private var sessionActions: LinearLayout? = null
    private var sessionPinned: LinearLayout? = null
    private var sessionStepsScroll: ScrollView? = null
    private var sessionDetail: TextView? = null
    private var sessionDetailScroll: ScrollView? = null
    // The detail lines from the last full payload, and the text-only notes (the
    // capture line and Heard) that Rust sends between payloads.
    private var sessionDetailBase: List<String> = emptyList()
    private var sessionNoteLines: List<String> = emptyList()
    private var sessionParams: WindowManager.LayoutParams? = null
    private var sessionAttached: Boolean = false
    private var sessionOutline: View? = null
    private var sessionOutlineParams: WindowManager.LayoutParams? = null
    private var sessionOutlineAttached: Boolean = false
    // The assistant's own flashed outline, separate from the session pill.
    private var assistantOutline: View? = null
    private var assistantOutlineParams: WindowManager.LayoutParams? = null
    private var assistantOutlineAttached: Boolean = false
    private var assistantOutlineRun: String = ""

    /**
     * Payload: run id, phase, message, then `app`, `route`, `consent` and `check`
     * detail lines, `action<TAB>verb<TAB>label` lines and `step<TAB>text` lines
     * (see `pill_payload` in `session_run.rs`). Every value is plain text: it is
     * never parsed as a button, a heading or markup.
     */
    fun showSession(context: Context, payload: String) {
        val lines = payload.split('\n')
        val runId = lines.firstOrNull().orEmpty()
        if (!isRunId(runId)) return
        val app = context.applicationContext
        postToMain {
            showSessionOnMain(app, runId, lines)
            FloatingMic.evaluate(app)
        }
    }

    /**
     * Payload: run id, then `capture<TAB>text` and `heard<TAB>text` lines. Text
     * only: it updates the detail lines and never the buttons, a press id or the
     * idle timer, so a throttled update cannot reopen a press.
     */
    fun updateSessionNote(payload: String) {
        val lines = payload.split('\n')
        val runId = lines.firstOrNull().orEmpty()
        if (!isRunId(runId)) return
        postToMain { updateSessionNoteOnMain(runId, lines) }
    }

    private fun updateSessionNoteOnMain(runId: String, lines: List<String>) {
        if (runId != sessionRunId || sessionPill == null) return
        val note = mutableListOf<String>()
        for (line in lines.drop(1)) {
            when {
                line.startsWith("capture\t") -> {
                    val text = line.substringAfter('\t')
                    if (text.isNotEmpty()) note.add(text)
                }
                line.startsWith("heard\t") -> note.add("Heard: " + line.substringAfter('\t'))
            }
        }
        sessionNoteLines = note
        showSessionDetail(sessionDetailBase + sessionNoteLines)
    }

    /** Hide the session pill and its outline, but only for `runId`. */
    fun hideSession(context: Context, runId: String) {
        val app = context.applicationContext
        postToMain {
            hideSessionOnMain(app, runId)
            FloatingMic.evaluate(app)
        }
    }

    /** Payload is `runId` newline `left top right bottom` in device pixels. */
    fun drawSessionOutline(context: Context, payload: String) {
        // Lines: run id, `left top right bottom`, then the draw request number.
        val lines = payload.split('\n')
        val runId = lines.getOrElse(0) { "" }
        val rect = lines.getOrElse(1) { "" }.split(' ').mapNotNull { it.toIntOrNull() }
        val request = lines.getOrElse(2) { "" }
        if (!isRunId(runId) || rect.size != 4 || request.isEmpty()) return
        val app = context.applicationContext
        postToMain { drawSessionOutlineOnMain(app, runId, rect, request) }
    }

    /** Payload is the run id. Removes the outline for that run only. */
    fun clearSessionOutline(context: Context, runId: String) {
        val app = context.applicationContext
        postToMain { clearSessionOutlineOnMain(app, runId) }
    }

    private fun showSessionOnMain(context: Context, runId: String, lines: List<String>) {
        try {
            if (!Settings.canDrawOverlays(context)) {
                sendLive("session_pill_failed:$runId")
                return
            }
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            if (sessionRunId.isNotEmpty() && sessionRunId != runId) {
                hideSessionOnMain(context, sessionRunId)
            }
            // Notes belong to one run: a different run starts with none.
            if (sessionRunId != runId) sessionNoteLines = emptyList()
            sessionRunId = runId
            val pill = sessionPill ?: buildSessionPill(context, manager).also { sessionPill = it }
            val layout = sessionParams ?: return
            val steps = sessionSteps ?: return
            val actions = sessionActions ?: return
            sessionTitle?.text = lines.getOrElse(2) { "" }
            val details = mutableListOf<String>()
            val pinned = sessionPinned ?: return
            val stepsScroll = sessionStepsScroll ?: return
            steps.removeAllViews()
            actions.removeAllViews()
            pinned.removeAllViews()
            // The single-use id of these buttons. Rust drops any press without
            // it (or with a used or older one); Stop reaches the run without it.
            val pressSuffix = lines.drop(3)
                .firstOrNull { it.startsWith("press\t") }
                ?.substringAfter('\t')
                ?.takeIf { it.isNotEmpty() }
                ?.let { ":$it" }
                .orEmpty()
            for (line in lines.drop(3)) {
                when {
                    line.startsWith("app\t") -> details.add("App: " + line.substringAfter('\t'))
                    line.startsWith("route\t") -> details.add("Route: " + line.substringAfter('\t'))
                    line.startsWith("consent\t") -> details.add(line.substringAfter('\t'))
                    line.startsWith("check\t") -> details.add("Check: " + line.substringAfter('\t'))
                    line.startsWith("mode\t") -> details.add("Mode: " + line.substringAfter('\t'))
                    line.startsWith("action\t") -> {
                        val parts = line.split('\t')
                        if (parts.size >= 3) {
                            val verb = parts[1]
                            val row = if (verb == "stop") pinned else actions
                            row.addView(liveButton(context, parts[2]) {
                                sendLive("session_$verb:$runId$pressSuffix")
                            })
                        }
                    }
                    line.startsWith("step\t") -> {
                        steps.addView(sessionStepText(context, line.substringAfter('\t')))
                    }
                }
            }
            stepsScroll.visibility = if (steps.childCount == 0) View.GONE else View.VISIBLE
            sessionDetailBase = details
            showSessionDetail(details + sessionNoteLines)
            pill.visibility = View.VISIBLE
            if (sessionAttached) {
                manager.updateViewLayout(pill, layout)
            } else {
                manager.addView(pill, layout)
                sessionAttached = true
            }
            // After the layout pass, so the reported rectangle is the real one.
            pill.post { reportSessionPill(pill) }
        } catch (err: Exception) {
            Log.w(TAG, "cannot show session pill: ${err.javaClass.simpleName}")
            sendLive("session_pill_failed:$runId")
        }
    }

    private fun buildSessionPill(context: Context, manager: WindowManager): LinearLayout {
        val density = context.resources.displayMetrics.density
        val pad = (10 * density).toInt()
        val screenWidth = context.resources.displayMetrics.widthPixels
        val root = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(pad, (6 * density).toInt(), pad, (6 * density).toInt())
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = 16 * density
                setColor(Color.argb(235, 22, 24, 28))
                setStroke((1 * density).toInt(), Color.argb(120, 255, 255, 255))
            }
        }
        // A short bar at the top: the place to drag the pill by.
        val handle = View(context).apply {
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = 2 * density
                setColor(Color.argb(140, 255, 255, 255))
            }
        }
        val title = TextView(context).apply {
            textSize = 13f
            setTextColor(Color.WHITE)
            maxLines = 3
            ellipsize = android.text.TextUtils.TruncateAt.END
            maxWidth = (screenWidth * 0.9f).toInt()
        }
        // Consent, route, app and check text: scrollable, so long text is never cut off.
        val detail = TextView(context).apply {
            textSize = 12f
            setTextColor(Color.argb(230, 255, 255, 255))
            textDirection = View.TEXT_DIRECTION_LOCALE
            textAlignment = View.TEXT_ALIGNMENT_VIEW_START
            maxWidth = (screenWidth * 0.9f).toInt()
        }
        // The detail area is as tall as its text, up to 150 dp, then it scrolls.
        val detailScroll = CappedScrollView(context, (150 * density).toInt()).apply {
            isVerticalScrollBarEnabled = true
            visibility = View.GONE
            addView(detail)
        }
        val steps = LinearLayout(context).apply { orientation = LinearLayout.VERTICAL }
        // The reviewed steps are as tall as they are, up to 120 dp, then they scroll.
        val stepsScroll = CappedScrollView(context, (120 * density).toInt()).apply {
            visibility = View.GONE
            addView(steps)
        }
        val actions = LinearLayout(context).apply { orientation = LinearLayout.HORIZONTAL }
        val strip = HorizontalScrollView(context).apply {
            isHorizontalScrollBarEnabled = false
            addView(actions)
        }
        // Stop sits outside the scrolling strip, so it is always on screen.
        val pinned = LinearLayout(context).apply { orientation = LinearLayout.HORIZONTAL }
        root.addView(handle, LinearLayout.LayoutParams(
            (40 * density).toInt(),
            (4 * density).toInt(),
        ).apply {
            gravity = Gravity.CENTER_HORIZONTAL
            bottomMargin = (4 * density).toInt()
        })
        root.addView(title)
        root.addView(detailScroll, LinearLayout.LayoutParams(
            LinearLayout.LayoutParams.WRAP_CONTENT,
            LinearLayout.LayoutParams.WRAP_CONTENT,
        ))
        root.addView(stepsScroll)
        root.addView(strip)
        root.addView(pinned)
        sessionTitle = title
        sessionDetail = detail
        sessionDetailScroll = detailScroll
        sessionSteps = steps
        sessionStepsScroll = stepsScroll
        sessionActions = actions
        sessionPinned = pinned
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
        sessionParams = layout
        enableDrag(root, manager, layout, onMoved = { reportSessionPill(root) }) { sessionAttached }
        return root
    }

    /** Show the detail lines in their scroll area, or hide the area when there are none. */
    private fun showSessionDetail(details: List<String>) {
        val scroll = sessionDetailScroll ?: return
        val text = sessionDetail ?: return
        text.text = details.joinToString("\n")
        scroll.visibility = if (details.isEmpty()) View.GONE else View.VISIBLE
        scroll.scrollTo(0, 0)
    }

    private fun sessionStepText(context: Context, text: String): TextView =
        TextView(context).apply {
            this.text = text
            textSize = 12f
            setTextColor(Color.argb(220, 255, 255, 255))
            maxLines = 1
            ellipsize = android.text.TextUtils.TruncateAt.END
        }

    private fun hideSessionOnMain(context: Context, runId: String) {
        if (runId != sessionRunId) return
        sessionRunId = ""
        sessionNoteLines = emptyList()
        sessionDetailBase = emptyList()
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            sessionPill?.let { pill ->
                // Synchronous: GONE first, and no animation may bring it back.
                pill.animate().cancel()
                pill.visibility = View.GONE
                if (sessionAttached) removeFrom(manager, pill)
            }
            if (sessionOutlineAttached) sessionOutline?.let { removeFrom(manager, it) }
        } catch (err: Exception) {
            Log.w(TAG, "cannot hide session pill: ${err.javaClass.simpleName}")
        }
        sessionAttached = false
        sessionOutlineAttached = false
    }

    private fun drawSessionOutlineOnMain(
        context: Context,
        runId: String,
        rect: List<Int>,
        request: String,
    ) {
        if (runId != sessionRunId) return
        val (left, top, right, bottom) = rect
        if (right <= left || bottom <= top) return
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            val density = context.resources.displayMetrics.density
            val view = sessionOutline ?: View(context).also { sessionOutline = it }
            view.background = outlineRing(density)
            val layout = sessionOutlineParams ?: outlineLayout().also { sessionOutlineParams = it }
            layout.width = right - left
            layout.height = bottom - top
            layout.gravity = Gravity.TOP or Gravity.START
            layout.x = left
            layout.y = top
            if (sessionOutlineAttached) {
                manager.updateViewLayout(view, layout)
            } else {
                manager.addView(view, layout)
                sessionOutlineAttached = true
            }
            // The confirmation echoes the request number and the rectangle.
            awaitSessionDraw(view, runId, "$request ${rect.joinToString(" ")}")
        } catch (err: Exception) {
            Log.w(TAG, "cannot draw session outline: ${err.javaClass.simpleName}")
        }
    }

    /**
     * Send `session_drawn:<run>:<rect>` once, after this outline's first draw.
     * Rust taps only after it hears the same rectangle back, within its bound.
     * A view that never draws never confirms, so nothing is tapped.
     */
    private fun awaitSessionDraw(view: View, runId: String, signature: String) {
        view.viewTreeObserver.addOnPreDrawListener(object : ViewTreeObserver.OnPreDrawListener {
            private var done = false

            override fun onPreDraw(): Boolean {
                if (!done) {
                    done = true
                    view.viewTreeObserver.removeOnPreDrawListener(this)
                    // Posted, so the confirmation follows the frame being drawn.
                    view.post {
                        if (runId == sessionRunId && sessionOutlineAttached) {
                            sendLive("session_drawn:$runId:$signature")
                        }
                    }
                }
                return true
            }
        })
    }

    private fun clearSessionOutlineOnMain(context: Context, runId: String) {
        if (runId != sessionRunId || !sessionOutlineAttached) return
        try {
            val manager = windowManager
                ?: (context.getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                    .also { windowManager = it }
            sessionOutline?.let { removeFrom(manager, it) }
        } catch (err: Exception) {
            Log.w(TAG, "cannot clear session outline: ${err.javaClass.simpleName}")
        }
        sessionOutlineAttached = false
    }

    private fun isRunId(id: String): Boolean =
        id.length in 16..64 && id.all { it in '0'..'9' || it in 'a'..'f' }

    private const val TAG = "MesaPilot"
}

/**
 * A [ScrollView] whose height is its content's height, up to [maxHeightPx]. Short
 * detail takes only the room it needs; long detail scrolls inside the cap.
 */
private class CappedScrollView(context: Context, private val maxHeightPx: Int) :
    ScrollView(context) {
    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val capped = View.MeasureSpec.makeMeasureSpec(maxHeightPx, View.MeasureSpec.AT_MOST)
        super.onMeasure(widthMeasureSpec, capped)
    }
}
