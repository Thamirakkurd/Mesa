package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.view.View
import android.view.ViewGroup
import kotlin.math.max

/** What the pill can show. */
internal enum class Pill {
    REST, HEAR, WORK, DONE, TELL, ASK,

    /** It was just opened, and waits for the first words. */
    OPEN,

    /** A translation lies on the page. */
    LENS,

    /** The user marks words on the page. */
    MARK,

    /** Mesa plays a game. It takes as little of the screen as it can. */
    GAME,
}

/** What the pill says and offers. */
internal data class PillWords(
    val words: String,
    val note: String = "",
    /** A button with a word on it, if there is one. */
    val button: String = "",
)

/** The small assistant: its button, and beside it what it hears, does or answers. */
@SuppressLint("ViewConstructor")
internal class DockPill(private val ctx: Context, private val on: Actions) : ViewGroup(ctx) {
    /** What the user can do here. */
    interface Actions {
        /** The round button was tapped. */
        fun shapeTapped()
        fun wordsTapped()
        /** The button with a word on it. */
        fun buttonTapped()
        fun startWriting()
        fun stopTask()
        fun turnOff()
        fun answer(yes: Boolean)
    }

    val shape = VoiceShape(ctx)
    private val title = LiveText(ctx, 17f, 23f, 600)
    private val answer = LiveText(ctx, 18f, 25f, 500)
    private val note = LiveText(ctx, 14f, 19f, 400)
    private val stop = IconButton(ctx, R.drawable.ic_dock_stop, 0.42f)
    private val close = IconButton(ctx, R.drawable.ic_dock_close, 0.46f)
    private val keys = IconButton(ctx, R.drawable.ic_dock_keys, 0.5f)
    private val word = WordButton(ctx, strong = false)

    /** What stands at the right edge, from left to right. */
    private val tail = listOf(word, keys, stop, close)
    private val no = WordButton(ctx, strong = false)
    private val yes = WordButton(ctx, strong = true)

    var kind = Pill.REST
        private set

    /** The words of an answer or a question get more room than a step. */
    private val head: LiveText
        get() = if (kind == Pill.TELL) answer else title

    private val edge: Int
        get() = ctx.dpi(if (kind == Pill.REST) 6f else 8f)
    private val button = ctx.dpi(56f)
    private val stopSide = ctx.dpi(48f)
    private val gap = ctx.dpi(12f)
    private val apart = ctx.dpi(6f)
    private val askHeight = ctx.dpi(52f)

    init {
        (listOf(shape, title, answer, note, no, yes) + tail).forEach(::addView)
        clipChildren = false
        shape.setOnClickListener { on.shapeTapped() }
        shape.setOnLongClickListener {
            on.turnOff()
            true
        }
        listOf(title, answer, note).forEach { text -> text.setOnClickListener { on.wordsTapped() } }
        stop.setOnClickListener { on.stopTask() }
        stop.contentDescription = "Stop"
        close.setOnClickListener { on.stopTask() }
        close.contentDescription = "Close"
        keys.setOnClickListener { on.startWriting() }
        keys.contentDescription = "Write"
        word.setOnClickListener { on.buttonTapped() }
        word.corners(stopSide / 2f)
        no.text = "No"
        no.setOnClickListener { on.answer(false) }
        yes.text = "Yes"
        yes.setOnClickListener { on.answer(true) }
        val outer = ctx.dp(26f)
        val inner = ctx.dp(12f)
        no.corners(outer, inner, inner, outer)
        yes.corners(inner, outer, outer, inner)
        title.lines = 3
        answer.lines = 7
        note.lines = 1
        title.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        answer.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }

    fun look(palette: MesaLook.Palette) {
        listOf(title, answer, note).forEach(LiveText::rescale)
        shape.tint(palette.p, palette.onP)
        title.tint(palette.on)
        answer.tint(palette.on)
        note.tint(palette.soft)
        listOf(stop, close, keys).forEach { it.look(palette.glassIn, palette.on) }
        word.look(palette)
        no.look(palette)
        yes.look(palette)
        requestLayout()
    }

    /** Show something else. [describe] is what a screen reader says for the button. */
    fun show(next: Pill, text: PillWords, describe: String) {
        kind = next
        val (words, small, button) = text
        title.newest = next == Pill.HEAR
        title.lines = when (next) {
            Pill.LENS, Pill.OPEN, Pill.GAME -> 1
            Pill.WORK, Pill.MARK -> 2
            else -> 3
        }
        note.lines = when (next) {
            Pill.ASK, Pill.TELL -> 3
            Pill.OPEN, Pill.MARK, Pill.GAME -> 2
            else -> 1
        }
        val talks = next == Pill.TELL
        (if (talks) title else answer).apply { show("") }
        head.show(words, if (next == Pill.HEAR) 0L else WORD_APART)
        note.show(small)
        title.visibility = if (talks || next == Pill.REST) GONE else VISIBLE
        answer.visibility = if (talks) VISIBLE else GONE
        note.visibility = if (small.isEmpty()) GONE else VISIBLE
        shape.picture = when (next) {
            Pill.LENS -> R.drawable.ic_dock_translate
            Pill.MARK -> R.drawable.ic_dock_select
            Pill.GAME -> R.drawable.ic_dock_play
            else -> R.drawable.ic_dock_mic
        }
        val seen = { yes: Boolean -> if (yes) VISIBLE else GONE }
        word.text = button
        word.visibility = seen(button.isNotEmpty())
        keys.visibility = seen(next == Pill.OPEN || next == Pill.MARK)
        stop.visibility = seen(next == Pill.HEAR || next == Pill.WORK || next == Pill.LENS || next == Pill.GAME)
        close.visibility = seen(next == Pill.MARK)
        val asks = if (next == Pill.ASK) VISIBLE else GONE
        no.visibility = asks
        yes.visibility = asks
        shape.contentDescription = describe
        requestLayout()
    }

    /** The size it wants when it may be [most] wide. */
    fun sizeIn(most: Int): Pair<Int, Int> {
        if (kind == Pill.REST) return (button + 2 * edge) to (button + 2 * edge)
        val room = roomIn(most)
        // From hearing to working only the words change. The glass stands still.
        val full = kind != Pill.DONE && kind != Pill.GAME
        val words = if (full) room else max(head.widthIn(room), note.widthIn(room))
        val width = most - room + words
        return width to (2 * edge + rowHeight(words) + if (kind == Pill.ASK) askHeight + ctx.dpi(8f) else 0)
    }

    private fun rowHeight(words: Int): Int = max(button, textHeight(words) + 2 * ctx.dpi(5f))

    private fun textHeight(words: Int): Int = head.heightIn(words) + note.heightIn(words)

    /** What is left for words beside the buttons. */
    private fun roomIn(most: Int): Int {
        val right = tailWidth()
        return max(1, most - 2 * edge - button - gap - if (right > 0) right + gap else ctx.dpi(12f))
    }

    private fun wide(part: View): Int {
        if (part !== word) return stopSide
        val free = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        word.measure(free, MeasureSpec.makeMeasureSpec(stopSide, MeasureSpec.EXACTLY))
        return word.measuredWidth
    }

    private fun tailWidth(): Int {
        val seen = tail.filter { it.visibility == VISIBLE }
        return seen.sumOf(::wide) + apart * max(0, seen.size - 1)
    }

    /** The buttons keep to the right edge while the glass is still growing. */
    fun follow(glassWidth: Float) {
        val least = 2 * edge + button + gap + tailWidth()
        // Until there is room for them, the words have the place.
        val share = (glassWidth / width * 4f - 3f).coerceIn(0f, 1f)
        for (part in tail) {
            part.translationX = max(glassWidth, least.toFloat()) - width
            part.alpha = share
        }
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        val height = MeasureSpec.getSize(heightSpec)
        val exact = { size: Int -> MeasureSpec.makeMeasureSpec(size, MeasureSpec.EXACTLY) }
        shape.measure(exact(button), exact(button))
        for (part in tail) part.measure(exact(wide(part)), exact(stopSide))
        val words = roomIn(width)
        for (text in listOf(title, answer, note)) text.measure(exact(words), exact(0))
        val half = max(1, (width - 2 * edge - ctx.dpi(4f)) / 2)
        no.measure(exact(half), exact(askHeight))
        yes.measure(exact(half), exact(askHeight))
        setMeasuredDimension(width, height)
    }

    override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
        val width = r - l
        val words = roomIn(width)
        val row = if (kind == Pill.REST) button else rowHeight(words)
        // The buttons keep to the bottom of a long text, where the thumb is.
        val low = edge + row - button
        shape.layout(edge, low, edge + button, low + button)
        val stopTop = low + (button - stopSide) / 2
        var right = width - edge
        for (part in tail.asReversed()) {
            if (part.visibility != VISIBLE) continue
            part.layout(right - part.measuredWidth, stopTop, right, stopTop + stopSide)
            right -= part.measuredWidth + apart
        }
        val left = edge + button + gap
        var top = edge + (row - textHeight(words)) / 2
        val tall = head.heightIn(words)
        head.layout(left, top, left + words, top + tall)
        top += tall
        note.layout(left, top, left + words, top + note.heightIn(words))
        val askTop = edge + row + ctx.dpi(8f)
        no.layout(edge, askTop, edge + no.measuredWidth, askTop + askHeight)
        yes.layout(width - edge - yes.measuredWidth, askTop, width - edge, askTop + askHeight)
    }

    private companion object {
        const val WORD_APART = 34L
    }
}
