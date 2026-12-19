package com.thamir.mesa

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.RectF
import android.graphics.Typeface
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import java.util.concurrent.CopyOnWriteArrayList

/**
 * Full-screen, non-interactive annotation layer.
 *
 * Rust sends flat tab-separated draw lines (`assistant_draw`); this class only
 * paints them. It is deliberately thin: no parsing decisions, no policy, no
 * network. Shapes fade out on their own unless `keep=1`.
 */
class AssistantDrawOverlay private constructor(private val ctx: Context) {
    private data class Shape(
        val id: String,
        val kind: String,
        val x: Float,
        val y: Float,
        val w: Float,
        val h: Float,
        val x2: Float,
        val y2: Float,
        val r: Float,
        val step: Int,
        val color: Int,
        val keep: Boolean,
        val text: String,
        val createdAt: Long,
    )

    private val main = Handler(Looper.getMainLooper())
    private val shapes = CopyOnWriteArrayList<Shape>()
    private var view: DrawView? = null
    private var params: WindowManager.LayoutParams? = null
    @Volatile private var showing = false
    @Volatile private var active = false
    private var captureDepth = 0

    /** Whether anything is painted right now. */
    fun isActive(): Boolean = active

    /** Show the layer (idempotent). */
    fun show() {
        main.post {
            if (showing) return@post
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager ?: return@post
            val drawView = DrawView(ctx)
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
            } else {
                @Suppress("DEPRECATION")
                WindowManager.LayoutParams.TYPE_PHONE
            }
            val layout = WindowManager.LayoutParams(
                WindowManager.LayoutParams.MATCH_PARENT,
                WindowManager.LayoutParams.MATCH_PARENT,
                type,
                WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE or
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                    WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                    WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
                PixelFormat.TRANSLUCENT,
            )
            layout.gravity = Gravity.TOP or Gravity.START
            try {
                wm.addView(drawView, layout)
            } catch (err: Exception) {
                Log.w(TAG, "draw overlay refused: ${err.javaClass.simpleName}")
                return@post
            }
            view = drawView
            params = layout
            showing = true
        }
    }

    /** Remove the layer and forget every shape. */
    fun hide() {
        main.post {
            active = false
            shapes.clear()
            view?.invalidate()
            val drawView = view ?: return@post
            val wm = ctx.getSystemService(Context.WINDOW_SERVICE) as? WindowManager
            try {
                wm?.removeView(drawView)
            } catch (err: Exception) {
                Log.w(TAG, "draw overlay already gone: ${err.javaClass.simpleName}")
            }
            view = null
            showing = false
        }
    }

    /** Screenshot started: annotations must not appear in the capture. */
    fun onCaptureStart() {
        captureDepth += 1
        if (captureDepth == 1) main.post { view?.visibility = View.INVISIBLE }
    }

    /** Screenshot finished. */
    fun onCaptureEnd() {
        captureDepth = maxOf(0, captureDepth - 1)
        if (captureDepth == 0) main.post { view?.visibility = View.VISIBLE }
    }

    /** Apply one `assistant_draw` payload (flat lines). Empty payload clears and hides. */
    fun apply(payload: String) {
        if (payload.isBlank()) {
            shapes.clear()
            active = false
            hide()
            return
        }
        val now = System.currentTimeMillis()
        for (line in payload.split('\n')) {
            if (line.isBlank()) continue
            val fields = line.split('\t')
            if (fields.size < 13) continue
            val kind = fields[1]
            if (kind == "clear") {
                shapes.clear()
                active = false
                continue
            }
            if (kind == "erase") {
                shapes.removeAll { it.id == fields[0] }
                continue
            }
            val shape = Shape(
                id = fields[0],
                kind = kind,
                x = fields[2].toFloatOrNull() ?: 0f,
                y = fields[3].toFloatOrNull() ?: 0f,
                w = fields[4].toFloatOrNull() ?: 0f,
                h = fields[5].toFloatOrNull() ?: 0f,
                x2 = fields[6].toFloatOrNull() ?: 0f,
                y2 = fields[7].toFloatOrNull() ?: 0f,
                r = fields[8].toFloatOrNull() ?: 0f,
                step = fields[9].toIntOrNull() ?: 0,
                color = parseColor(fields[10]),
                keep = fields[11] == "1",
                text = fields[12],
                createdAt = now,
            )
            shapes.add(shape)
        }
        active = shapes.isNotEmpty()
        if (active) {
            show()
            main.post { view?.invalidate() }
            scheduleFade(now)
        } else {
            hide()
        }
    }

    /** Repaint periodically so faded shapes disappear. */
    private fun scheduleFade(now: Long) {
        main.postDelayed({
            shapes.removeAll { !it.keep && now - it.createdAt > fadeMs(it) }
            active = shapes.isNotEmpty()
            view?.invalidate()
            if (active) scheduleFade(System.currentTimeMillis())
        }, 500)
    }

    private fun fadeMs(shape: Shape): Long = if (shape.kind == "answer") 15_000L else 5_000L

    private fun parseColor(raw: String): Int {
        if (raw.startsWith("#") && (raw.length == 7 || raw.length == 9)) {
            return try {
                if (raw.length == 9) Color.parseColor(raw) else Color.parseColor(raw) or -0x1000000
            } catch (_: IllegalArgumentException) {
                Color.RED
            }
        }
        return when (raw) {
            "green" -> Color.parseColor("#8AA27F")
            "blue" -> Color.parseColor("#5B8DEF")
            "yellow" -> Color.parseColor("#E8C547")
            "orange" -> Color.parseColor("#E89347")
            "purple" -> Color.parseColor("#A47BE8")
            "white" -> Color.WHITE
            "black" -> Color.BLACK
            else -> Color.parseColor("#E5574C")
        }
    }

    /** Thin renderer: draws shapes, decides nothing. */
    private inner class DrawView(context: Context) : View(context) {
        private val stroke = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeWidth = 6f
        }
        private val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.FILL }
        private val text = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            textSize = 34f
            typeface = Typeface.create(Typeface.DEFAULT, Typeface.BOLD)
        }

        override fun onDraw(canvas: Canvas) {
            for (shape in shapes) {
                stroke.color = shape.color
                fill.color = shape.color
                text.color = shape.color
                when (shape.kind) {
                    "box" -> canvas.drawRoundRect(
                        RectF(shape.x, shape.y, shape.x + shape.w, shape.y + shape.h),
                        12f,
                        12f,
                        stroke,
                    )
                    "circle" -> canvas.drawCircle(shape.x, shape.y, shape.r, stroke)
                    "arrow" -> drawArrow(canvas, shape)
                    "step" -> drawStep(canvas, shape)
                    "label" -> drawText(canvas, shape.text, shape.x, shape.y, 34f)
                    "card", "answer" -> drawCard(canvas, shape)
                    else -> {}
                }
            }
        }

        private fun drawArrow(canvas: Canvas, shape: Shape) {
            val path = Path()
            path.moveTo(shape.x, shape.y)
            // Quadratic curve through the midpoint for a natural gesture.
            path.quadTo(
                (shape.x + shape.x2) / 2f,
                (shape.y + shape.y2) / 2f - 60f,
                shape.x2,
                shape.y2,
            )
            canvas.drawPath(path, stroke)
            val angle = Math.atan2((shape.y2 - shape.y).toDouble(), (shape.x2 - shape.x).toDouble())
            val head = 28f
            for (offset in listOf(2.6, -2.6)) {
                val line = Path()
                line.moveTo(shape.x2, shape.y2)
                line.lineTo(
                    shape.x2 + (head * Math.cos(angle + offset)).toFloat(),
                    shape.y2 + (head * Math.sin(angle + offset)).toFloat(),
                )
                canvas.drawPath(line, stroke)
            }
        }

        private fun drawStep(canvas: Canvas, shape: Shape) {
            canvas.drawCircle(shape.x, shape.y, 26f, fill)
            val badge = Paint(Paint.ANTI_ALIAS_FLAG).apply {
                color = Color.parseColor("#1E1F1D")
                textSize = 30f
                textAlign = Paint.Align.CENTER
                typeface = Typeface.DEFAULT_BOLD
            }
            canvas.drawText(shape.step.toString(), shape.x, shape.y + 10f, badge)
        }

        private fun drawText(canvas: Canvas, value: String, x: Float, y: Float, size: Float) {
            text.textSize = size
            canvas.drawText(value, x, y, text)
        }

        private fun drawCard(canvas: Canvas, shape: Shape) {
            val lines = wrap(shape.text, 42)
            val height = 40f + lines.size * 42f
            val rect = RectF(shape.x, shape.y, shape.x + 620f, shape.y + height)
            val background = Paint(Paint.ANTI_ALIAS_FLAG).apply {
                color = Color.parseColor("#E61E1F1D")
            }
            canvas.drawRoundRect(rect, 18f, 18f, background)
            canvas.drawRoundRect(rect, 18f, 18f, stroke)
            lines.forEachIndexed { index, line ->
                drawText(canvas, line, shape.x + 20f, shape.y + 46f + index * 42f, 32f)
            }
        }

        private fun wrap(value: String, width: Int): List<String> =
            value.split(' ').fold(mutableListOf<StringBuilder>()) { acc, word ->
                if (acc.isEmpty() || acc.last().length + word.length > width) {
                    acc.add(StringBuilder(word))
                } else {
                    acc.last().append(' ').append(word)
                }
                acc
            }.map { it.toString() }
    }

    companion object {
        private const val TAG = "AssistantDraw"
        @Volatile private var instance: AssistantDrawOverlay? = null

        @Synchronized
        fun get(ctx: Context): AssistantDrawOverlay {
            return instance ?: AssistantDrawOverlay(ctx.applicationContext).also { instance = it }
        }
    }
}
