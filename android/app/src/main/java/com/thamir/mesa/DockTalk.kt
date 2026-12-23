package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Rect
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.ScrollView
import kotlin.math.min

/** One thing that was said, by the user or by the assistant. */
internal data class Said(
    val mine: Boolean,
    val words: String,
    val wrong: Boolean = false,
    /** More of it is coming. */
    val live: Boolean = false,
)

/** The conversation on the open panel, in bubbles as in the chat. */
@SuppressLint("ViewConstructor")
internal class DockTalk(private val ctx: Context, private val on: Actions) : ScrollView(ctx) {
    interface Actions {
        fun speak(words: String)
        fun copy(words: String)
        fun translate(words: String)
    }

    private val list = LinearLayout(ctx).apply {
        orientation = LinearLayout.VERTICAL
        clipChildren = false
    }
    private val bubbles = List(MOST) { Bubble(ctx) }
    private val acts = LinearLayout(ctx)
    private val buttons = listOf(
        IconButton(ctx, R.drawable.ic_dock_speak, 0.52f),
        IconButton(ctx, R.drawable.ic_dock_copy, 0.5f),
        IconButton(ctx, R.drawable.ic_dock_translate, 0.52f),
    )
    private var palette: MesaLook.Palette? = null
    private var shown: List<Said> = emptyList()
    private var answer = ""

    /** The last question stays at the top, until the user scrolls. */
    private var follows = true

    /** The most room it takes, in dp. */
    var most = USUAL

    init {
        isVerticalScrollBarEnabled = false
        overScrollMode = OVER_SCROLL_NEVER
        bubbles.forEach { bubble ->
            bubble.visibility = GONE
            list.addView(bubble, line(6f))
        }
        val names = listOf("Read aloud", "Copy", "Translate")
        val deeds = listOf<(String) -> Unit>(on::speak, on::copy, on::translate)
        buttons.forEachIndexed { i, button ->
            button.contentDescription = names[i]
            button.setOnClickListener { deeds[i](answer) }
            val side = ctx.dpi(40f)
            acts.addView(button, LinearLayout.LayoutParams(side, side).apply { marginEnd = ctx.dpi(6f) })
        }
        list.addView(acts, line(4f))
        addView(list)
    }

    private fun line(space: Float) = LinearLayout.LayoutParams(
        LinearLayout.LayoutParams.MATCH_PARENT,
        LinearLayout.LayoutParams.WRAP_CONTENT,
    ).apply { topMargin = ctx.dpi(space) }

    fun look(next: MesaLook.Palette) {
        palette = next
        bubbles.forEach { it.look(next) }
        buttons.forEach { it.look(0, next.soft) }
    }

    /** Show the newest of [talk]. */
    fun show(talk: List<Said>) {
        val next = talk.takeLast(MOST)
        if (next == shown) return
        if (next.lastOrNull()?.mine == true) follows = true
        shown = next
        bubbles.forEachIndexed { i, bubble ->
            val said = next.getOrNull(i)
            bubble.visibility = if (said == null) GONE else VISIBLE
            if (said != null) bubble.show(said)
        }
        val last = next.lastOrNull()
        answer = last?.takeIf { !it.mine && !it.live && !it.wrong }?.words.orEmpty()
        acts.visibility = if (answer.isEmpty()) GONE else VISIBLE
        // A long answer is read from its beginning, not from its end.
        post(::keepUp)
    }

    private fun keepUp() {
        if (follows && shown.isNotEmpty()) scrollTo(0, topOfLast())
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (event.actionMasked == MotionEvent.ACTION_MOVE) follows = false
        return super.onTouchEvent(event)
    }

    private fun topOfLast(): Int {
        val at = (shown.lastIndex downTo 0).firstOrNull { shown[it].mine } ?: 0
        return bubbles[at].top
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val room = MeasureSpec.makeMeasureSpec(ctx.dpi(most), MeasureSpec.AT_MOST)
        super.onMeasure(widthSpec, room)
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        // The panel lets its parts draw outside of themselves, and this one must not.
        clipBounds = Rect(0, 0, w, h)
        post(::keepUp)
    }

    /** A bubble that is as wide as its words. */
    private class Bubble(private val ctx: Context) : ViewGroup(ctx) {
        private val text = LiveText(ctx, 17f, 24f, 480)
        private var palette: MesaLook.Palette? = null
        private var said = Said(mine = false, words = "")
        private val sides = ctx.dpi(16f)
        private val ends = ctx.dpi(11f)

        init {
            text.lines = MANY
            addView(text)
            setPadding(0, 0, 0, 0)
            text.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }

        fun look(next: MesaLook.Palette) {
            palette = next
            text.rescale()
            paint()
        }

        fun show(next: Said) {
            val turned = next.mine != said.mine
            said = next
            if (turned) text.show("")
            text.show(next.words, if (next.mine || next.live) 0L else WORD_APART)
            paint()
            requestLayout()
        }

        private fun paint() {
            val look = palette ?: return
            val big = ctx.dp(22f)
            val small = ctx.dp(7f)
            background = null
            text.background = null
            text.tint(
                when {
                    said.mine -> look.onP
                    said.wrong -> look.bad
                    else -> look.on
                },
            )
            fill = if (said.mine) round(look.p, big, big, small, big) else round(look.glassIn, big, big, big, small)
            setWillNotDraw(false)
            invalidate()
        }

        private var fill = round(0, 0f)

        override fun onDraw(canvas: android.graphics.Canvas) {
            fill.setBounds(text.left - sides, 0, text.right + sides, height)
            fill.draw(canvas)
        }

        override fun onMeasure(widthSpec: Int, heightSpec: Int) {
            val width = MeasureSpec.getSize(widthSpec)
            val room = (width * (if (said.mine) 0.82f else 0.94f)).toInt() - 2 * sides
            val words = min(room, text.widthIn(room))
            text.measure(MeasureSpec.makeMeasureSpec(words, MeasureSpec.EXACTLY), heightSpec)
            setMeasuredDimension(width, text.measuredHeight + 2 * ends)
        }

        override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
            val left = if (said.mine) r - l - sides - text.measuredWidth else sides
            text.layout(left, ends, left + text.measuredWidth, ends + text.measuredHeight)
        }
    }

    companion object {
        /** Bubbles that can be seen. The page in Mesa has all of them. */
        private const val MOST = 8
        private const val MANY = 400
        private const val WORD_APART = 24L
        const val USUAL = 250f

        /** When the panel is pulled up. */
        const val TALL = 560f
    }
}
