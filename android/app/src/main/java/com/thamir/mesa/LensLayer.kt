package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PointF
import android.graphics.Rect
import android.graphics.RectF
import android.os.SystemClock
import android.text.Layout
import android.text.TextPaint
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min

/**
 * What lies on the page of another app: a translation in the place of the real text, and the
 * words the user marks. It covers the whole screen, so its points are those of the screen.
 */
@SuppressLint("ViewConstructor")
internal class LensLayer(private val ctx: Context, private val host: Host) : FrameLayout(ctx) {
    /** What the user does with marked words. */
    interface Host {
        /** Other words are marked. [done]: the finger is up. */
        fun marked(text: String, done: Boolean)
        fun translateMarked()
        fun copyMarked(text: String)
        fun askMarked()
        /** A tap where there is nothing to mark. */
        fun leaveMarking()
    }

    /** One text whose letters can be marked. */
    private class Words(val text: String, val places: Array<RectF?>, whole: Rect? = null) {
        val box = whole?.let(::RectF) ?: RectF().apply { places.forEach { place -> place?.let(::union) } }
        val rtl = text.firstOrNull { it.isLetter() }?.let { Character.getDirectionality(it) in RTL } == true
    }

    /** A place in the text: the letter [at] of text number [text]. */
    private data class Spot(val text: Int, val at: Int) : Comparable<Spot> {
        override fun compareTo(other: Spot) = compareValuesBy(this, other, Spot::text, Spot::at)
    }

    private enum class Grip { NONE, START, END, WORDS }

    private val usual = TextPaint(Paint.ANTI_ALIAS_FLAG)
    private val back = Paint(Paint.ANTI_ALIAS_FLAG)
    private val mark = Paint(Paint.ANTI_ALIAS_FLAG)
    private val handle = Paint(Paint.ANTI_ALIAS_FLAG)
    private val hint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }

    /** Goes around marks and hints, so that they can be seen on their own colour too. */
    private val rim = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
    private var front = 0
    private var night = false
    private val shape = Path()
    private val row = RectF()
    private val origin = IntArray(2)
    private val slop = ViewConfiguration.get(ctx).scaledTouchSlop

    /** The translation, newest state. */
    var patches: List<LensPatch> = emptyList()
        private set

    /** The user looks at the original for a moment, or the page moves. */
    private var hidden = false

    /** The glass of the assistant lies here, and must not be covered. */
    private val glass = Rect()
    private val hole = Path()

    // ---- marking ----
    private var texts: List<Words> = emptyList()
    private var start: Spot? = null
    private var end: Spot? = null
    private var grip = Grip.NONE
    private val down = PointF()
    private var moved = false
    private val menu = LinearLayout(ctx)

    /** Words can be marked now. */
    var marking = false
        private set

    init {
        setWillNotDraw(false)
        clipChildren = false
        hint.strokeWidth = ctx.dp(1.5f)
        rim.strokeWidth = ctx.dp(1f)
        setUpMenu()
        look()
    }

    fun look() {
        night = ctx.isNight()
        val colours = MesaLook.page(ctx)
        back.color = colours.back
        front = colours.front
        mark.color = colours.mark
        handle.color = colours.strong
        hint.color = colours.strong and 0x00FFFFFF or 0x4D000000
        rim.color = if (night) 0x73000000 else 0x99FFFFFF.toInt()
        menu.background = round(colours.menu, ctx.dp(26f))
        for (i in 0 until menu.childCount) {
            val item = menu.getChildAt(i) as TextView
            item.setTextColor(colours.onMenu)
            item.compoundDrawablesRelative.forEach { it?.setTint(colours.onMenu) }
        }
        invalidate()
    }

    // ---- the translation ----

    /** Lay [next] over the page. Those that were there already do not fade in again. */
    fun show(next: List<LensPatch>) {
        val now = SystemClock.uptimeMillis()
        val before = patches.associateBy { it.block.text }
        next.forEach { it.since = before[it.block.text]?.since ?: now }
        patches = next
        hidden = false
        if (night != ctx.isNight()) look()
        animate().cancel()
        if (alpha < 1f) animate().alpha(1f).setDuration(BACK_MS).start()
        invalidate()
    }

    /** The page moves under it, or the user wants to see the original. */
    fun fade() {
        if (hidden) return
        hidden = true
        animate().cancel()
        animate().alpha(0f).setDuration(if (MesaLook.still) 0L else AWAY_MS).start()
    }

    /** Nothing moved after all. */
    fun comeBack() {
        if (!hidden) return
        hidden = false
        animate().cancel()
        animate().alpha(1f).setDuration(BACK_MS).start()
    }

    /** Leave this part of the screen to the assistant. */
    fun leaveFree(place: Rect?, round: Float) {
        hole.rewind()
        if (place == null) {
            glass.setEmpty()
        } else {
            glass.set(place)
            val corner = min(round, min(place.width(), place.height()) / 2f)
            hole.addRoundRect(RectF(place), corner, corner, Path.Direction.CW)
        }
        invalidate()
    }

    override fun onDraw(canvas: Canvas) {
        getLocationOnScreen(origin)
        canvas.save()
        canvas.translate(-origin[0].toFloat(), -origin[1].toFloat())
        if (!glass.isEmpty) canvas.clipOutPath(hole)
        val now = SystemClock.uptimeMillis()
        var coming = false
        for (patch in patches) {
            val share = if (MesaLook.still) 1f else ((now - patch.since) / COME_MS).coerceIn(0f, 1f)
            if (share < 1f) coming = true
            patch.draw(canvas, back, front, ctx.dp(8f), share)
        }
        if (marking) drawMarks(canvas)
        canvas.restore()
        if (coming) postInvalidateOnAnimation()
    }

    // ---- marking words ----

    /** Let the user mark words of [blocks], or of their translation where there is one. */
    fun beginMarking(blocks: List<LensBlock>) {
        if (night != ctx.isNight()) look()
        val translated = patches.associateBy { it.block.text }
        texts = blocks.mapNotNull { block ->
            val patch = translated[block.text]
            val words = when {
                patch != null -> Words(patch.words, patch.places())
                else -> block.places()?.let { Words(block.text, it) } ?: Words(block.text, guessed(block), block.view)
            }
            words.takeIf { !it.box.isEmpty }
        }
        start = null
        end = null
        marking = true
        menu.visibility = GONE
        invalidate()
    }

    fun endMarking() {
        marking = false
        texts = emptyList()
        start = null
        end = null
        menu.visibility = GONE
        invalidate()
    }

    /** Where the letters must be, for an app that does not tell. */
    private fun guessed(block: LensBlock): Array<RectF?> {
        val paint = TextPaint(usual)
        paint.textSize = block.letterSize(paint, ctx.letters(16f))
        val how = if (block.centred) Layout.Alignment.ALIGN_CENTER else Layout.Alignment.ALIGN_NORMAL
        val tight = LensBlock.layout(block.text, paint, block.view.width(), how, Int.MAX_VALUE)
        val apart = max(0f, (block.view.height() - tight.height) / tight.lineCount.toFloat())
        val built = LensBlock.layout(block.text, paint, block.view.width(), how, Int.MAX_VALUE, apart)
        val places = LensPatch.letters(built, block.text.length, block.view.left.toFloat(), block.view.top.toFloat())
        // It can only be too tall. The rest is not on the screen.
        places.forEachIndexed { i, place -> if (place != null && place.top > block.view.bottom) places[i] = null }
        return places
    }

    private fun drawMarks(canvas: Canvas) {
        val from = start
        val to = end
        if (from == null || to == null) {
            for (text in texts) {
                row.set(text.box)
                row.inset(-ctx.dp(5f), -ctx.dp(3f))
                canvas.drawRoundRect(row, ctx.dp(8f), ctx.dp(8f), hint)
                row.inset(-ctx.dp(1.25f), -ctx.dp(1.25f))
                canvas.drawRoundRect(row, ctx.dp(9.25f), ctx.dp(9.25f), rim)
            }
            return
        }
        for (number in from.text..to.text) {
            val text = texts[number]
            val first = if (number == from.text) from.at else 0
            val last = if (number == to.text) to.at else text.places.lastIndex
            row.setEmpty()
            for (i in first..last) {
                val place = text.places[i] ?: continue
                if (!row.isEmpty && (place.centerY() > row.bottom || place.centerY() < row.top)) {
                    drawRow(canvas)
                    row.setEmpty()
                }
                if (row.isEmpty) row.set(place) else row.union(place)
            }
            if (!row.isEmpty) drawRow(canvas)
        }
        handleAt(Grip.START)?.let { drawHandle(canvas, it, toRight = false) }
        handleAt(Grip.END)?.let { drawHandle(canvas, it, toRight = true) }
    }

    private fun drawRow(canvas: Canvas) {
        row.inset(-2f, 0f)
        canvas.drawRoundRect(row, ctx.dp(4f), ctx.dp(4f), mark)
        canvas.drawRoundRect(row, ctx.dp(4f), ctx.dp(4f), rim)
    }

    /** The point where a handle touches the text. */
    private fun handleAt(which: Grip): PointF? {
        val spot = (if (which == Grip.START) start else end) ?: return null
        val text = texts[spot.text]
        val place = text.places[spot.at] ?: return null
        val left = (which == Grip.START) != text.rtl
        return PointF(if (left) place.left else place.right, place.bottom)
    }

    /** A drop that hangs under the line, with its point at the text. */
    private fun drawHandle(canvas: Canvas, at: PointF, toRight: Boolean) {
        val r = ctx.dp(HANDLE)
        val side = if (toRight) 1f else -1f
        shape.rewind()
        shape.addCircle(at.x + side * r, at.y + r, r, Path.Direction.CW)
        val inner = at.x + side * r
        shape.addRect(min(at.x, inner), at.y, max(at.x, inner), at.y + r, Path.Direction.CW)
        canvas.drawPath(shape, handle)
    }

    /** The letter nearest to a finger. Being in the right line matters more than the distance. */
    private fun spotAt(x: Float, y: Float): Spot? {
        var best: Spot? = null
        var least = Float.MAX_VALUE
        texts.forEachIndexed { number, text ->
            if (y < text.box.top - FAR && y < text.box.top - text.box.height()) return@forEachIndexed
            text.places.forEachIndexed { i, place ->
                if (place != null) {
                    val dx = max(0f, max(place.left - x, x - place.right))
                    val dy = max(0f, max(place.top - y, y - place.bottom))
                    val away = dx + dy * 5f
                    if (away < least) {
                        least = away
                        best = Spot(number, i)
                    }
                }
            }
        }
        return best
    }

    private fun textAt(x: Float, y: Float): Int {
        val near = ctx.dp(8f)
        return texts.indexOfFirst {
            x > it.box.left - near && x < it.box.right + near && y > it.box.top - near && y < it.box.bottom + near
        }
    }

    /** The word around a letter. */
    private fun wordAt(spot: Spot): Pair<Spot, Spot> {
        val text = texts[spot.text].text
        val words = java.text.BreakIterator.getWordInstance()
        words.setText(text)
        val end = words.following(spot.at.coerceAtMost(text.lastIndex)).let { if (it < 0) text.length else it }
        val start = words.previous().coerceAtLeast(0)
        return Spot(spot.text, start) to Spot(spot.text, max(start, end - 1))
    }

    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (!marking) return false
        val x = event.rawX
        val y = event.rawY
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                down.set(x, y)
                moved = false
                grip = gripAt(x, y)
            }
            MotionEvent.ACTION_MOVE -> {
                if (!moved && hypot(x - down.x, y - down.y) < slop) return true
                if (!moved && grip == Grip.NONE && textAt(down.x, down.y) >= 0) {
                    // Pulling over the words marks them.
                    spotAt(down.x, down.y)?.let(::wordAt)?.let { (first, last) ->
                        start = first
                        end = last
                        grip = Grip.WORDS
                        anchor = first to last
                    }
                }
                moved = true
                menu.visibility = GONE
                pull(x, y)
            }
            MotionEvent.ACTION_UP -> {
                if (!moved && grip == Grip.NONE) tap(x, y) else tell(done = true)
                grip = Grip.NONE
            }
            MotionEvent.ACTION_CANCEL -> {
                tell(done = true)
                grip = Grip.NONE
            }
        }
        return true
    }

    /** The word at which pulling over the text began. */
    private var anchor: Pair<Spot, Spot>? = null

    private fun gripAt(x: Float, y: Float): Grip {
        val r = ctx.dp(HANDLE)
        fun far(which: Grip): Float {
            val at = handleAt(which) ?: return Float.MAX_VALUE
            val side = if (which == Grip.START) -r else r
            return hypot(x - at.x - side, y - at.y - r)
        }
        val first = far(Grip.START)
        val last = far(Grip.END)
        return when {
            min(first, last) > ctx.dp(30f) -> Grip.NONE
            first < last -> Grip.START
            else -> Grip.END
        }
    }

    private fun pull(x: Float, y: Float) {
        // A handle hangs under its line, and so does the finger that holds it.
        val under = if (grip == Grip.START || grip == Grip.END) ctx.dp(HANDLE * 2.4f) else 0f
        val spot = spotAt(x, y - under) ?: return
        val first = start ?: return
        val last = end ?: return
        when (grip) {
            Grip.START -> if (spot <= last) start = spot else {
                start = last
                end = spot
                grip = Grip.END
            }
            Grip.END -> if (spot >= first) end = spot else {
                end = first
                start = spot
                grip = Grip.START
            }
            Grip.WORDS -> {
                val (from, to) = anchor ?: return
                val (left, right) = wordAt(spot)
                start = minOf(from, left)
                end = maxOf(to, right)
            }
            Grip.NONE -> return
        }
        tell(done = false)
        invalidate()
    }

    private fun tap(x: Float, y: Float) {
        val number = textAt(x, y)
        if (number < 0) {
            if (start == null) return host.leaveMarking()
            start = null
            end = null
            menu.visibility = GONE
            host.marked("", true)
        } else {
            val places = texts[number].places
            start = Spot(number, places.indexOfFirst { it != null })
            end = Spot(number, places.indexOfLast { it != null })
            tell(done = true)
        }
        invalidate()
    }

    private fun tell(done: Boolean) {
        val text = markedText()
        if (text.isEmpty()) return
        host.marked(text, done)
        if (done) placeMenu()
    }

    private fun markedText(): String {
        val from = start ?: return ""
        val to = end ?: return ""
        return (from.text..to.text).joinToString("\n") { number ->
            val text = texts[number].text
            val first = if (number == from.text) from.at else 0
            val last = if (number == to.text) to.at + 1 else text.length
            text.substring(first, last.coerceIn(first, text.length))
        }.trim()
    }

    // ---- what can be done with them ----

    private fun setUpMenu() {
        menu.gravity = Gravity.CENTER_VERTICAL
        menu.setPadding(ctx.dpi(6f), 0, ctx.dpi(6f), 0)
        menu.elevation = ctx.dp(6f)
        val add = { words: String, picture: Int, act: () -> Unit ->
            val item = TextView(ctx)
            item.text = words
            item.typeface = MesaLook.face(ctx, 600)
            item.setTextSize(android.util.TypedValue.COMPLEX_UNIT_PX, ctx.letters(15f))
            item.gravity = Gravity.CENTER_VERTICAL
            item.setPadding(ctx.dpi(12f), 0, ctx.dpi(12f), 0)
            item.compoundDrawablePadding = ctx.dpi(7f)
            val icon = ctx.getDrawable(picture)!!.mutate()
            icon.setBounds(0, 0, ctx.dpi(19f), ctx.dpi(19f))
            item.setCompoundDrawablesRelative(icon, null, null, null)
            item.setOnClickListener { act() }
            menu.addView(item, LinearLayout.LayoutParams(LayoutParams.WRAP_CONTENT, ctx.dpi(48f)))
        }
        add("Translate", R.drawable.ic_dock_translate) { host.translateMarked() }
        add("Copy", R.drawable.ic_dock_copy) { host.copyMarked(markedText()) }
        add("Ask", R.drawable.ic_dock_ask) { host.askMarked() }
        menu.visibility = GONE
        addView(menu, LayoutParams(LayoutParams.WRAP_CONTENT, LayoutParams.WRAP_CONTENT))
    }

    /** Under the marked words if there is room, or else above them. */
    private fun placeMenu() {
        val from = start ?: return
        val to = end ?: return
        val first = texts[from.text].places[from.at] ?: return
        val last = texts[to.text].places[to.at] ?: return
        val free = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED)
        menu.measure(free, free)
        val side = ctx.dp(12f)
        val under = last.bottom + ctx.dp(HANDLE * 2 + 8f)
        val lowest = (if (glass.isEmpty) height else glass.top) - menu.measuredHeight - side
        val above = first.top - menu.measuredHeight - side
        val y = if (under <= lowest) under else max(ctx.dp(44f), min(above, lowest))
        val x = texts[from.text].box.left.coerceIn(side, max(side, width - menu.measuredWidth - side))
        menu.translationX = x - origin[0]
        menu.translationY = y - origin[1]
        menu.visibility = VISIBLE
        if (!MesaLook.still) {
            menu.alpha = 0f
            menu.animate().alpha(1f).setDuration(120L).start()
        }
    }

    private companion object {
        const val HANDLE = 10f
        const val FAR = 400f
        const val AWAY_MS = 70L
        const val BACK_MS = 140L
        const val COME_MS = 220f
        val RTL = setOf(
            Character.DIRECTIONALITY_RIGHT_TO_LEFT,
            Character.DIRECTIONALITY_RIGHT_TO_LEFT_ARABIC,
        )
    }
}
