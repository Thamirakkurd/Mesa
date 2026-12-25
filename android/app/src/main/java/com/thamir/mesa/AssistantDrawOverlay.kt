package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PathMeasure
import android.graphics.PointF
import android.graphics.RectF
import android.graphics.Typeface
import android.hardware.input.InputManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.Layout
import android.text.StaticLayout
import android.text.TextPaint
import android.util.Log
import android.view.View
import android.view.WindowManager
import java.util.concurrent.CopyOnWriteArrayList
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sin

/**
 * What Mesa draws over the screen to show the user something.
 *
 * Rust sends one line for each shape (`assistant_draw`): id, kind, points, number, colour,
 * whether it stays, and words, with tabs between them. This class only paints them. Touches go
 * through to the app below, and a shape goes away by itself.
 */
class AssistantDrawOverlay private constructor(private val ctx: Context) {
    private class Shape(
        val id: String,
        val kind: String,
        val points: List<PointF>,
        val step: String,
        val color: Int,
        val keep: Boolean,
        val text: String,
    ) {
        val born = SystemClock.uptimeMillis()
        val isCard = kind == "card" || kind == "answer"
        val lives = when (kind) {
            "card", "answer" -> CARD_MS
            "touch" -> TOUCH_MS
            else -> SHAPE_MS
        }
    }

    private val main = Handler(Looper.getMainLooper())
    private val shapes = CopyOnWriteArrayList<Shape>()
    private var view: DrawView? = null
    private val wipe = Runnable { wipeOld() }

    /** Take in lines from Rust. None at all takes everything away. */
    fun apply(payload: String) {
        if (payload.isBlank()) {
            hide()
            return
        }
        for (line in payload.split('\n')) {
            val fields = line.split('\t')
            when (fields.getOrNull(1)) {
                null -> continue
                "clear" -> shapes.clear()
                "erase" -> shapes.removeAll { it.id == fields[0] }
                // What belongs to a place on the page is wrong now.
                "moved" -> shapes.removeAll { !it.isCard }
                else -> read(fields)?.let { next ->
                    shapes.removeAll { it.id == next.id }
                    shapes.add(next)
                }
            }
        }
        main.post { refresh() }
    }

    /** Mark a place that Mesa touches. */
    fun touch(x: Float, y: Float) {
        shapes.add(Shape("", "touch", listOf(PointF(x, y)), "", colorOf("blue"), keep = false, text = ""))
        main.post { refresh() }
    }

    fun hide() {
        shapes.clear()
        main.post { refresh() }
    }

    private fun read(fields: List<String>): Shape? {
        if (fields.size < 7) return null
        val points = fields[2].split(' ').mapNotNull { point ->
            val x = point.substringBefore(',').toFloatOrNull()
            val y = point.substringAfter(',').toFloatOrNull()
            if (x == null || y == null) null else PointF(x, y)
        }
        val needed = when (fields[1]) {
            "card", "answer" -> 0
            "step", "label" -> 1
            "angle" -> 3
            else -> 2
        }
        if (points.size < needed) return null
        val color = colorOf(fields[4])
        return Shape(fields[0], fields[1], points, fields[3], color, fields[5] == "1", fields[6])
    }

    private fun wipeOld() {
        val now = SystemClock.uptimeMillis()
        shapes.removeAll { !it.keep && now >= it.born + it.lives }
        refresh()
    }

    /** Show the layer while there is something on it. */
    private fun refresh() {
        main.removeCallbacks(wipe)
        if (shapes.isEmpty()) {
            remove()
            return
        }
        if (view == null) stand()
        view?.invalidate()
        val next = shapes.filter { !it.keep }.minOfOrNull { it.born + it.lives } ?: return
        main.postAtTime(wipe, next)
    }

    private fun stand() {
        val next = DrawView(ctx)
        val layout = ClearPane.wholeScreen(WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY, clear = true)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            // Android gives touches to the app below only if the user can see through.
            layout.alpha = ctx.getSystemService(InputManager::class.java).maximumObscuringOpacityForTouch
        }
        try {
            ctx.getSystemService(WindowManager::class.java).addView(next, layout)
            view = next
        } catch (err: RuntimeException) {
            Log.w(TAG, "refused: ${err.javaClass.simpleName}")
        }
    }

    private fun remove() {
        val old = view ?: return
        view = null
        try {
            ctx.getSystemService(WindowManager::class.java).removeViewImmediate(old)
        } catch (err: RuntimeException) {
            Log.w(TAG, "already gone: ${err.javaClass.simpleName}")
        }
    }

    private fun colorOf(name: String): Int = when (name) {
        "green" -> 0xFF4E9A51.toInt()
        "blue" -> 0xFF3F7BE0.toInt()
        "yellow" -> 0xFFF0C63A.toInt()
        "orange" -> 0xFFEB8A34.toInt()
        "purple" -> 0xFF8F63DB.toInt()
        "white" -> Color.WHITE
        "black" -> 0xFF1B1118.toInt()
        else -> try {
            Color.parseColor(rgbFirst(name))
        } catch (_: IllegalArgumentException) {
            0xFFE0483C.toInt()
        }
    }

    /** Rust writes the alpha last, and Android wants it first. */
    private fun rgbFirst(name: String) =
        if (name.length == 9) "#${name.substring(7)}${name.substring(1, 7)}" else name

    @SuppressLint("ViewConstructor")
    private inner class DrawView(context: Context) : View(context) {
        private val dp = resources.displayMetrics.density
        private val place = IntArray(2)
        private val measure = PathMeasure()
        private val line = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            style = Paint.Style.STROKE
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
        }
        private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
        private val words = TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
            textSize = 16 * resources.displayMetrics.scaledDensity
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        }

        override fun onDraw(canvas: Canvas) {
            // The points count from the corner of the screen, wherever this window begins.
            getLocationOnScreen(place)
            canvas.translate(-place[0].toFloat(), -place[1].toFloat())
            val now = SystemClock.uptimeMillis()
            var isMoving = false
            for (shape in shapes) {
                val drawn = ((now - shape.born) / DRAWN_MS.toFloat()).coerceIn(0f, 1f)
                isMoving = isMoving || drawn < 1f || shape.kind == "touch"
                // Quick at first, like a hand.
                draw(canvas, shape, 1 - (1 - drawn) * (1 - drawn) * (1 - drawn))
            }
            if (isMoving) postInvalidateOnAnimation()
        }

        private fun draw(canvas: Canvas, shape: Shape, share: Float) {
            val points = shape.points
            when (shape.kind) {
                "box" -> {
                    val box = RectF(points[0].x, points[0].y, points[1].x, points[1].y).apply { sort() }
                    val round = min(14 * dp, min(box.width(), box.height()) / 2)
                    stroke(canvas, Path().apply { addRoundRect(box, round, round, Path.Direction.CW) }, shape.color, share)
                    tag(canvas, shape, box.left, box.top - GAP * dp, above = true, room = box.bottom)
                }
                "circle" -> {
                    val r = distance(points[0], points[1])
                    val (x, y) = points[0].x to points[0].y
                    stroke(canvas, Path().apply { addCircle(x, y, r, Path.Direction.CW) }, shape.color, share)
                    tag(canvas, shape, x, y - r - GAP * dp, above = true, room = y + r, centred = true)
                }
                "line" -> {
                    stroke(canvas, along(points), shape.color, share)
                    val x = (points[0].x + points[1].x) / 2
                    val y = (points[0].y + points[1].y) / 2
                    tag(canvas, shape, x, y - GAP * dp, above = true, room = y, centred = true)
                }
                "arrow" -> arrow(canvas, shape, points[0], points[1], share)
                "angle" -> angle(canvas, shape, share)
                "path" -> {
                    stroke(canvas, smooth(points), shape.color, share)
                    tag(canvas, shape, points.last().x, points.last().y + GAP * dp, above = false, room = 0f)
                }
                "step" -> badge(canvas, shape)
                "touch" -> ring(canvas, shape)
                "label" -> tag(canvas, shape, points[0].x, points[0].y, above = true, room = points[0].y)
                "card", "answer" -> card(canvas, shape)
            }
        }

        /** The first part of a line, with a light edge, so that it can be seen on everything. */
        private fun stroke(canvas: Canvas, path: Path, color: Int, share: Float) {
            val part = if (share >= 1f) path else Path().also { part ->
                measure.setPath(path, false)
                measure.getSegment(0f, measure.length * share, part, true)
            }
            line.strokeWidth = (WIDTH + 2 * EDGE) * dp
            line.color = if (isLight(color)) 0x73000000 else 0xB3FFFFFF.toInt()
            canvas.drawPath(part, line)
            line.strokeWidth = WIDTH * dp
            line.color = color
            canvas.drawPath(part, line)
        }

        private fun arrow(canvas: Canvas, shape: Shape, from: PointF, to: PointF, share: Float) {
            // A little bent, as if drawn by hand.
            val bend = PointF(
                (from.x + to.x) / 2 + (to.y - from.y) * BEND,
                (from.y + to.y) / 2 - (to.x - from.x) * BEND,
            )
            val shaft = Path().apply {
                moveTo(from.x, from.y)
                quadTo(bend.x, bend.y, to.x, to.y)
            }
            stroke(canvas, shaft, shape.color, min(1f, share / 0.7f))
            if (share > 0.7f) {
                val way = atan2(to.y - bend.y, to.x - bend.x)
                val length = min(18 * dp, distance(from, to) / 2)
                val end = { turn: Float -> PointF(to.x - length * cos(way + turn), to.y - length * sin(way + turn)) }
                stroke(canvas, along(listOf(end(0.5f), to, end(-0.5f))), shape.color, 1f)
            }
            tag(canvas, shape, from.x, from.y - GAP * dp, above = true, room = from.y, centred = true)
        }

        /** Two legs, and between them the angle with its degrees. */
        private fun angle(canvas: Canvas, shape: Shape, share: Float) {
            val (a, corner, b) = shape.points
            stroke(canvas, along(shape.points), shape.color, min(1f, share / 0.7f))
            if (share <= 0.7f) return
            val first = Math.toDegrees(atan2(a.y - corner.y, a.x - corner.x).toDouble()).toFloat()
            val second = Math.toDegrees(atan2(b.y - corner.y, b.x - corner.x).toDouble()).toFloat()
            // The shorter way round.
            val turn = ((second - first + 540) % 360) - 180
            val r = (min(distance(a, corner), distance(b, corner)) * 0.35f).coerceIn(20 * dp, 64 * dp)
            val around = RectF(corner.x - r, corner.y - r, corner.x + r, corner.y + r)
            fill.color = shape.color
            fill.alpha = 70
            canvas.drawArc(around, first, turn, true, fill)
            stroke(canvas, Path().apply { addArc(around, first, turn) }, shape.color, 1f)
            val middle = Math.toRadians((first + turn / 2).toDouble())
            val far = r + 26 * dp
            val x = corner.x + far * cos(middle).toFloat()
            val y = corner.y + far * sin(middle).toFloat()
            tag(canvas, shape, x, y + words.textSize, above = true, room = y, centred = true)
        }

        private fun ring(canvas: Canvas, shape: Shape) {
            val at = shape.points[0]
            val share = ((SystemClock.uptimeMillis() - shape.born) / TOUCH_MS.toFloat()).coerceIn(0f, 1f)
            fill.color = Color.WHITE
            fill.alpha = ((1 - share) * 160).toInt()
            canvas.drawCircle(at.x, at.y, (12 + 26 * share) * dp, fill)
            fill.color = shape.color
            fill.alpha = ((1 - share) * 255).toInt()
            canvas.drawCircle(at.x, at.y, 9 * dp, fill)
        }

        private fun badge(canvas: Canvas, shape: Shape) {
            val at = shape.points[0]
            fill.color = Color.WHITE
            canvas.drawCircle(at.x, at.y, 14 * dp, fill)
            fill.color = shape.color
            canvas.drawCircle(at.x, at.y, 12.5f * dp, fill)
            words.color = inkOn(shape.color)
            val width = words.measureText(shape.step)
            canvas.drawText(shape.step, at.x - width / 2, at.y - (words.ascent() + words.descent()) / 2, words)
        }

        /**
         * Words in a small box. It stands above `y`, or below `room` if there is no space, and
         * never leaves the screen.
         */
        private fun tag(
            canvas: Canvas, shape: Shape, x: Float, y: Float, above: Boolean, room: Float, centred: Boolean = false,
        ) {
            if (shape.text.isEmpty()) return
            val text = lay(shape.text, inkOn(shape.color), min(280 * dp, width - 48 * dp))
            val (w, h) = text.wide() + 20 * dp to text.height + 12 * dp
            val left = (if (centred) x - w / 2 else x).coerceIn(8 * dp, max(8 * dp, width - w - 8 * dp))
            val top = when {
                !above -> y
                y - h >= 32 * dp -> y - h
                else -> room + GAP * dp
            }.coerceAtMost(height - h - 8 * dp)
            fill.color = shape.color
            canvas.drawRoundRect(left, top, left + w, top + h, 12 * dp, 12 * dp, fill)
            paint(canvas, text, left + 10 * dp, top + 6 * dp)
        }

        private fun card(canvas: Canvas, shape: Shape) {
            val w = min(width - 32 * dp, 440 * dp)
            val text = lay(shape.text, Color.WHITE, w - 36 * dp)
            val (left, top) = (width - w) / 2 to 72 * dp
            fill.color = 0xEB1B1118.toInt()
            canvas.drawRoundRect(left, top, left + w, top + text.height + 32 * dp, 24 * dp, 24 * dp, fill)
            paint(canvas, text, left + 18 * dp, top + 16 * dp)
        }

        private fun lay(text: String, color: Int, most: Float): StaticLayout {
            // Each layout keeps its own colour until it is painted.
            val ink = TextPaint(words).apply { this.color = color }
            return StaticLayout.Builder.obtain(text, 0, text.length, ink, most.toInt())
                .setAlignment(Layout.Alignment.ALIGN_NORMAL)
                .setIncludePad(false)
                .build()
        }

        private fun StaticLayout.wide() = (0 until lineCount).maxOf { getLineRight(it) - getLineLeft(it) }

        private fun paint(canvas: Canvas, text: StaticLayout, x: Float, y: Float) {
            canvas.save()
            // Kurdish and Arabic begin on the right of the space that was given.
            canvas.translate(x - (0 until text.lineCount).minOf { text.getLineLeft(it) }, y)
            text.draw(canvas)
            canvas.restore()
        }

        private fun along(points: List<PointF>) = Path().apply {
            moveTo(points[0].x, points[0].y)
            points.drop(1).forEach { lineTo(it.x, it.y) }
        }

        /** Through the middles, so that it has no corners. */
        private fun smooth(points: List<PointF>) = Path().apply {
            moveTo(points[0].x, points[0].y)
            for (at in 1 until points.size - 1) {
                val (now, next) = points[at] to points[at + 1]
                quadTo(now.x, now.y, (now.x + next.x) / 2, (now.y + next.y) / 2)
            }
            lineTo(points.last().x, points.last().y)
        }

        private fun distance(a: PointF, b: PointF) = hypot(a.x - b.x, a.y - b.y)

        private fun isLight(color: Int) = Color.luminance(color) > 0.45f

        private fun inkOn(color: Int) = if (isLight(color)) 0xFF1B1118.toInt() else Color.WHITE
    }

    companion object {
        private const val TAG = "AssistantDraw"
        private const val SHAPE_MS = 10_000L
        private const val CARD_MS = 15_000L
        private const val TOUCH_MS = 650L

        /** For so long a shape is being drawn. */
        private const val DRAWN_MS = 420L

        /** In dp: a line, its light edge, and the space between a shape and its words. */
        private const val WIDTH = 4f
        private const val EDGE = 1.5f
        private const val GAP = 8f

        /** How far an arrow is bent, as a share of its length. */
        private const val BEND = 0.12f

        @SuppressLint("StaticFieldLeak") // Only the application's own context.
        @Volatile
        private var instance: AssistantDrawOverlay? = null

        @Synchronized
        fun get(ctx: Context): AssistantDrawOverlay =
            instance ?: AssistantDrawOverlay(ctx.applicationContext).also { instance = it }
    }
}
