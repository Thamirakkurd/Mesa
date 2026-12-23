package com.thamir.mesa

import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.RectF
import android.text.Layout
import android.text.StaticLayout
import android.text.TextDirectionHeuristics
import android.text.TextPaint
import android.text.TextUtils
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min
import org.json.JSONArray
import org.json.JSONObject

/** A paragraph, title or label of the page, as the engine tells it. */
internal class LensBlock(from: JSONObject) {
    val text: String = from.getString("t")
    /** Where its letters are. */
    val words: Rect = rect(from.getJSONArray("b"))
    /** The room its app gives it. */
    val view: Rect = rect(from.getJSONArray("v"))
    val line = from.optInt("h")
    val lines = from.optInt("n")
    private val size = from.optInt("s")
    val cut = from.optBoolean("cut")
    private val letters: JSONArray? = from.optJSONArray("c")

    /** Letters stand in the middle of a button, and at the side of a paragraph. */
    val centred: Boolean
        get() = view.width() > words.width() * 1.15f &&
            abs(view.exactCenterX() - words.exactCenterX()) < view.width() * 0.02f

    /**
     * The size of its letters. Apps tell the height of a line, which can have any space around
     * the letters, so the text itself has to agree: it needs as many lines as it has there.
     */
    fun letterSize(paint: TextPaint, usual: Float): Float {
        if (line <= 0) return if (size > 0) size.toFloat() else min(usual, view.height() / LINE)
        var guess = line / LINE
        if (lines <= 1 || cut) return guess
        val width = max(1, view.width())
        repeat(TRIES) {
            paint.textSize = guess
            val built = layout(text, paint, width, Layout.Alignment.ALIGN_NORMAL, Int.MAX_VALUE)
            if (built.lineCount <= lines) return guess
            guess *= 0.95f
        }
        return guess
    }

    /** The place of every letter on the screen, null for one that cannot be seen. */
    fun places(): Array<RectF?>? {
        val flat = letters ?: return null
        if (flat.length() != text.length * 4) return null
        return Array(text.length) { i ->
            val at = i * 4
            val place = RectF(
                flat.getInt(at).toFloat(),
                flat.getInt(at + 1).toFloat(),
                flat.getInt(at + 2).toFloat(),
                flat.getInt(at + 3).toFloat(),
            )
            place.takeIf { it.height() > 0f }
        }
    }

    companion object {
        /** The height of a line of the usual typeface, for letters of size 1. */
        const val LINE = 1.172f
        private const val TRIES = 12

        fun rect(sides: JSONArray) =
            Rect(sides.getInt(0), sides.getInt(1), sides.getInt(2), sides.getInt(3))

        fun layout(
            text: String,
            paint: TextPaint,
            width: Int,
            how: Layout.Alignment,
            most: Int,
        ): StaticLayout = StaticLayout.Builder.obtain(text, 0, text.length, paint, max(1, width))
            .setAlignment(how)
            .setIncludePad(false)
            .setTextDirection(TextDirectionHeuristics.FIRSTSTRONG_LTR)
            .setMaxLines(most)
            .setEllipsize(TextUtils.TruncateAt.END)
            .build()
    }
}

/**
 * A translation in the place of its text. It has the size of the real letters where it fits.
 * Longer ones first become a little smaller, then grow into free room below, and only then
 * become really small.
 */
internal class LensPatch(
    val block: LensBlock,
    val words: String,
    paint: TextPaint,
    usual: Float,
    /** The places of all other texts. */
    others: List<Rect>,
    private val screen: Rect,
    private val gap: Float,
) {
    private val paint = TextPaint(paint)
    private val built: StaticLayout
    private val left: Float
    private val top: Float

    /** What it covers. */
    val place = RectF()

    /** When it first appeared, to let it come softly. */
    var since = 0L

    init {
        val size = block.letterSize(this.paint, usual)
        val right = roomRight(others)
        val width = if (block.lines > 1 || block.lines == 0) {
            block.view.width()
        } else {
            // A short label may become wider, up to its neighbour.
            this.paint.textSize = size
            val wanted = ceil(Layout.getDesiredWidth(words, this.paint)).toInt() + 1
            wanted.coerceIn(block.words.width(), max(block.words.width(), right - block.words.left))
        }
        val low = roomBelow(others)
        var chosen: StaticLayout? = null
        for ((share, most) in listOf(1f to block.words.height(), 0.9f to block.words.height(), 0.9f to low, 0.72f to low)) {
            this.paint.textSize = size * share
            val spot = lay(width, Int.MAX_VALUE)
            if (spot.height <= most + size * 0.15f) {
                chosen = spot
                break
            }
        }
        built = chosen ?: lay(width, max(1, (low / this.paint.fontSpacing).toInt()))
        var widest = 0f
        for (i in 0 until built.lineCount) widest = max(widest, built.getLineWidth(i))
        val from = if (block.centred) {
            block.words.exactCenterX() - width / 2f
        } else {
            (if (block.lines > 1 || block.lines == 0) block.view.left else block.words.left).toFloat()
        }
        left = from.coerceIn(0f, max(0f, screen.right - width - 1f))
        // One short line stands in the middle of the old one.
        top = if (built.height < block.words.height() && block.lines <= 1) {
            block.words.exactCenterY() - built.height / 2f
        } else {
            block.words.top.toFloat()
        }
        var first = Float.MAX_VALUE
        for (i in 0 until built.lineCount) first = min(first, built.getLineLeft(i))
        place.set(left + first, top, left + first + widest, top + built.height)
        place.union(RectF(block.words))
        place.inset(-gap, -gap * 0.55f)
    }

    private fun lay(width: Int, most: Int) = LensBlock.layout(
        words,
        paint,
        width,
        if (block.centred) Layout.Alignment.ALIGN_CENTER else Layout.Alignment.ALIGN_NORMAL,
        most,
    )

    /** How far down it may go: to the next text under it. */
    private fun roomBelow(others: List<Rect>): Int {
        val next = others.filter {
            it.top >= block.words.bottom - 2 && it.left < block.view.right && it.right > block.view.left
        }.minOfOrNull { it.top } ?: screen.bottom
        val most = block.words.height() * 2 + ceil(gap * 4).toInt()
        return (next - block.words.top - ceil(gap).toInt()).coerceIn(block.words.height(), most)
    }

    /** How far right a label may go: to its neighbour or the edge of its row. */
    private fun roomRight(others: List<Rect>): Int {
        val next = others.filter {
            it.left >= block.words.right && it.top < block.words.bottom && it.bottom > block.words.top
        }.minOfOrNull { it.left } ?: screen.right
        return next - ceil(gap * 2).toInt()
    }

    fun draw(canvas: Canvas, back: Paint, front: Int, round: Float, share: Float) {
        val strength = back.alpha
        back.alpha = (strength * share).toInt()
        canvas.drawRoundRect(place, round, round, back)
        back.alpha = strength
        paint.color = front
        paint.alpha = (255 * share).toInt()
        canvas.save()
        canvas.translate(left, top)
        built.draw(canvas)
        canvas.restore()
    }

    /** Where every letter of the translation is, to mark some of them. */
    fun places(): Array<RectF?> = letters(built, words.length, left, top)

    companion object {
        /** The places of the letters of a text that is laid out at [left], [top]. */
        fun letters(built: Layout, length: Int, left: Float, top: Float): Array<RectF?> =
            Array(length) { i ->
                val row = built.getLineForOffset(i)
                val end = built.getLineEnd(row)
                val start = built.getPrimaryHorizontal(i)
                val next = when {
                    i + 1 < end -> built.getPrimaryHorizontal(i + 1)
                    built.getParagraphDirection(row) == Layout.DIR_RIGHT_TO_LEFT -> built.getLineLeft(row)
                    else -> built.getLineRight(row)
                }
                RectF(
                    left + min(start, next),
                    top + built.getLineTop(row),
                    left + max(start, next),
                    top + built.getLineBottom(row),
                )
            }
    }
}
