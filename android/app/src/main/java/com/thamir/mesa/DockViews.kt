package com.thamir.mesa

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.os.SystemClock
import android.text.Layout
import android.text.SpannableString
import android.text.Spanned
import android.text.StaticLayout
import android.text.TextPaint
import android.text.TextUtils
import android.text.style.CharacterStyle
import android.text.style.UpdateAppearance
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.TextView
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.cos
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sin

/** Letters of the floating assistant grow with the phone's setting, but not out of the pill. */
private const val MOST_SCALE = 1.25f

internal fun Context.dp(value: Float): Float = value * resources.displayMetrics.density

internal fun Context.dpi(value: Float): Int = (dp(value) + 0.5f).toInt()

internal fun Context.letters(value: Float): Float =
    dp(value) * resources.configuration.fontScale.coerceIn(0.9f, MOST_SCALE)

/** A filled shape with round corners. */
internal fun round(colour: Int, vararg corners: Float): GradientDrawable = GradientDrawable().apply {
    setColor(colour)
    when (corners.size) {
        1 -> cornerRadius = corners[0]
        // Top left, top right, bottom right, bottom left.
        else -> cornerRadii = FloatArray(8) { corners[it / 2] }
    }
}

/**
 * The assistant's button: a soft shape with nine waves. They grow with the voice, and the
 * shape turns while the assistant works. It draws nothing while nothing happens.
 */
internal class VoiceShape(private val ctx: Context) : View(ctx) {
    private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
    private val shape = Path()
    private var icon: Drawable = ctx.getDrawable(R.drawable.ic_dock_mic)!!.mutate()
    private var iconColour = 0
    private val again = Runnable { invalidate() }

    private var swell = REST_SWELL
    private var wanted = REST_SWELL
    private var turn = 0f
    private var spin = 0f
    private var last = 0L

    /** The glass draws it now, on the way between the button and the panel. */
    var lent = false
        set(value) {
            if (field == value) return
            field = value
            invalidate()
        }

    /** What the assistant is there for now. */
    var picture = R.drawable.ic_dock_mic
        set(value) {
            if (field == value) return
            field = value
            icon = ctx.getDrawable(value)!!.mutate()
            icon.setTint(iconColour)
            invalidate()
        }

    /** Go on from where [other] is. */
    fun like(other: VoiceShape) {
        swell = other.swell
        wanted = other.wanted
        turn = other.turn
        spin = other.spin
        last = other.last
    }

    /** The assistant is busy: the shape turns. */
    var working = false
        set(value) {
            if (field == value) return
            field = value
            wake()
        }

    fun tint(shapeColour: Int, iconColour: Int) {
        fill.color = shapeColour
        this.iconColour = iconColour
        icon.setTint(iconColour)
        invalidate()
    }

    /** Loudness from 0 to 1. */
    fun hear(level: Float) {
        val now = REST_SWELL + level.coerceIn(0f, 1f) * MORE_SWELL
        if (now <= REST_SWELL + 0.004f) return
        wanted = max(wanted, now)
        wake()
    }

    private fun wake() {
        removeCallbacks(again)
        postInvalidateOnAnimation()
    }

    override fun onDraw(canvas: Canvas) {
        if (!lent) paint(canvas)
    }

    fun paint(canvas: Canvas) {
        val now = SystemClock.uptimeMillis()
        val frames = ((now - last).coerceIn(1L, 50L)) / FRAME_MS
        last = now
        val quiet = MesaLook.still
        val pace = if (working && !quiet) WORKING_SPIN else 0f
        spin += (pace - spin) * min(1f, 0.08f * frames)
        swell += (wanted - swell) * min(1f, 0.2f * frames)
        wanted += (REST_SWELL - wanted) * min(1f, 0.05f * frames)
        turn += (spin + (swell - REST_SWELL) * 0.12f) * frames

        val half = min(width, height) / 2f
        val far = half * 0.93f
        shape.rewind()
        for (step in 0 until POINTS) {
            val angle = step * 2.0 * PI / POINTS
            val reach = far * (1f + swell * cos(WAVES * angle).toFloat()) / (1f + swell)
            val x = width / 2f + reach * cos(angle + turn).toFloat()
            val y = height / 2f + reach * sin(angle + turn).toFloat()
            if (step == 0) shape.moveTo(x, y) else shape.lineTo(x, y)
        }
        shape.close()
        canvas.drawPath(shape, fill)
        val side = (half * 0.44f).toInt()
        val cx = width / 2
        val cy = height / 2
        icon.setBounds(cx - side, cy - side, cx + side, cy + side)
        icon.draw(canvas)

        val waving = abs(swell - REST_SWELL) > 0.003f || abs(wanted - REST_SWELL) > 0.003f
        when {
            waving -> postInvalidateOnAnimation()
            // The model may need the phone's whole strength: a slow turn needs few frames.
            spin > 0.0015f -> postDelayed(again, TURN_MS)
            else -> spin = 0f
        }
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(again)
        super.onDetachedFromWindow()
    }

    private companion object {
        const val POINTS = 90
        const val WAVES = 9
        const val REST_SWELL = 0.05f
        const val MORE_SWELL = 0.17f
        const val WORKING_SPIN = 0.026f
        const val FRAME_MS = 1000f / 60f
        const val TURN_MS = 24L
    }
}

/** Words that arrive one after the other, each rising a little into its place. */
internal class LiveText(
    private val ctx: Context,
    private val size: Float,
    private val line: Float,
    weight: Int,
) : View(ctx) {
    private val paint = TextPaint(Paint.ANTI_ALIAS_FLAG).apply {
        typeface = MesaLook.face(ctx, weight)
    }
    private var text = SpannableString("")
    private var laid: StaticLayout? = null
    private var moving = false

    /** The most lines shown. */
    var lines = 1
        set(value) {
            if (field != value) laid = null
            field = value
        }

    /** With too many lines, show the newest words instead of the first ones. */
    var newest = false
        set(value) {
            if (field != value) laid = null
            field = value
        }

    /** The words shown. */
    val shown: String
        get() = text.toString()

    init {
        rescale()
    }

    fun rescale() {
        paint.textSize = ctx.letters(size)
        laid = null
    }

    fun tint(colour: Int) {
        paint.color = colour
        invalidate()
    }

    /** Show [next]. Only words that were not there before arrive, [apart] milliseconds apart. */
    fun show(next: String, apart: Long = 0L) {
        val before = shown
        if (before == next) return
        val fresh = SpannableString(next)
        if (!MesaLook.still && next.isNotEmpty()) {
            var from = next.commonPrefixWith(before).length
            if (from < next.length) from = next.lastIndexOf(' ', from) + 1
            var start = SystemClock.uptimeMillis()
            for (word in Regex("\\S+").findAll(next, from)) {
                fresh.setSpan(
                    Arriving(start),
                    word.range.first,
                    word.range.last + 1,
                    Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                )
                start += apart
            }
            // Words still on their way go on from where they are.
            text.getSpans(0, before.length, Arriving::class.java).forEach { old ->
                val end = text.getSpanEnd(old)
                if (end <= from) {
                    fresh.setSpan(old, text.getSpanStart(old), end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                }
            }
            moving = true
        }
        text = fresh
        laid = null
        contentDescription = next
        requestLayout()
        invalidate()
    }

    private fun layout(width: Int): StaticLayout {
        laid?.takeIf { it.width == width }?.let { return it }
        val built = StaticLayout.Builder.obtain(text, 0, text.length, paint, max(1, width))
            .setAlignment(Layout.Alignment.ALIGN_NORMAL)
            .setIncludePad(false)
            .setLineSpacing(extra(), 1f)
            .setBreakStrategy(Layout.BREAK_STRATEGY_SIMPLE)
        if (!newest) {
            built.setMaxLines(lines).setEllipsize(TextUtils.TruncateAt.END)
        }
        return built.build().also { laid = it }
    }

    /** What is missing between the typeface's own line height and the wanted one. */
    private fun extra(): Float {
        val own = paint.fontMetrics.run { descent - ascent }
        return ctx.letters(line) - own
    }

    /** How wide the words are when they may take [most]. */
    fun widthIn(most: Int): Int {
        if (text.isEmpty()) return 0
        val built = layout(most)
        var widest = 0f
        for (i in 0 until built.lineCount) widest = max(widest, built.getLineWidth(i))
        return min(most, ceil(widest).toInt() + 1)
    }

    fun heightIn(width: Int): Int {
        if (text.isEmpty()) return 0
        return (min(layout(width).lineCount, lines) * ctx.letters(line)).toInt()
    }

    override fun onMeasure(widthSpec: Int, heightSpec: Int) {
        val width = MeasureSpec.getSize(widthSpec)
        setMeasuredDimension(width, heightIn(width))
    }

    override fun onDraw(canvas: Canvas) {
        if (text.isEmpty()) return
        val now = SystemClock.uptimeMillis()
        val arriving = text.getSpans(0, text.length, Arriving::class.java)
        moving = false
        for (word in arriving) if (word.at(now, ctx.dp(RISE))) moving = true
        val built = layout(width)
        canvas.save()
        val hidden = max(0, built.lineCount - lines)
        // The extra space of a line belongs above its letters as well as below.
        canvas.translate(0f, extra() / 2f - if (hidden > 0) built.getLineTop(hidden).toFloat() else 0f)
        if (hidden > 0) {
            canvas.clipRect(0, built.getLineTop(hidden), width, built.height + ctx.dpi(RISE))
        }
        built.draw(canvas)
        canvas.restore()
        if (moving) postInvalidateOnAnimation()
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        info.className = TextView::class.java.name
        info.text = shown
    }

    /** A word on its way into its place. */
    private class Arriving(private val start: Long) : CharacterStyle(), UpdateAppearance {
        private var there = 0f
        private var below = 0f

        /** Whether it is still on its way at [now]. */
        fun at(now: Long, rise: Float): Boolean {
            val part = ((now - start) / ARRIVE_MS).coerceIn(0f, 1f)
            there = min(1f, part * 1.8f)
            below = rise * (1f - part) * (1f - part) * (1f - part)
            return part < 1f
        }

        override fun updateDrawState(paint: TextPaint) {
            paint.alpha = (paint.alpha * there).toInt()
            paint.baselineShift += below.toInt()
        }
    }

    private companion object {
        const val ARRIVE_MS = 380f
        const val RISE = 9f
    }
}

/** A button with a word on it. It becomes more square under the finger. */
internal class WordButton(private val ctx: Context, private val strong: Boolean) : TextView(ctx) {
    private var colour = 0
    private var corners = floatArrayOf(0f)
    private val shape = round(0, 0f)
    private val press = Spring()
    private var last = 0L

    init {
        gravity = Gravity.CENTER
        typeface = MesaLook.face(ctx, 700)
        isSingleLine = true
        ellipsize = TextUtils.TruncateAt.END
        setPadding(ctx.dpi(12f), 0, ctx.dpi(12f), 0)
        background = shape
        isClickable = true
        isAllCaps = false
        accessibilityDelegate = object : AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.className = android.widget.Button::class.java.name
            }
        }
    }

    /** Corners at the top left, top right, bottom right and bottom left. */
    fun corners(vararg all: Float) {
        corners = all
        reshape()
    }

    fun look(palette: MesaLook.Palette) {
        colour = if (strong) palette.p else palette.glassIn
        setTextColor(if (strong) palette.onP else palette.on)
        setTextSize(TypedValue.COMPLEX_UNIT_PX, ctx.letters(16f))
        shape.setColor(colour)
    }

    private fun reshape() {
        val pressed = press.at / 100f
        val small = ctx.dp(14f)
        shape.cornerRadii = FloatArray(8) {
            val corner = corners[(it / 2) % corners.size]
            max(0f, corner + (small - corner) * pressed)
        }
    }

    override fun setPressed(pressed: Boolean) {
        val was = isPressed
        super.setPressed(pressed)
        if (was == pressed) return
        press.goal = if (pressed) 100f else 0f
        last = 0L
        postInvalidateOnAnimation()
    }

    override fun onDraw(canvas: Canvas) {
        if (!press.resting) {
            val now = SystemClock.uptimeMillis()
            press.step(if (last == 0L) 0.008f else (now - last) / 1000f)
            last = now
            reshape()
            postInvalidateOnAnimation()
        }
        super.onDraw(canvas)
    }
}

/** A round button with a picture on it. */
internal class IconButton(ctx: Context, picture: Int, private val part: Float) : View(ctx) {
    private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
    private var icon: Drawable = ctx.getDrawable(picture)!!.mutate()
    private var shown = picture
    private var front = 0

    init {
        isClickable = true
        accessibilityDelegate = object : AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.className = android.widget.Button::class.java.name
            }
        }
    }

    /** Another picture on the same button. */
    fun show(picture: Int) {
        if (picture == shown) return
        shown = picture
        icon = context.getDrawable(picture)!!.mutate()
        icon.setTint(front)
        invalidate()
    }

    fun look(back: Int, front: Int) {
        this.front = front
        fill.color = back
        icon.setTint(front)
        invalidate()
    }

    override fun setPressed(pressed: Boolean) {
        super.setPressed(pressed)
        val to = if (pressed) 0.9f else 1f
        animate().scaleX(to).scaleY(to).setDuration(if (pressed) 90L else 220L).start()
    }

    override fun onDraw(canvas: Canvas) {
        canvas.drawCircle(width / 2f, height / 2f, min(width, height) / 2f, fill)
        val side = (min(width, height) * part / 2f).toInt()
        icon.setBounds(width / 2 - side, height / 2 - side, width / 2 + side, height / 2 + side)
        icon.draw(canvas)
    }
}
