package com.thamir.mesa

import android.content.Context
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
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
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

    private fun orbCanvasSizePx(): Int = dp(112f).coerceAtLeast(160)

    private fun dockWidthPx(): Int {
        return if (confirm == null) {
            orbCanvasSizePx()
        } else {
            val dm = ctx.resources.displayMetrics
            (dp(300f)).coerceAtMost((dm.widthPixels - dp(24f)).coerceAtLeast(220))
        }
    }

    private fun dockHeightPx(): Int {
        return if (confirm == null) {
            orbCanvasSizePx()
        } else {
            orbCanvasSizePx() + dp(136f)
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
            layout.gravity = Gravity.TOP or Gravity.START
            // Dock neatly at the top-right edge so it never covers headers.
            layout.x = (dm.widthPixels - dockWidthPx() - dp(8f)).coerceAtLeast(0)
            layout.y = dp(96f)
            try {
                wm.addView(orb, layout)
            } catch (err: Exception) {
                Log.w(TAG, "orb refused: ${err.javaClass.simpleName}")
                return@post
            }
            view = orb
            params = layout
            showing = true
            PilotOverlay.suppressForDock(ctx, true)
        }
    }

    /** Hide the floating orb and clear any confirmation card. */
    fun hide() {
        main.post {
            active = false
            confirm = null
            audioLevel = 0f
            val orb = view ?: return@post
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            try {
                wm?.removeView(orb)
            } catch (err: Exception) {
                Log.w(TAG, "orb already gone: ${err.javaClass.simpleName}")
            }
            view = null
            showing = false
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
        main.post { view?.invalidate() }
    }

    /** Mirror live microphone state (true only while capturing). */
    fun setMic(on: Boolean) {
        micOn = on
        if (!on) audioLevel = 0f
        main.post { view?.invalidate() }
    }

    /** Update normalized voice input amplitude (`0f..1f`) for grow & glow. */
    fun setAudioLevel(level: Float) {
        audioLevel = level.coerceIn(0f, 1f)
    }

    /** Show (or clear) the risky-action confirmation card below the orb. */
    fun applyConfirm(payload: String) {
        if (payload.isBlank()) {
            confirm = null
            main.post {
                relayout()
                view?.invalidate()
            }
            return
        }
        val fields = payload.split('\t')
        val card = ConfirmCard(
            confirmId = fields.getOrNull(0) ?: "",
            countdown = fields.getOrNull(1)?.toIntOrNull() ?: 60,
            summary = fields.getOrNull(2) ?: "",
            reason = fields.getOrNull(3) ?: "",
            shownAt = System.currentTimeMillis(),
        )
        confirm = card
        show()
        main.post {
            relayout()
            view?.invalidate()
        }
        // Display countdown only: Rust auto-denies on timeout.
        main.postDelayed({
            if (confirm?.confirmId == card.confirmId) {
                confirm = null
                relayout()
                view?.invalidate()
            }
        }, card.countdown * 1000L)
    }

    private fun relayout() {
        val orb = view ?: return
        val layout = params ?: return
        layout.width = dockWidthPx()
        layout.height = dockHeightPx()
        val dm = ctx.resources.displayMetrics
        layout.x = layout.x.coerceIn(0, (dm.widthPixels - layout.width).coerceAtLeast(0))
        orb.requestLayout()
        val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager ?: return
        try {
            wm.updateViewLayout(orb, layout)
        } catch (_: IllegalArgumentException) {
        }
    }

    private fun answer(card: ConfirmCard, approved: Boolean) {
        MesaNative.nativeAssistantConfirm(card.confirmId, approved)
        confirm = null
        main.post {
            relayout()
            view?.invalidate()
        }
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
        private val textPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            typeface = Typeface.DEFAULT_BOLD
        }
        private var phase = 0f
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

        private val longPressRunnable = Runnable {
            if (!dragging && confirm == null) {
                longPressed = true
                // Long-press stops ONLY the Assistant, never chat/pilot runs.
                action("assistant_stop")
            }
        }

        private val animator = object : Runnable {
            override fun run() {
                if (!showing) return
                val target = if (micOn) audioLevel else 0f
                // Fast attack, smooth organic decay.
                val alpha = if (target > smoothedLevel) 0.42f else 0.16f
                smoothedLevel += (target - smoothedLevel) * alpha
                phase = (phase + 0.08f) % (Math.PI.toFloat() * 2f)
                invalidate()
                main.postDelayed(this, 33)
            }
        }

        init {
            main.postDelayed(animator, 33)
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
            val isHearing = micOn && smoothedLevel > 0.04f

            // Subtle breathing when idle/listening; strong organic growth when hearing.
            val breath = 0.5f + 0.5f * sin(phase.toDouble()).toFloat()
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
            val glowRadius = radius * (1.55f + smoothedLevel * 0.55f)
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
                val startAngle = (phase * 180f / Math.PI.toFloat()) * 2.2f
                canvas.drawArc(arcBounds, startAngle, 110f, false, strokePaint)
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

            textPaint.color = Color.WHITE
            textPaint.textSize = 13f * density
            canvas.drawText(card.summary.take(36), box.left + 12f * density, top + 24f * density, textPaint)
            textPaint.color = Color.parseColor("#B8B9B6")
            textPaint.textSize = 11f * density
            canvas.drawText(card.reason.take(44), box.left + 12f * density, top + 44f * density, textPaint)

            val btnTop = top + 58f * density
            val btnBot = top + 98f * density
            val mid = (box.left + box.right) / 2f
            cardDeny.set(box.left + 12f * density, btnTop, mid - 6f * density, btnBot)
            cardApprove.set(mid + 6f * density, btnTop, box.right - 12f * density, btnBot)

            paint.color = Color.parseColor("#3A3B39")
            canvas.drawRoundRect(cardDeny, 12f * density, 12f * density, paint)
            paint.color = Color.parseColor("#8AA27F")
            canvas.drawRoundRect(cardApprove, 12f * density, 12f * density, paint)

            textPaint.textSize = 12f * density
            textPaint.color = Color.WHITE
            val denyLabel = "Deny"
            canvas.drawText(denyLabel, cardDeny.centerX() - textPaint.measureText(denyLabel) / 2f, cardDeny.centerY() + 4f * density, textPaint)
            textPaint.color = Color.parseColor("#1E1F1D")
            val okLabel = "Approve"
            canvas.drawText(okLabel, cardApprove.centerX() - textPaint.measureText(okLabel) / 2f, cardApprove.centerY() + 4f * density, textPaint)

            val elapsed = (System.currentTimeMillis() - card.shownAt) / 1000f
            val left = ((card.countdown - elapsed) / card.countdown).coerceIn(0f, 1f)
            paint.color = Color.parseColor("#E5574C")
            canvas.drawRect(
                box.left + 12f * density,
                box.bottom - 10f * density,
                box.left + 12f * density + (box.width() - 24f * density) * left,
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
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX
                    downY = event.rawY
                    originX = params?.x ?: 0
                    originY = params?.y ?: 0
                    dragging = false
                    longPressed = false
                    main.postDelayed(longPressRunnable, 500)
                    return true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downX
                    val dy = event.rawY - downY
                    if (!dragging && (abs(dx) > 16 || abs(dy) > 16)) {
                        dragging = true
                        main.removeCallbacks(longPressRunnable)
                    }
                    if (dragging) {
                        val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
                        params?.let {
                            it.x = (originX + dx).toInt()
                            it.y = (originY + dy).toInt()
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
                    if (!dragging && !longPressed && event.action == MotionEvent.ACTION_UP) {
                        val card = confirm
                        if (card != null) {
                            if (cardDeny.contains(event.x, event.y)) {
                                answer(card, false)
                                return true
                            }
                            if (cardApprove.contains(event.x, event.y)) {
                                answer(card, true)
                                return true
                            }
                        }
                        // Single tap toggles listening/mic.
                        action("assistant_toggle_mic")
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

        /** Kept for compatibility with callers referencing the dock last text. */
        @Volatile var lastText: String = ""
    }
}
