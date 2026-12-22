package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.view.View
import android.view.ViewGroup
import kotlin.math.max

/** What the pill can show. */
internal enum class Pill { REST, HEAR, WORK, DONE, TELL, ASK }

/** The small assistant: its button, and beside it what it hears, does or answers. */
@SuppressLint("ViewConstructor")
internal class DockPill(private val ctx: Context, private val on: Actions) : ViewGroup(ctx) {
    /** What the user can do here. */
    interface Actions {
        fun openPanel(listen: Boolean)
        fun stopTask()
        fun turnOff()
        fun answer(yes: Boolean)
    }

    val shape = VoiceShape(ctx)
    private val title = LiveText(ctx, 17f, 23f, 600)
    private val answer = LiveText(ctx, 18f, 25f, 500)
    private val note = LiveText(ctx, 14f, 19f, 400)
    private val stop = IconButton(ctx, R.drawable.ic_dock_stop, 0.42f)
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
    private val askHeight = ctx.dpi(52f)

    init {
        listOf(shape, title, answer, note, stop, no, yes).forEach(::addView)
        clipChildren = false
        shape.setOnClickListener { on.openPanel(listen = true) }
        shape.setOnLongClickListener {
            on.turnOff()
            true
        }
        title.setOnClickListener { on.openPanel(listen = false) }
        answer.setOnClickListener { on.openPanel(listen = false) }
        stop.setOnClickListener { on.stopTask() }
        stop.contentDescription = "Stop"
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
        stop.look(palette.glassIn, palette.on)
        no.look(palette)
        yes.look(palette)
        requestLayout()
    }

    /** Show something else. [describe] is what a screen reader says for the button. */
    fun show(next: Pill, words: String, small: String, describe: String) {
        kind = next
        title.newest = next == Pill.HEAR
        title.lines = if (next == Pill.WORK) 2 else 3
        note.lines = if (next == Pill.ASK || next == Pill.TELL) 3 else 1
        val talks = next == Pill.TELL
        (if (talks) title else answer).apply { show("") }
        head.show(words, if (next == Pill.HEAR) 0L else WORD_APART)
        note.show(small)
        title.visibility = if (talks || next == Pill.REST) GONE else VISIBLE
        answer.visibility = if (talks) VISIBLE else GONE
        note.visibility = if (small.isEmpty()) GONE else VISIBLE
        stop.visibility = if (next == Pill.HEAR || next == Pill.WORK) VISIBLE else GONE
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
        val full = kind != Pill.DONE
        val words = if (full) room else max(head.widthIn(room), note.widthIn(room))
        val width = most - room + words
        return width to (2 * edge + rowHeight(words) + if (kind == Pill.ASK) askHeight + ctx.dpi(8f) else 0)
    }

    private fun rowHeight(words: Int): Int = max(button, textHeight(words) + 2 * ctx.dpi(5f))

    private fun textHeight(words: Int): Int = head.heightIn(words) + note.heightIn(words)

    /** What is left for words beside the buttons. */
    private fun roomIn(most: Int): Int {
        val right = if (stop.visibility == VISIBLE) stopSide + gap else ctx.dpi(12f)
        return max(1, most - 2 * edge - button - gap - right)
    }

    /** The stop button keeps to the right edge while the glass is still growing. */
    fun follow(glassWidth: Float) {
        val least = 2 * edge + button + gap + stopSide
        stop.translationX = max(glassWidth, least.toFloat()) - width
        // Until there is room for it, the words have the place.
        stop.alpha = (glassWidth / width * 4f - 3f).coerceIn(0f, 1f)
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        val height = MeasureSpec.getSize(heightSpec)
        val exact = { size: Int -> MeasureSpec.makeMeasureSpec(size, MeasureSpec.EXACTLY) }
        shape.measure(exact(button), exact(button))
        stop.measure(exact(stopSide), exact(stopSide))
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
        stop.layout(width - edge - stopSide, stopTop, width - edge, stopTop + stopSide)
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
