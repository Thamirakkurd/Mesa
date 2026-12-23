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

    /** Its end or its beginning cannot be seen. */
    var cut = from.optBoolean("cut")
        private set
    val begun = from.optBoolean("begun")
    private val button = from.optBoolean("btn")
    private val letters: JSONArray? = from.optJSONArray("c")

    /** Letters stand in the middle of a button, and at the side of a paragraph. */
    val centred: Boolean
        get() = button || view.width() > words.width() * 1.15f &&
            abs(view.exactCenterX() - words.exactCenterX()) < view.width() * 0.02f

    /** One line, such as a title or the word on a button. */
    fun single(size: Float): Boolean =
        button || if (lines > 0) lines == 1 && !cut && !begun else words.height() < size * 2f

    /**
     * The size of its letters. Apps tell the height of a line, which can have any space around
     * the letters, so the text itself has to agree: it needs as many lines as it has there.
     */
    fun letterSize(paint: TextPaint, usual: Float): Float {
        if (button) return min(usual, view.height() * ON_BUTTON)
        if (line <= 0) return if (size > 0) size.toFloat() else fitted(paint, usual)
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

    /** Nothing is known but the room: the size with which the text fills it. */
    private fun fitted(paint: TextPaint, usual: Float): Float {
        var small = usual * 0.6f
        var large = usual * 3f
        repeat(TRIES) {
            val size = (small + large) / 2f
            paint.textSize = size
            val built = layout(text, paint, max(1, view.width()), Layout.Alignment.ALIGN_NORMAL, Int.MAX_VALUE)
            if (built.lineCount * size * USUAL_LINE <= view.height()) small = size else large = size
        }
        if (small > usual * LEAST) return small
        // So small is no text. Most of it must be beyond the edge of the screen.
        cut = true
        return usual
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

        /** The smallest letters that pages have, compared to the usual ones. */
        private const val LEAST = 0.7f

        /** How much of a button's height its letters take, mostly. */
        private const val ON_BUTTON = 0.42f

        /** The same with the space that most pages have between their lines. */
        private const val USUAL_LINE = 1.38f

        fun rect(sides: JSONArray) =
            Rect(sides.getInt(0), sides.getInt(1), sides.getInt(2), sides.getInt(3))

        fun layout(
            text: String,
            paint: TextPaint,
            width: Int,
            how: Layout.Alignment,
            most: Int,
            apart: Float = 0f,
        ): StaticLayout = StaticLayout.Builder.obtain(text, 0, text.length, paint, max(1, width))
            .setAlignment(how)
            .setLineSpacing(apart, 1f)
            .setIncludePad(false)
            .setTextDirection(TextDirectionHeuristics.FIRSTSTRONG_LTR)
            .setMaxLines(most)
            .setEllipsize(TextUtils.TruncateAt.END)
            .build()
    }
}

/**
 * A translation in the place of its text, with letters of the same size where it fits.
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

    /** Extra space of a line. Half of it belongs above the letters. */
    private var apart = 0f

    /** What it covers. */
    val place = RectF()

    /** When it first appeared, to let it come softly. */
    var since = 0L

    init {
        val size = block.letterSize(this.paint, usual)
        if (block.single(size)) {
            val (from, width) = roomFor(size, others)
            built = lay(width, 1)
            left = from
            top = block.words.exactCenterY() - built.height / 2f
        } else {
            built = paragraph(size, roomBelow(others))
            left = block.view.left.toFloat()
            // Of a text whose beginning was scrolled away, the end stays in its place.
            top = if (block.begun) {
                block.words.bottom - built.height.toFloat()
            } else {
                block.words.top + apart / 2f
            }
        }
        var first = Float.MAX_VALUE
        var last = 0f
        for (i in 0 until built.lineCount) {
            first = min(first, built.getLineLeft(i))
            last = max(last, built.getLineRight(i))
        }
        place.set(left + first, top, left + last, top + built.height)
        if (block.begun) place.top = max(place.top, block.words.top.toFloat())
        place.union(RectF(block.words))
        place.inset(-gap, -gap * 0.55f)
    }

    private fun lay(width: Int, most: Int, apart: Float = 0f) = LensBlock.layout(
        words,
        paint,
        width,
        if (block.centred) Layout.Alignment.ALIGN_CENTER else Layout.Alignment.ALIGN_NORMAL,
        most,
        apart,
    )

    private fun paragraph(size: Float, low: Int): StaticLayout {
        val width = block.view.width()
        val spot = fitting(size, low)
        // The space between the lines that the page has, as far as there is room for it.
        val free = block.words.height() - spot.height
        if (block.begun || free <= spot.lineCount) return spot
        apart = min(free / spot.lineCount.toFloat(), paint.textSize * 0.4f)
        return lay(width, spot.lineCount, apart)
    }

    /** Longer words first become a little smaller, then go on below, and then really small. */
    private fun fitting(size: Float, low: Int): StaticLayout {
        val own = block.words.height()
        if (block.begun || block.cut) {
            // Only a part of it is on the screen, and says nothing about how long it may be.
            paint.textSize = size
            val rows = ((own + size * 0.3f) / paint.fontSpacing).toInt()
            return lay(block.view.width(), if (block.begun) Int.MAX_VALUE else max(1, rows))
        }
        for ((share, most) in listOf(1f to own, 0.9f to own, 0.9f to low, 0.72f to low)) {
            paint.textSize = size * share
            val spot = lay(block.view.width(), Int.MAX_VALUE)
            if (spot.height <= most + size * 0.15f) return spot
        }
        return lay(block.view.width(), max(1, (low / paint.fontSpacing).toInt()))
    }

    /**
     * Where a label begins and how wide it may be. It stays inside its button, or grows
     * towards the side that is free.
     */
    private fun roomFor(size: Float, others: List<Rect>): Pair<Float, Int> {
        val old = block.words
        val beside = others.filter { it.top < old.bottom && it.bottom > old.top }
        val far = (beside.filter { it.left >= old.right }.minOfOrNull { it.left } ?: screen.right) - 2 * gap
        val near = (beside.filter { it.right <= old.left }.maxOfOrNull { it.right } ?: 0) + 2 * gap
        val right = max(0f, far - old.right)
        val left = max(0f, old.left - near)
        val inside = max(old.width().toFloat(), block.view.width() - 2 * gap)
        val outside = if (block.centred) {
            max(inside, old.width() + 2 * min(left, right))
        } else {
            old.width() + max(left, right)
        }
        val steps = if (block.centred) {
            listOf(1f to inside, 0.84f to inside, 0.84f to outside, 0.7f to outside)
        } else {
            listOf(1f to outside, 0.84f to outside, 0.7f to outside)
        }
        var width = outside
        for ((share, most) in steps) {
            paint.textSize = size * share
            val wanted = Layout.getDesiredWidth(words, paint) + 1f
            width = min(wanted, most)
            if (wanted <= most) break
        }
        val whole = ceil(width).toInt()
        val from = when {
            block.centred -> old.exactCenterX() - whole / 2f
            whole <= old.width() + right -> old.left.toFloat()
            else -> old.right - whole.toFloat()
        }
        return from to max(1, whole)
    }

    /** How far down it may go: to the next text under it. */
    private fun roomBelow(others: List<Rect>): Int {
        val next = others.filter {
            it.top >= block.words.bottom - 2 && it.left < block.view.right && it.right > block.view.left
        }.minOfOrNull { it.top } ?: screen.bottom
        val most = block.words.height() * 2 + ceil(gap * 4).toInt()
        return (next - block.words.top - ceil(gap).toInt()).coerceIn(block.words.height(), most)
    }

    fun draw(canvas: Canvas, back: Paint, front: Int, round: Float, share: Float) {
        val strength = back.alpha
        back.alpha = (strength * share).toInt()
        canvas.drawRoundRect(place, round, round, back)
        back.alpha = strength
        paint.color = front
        paint.alpha = (255 * share).toInt()
        canvas.save()
        if (block.begun) canvas.clipRect(place)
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
