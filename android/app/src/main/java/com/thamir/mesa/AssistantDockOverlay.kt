package com.thamir.mesa

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.RectF
import android.graphics.Typeface
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import kotlin.math.abs

/**
 * Compact draggable assistant dock: status, mode badge, mic toggle, Stop
 * button and an inline confirmation card for risky actions.
 *
 * Thin UI only: every button calls back into Rust, every decision (approve,
 * deny, timeout) is made there. The dock also suppresses [PilotOverlay] while
 * it is visible so two pills never overlap.
 */
class AssistantDockOverlay private constructor(private val ctx: Context) {
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var view: DockView? = null
    private var params: WindowManager.LayoutParams? = null
    @Volatile private var showing = false
    @Volatile private var active = false
    @Volatile private var status: String = ""
    @Volatile private var mode: String = "Guide"
    @Volatile private var confirm: ConfirmCard? = null
    @Volatile private var micOn = false
    @Volatile private var typing = false
    @Volatile private var inputView: android.widget.EditText? = null

    private data class ConfirmCard(
        val confirmId: String,
        val countdown: Int,
        val summary: String,
        val reason: String,
        val shownAt: Long,
    )

    fun isActive(): Boolean = active

    /** Density-aware dock width clamped to the current display width. */
    private fun dockWidthPx(): Int {
        val dm = ctx.resources.displayMetrics
        val margin = (24f * dm.density).toInt()
        val desired = (340f * dm.density).toInt()
        return desired.coerceIn((240f * dm.density).toInt().coerceAtMost(dm.widthPixels), (dm.widthPixels - margin).coerceAtLeast(180))
    }

    /** Density-aware dock height matching the scaled virtual layout. */
    private fun dockHeightPx(): Int {
        val scale = dockWidthPx().toFloat() / 760f
        val virtualHeight = if (confirm == null) 150f else 360f
        return (virtualHeight * scale).toInt().coerceAtLeast(48)
    }

    /** Show the dock (idempotent). */
    fun show() {
        main.post {
            if (showing) return@post
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager ?: return@post
            val dock = DockView(ctx)
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
            } else {
                @Suppress("DEPRECATION")
                WindowManager.LayoutParams.TYPE_PHONE
            }
            val dm = ctx.resources.displayMetrics
            val layout = WindowManager.LayoutParams(
                dockWidthPx(),
                WindowManager.LayoutParams.WRAP_CONTENT,
                type,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE,
                PixelFormat.TRANSLUCENT,
            )
            layout.gravity = Gravity.TOP or Gravity.START
            layout.x = (12f * dm.density).toInt()
            layout.y = (80f * dm.density).toInt()
            try {
                wm.addView(dock, layout)
            } catch (err: Exception) {
                Log.w(TAG, "dock refused: ${err.javaClass.simpleName}")
                return@post
            }
            view = dock
            params = layout
            showing = true
            // One pill at a time.
            PilotOverlay.suppressForDock(ctx, true)
        }
    }

    /** Hide the dock and clear its card. */
    fun hide() {
        main.post {
            active = false
            confirm = null
            closeTyping()
            val dock = view ?: return@post
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            try {
                wm?.removeView(dock)
            } catch (err: Exception) {
                Log.w(TAG, "dock already gone: ${err.javaClass.simpleName}")
            }
            view = null
            showing = false
            typing = false
            PilotOverlay.suppressForDock(ctx, false)
        }
    }

    /** Update dock state strictly from the authoritative `running` flag. */
    fun updateStatus(label: String, modeLabel: String, running: Boolean) {
        status = label
        mode = modeLabel
        active = running
        if (!running && !typing) {
            hide()
        } else if (running) {
            show()
        }
        main.post { view?.invalidate() }
    }

    /** Show (or, with an empty payload, clear) the confirmation card. */
    fun applyConfirm(payload: String) {
        if (payload.isBlank()) {
            confirm = null
            main.post {
                relayoutDock()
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
            relayoutDock()
            view?.invalidate()
        }
        // The countdown is display only: Rust auto-denies on timeout, so a
        // frozen UI can never approve by accident.
        main.postDelayed({
            if (confirm?.confirmId == card.confirmId) {
                confirm = null
                relayoutDock()
                view?.invalidate()
            }
        }, card.countdown * 1000L)
    }

    /** Re-measure and push updated WindowManager bounds after card or size changes. */
    private fun relayoutDock() {
        val dock = view ?: return
        val layout = params ?: return
        layout.width = dockWidthPx()
        dock.requestLayout()
        val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager ?: return
        try {
            wm.updateViewLayout(dock, layout)
        } catch (_: IllegalArgumentException) {
        }
    }

    /** Mirror the microphone state (true only while actually recording). */
    fun setMic(on: Boolean) {
        micOn = on
        main.post { view?.invalidate() }
    }

    private fun answer(card: ConfirmCard, approved: Boolean) {
        MesaNative.nativeAssistantConfirm(card.confirmId, approved)
        confirm = null
        view?.invalidate()
    }

    private fun action(name: String) {
        MesaNative.nativePilotAction(name)
    }

    /**
     * Toggle the inline text input.
     *
     * The dock window is `FLAG_NOT_FOCUSABLE` so touches pass through to the app
     * underneath; typing needs focus, so the flag is cleared only while the
     * input is open and restored as soon as it closes.
     */
    private fun toggleTyping() {
        if (typing) {
            closeTyping()
        } else {
            openTyping()
        }
    }

    private fun openTyping() {
        val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager ?: return
        val dockParams = params ?: return
        if (view == null) return
        if (inputView != null) {
            inputView?.requestFocus()
            return
        }
        val edit = EditText(ctx).apply {
            hint = "Ask or tell the assistant"
            setSingleLine()
            imeOptions = EditorInfo.IME_ACTION_SEND
            setTextColor(android.graphics.Color.WHITE)
            setHintTextColor(android.graphics.Color.parseColor("#B8B9B6"))
            setBackgroundColor(android.graphics.Color.parseColor("#2A2B29"))
            setPadding(24, 12, 24, 12)
            setOnEditorActionListener { _, actionId, _ ->
                if (actionId == EditorInfo.IME_ACTION_SEND) {
                    submitTyping()
                    true
                } else {
                    false
                }
            }
        }
        val lp = WindowManager.LayoutParams(
            WindowManager.LayoutParams.MATCH_PARENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            // Focusable ONLY while typing, so the keyboard can open.
            WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL,
            android.graphics.PixelFormat.TRANSLUCENT,
        )
        lp.gravity = android.view.Gravity.BOTTOM
        lp.softInputMode = WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE
        try {
            wm.addView(edit, lp)
        } catch (_: Exception) {
            return
        }
        // The dock pill itself stays non-focusable: only the input takes focus.
        dockParams.flags = dockParams.flags or WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
        view?.let { dock ->
            try {
                wm.updateViewLayout(dock, dockParams)
            } catch (_: IllegalArgumentException) {
            }
        }
        inputView = edit
        typing = true
        edit.requestFocus()
        view?.invalidate()
    }

    private fun submitTyping() {
        val text = inputView?.text?.toString()?.trim().orEmpty()
        if (text.isNotEmpty()) {
            setLastText(text)
            MesaNative.nativeAssistantText(text)
        }
        closeTyping()
    }

    private fun closeTyping() {
        val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
        inputView?.let { edit ->
            try {
                wm?.removeView(edit)
            } catch (_: IllegalArgumentException) {
            }
        }
        inputView = null
        typing = false
        view?.invalidate()
    }

    /** Draggable, clickable dock. */
    private inner class DockView(context: Context) : View(context) {
        private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
        private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            textSize = 30f
            typeface = Typeface.DEFAULT_BOLD
        }
        private var downX = 0f
        private var downY = 0f
        private var originX = 0
        private var originY = 0
        private var dragging = false
        private var dotPhase = 0f

        private val pill = RectF()
        private val modeRect = RectF()
        private val micRect = RectF()
        private val typeRect = RectF()
        private val stopRect = RectF()
        private val cardApprove = RectF()
        private val cardDeny = RectF()

        init {
            // Pulse the status dot.
            main.postDelayed(object : Runnable {
                override fun run() {
                    dotPhase = (dotPhase + 0.15f) % 1f
                    invalidate()
                    if (showing) main.postDelayed(this, 100)
                }
            }, 100)
        }

        override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
            setMeasuredDimension(dockWidthPx(), dockHeightPx())
        }

        override fun onDraw(canvas: Canvas) {
            val scale = (width.toFloat() / 760f).coerceAtLeast(0.1f)
            canvas.save()
            canvas.scale(scale, scale)
            pill.set(0f, 0f, 760f, 130f)
            paint.color = Color.parseColor("#1E1F1D")
            canvas.drawRoundRect(pill, 65f, 65f, paint)

            // Status dot.
            paint.color = if (active) Color.parseColor("#8AA27F") else Color.parseColor("#6B6C6A")
            val dotAlpha = (170 + 85 * abs(0.5f - dotPhase) * 2).toInt()
            paint.alpha = if (active) dotAlpha else 255
            canvas.drawCircle(52f, 65f, 16f, paint)
            paint.alpha = 255

            // Right-hand controls are fixed, so they are laid out first and
            // everything else shares the space that is left: the badge grows
            // leftwards from the type button and the status line ellipsizes
            // into whatever remains. This keeps "Guide" from ever colliding
            // with "T" on a narrow pill.
            typeRect.set(568f, 34f, 600f, 96f)
            micRect.set(608f, 34f, 672f, 96f)
            stopRect.set(680f, 34f, 744f, 96f)

            // Mode badge, sized to its label.
            text.color = Color.parseColor("#8AA27F")
            text.textSize = 26f
            val modeText = modeLabel()
            val modeTextWidth = text.measureText(modeText)
            val modeWidth = maxOf(60f, modeTextWidth + 28f)
            modeRect.set(typeRect.left - 8f - modeWidth, 34f, typeRect.left - 8f, 96f)
            paint.color = Color.parseColor("#2A2B29")
            canvas.drawRoundRect(modeRect, 16f, 16f, paint)
            canvas.drawText(modeText, modeRect.centerX() - modeTextWidth / 2f, 74f, text)

            // Status line fills the gap between the dot and the badge.
            text.color = Color.WHITE
            text.textSize = 30f
            val statusLeft = 92f
            val statusRight = modeRect.left - 12f
            canvas.drawText(
                ellipsize(status, statusRight - statusLeft),
                statusLeft,
                76f,
                text,
            )

            // Type button: focuses the inline input for a text task.
            paint.color = if (typing) Color.parseColor("#8AA27F") else Color.parseColor("#2A2B29")
            canvas.drawRoundRect(typeRect, 16f, 16f, paint)
            text.color = if (typing) Color.parseColor("#1E1F1D") else Color.WHITE
            text.textSize = 24f
            canvas.drawText("T", typeRect.centerX() - text.measureText("T") / 2f, 74f, text)
            text.textSize = 30f

            // Mic toggle: bright red while the mic is really recording.
            paint.color = when {
                micOn && active -> Color.parseColor("#E5574C")
                micOn -> Color.parseColor("#8AA27F")
                else -> Color.parseColor("#2A2B29")
            }
            canvas.drawRoundRect(micRect, 16f, 16f, paint)
            text.color = Color.WHITE
            canvas.drawText(if (micOn) "\u25CF" else "\u25CB", 628f, 76f, text)

            // Stop button.
            paint.color = Color.parseColor("#E5574C")
            canvas.drawRoundRect(stopRect, 16f, 16f, paint)
            paint.color = Color.WHITE
            canvas.drawRect(700f, 54f, 724f, 76f, paint)

            val card = confirm
            if (card == null) {
                canvas.restore()
                return
            }
            val cardTop = 150f
            val box = RectF(0f, cardTop, 760f, cardTop + 200f)
            paint.color = Color.parseColor("#2A2B29")
            canvas.drawRoundRect(box, 24f, 24f, paint)
            text.color = Color.WHITE
            text.textSize = 28f
            canvas.drawText(card.summary.take(44), 24f, cardTop + 48f, text)
            text.color = Color.parseColor("#B8B9B6")
            text.textSize = 24f
            canvas.drawText(card.reason.take(52), 24f, cardTop + 88f, text)

            cardDeny.set(24f, cardTop + 112f, 300f, cardTop + 176f)
            cardApprove.set(320f, cardTop + 112f, 736f, cardTop + 176f)
            paint.color = Color.parseColor("#3A3B39")
            canvas.drawRoundRect(cardDeny, 18f, 18f, paint)
            paint.color = Color.parseColor("#8AA27F")
            canvas.drawRoundRect(cardApprove, 18f, 18f, paint)
            text.color = Color.WHITE
            text.textSize = 26f
            canvas.drawText("Deny", 130f, cardTop + 152f, text)
            text.color = Color.parseColor("#1E1F1D")
            canvas.drawText("Approve", 470f, cardTop + 152f, text)

            // Countdown bar.
            val elapsed = (System.currentTimeMillis() - card.shownAt) / 1000f
            val left = ((card.countdown - elapsed) / card.countdown).coerceIn(0f, 1f)
            paint.color = Color.parseColor("#E5574C")
            canvas.drawRect(24f, cardTop + 186f, 24f + 712f * left, cardTop + 194f, paint)
            canvas.restore()
        }

        private fun modeLabel(): String {
            // Mirror AssistantMode::label so the badge and the dock's status
            // payload agree: Guide / Dry / Act.
            return when {
                mode.equals("DryRun", ignoreCase = true) || mode.equals("Dry", ignoreCase = true) ->
                    "Dry"
                mode.equals("Act", ignoreCase = true) -> "Act"
                else -> "Guide"
            }
        }

        /** Shorten `value` with an ellipsis so it fits in `width` at 30f. */
        private fun ellipsize(value: String, width: Float): String {
            if (text.measureText(value) <= width) return value
            var end = value.length
            while (end > 1 && text.measureText(value.substring(0, end) + "\u2026") > width) {
                end -= 1
            }
            return value.substring(0, end) + "\u2026"
        }

        override fun onTouchEvent(event: MotionEvent): Boolean {
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX
                    downY = event.rawY
                    originX = params?.x ?: 0
                    originY = params?.y ?: 0
                    dragging = false
                    return true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = event.rawX - downX
                    val dy = event.rawY - downY
                    if (!dragging && (abs(dx) > 16 || abs(dy) > 16)) dragging = true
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
                MotionEvent.ACTION_UP -> {
                    if (!dragging) {
                        val scale = (width.toFloat() / 760f).coerceAtLeast(0.1f)
                        handleTap(event.x / scale, event.y / scale)
                    }
                    return true
                }
            }
            return false
        }

        private fun handleTap(x: Float, y: Float) {
            val card = confirm
            if (card != null) {
                if (cardDeny.contains(x, y)) {
                    answer(card, false)
                    return
                }
                if (cardApprove.contains(x, y)) {
                    answer(card, true)
                    return
                }
            }
            when {
                stopRect.contains(x, y) -> action("stop")
                typeRect.contains(x, y) -> toggleTyping()
                micRect.contains(x, y) -> action("assistant_toggle_mic")
            }
        }
    }

    companion object {
        private const val TAG = "AssistantDock"
        @Volatile private var instance: AssistantDockOverlay? = null

        @Synchronized
        fun get(ctx: Context): AssistantDockOverlay {
            return instance ?: AssistantDockOverlay(ctx.applicationContext).also { instance = it }
        }

        /** Typed dock text, surfaced for callers that need the last value. */
        @Volatile var lastText: String = ""

        internal fun setLastText(text: String) {
            lastText = text
        }
    }
}
