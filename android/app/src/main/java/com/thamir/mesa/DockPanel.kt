package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import kotlin.math.max
import kotlin.math.min

/** One thing the assistant did, or is doing. */
internal class DockStep(val words: String, val began: Long) {
    /** How long it took, once it is over. */
    var took = -1L
}

/** Everything the open panel shows. */
internal class PanelState(
    val title: String,
    val note: String,
    val heard: String,
    val answer: String,
    val wrong: Boolean,
    val steps: List<DockStep>,
    val working: Boolean,
    val quiet: String?,
    val strong: String,
)

/** The larger assistant, almost half a screen tall. */
@SuppressLint("ViewConstructor")
internal class DockPanel(private val ctx: Context, private val on: Actions) : LinearLayout(ctx) {
    /** What the user can do here. The two buttons change their meaning with their words. */
    interface Actions {
        fun makeSmall()
        fun toggleVoice()
        fun press(word: String)
    }

    val shape = VoiceShape(ctx)
    private val grip = View(ctx)
    private val title = LiveText(ctx, 23f, 27f, 800)
    private val note = LiveText(ctx, 14f, 19f, 400)
    private val heard = LiveText(ctx, 18f, 25f, 500)
    private val answer = LiveText(ctx, 18f, 25f, 500)
    private val said = LinearLayout(ctx).apply { orientation = VERTICAL }
    private val scroll = object : ScrollView(ctx) {
        override fun onMeasure(widthSpec: Int, heightSpec: Int) {
            val most = MeasureSpec.makeMeasureSpec(ctx.dpi(150f), MeasureSpec.AT_MOST)
            super.onMeasure(widthSpec, most)
        }
    }
    private val rows = List(STEPS) { StepRow(ctx) }
    private val end = LinearLayout(ctx)
    private val small = IconButton(ctx, R.drawable.ic_dock_down, 0.44f)
    private val quiet = WordButton(ctx, strong = false)
    private val strong = WordButton(ctx, strong = true)
    private var palette: MesaLook.Palette? = null
    private var wrong = false

    init {
        orientation = VERTICAL
        clipChildren = false
        clipToPadding = false
        setPadding(ctx.dpi(14f), ctx.dpi(10f), ctx.dpi(14f), ctx.dpi(14f))
        addView(grip, LayoutParams(ctx.dpi(46f), ctx.dpi(5f)).apply { gravity = Gravity.CENTER_HORIZONTAL })

        val names = LinearLayout(ctx).apply { orientation = VERTICAL }
        names.addView(title, wide())
        names.addView(note, wide())
        val top = LinearLayout(ctx).apply { gravity = Gravity.CENTER_VERTICAL }
        val round = ctx.dpi(64f)
        top.addView(shape, LayoutParams(round, round))
        top.addView(names, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = ctx.dpi(14f) })
        addView(top, below(8f))

        said.setPadding(ctx.dpi(6f), 0, ctx.dpi(6f), 0)
        said.addView(heard, wide())
        said.addView(answer, wide().apply { topMargin = ctx.dpi(4f) })
        scroll.addView(said)
        scroll.isVerticalScrollBarEnabled = false
        scroll.overScrollMode = OVER_SCROLL_NEVER
        addView(scroll, below(10f))

        rows.forEachIndexed { i, row -> addView(row, below(if (i == 0) 10f else 3f)) }

        val tall = ctx.dpi(54f)
        end.addView(small, LayoutParams(tall, tall))
        end.addView(quiet, LayoutParams(0, tall, 1f).apply { marginStart = ctx.dpi(8f) })
        end.addView(strong, LayoutParams(0, tall, 1f).apply { marginStart = ctx.dpi(8f) })
        addView(end, below(12f))

        title.lines = 1
        note.lines = 1
        heard.lines = MANY
        answer.lines = MANY
        quiet.corners(ctx.dp(27f))
        strong.corners(ctx.dp(27f))
        small.contentDescription = "Make the assistant small"
        small.setOnClickListener { on.makeSmall() }
        shape.setOnClickListener { on.toggleVoice() }
        shape.contentDescription = "Turn the microphone on or off"
        quiet.setOnClickListener { on.press(quiet.text.toString()) }
        strong.setOnClickListener { on.press(strong.text.toString()) }
        answer.accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
    }

    private fun wide() = LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT)

    private fun below(space: Float) = wide().apply { topMargin = ctx.dpi(space) }

    fun look(next: MesaLook.Palette) {
        palette = next
        listOf(title, note, heard, answer).forEach(LiveText::rescale)
        grip.background = round(next.on and 0x00FFFFFF or 0x66000000, ctx.dp(3f))
        shape.tint(next.p, next.onP)
        title.tint(next.on)
        note.tint(next.soft)
        heard.tint(next.on)
        answer.tint(if (wrong) next.bad else next.soft)
        small.look(next.glassIn, next.on)
        quiet.look(next)
        strong.look(next)
        rows.forEach { it.look(next) }
    }

    fun show(state: PanelState) {
        wrong = state.wrong
        title.show(state.title)
        note.show(state.note)
        heard.show(state.heard)
        answer.show(state.answer, WORD_APART)
        palette?.let { answer.tint(if (wrong) it.bad else it.soft) }
        heard.visibility = if (state.heard.isEmpty()) GONE else VISIBLE
        answer.visibility = if (state.answer.isEmpty()) GONE else VISIBLE
        scroll.visibility = if (state.heard.isEmpty() && state.answer.isEmpty()) GONE else VISIBLE
        val recent = state.steps.takeLast(STEPS)
        rows.forEachIndexed { i, row ->
            val step = recent.getOrNull(i)
            row.visibility = if (step == null) GONE else VISIBLE
            if (step != null) row.show(step, first = i == 0, last = i == recent.lastIndex, state.working)
        }
        quiet.visibility = if (state.quiet == null) GONE else VISIBLE
        quiet.text = state.quiet.orEmpty()
        strong.text = state.strong
        shape.working = state.working
    }

    /** Its height at [width], but never more than [most]. */
    fun heightIn(width: Int, most: Int): Int {
        measure(
            MeasureSpec.makeMeasureSpec(width, MeasureSpec.EXACTLY),
            MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED),
        )
        return min(measuredHeight, most)
    }

    /** Whether the words under a finger at [y] still have lines to scroll to. */
    fun scrollsAt(y: Float, dy: Float): Boolean =
        scroll.visibility == VISIBLE && y > scroll.top && y < scroll.bottom &&
            scroll.canScrollVertically(if (dy < 0) 1 else -1)

    private var behind = 0f

    /**
     * The glass is on its way to this height. The title rides on its upper edge and the
     * buttons on its lower one; a line in between appears once there is room for it.
     */
    fun follow(glassHeight: Float) {
        val now = glassHeight - height
        if (now == behind) return
        behind = now
        end.translationY = now
        for (row in rows) {
            val hidden = (row.bottom - (end.top + now)) / max(1, row.height)
            row.alpha = (1f - hidden).coerceIn(0f, 1f)
        }
    }

    /** Let the parts rise one after the other while the glass opens. */
    fun arrive() {
        if (MesaLook.still) return
        for (i in 0 until childCount) {
            val part = getChildAt(i)
            part.animate().cancel()
            part.alpha = 0f
            part.translationY = ctx.dp(18f)
            part.animate().alpha(1f).translationY(0f)
                .setStartDelay(24L * i)
                .setDuration(380L)
                .setInterpolator(GLIDE)
                .start()
        }
    }

    /** A line for one step: an arrow that turns while it is being done, then a tick. */
    private class StepRow(private val ctx: Context) : LinearLayout(ctx) {
        private val sign = Sign(ctx)
        private val words = TextView(ctx)
        private val time = TextView(ctx)
        private var palette: MesaLook.Palette? = null
        private var corners = 0 to 0

        init {
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = ctx.dpi(52f)
            setPadding(ctx.dpi(10f), ctx.dpi(6f), ctx.dpi(14f), ctx.dpi(6f))
            val side = ctx.dpi(36f)
            addView(sign, LayoutParams(side, side))
            addView(words, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = ctx.dpi(12f) })
            addView(time, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
            words.typeface = MesaLook.face(ctx, 600)
            words.isSingleLine = true
            words.ellipsize = TextUtils.TruncateAt.END
            time.typeface = MesaLook.face(ctx, 400)
        }

        fun look(next: MesaLook.Palette) {
            palette = next
            words.setTextColor(next.on)
            words.setTextSize(TypedValue.COMPLEX_UNIT_PX, ctx.letters(16f))
            time.setTextColor(next.soft)
            time.setTextSize(TypedValue.COMPLEX_UNIT_PX, ctx.letters(14f))
            sign.look(next)
            corners = -1 to -1
        }

        fun show(step: DockStep, first: Boolean, last: Boolean, working: Boolean) {
            words.text = step.words
            time.text = if (step.took < 0) "" else "%.1f s".format(java.util.Locale.ROOT, step.took / 1000f)
            sign.show(done = step.took >= 0 || !working)
            val shape = (if (first) 22 else 8) to (if (last) 22 else 8)
            val colour = palette?.glassIn ?: return
            if (shape == corners) return
            corners = shape
            val top = ctx.dp(shape.first.toFloat())
            val bottom = ctx.dp(shape.second.toFloat())
            background = round(colour, top, top, bottom, bottom)
        }
    }

    /** The round sign of a step. */
    private class Sign(ctx: Context) : View(ctx) {
        private val go = ctx.getDrawable(R.drawable.ic_dock_go)!!.mutate()
        private val tick = ctx.getDrawable(R.drawable.ic_dock_check)!!.mutate()
        private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
        private var palette: MesaLook.Palette? = null
        private var done = false

        fun look(next: MesaLook.Palette) {
            palette = next
            tick.setTint(next.onP)
            go.setTint(next.on)
            invalidate()
        }

        fun show(done: Boolean) {
            if (this.done == done) return
            this.done = done
            if (done && !MesaLook.still) {
                scaleX = 0.5f
                scaleY = 0.5f
                rotation = -60f
                animate().scaleX(1f).scaleY(1f).rotation(0f).setDuration(520L).setInterpolator(BOUNCE).start()
            }
            invalidate()
        }

        override fun onDraw(canvas: Canvas) {
            val look = palette ?: return
            fill.color = if (done) look.p else look.glassIn
            canvas.drawCircle(width / 2f, height / 2f, width / 2f, fill)
            val side = (width * 0.29f).toInt()
            val icon = if (done) tick else go
            icon.setBounds(width / 2 - side, height / 2 - side, width / 2 + side, height / 2 + side)
            icon.draw(canvas)
        }
    }

    private companion object {
        /** Steps shown at once. The newest are what matters. */
        const val STEPS = 3
        const val MANY = 200
        const val WORD_APART = 34L

        /** The page's `--glide`: quick at first, then it settles without passing its end. */
        val GLIDE = android.view.animation.PathInterpolator(0.2f, 0.7f, 0.1f, 1f)
        val BOUNCE = android.view.animation.OvershootInterpolator(1.6f)
    }
}
