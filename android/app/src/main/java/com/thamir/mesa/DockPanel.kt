package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.PointF
import android.os.Build
import android.text.Editable
import android.text.InputType
import android.text.TextUtils
import android.text.TextWatcher
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.LinearLayout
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
    val talk: List<Said>,
    val steps: List<DockStep>,
    val working: Boolean,
    val quiet: String?,
    val strong: String,
    /** It waits for a yes, so nothing else is asked. */
    val asks: Boolean,
)

/** The larger assistant, almost half a screen tall. */
@SuppressLint("ViewConstructor")
internal class DockPanel(private val ctx: Context, private val on: Actions) : LinearLayout(ctx) {
    /** What the user can do here. The two buttons change their meaning with their words. */
    interface Actions : DockTalk.Actions {
        fun makeSmall()
        fun startTyping()
        fun typed()
        fun send(words: String)
        fun toggleVoice()
        fun press(word: String)
        fun choose(chip: DockChips.Chip)
    }

    val shape = VoiceShape(ctx)
    private val grip = View(ctx)
    private val title = LiveText(ctx, 23f, 27f, 800)
    private val note = LiveText(ctx, 14f, 19f, 400)
    private val talk = DockTalk(ctx, on)

    /** What can be asked for with one tap, as long as nothing was said. */
    private val offers = LinearLayout(ctx)
    private val rows = List(STEPS) { StepRow(ctx) }
    private val head = LinearLayout(ctx)
    private val typing = LinearLayout(ctx)
    val field = EditText(ctx)
    private val send = IconButton(ctx, R.drawable.ic_dock_send, 0.46f)
    private val end = LinearLayout(ctx)
    private val small = IconButton(ctx, R.drawable.ic_dock_down, 0.44f)
    private val quiet = WordButton(ctx, strong = false)
    private val strong = WordButton(ctx, strong = true)
    private var palette: MesaLook.Palette? = null

    /** The user has pulled it up, to read more. */
    var tall = false

    init {
        orientation = VERTICAL
        clipChildren = false
        clipToPadding = false
        setPadding(ctx.dpi(14f), ctx.dpi(10f), ctx.dpi(14f), ctx.dpi(14f))
        addView(grip, LayoutParams(ctx.dpi(46f), ctx.dpi(5f)).apply { gravity = Gravity.CENTER_HORIZONTAL })

        val names = LinearLayout(ctx).apply { orientation = VERTICAL }
        names.addView(title, wide())
        names.addView(note, wide())
        head.gravity = Gravity.CENTER_VERTICAL
        val round = ctx.dpi(64f)
        head.addView(shape, LayoutParams(round, round))
        head.addView(names, LayoutParams(0, LayoutParams.WRAP_CONTENT, 1f).apply { marginStart = ctx.dpi(14f) })
        addView(head, below(8f))

        addView(talk, below(8f))
        DockChips.FIRST.forEachIndexed { i, chip ->
            val button = WordButton(ctx, strong = false)
            button.text = chip.words
            button.corners(ctx.dp(22f))
            button.setOnClickListener { on.choose(chip) }
            offers.addView(button, LayoutParams(0, ctx.dpi(46f), 1f).apply { if (i > 0) marginStart = ctx.dpi(8f) })
        }
        addView(offers, below(12f))

        rows.forEachIndexed { i, row -> addView(row, below(if (i == 0) 10f else 3f)) }

        setUpField()
        addView(typing, below(12f))

        val tall = ctx.dpi(54f)
        end.addView(small, LayoutParams(tall, tall))
        end.addView(quiet, LayoutParams(0, tall, 1f).apply { marginStart = ctx.dpi(8f) })
        end.addView(strong, LayoutParams(0, tall, 1f).apply { marginStart = ctx.dpi(8f) })
        addView(end, below(8f))

        title.lines = 1
        note.lines = 1
        quiet.corners(ctx.dp(27f))
        strong.corners(ctx.dp(27f))
        small.contentDescription = "Make the assistant small"
        small.setOnClickListener { on.makeSmall() }
        shape.setOnClickListener { on.toggleVoice() }
        shape.contentDescription = "Turn the microphone on or off"
        quiet.setOnClickListener { on.press(quiet.text.toString()) }
        strong.setOnClickListener { on.press(strong.text.toString()) }
    }

    /** Writing instead of speaking. */
    private fun setUpField() {
        typing.gravity = Gravity.CENTER_VERTICAL
        typing.addView(field, LayoutParams(0, ctx.dpi(52f), 1f))
        val side = ctx.dpi(44f)
        typing.addView(send, LayoutParams(side, side).apply { marginEnd = ctx.dpi(4f) })
        field.background = null
        field.setPadding(ctx.dpi(20f), 0, ctx.dpi(8f), 0)
        field.typeface = MesaLook.face(ctx, 400)
        field.hint = "Type a task or a question"
        field.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or
            InputType.TYPE_TEXT_FLAG_AUTO_CORRECT
        field.imeOptions = EditorInfo.IME_ACTION_SEND or EditorInfo.IME_FLAG_NO_FULLSCREEN
        field.setOnEditorActionListener { _, _, _ ->
            on.send(field.text.toString())
            true
        }
        field.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(text: CharSequence?, at: Int, before: Int, after: Int) = Unit
            override fun onTextChanged(text: CharSequence?, at: Int, before: Int, after: Int) = Unit
            override fun afterTextChanged(text: Editable?) {
                showSend()
                on.typed()
            }
        })
        // The window can only take the keyboard once it was asked to.
        field.setOnTouchListener { _, event ->
            if (event.actionMasked == MotionEvent.ACTION_UP) on.startTyping()
            false
        }
        send.contentDescription = "Send"
        send.setOnClickListener { on.send(field.text.toString()) }
        showSend()
    }

    private fun showSend() {
        val ready = field.text.isNotBlank()
        send.alpha = if (ready) 1f else 0f
        send.isEnabled = ready
    }

    private fun wide() = LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT)

    private fun below(space: Float) = wide().apply { topMargin = ctx.dpi(space) }

    fun look(next: MesaLook.Palette) {
        palette = next
        listOf(title, note).forEach(LiveText::rescale)
        talk.look(next)
        for (i in 0 until offers.childCount) (offers.getChildAt(i) as WordButton).look(next)
        grip.background = round(next.on and 0x00FFFFFF or 0x66000000, ctx.dp(3f))
        shape.tint(next.p, next.onP)
        title.tint(next.on)
        note.tint(next.soft)
        typing.background = round(next.glassIn, ctx.dp(26f))
        field.setTextColor(next.on)
        field.setHintTextColor(next.soft)
        field.highlightColor = next.p and 0x00FFFFFF or 0x55000000
        field.setTextSize(TypedValue.COMPLEX_UNIT_PX, ctx.letters(17f))
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            field.textCursorDrawable = round(next.p, ctx.dp(1f)).apply { setSize(ctx.dpi(2f), ctx.dpi(22f)) }
        }
        send.look(next.p, next.onP)
        small.look(next.glassIn, next.on)
        quiet.look(next)
        strong.look(next)
        rows.forEach { it.look(next) }
    }

    fun show(state: PanelState) {
        title.show(state.title)
        note.show(state.note)
        val silent = state.talk.isEmpty()
        talk.show(state.talk)
        talk.visibility = if (silent) GONE else VISIBLE
        offers.visibility = if (silent && !state.asks && !state.working) VISIBLE else GONE
        field.hint = if (silent) "Type a task or a question" else "Ask more"
        val recent = state.steps.takeLast(STEPS)
        rows.forEachIndexed { i, row ->
            val step = recent.getOrNull(i)
            row.visibility = if (step == null) GONE else VISIBLE
            if (step != null) row.show(step, first = i == 0, last = i == recent.lastIndex, state.working)
        }
        quiet.visibility = if (state.quiet == null) GONE else VISIBLE
        quiet.text = state.quiet.orEmpty()
        strong.text = state.strong
        typing.visibility = if (state.asks) GONE else VISIBLE
        shape.working = state.working
    }

    /** The middle of the voice's shape, from the panel's upper left corner. */
    fun shapeSpot(into: PointF) {
        into.set(head.left + shape.left + shape.width / 2f, head.top + shape.top + shape.height / 2f)
    }

    /** Its height at [width], but never more than [most]. */
    fun heightIn(width: Int, most: Int): Int {
        val wide = MeasureSpec.makeMeasureSpec(width, MeasureSpec.EXACTLY)
        val free = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        val wanted = if (tall) DockTalk.TALL else DockTalk.USUAL
        talk.most = wanted
        talk.forceLayout()
        measure(wide, free)
        if (measuredHeight > most) {
            // The conversation can be scrolled. The buttons under it have to stay in sight.
            talk.most = max(LEAST_TALK, wanted - (measuredHeight - most) / ctx.dp(1f))
            talk.forceLayout()
            measure(wide, free)
        }
        return min(measuredHeight, most)
    }

    /** Whether the words under a finger at [y] still have lines to scroll to. */
    fun scrollsAt(y: Float, dy: Float): Boolean =
        talk.visibility == VISIBLE && y > talk.top && y < talk.bottom &&
            talk.canScrollVertically(if (dy < 0) 1 else -1)

    private var behind = 0f

    /**
     * The glass is on its way to this height. The title rides on its upper edge, the field and
     * the buttons on its lower one. Everything appears once there is room for it.
     */
    fun follow(glassHeight: Float) {
        val now = glassHeight - height
        if (now == behind) return
        behind = now
        val low = (if (typing.visibility == VISIBLE) typing.top else end.top) + now
        typing.translationY = now
        end.translationY = now
        typing.alpha = roomFor(typing, head.bottom - now)
        end.alpha = roomFor(end, head.bottom - now)
        for (part in rows + talk + offers) {
            val hidden = (part.bottom - low) / max(1, part.height)
            part.alpha = (1f - hidden).coerceIn(0f, 1f)
        }
    }

    /** How much of a part of the lower edge can be seen below [y]. */
    private fun roomFor(part: View, y: Float): Float =
        ((part.top - y) / ctx.dp(24f) + 1f).coerceIn(0f, 1f)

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
        const val LEAST_TALK = 72f

        val BOUNCE = android.view.animation.OvershootInterpolator(1.6f)
    }
}
