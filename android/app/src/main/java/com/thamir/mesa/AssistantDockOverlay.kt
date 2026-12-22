package com.thamir.mesa

import android.content.Context
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.RadialGradient
import android.graphics.RectF
import android.graphics.Shader
import android.graphics.Typeface
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.TextPaint
import android.text.TextUtils
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.WindowManager
import kotlin.math.abs
import kotlin.math.sin

/**
 * Single draggable floating assistant icon (orb) that grows and glows in real
 * time when hearing the user's voice.
 *
 * Thin UI only: every gesture forwards into Rust, and every decision (mic
 * toggle, stop, risky-action approval/denial, timeout) lives there. A compact
 * confirmation card unfolds below the orb ONLY when a risky action needs a
 * yes/no decision.
 */
class AssistantDockOverlay private constructor(private val ctx: Context) {
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var view: OrbView? = null
    private var sheetOpen = false
    @Volatile private var mesaInFront = false
    private var params: WindowManager.LayoutParams? = null
    @Volatile private var showing = false
    @Volatile private var active = false
    @Volatile private var status: String = ""
    @Volatile private var mode: String = "Guide"
    @Volatile private var confirm: ConfirmCard? = null
    @Volatile private var micOn = false
    @Volatile private var audioLevel = 0f

    private data class ConfirmCard(
        val confirmId: String,
        val countdown: Int,
        val summary: String,
        val reason: String,
        val shownAt: Long,
    )

    fun isActive(): Boolean = active

    private fun dp(value: Float): Int = (value * ctx.resources.displayMetrics.density).toInt()

    private fun orbCanvasSizePx(): Int = dp(96f)

    private fun dockWidthPx(): Int {
        return if (confirm == null) {
            orbCanvasSizePx()
        } else {
            val dm = ctx.resources.displayMetrics
            dp(328f).coerceAtMost(dm.widthPixels - dp(16f))
        }
    }

    private fun dockHeightPx(): Int {
        return if (confirm == null) {
            orbCanvasSizePx()
        } else {
            orbCanvasSizePx() + dp(154f)
        }
    }

    /** Show the floating orb (idempotent). */
    fun show() {
        main.post {
            if (showing) return@post
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager ?: return@post
            val orb = OrbView(ctx)
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
            } else {
                @Suppress("DEPRECATION")
                WindowManager.LayoutParams.TYPE_PHONE
            }
            val dm = ctx.resources.displayMetrics
            val layout = WindowManager.LayoutParams(
                dockWidthPx(),
                dockHeightPx(),
                type,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE,
                PixelFormat.TRANSLUCENT,
            )
            layout.gravity = Gravity.TOP or Gravity.LEFT
            // Dock below the sheet header so it never covers the top-right close button.
            layout.x = (dm.widthPixels - dockWidthPx() - dp(8f)).coerceAtLeast(0)
            layout.y = dp(164f)
            clampToScreen(layout)
            try {
                wm.addView(orb, layout)
            } catch (err: Exception) {
                Log.w(TAG, "orb refused: ${err.javaClass.simpleName}")
                return@post
            }
            view = orb
            params = layout
            showing = true
            stepAside()
            orb.describeState()
            PilotOverlay.suppressForDock(ctx, true)
        }
    }

    /** The assistant sheet has the same buttons, and the orb would lie on top of them. */
    fun setSheetOpen(open: Boolean) {
        main.post {
            sheetOpen = open
            stepAside()
        }
    }

    /** Whether Mesa itself is on the screen, rather than another app. */
    fun setMesaInFront(inFront: Boolean) {
        main.post {
            mesaInFront = inFront
            stepAside()
        }
    }

    private fun stepAside() {
        view?.visibility = if (sheetOpen && mesaInFront) View.GONE else View.VISIBLE
        reportBounds()
    }

    /** Move to the other side: Mesa is about to touch what lies under the orb. */
    fun moveAside() {
        main.post {
            val orb = view ?: return@post
            val layout = params ?: return@post
            val screen = ctx.resources.displayMetrics.widthPixels
            val onTheRight = layout.x + layout.width / 2 > screen / 2
            layout.x = if (onTheRight) dp(8f) else screen - layout.width - dp(8f)
            clampToScreen(layout)
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            try {
                wm?.updateViewLayout(orb, layout)
            } catch (_: IllegalArgumentException) {
            }
            reportBounds()
        }
    }

    /** Tell Rust where the orb takes touches, once it is really there. */
    private fun reportBounds() {
        val orb = view
        if (orb == null || orb.visibility != View.VISIBLE) {
            action("dock_bounds\t")
            return
        }
        orb.postOnAnimation {
            orb.post {
                val at = IntArray(2)
                orb.getLocationOnScreen(at)
                val (left, top) = at
                if (orb === view && orb.visibility == View.VISIBLE) {
                    action("dock_bounds\t$left\t$top\t${left + orb.width}\t${top + orb.height}")
                }
            }
        }
    }

    fun isMesaInFront(): Boolean = mesaInFront

    /** Hide the floating orb and clear any confirmation card. */
    fun hide() {
        main.post {
            active = false
            confirm = null
            micOn = false
            audioLevel = 0f
            val orb = view ?: return@post
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            try {
                wm?.removeView(orb)
            } catch (err: Exception) {
                Log.w(TAG, "orb already gone: ${err.javaClass.simpleName}")
            }
            view = null
            params = null
            showing = false
            reportBounds()
            PilotOverlay.suppressForDock(ctx, false)
        }
    }

    /** Update orb state strictly from the authoritative `running` flag. */
    fun updateStatus(label: String, modeLabel: String, running: Boolean) {
        status = label
        mode = modeLabel
        active = running
        if (!running) {
            hide()
        } else {
            show()
        }
        main.post { view?.describeState() }
    }

    /** Mirror live microphone state (true only while capturing). */
    fun setMic(on: Boolean) {
        micOn = on
        if (!on) audioLevel = 0f
        main.post { view?.describeState() }
    }

    /** Update normalized voice input amplitude (`0f..1f`) for grow & glow. */
    fun setAudioLevel(level: Float) {
        audioLevel = level.coerceIn(0f, 1f)
    }

    /** Show (or clear) the risky-action confirmation card below the orb. */
    fun applyConfirm(payload: String) {
        if (payload.isBlank()) {
            main.post {
                confirm = null
                relayout()
            }
            return
        }
        val fields = payload.split('\t')
        val card = ConfirmCard(
            confirmId = fields.getOrNull(0) ?: "",
            countdown = (fields.getOrNull(1)?.toIntOrNull() ?: 60).coerceAtLeast(1),
            summary = fields.getOrNull(2) ?: "",
            reason = fields.getOrNull(3) ?: "",
            shownAt = SystemClock.elapsedRealtime(),
        )
        main.post {
            confirm = card
            relayout()
        }
        show()
        // Display countdown only: Rust auto-denies on timeout.
        main.postDelayed({
            if (confirm === card) {
                confirm = null
                relayout()
            }
        }, card.countdown * 1000L)
    }

    private fun clampToScreen(layout: WindowManager.LayoutParams) {
        val dm = ctx.resources.displayMetrics
        layout.x = layout.x.coerceIn(0, (dm.widthPixels - layout.width).coerceAtLeast(0))
        layout.y = layout.y.coerceIn(0, (dm.heightPixels - layout.height).coerceAtLeast(0))
    }

    private fun relayout() {
        val orb = view ?: return
        val layout = params ?: return
        // The orb sits at the right of the expanded card. Keep its screen
        // position as the card opens and closes, including after a drag.
        val right = layout.x + layout.width
        layout.width = dockWidthPx()
        layout.height = dockHeightPx()
        layout.x = right - layout.width
        clampToScreen(layout)
        orb.describeState()
        orb.requestLayout()
        val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager ?: return
        try {
            wm.updateViewLayout(orb, layout)
        } catch (_: IllegalArgumentException) {
        }
        reportBounds()
    }

    private fun answer(card: ConfirmCard, approved: Boolean) {
        if (card !== confirm) return
        MesaNative.nativeAssistantConfirm(card.confirmId, approved)
        confirm = null
        relayout()
    }

    private fun action(name: String) {
        MesaNative.nativePilotAction(name)
    }

    /** Draggable single-icon glowing orb view. */
    private inner class OrbView(context: Context) : View(context) {
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        private val strokePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
        }
        private val textPaint = TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
            typeface = Typeface.DEFAULT_BOLD
        }
        private val slop = ViewConfiguration.get(context).scaledTouchSlop
        private var downCard: ConfirmCard? = null
        private var downLocalX = 0f
        private var downLocalY = 0f
        private var lastFrame = 0L
        private var smoothedLevel = 0f
        private var downX = 0f
        private var downY = 0f
        private var originX = 0
        private var originY = 0
        private var dragging = false
        private var longPressed = false

        private val cardDeny = RectF()
        private val cardApprove = RectF()
        private val arcBounds = RectF()
        private val nextFrame = Runnable { invalidate() }

        private val longPressRunnable = Runnable {
            if (!dragging && downCard == null && confirm == null && isAttachedToWindow) {
                longPressed = true
                performLongClick()
            }
        }

        init {
            setOnClickListener {
                if (confirm == null) action("assistant_toggle_mic")
            }
            setOnLongClickListener {
                action("assistant_stop")
                true
            }
        }

        fun describeState() {
            val card = confirm
            isClickable = card == null
            contentDescription = if (card == null) {
                val mic = if (micOn) "Microphone on" else "Microphone off"
                "Mesa Assistant. $mode. $status. $mic. Tap to toggle voice. Hold to stop."
            } else {
                "Review in Mesa Assistant. ${card.summary}. ${card.reason}"
            }
            invalidate()
        }

        override fun onDetachedFromWindow() {
            main.removeCallbacks(longPressRunnable)
            removeCallbacks(nextFrame)
            super.onDetachedFromWindow()
        }

        override fun onConfigurationChanged(newConfig: Configuration) {
            super.onConfigurationChanged(newConfig)
            post { if (isAttachedToWindow) relayout() }
        }

        override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
            setMeasuredDimension(dockWidthPx(), dockHeightPx())
        }

        override fun onDraw(canvas: Canvas) {
            val orbSize = orbCanvasSizePx().toFloat()
            val cx = if (confirm == null) width / 2f else width - orbSize / 2f
            val cy = orbSize / 2f
            val density = ctx.resources.displayMetrics.density
            val baseRadius = 26f * density
            val lowerStatus = status.lowercase()
            val isThinking = lowerStatus.contains("think") ||
                lowerStatus.contains("act") ||
                lowerStatus.contains("work") ||
                lowerStatus.contains("transcrib")
            val isError = lowerStatus.contains("error")
            // Use elapsed time for a smooth attack/decay even if a frame
            // drops. No handler loop keeps an idle or detached orb alive.
            val now = SystemClock.elapsedRealtime()
            val dt = (now - lastFrame).coerceIn(0L, 66L).toFloat()
            lastFrame = now
            val target = if (micOn) audioLevel else 0f
            val tau = if (target > smoothedLevel) 60f else 185f
            smoothedLevel += (target - smoothedLevel) * (1f - kotlin.math.exp(-dt / tau))
            removeCallbacks(nextFrame)
            if (micOn || isThinking || smoothedLevel > 0.005f) {
                postDelayed(nextFrame, 33L)
            } else if (confirm != null) {
                postDelayed(nextFrame, 250L)
            }
            val isHearing = micOn && smoothedLevel > 0.04f

            // Subtle breathing when idle/listening; strong organic growth when hearing.
            val breath = 0.5f + 0.5f * sin((now % 2600L) * (2 * Math.PI / 2600)).toFloat()
            val radius = baseRadius * (1f + smoothedLevel * 0.30f + if (micOn && !isHearing) 0.04f * breath else 0f)

            val accent = when {
                isError -> Color.parseColor("#E5574C")
                isHearing -> Color.parseColor("#6EE7A8")
                micOn -> Color.parseColor("#8AA27F")
                isThinking -> Color.parseColor("#D9A84E")
                else -> Color.parseColor("#8AA27F")
            }

            // Multi-layer luminous radial glow when hearing or active.
            val glowStrength = when {
                isHearing -> (0.35f + smoothedLevel * 0.65f).coerceIn(0f, 1f)
                micOn -> 0.22f + 0.14f * breath
                isThinking -> 0.20f + 0.12f * breath
                else -> 0.12f
            }
            val glowRadius = (radius * (1.55f + smoothedLevel * 0.55f)).coerceAtMost(orbSize / 2f)
            val glowColor = Color.argb(
                (glowStrength * 180).toInt().coerceIn(0, 255),
                Color.red(accent),
                Color.green(accent),
                Color.blue(accent),
            )
            paint.shader = RadialGradient(
                cx,
                cy,
                glowRadius,
                intArrayOf(glowColor, Color.argb(0, Color.red(accent), Color.green(accent), Color.blue(accent))),
                floatArrayOf(0.35f, 1f),
                Shader.TileMode.CLAMP,
            )
            canvas.drawCircle(cx, cy, glowRadius, paint)
            paint.shader = null

            // Solid circular orb body.
            paint.color = Color.parseColor("#1E1F1D")
            canvas.drawCircle(cx, cy, radius, paint)

            // Crisp ring around the orb (rotates while thinking/acting).
            strokePaint.strokeWidth = (if (isHearing) 3.2f else 2.2f) * density
            strokePaint.color = accent
            if (isThinking) {
                strokePaint.alpha = 85
                canvas.drawCircle(cx, cy, radius, strokePaint)
                strokePaint.alpha = 255
                arcBounds.set(cx - radius, cy - radius, cx + radius, cy + radius)
                val startAngle = (now % 1200L) * 0.3f
                strokePaint.strokeCap = Paint.Cap.ROUND
                canvas.drawArc(arcBounds, startAngle, 110f, false, strokePaint)
                strokePaint.strokeCap = Paint.Cap.BUTT
            } else {
                strokePaint.alpha = if (isHearing) 255 else 210
                canvas.drawCircle(cx, cy, radius, strokePaint)
                strokePaint.alpha = 255
            }

            // Minimal centered microphone glyph (scales cleanly with the orb).
            val iconScale = radius / baseRadius
            drawMicIcon(canvas, cx, cy, density * iconScale, if (isHearing || micOn) accent else Color.WHITE)

            // Optional confirmation card when a risky action waits for Approve/Deny.
            val card = confirm ?: return
            val top = orbSize + dp(4f).toFloat()
            val pad = dp(10f).toFloat()
            val box = RectF(pad, top, width - pad, height - pad)
            paint.color = Color.parseColor("#242623")
            canvas.drawRoundRect(box, 18f * density, 18f * density, paint)

            val elapsed = (now - card.shownAt) / 1000f
            val seconds = kotlin.math.ceil(card.countdown - elapsed).toInt().coerceAtLeast(0)
            val left = box.left + 12f * density
            val available = box.width() - 24f * density
            textPaint.color = Color.parseColor("#F2D98B")
            textPaint.textSize = 12f * density
            canvas.drawText("Review action · ${seconds}s", left, top + 19f * density, textPaint)
            textPaint.color = Color.WHITE
            textPaint.textSize = 14f * density
            val summary = TextUtils.ellipsize(card.summary, textPaint, available, TextUtils.TruncateAt.END)
            canvas.drawText(summary.toString(), left, top + 40f * density, textPaint)
            textPaint.color = Color.parseColor("#C7C9C6")
            textPaint.textSize = 12f * density
            val reason = TextUtils.ellipsize(card.reason, textPaint, available, TextUtils.TruncateAt.END)
            canvas.drawText(reason.toString(), left, top + 59f * density, textPaint)

            val btnTop = top + 72f * density
            val btnBot = btnTop + 48f * density
            val mid = (box.left + box.right) / 2f
            cardDeny.set(box.left + 12f * density, btnTop, mid - 6f * density, btnBot)
            cardApprove.set(mid + 6f * density, btnTop, box.right - 12f * density, btnBot)

            paint.color = Color.parseColor("#3A3B39")
            canvas.drawRoundRect(cardDeny, 12f * density, 12f * density, paint)
            paint.color = Color.parseColor("#8AA27F")
            canvas.drawRoundRect(cardApprove, 12f * density, 12f * density, paint)

            textPaint.textSize = 14f * density
            textPaint.color = Color.WHITE
            val denyLabel = "Deny"
            canvas.drawText(denyLabel, cardDeny.centerX() - textPaint.measureText(denyLabel) / 2f, cardDeny.centerY() + 4f * density, textPaint)
            textPaint.color = Color.parseColor("#1E1F1D")
            val okLabel = "Approve"
            canvas.drawText(okLabel, cardApprove.centerX() - textPaint.measureText(okLabel) / 2f, cardApprove.centerY() + 4f * density, textPaint)

            val progress = ((card.countdown - elapsed) / card.countdown).coerceIn(0f, 1f)
            paint.color = Color.parseColor(if (seconds <= 10) "#E5574C" else "#F2D98B")
            canvas.drawRect(
                left,
                box.bottom - 10f * density,
                left + available * progress,
                box.bottom - 6f * density,
                paint,
            )
        }

        private fun drawMicIcon(canvas: Canvas, cx: Float, cy: Float, d: Float, color: Int) {
            paint.color = color
            val capsule = RectF(cx - 4.5f * d, cy - 10.5f * d, cx + 4.5f * d, cy + 1.5f * d)
            canvas.drawRoundRect(capsule, 4.5f * d, 4.5f * d, paint)

            strokePaint.color = color
            strokePaint.strokeWidth = 2.0f * d
            strokePaint.strokeCap = Paint.Cap.ROUND
            arcBounds.set(cx - 8f * d, cy - 7f * d, cx + 8f * d, cy + 5.5f * d)
            canvas.drawArc(arcBounds, 0f, 180f, false, strokePaint)
            canvas.drawLine(cx, cy + 5.5f * d, cx, cy + 10.5f * d, strokePaint)
            canvas.drawLine(cx - 4.5f * d, cy + 10.5f * d, cx + 4.5f * d, cy + 10.5f * d, strokePaint)
            strokePaint.strokeCap = Paint.Cap.BUTT
        }

        override fun onTouchEvent(event: MotionEvent): Boolean {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX
                    downY = event.rawY
                    downLocalX = event.x
                    downLocalY = event.y
                    downCard = confirm
                    originX = params?.x ?: 0
                    originY = params?.y ?: 0
                    dragging = false
                    longPressed = false
                    if (downCard == null) {
                        main.postDelayed(longPressRunnable, ViewConfiguration.getLongPressTimeout().toLong())
                    }
                    return true
                }
                MotionEvent.ACTION_POINTER_DOWN -> {
                    // A second finger cancels the tap, including any pending approval.
                    main.removeCallbacks(longPressRunnable)
                    longPressed = true
                    return true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downX
                    val dy = event.rawY - downY
                    if (!dragging && (abs(dx) > slop || abs(dy) > slop)) {
                        dragging = true
                        main.removeCallbacks(longPressRunnable)
                    }
                    if (dragging) {
                        val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
                        params?.let {
                            it.x = (originX + dx).toInt()
                            it.y = (originY + dy).toInt()
                            clampToScreen(it)
                            try {
                                wm?.updateViewLayout(this, it)
                            } catch (_: IllegalArgumentException) {
                            }
                        }
                    }
                    return true
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    main.removeCallbacks(longPressRunnable)
                    if (dragging) reportBounds()
                    if (!dragging && !longPressed && event.action == MotionEvent.ACTION_UP) {
                        val card = confirm
                        // A card appearing, expiring or changing under a finger
                        // must never turn the gesture into a different action.
                        if (downCard !== card) return true
                        if (card == null) {
                            performClick()
                        } else if (cardDeny.contains(downLocalX, downLocalY) &&
                            cardDeny.contains(event.x, event.y)
                        ) {
                            answer(card, false)
                        } else if (cardApprove.contains(downLocalX, downLocalY) &&
                            cardApprove.contains(event.x, event.y)
                        ) {
                            answer(card, true)
                        }
                    }
                    return true
                }
            }
            return false
        }
    }

    companion object {
        private const val TAG = "AssistantOrb"
        @Volatile private var instance: AssistantDockOverlay? = null

        @Synchronized
        fun get(ctx: Context): AssistantDockOverlay {
            return instance ?: AssistantDockOverlay(ctx.applicationContext).also { instance = it }
        }
    }
}
