package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Outline
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.Rect
import android.graphics.drawable.GradientDrawable
import android.os.SystemClock
import android.text.TextUtils
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.VelocityTracker
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.view.WindowManager
import android.view.animation.PathInterpolator
import android.widget.TextView
import com.thamir.mesa.driver.ScreenState
import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * The assistant's second screen in a small window, while the user goes on using the phone.
 *
 * It can be moved, and pushed to the edge until only a strip is left. A tap makes it bigger,
 * and there the user can take the app over. All of it runs on the main thread.
 */
internal class SecondWindow(private val ctx: Context, private val on: Actions) {
    interface Actions {
        /** End what the assistant is doing. */
        fun stopSecond()
        /** Bring the app to the phone's own screen. */
        fun takeOver()
    }

    private enum class Form { SMALL, EDGE, BIG }

    private val manager = ctx.getSystemService(WindowManager::class.java)
    private val params = WindowManager.LayoutParams(
        WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
        WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
            WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
            WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
            WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED,
        PixelFormat.TRANSLUCENT,
    ).apply {
        gravity = Gravity.TOP or Gravity.LEFT
        // The same name as the floating assistant, so that Mesa never reads it as a part of an app.
        title = ScreenState.OWN_GLASS
    }
    private var pane: Pane? = null
    private var form = Form.SMALL

    /** Where the small window is: at which side, and how far down, as a share of the way. */
    private var atRight = true
    private var down = 0.78f

    /** Height of the picture for each point of its width. */
    private var tall = 2.1f
    private var screenWidth = 0
    private var screenHeight = 0
    private var words = ""
    private var busy = false

    /** The user closed it. It comes back when the assistant goes on. */
    private var closed = false
    private var covered = false

    /** Show the newest picture. None means that there is no second screen any more. */
    fun show(picture: Bitmap?) {
        if (picture == null) {
            closed = false
            remove()
            return
        }
        tall = picture.height / picture.width.toFloat()
        if (closed || covered) return
        (pane ?: stand())?.picture?.show(picture)
    }

    /** What the assistant is doing there, or nothing while it waits. */
    fun tell(step: String, isBusy: Boolean) {
        if (isBusy && !busy) closed = false
        words = step
        busy = isBusy
        pane?.told()
    }

    /** Mark a touch, at a share of the width and height. */
    fun touch(x: Float, y: Float) {
        pane?.picture?.touch(x, y)
    }

    /** Mesa's own page shows the same picture, and this would lie on top of it. */
    fun setCovered(yes: Boolean) {
        covered = yes
        if (yes) remove()
    }

    fun look() {
        pane?.look()
    }

    private fun stand(): Pane? {
        measure()
        form = Form.SMALL
        val next = Pane()
        put(place(form))
        try {
            manager.addView(next, params)
        } catch (err: RuntimeException) {
            Log.w(TAG, "refused: ${err.javaClass.simpleName}")
            return null
        }
        pane = next
        next.alpha = 0f
        next.animate().alpha(1f).setDuration(180).start()
        return next
    }

    private fun remove() {
        val old = pane ?: return
        pane = null
        old.animate().cancel()
        try {
            manager.removeViewImmediate(old)
        } catch (err: RuntimeException) {
            Log.w(TAG, "already gone: ${err.javaClass.simpleName}")
        }
    }

    @Suppress("DEPRECATION")
    private fun measure() {
        val size = android.graphics.Point()
        // This is the size of the whole screen, on every version of Android that Mesa runs on.
        manager.defaultDisplay.getRealSize(size)
        screenWidth = size.x
        screenHeight = size.y
    }

    private fun place(form: Form): Rect {
        val big = form == Form.BIG
        val bar = ctx.dpi(if (big) BIG_BAR else BAR)
        val edge = ctx.dpi(EDGE)
        val most = min(screenWidth, screenHeight) * if (big) 0.74f else 0.4f
        // A picture that lies on its side is wide, and must fit, too.
        val highest = screenHeight * if (big) 0.7f else 0.36f
        val inside = min(most - 2 * edge, highest / tall)
        val width = (inside + 2 * edge).roundToInt()
        val height = (inside * tall).roundToInt() + edge + bar
        val margin = ctx.dpi(12f)
        val left = when {
            big -> (screenWidth - width) / 2
            form == Form.EDGE -> if (atRight) screenWidth - ctx.dpi(STRIP) else ctx.dpi(STRIP) - width
            else -> if (atRight) screenWidth - width - margin else margin
        }
        val free = screenHeight - height - ctx.dpi(TOP + BOTTOM)
        val top = if (big) (screenHeight - height) / 2 else ctx.dpi(TOP) + (free * down).roundToInt()
        return Rect(left, top, left + width, top + height)
    }

    /**
     * Where the glass is on the screen. The window itself is larger while the glass changes its
     * size: then it holds both places.
     */
    private val glass = Rect()

    private fun put(place: Rect, window: Rect = place) {
        glass.set(place)
        params.x = window.left
        params.y = window.top
        params.width = window.width()
        params.height = window.height()
        pane?.let {
            manager.updateViewLayout(it, params)
            it.requestLayout()
        }
    }

    /** Change between small, a strip, and big. */
    private fun go(next: Form) {
        val pane = pane ?: return
        val from = Rect(glass)
        val to = place(next)
        form = next
        if (to.width() == from.width() && to.height() == from.height()) {
            slide(from, to)
            return
        }
        // It always has the layout of the bigger one, and is drawn smaller on the way.
        val grows = to.width() > from.width()
        val big = if (grows) to else from
        val small = if (grows) from else to
        put(big, Rect(big).apply { union(small) })
        if (grows) pane.told()
        val share = small.width() / big.width().toFloat()
        val (x, y) = (small.left - big.left).toFloat() to (small.top - big.top).toFloat()
        pane.inside.apply {
            pivotX = 0f
            pivotY = 0f
            if (grows) {
                scaleX = share
                scaleY = share
                translationX = x
                translationY = y
            }
            val goal = if (grows) 1f else share
            animate().scaleX(goal).scaleY(goal)
                .translationX(if (grows) 0f else x).translationY(if (grows) 0f else y)
                .setDuration(if (MesaLook.still) 0 else 300).setInterpolator(EASE)
                .withEndAction {
                    scaleX = 1f
                    scaleY = 1f
                    translationX = 0f
                    translationY = 0f
                    put(to)
                    pane.told()
                }.start()
        }
    }

    private fun slide(from: Rect, to: Rect) {
        val began = SystemClock.uptimeMillis()
        val pane = pane ?: return
        val time = if (MesaLook.still) 1f else 260f
        val step = object : Runnable {
            override fun run() {
                if (this@SecondWindow.pane !== pane || pane.held) return
                val share = ((SystemClock.uptimeMillis() - began) / time).coerceAtMost(1f)
                val eased = EASE.getInterpolation(share)
                val x = from.left + ((to.left - from.left) * eased).roundToInt()
                val y = from.top + ((to.top - from.top) * eased).roundToInt()
                move(x, y)
                if (share < 1f) pane.postOnAnimation(this)
            }
        }
        step.run()
    }

    private fun move(x: Int, y: Int) {
        glass.offsetTo(x, y)
        params.x = x
        params.y = y
        pane?.let { manager.updateViewLayout(it, params) }
    }

    /** The finger has let go: to a side, or out of the way. */
    private fun drop(speed: Float) {
        val width = params.width
        val middle = params.x + width / 2
        val out = width / 4
        val isOut = params.x < -out || params.x + width > screenWidth + out
        val isFlung = abs(speed) > ctx.dp(FLING) && (speed > 0) == (middle > screenWidth / 2)
        atRight = if (abs(speed) > ctx.dp(FLING)) speed > 0 else middle > screenWidth / 2
        val free = screenHeight - params.height - ctx.dpi(TOP + BOTTOM)
        down = ((params.y - ctx.dpi(TOP)) / free.coerceAtLeast(1).toFloat()).coerceIn(0f, 1f)
        go(if (isOut || isFlung) Form.EDGE else Form.SMALL)
    }

    /** Everything in the window. */
    @SuppressLint("ViewConstructor", "ClickableViewAccessibility")
    private inner class Pane : ViewGroup(ctx) {
        val picture = Picture()

        /** What moves while the window changes its size. */
        val inside = object : ViewGroup(ctx) {
            override fun onMeasure(w: Int, h: Int) = arrange(MeasureSpec.getSize(w), MeasureSpec.getSize(h), true)
            override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) = arrange(r - l, b - t, false)

            private fun arrange(width: Int, height: Int, measures: Boolean) {
                if (measures) setMeasuredDimension(width, height)
                val big = form == Form.BIG
                val edge = ctx.dpi(EDGE)
                val bar = ctx.dpi(if (big) BIG_BAR else BAR)
                fun set(view: View, left: Int, top: Int, w: Int, h: Int) = if (measures) {
                    view.measure(exactly(w), exactly(h))
                } else {
                    view.layout(left, top, left + w, top + h)
                }
                set(picture, edge, edge, width - 2 * edge, height - edge - bar)
                val side = ctx.dpi(if (big) 44f else 34f)
                val top = height - bar + (bar - side) / 2
                val gap = ctx.dpi(8f)
                var right = width - ctx.dpi(if (big) 10f else 6f)
                set(stop, right - side, top, side, side)
                right -= side + gap
                if (big) {
                    set(less, right - side, top, side, side)
                    right -= side + gap
                }
                val left = ctx.dpi(if (big) 10f else 12f)
                set(take, left, top, (right - left).coerceAtLeast(0), side)
                set(line, left, top, (right - left).coerceAtLeast(0), side)
            }
        }
        private val line = TextView(ctx).apply {
            isSingleLine = true
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_VERTICAL or Gravity.START
            typeface = MesaLook.face(ctx, 600)
            setTextSize(TypedValue.COMPLEX_UNIT_PX, ctx.letters(13f))
        }
        private val stop = IconButton(ctx, R.drawable.ic_dock_stop, 0.42f)
        private val less = IconButton(ctx, R.drawable.ic_dock_small, 0.5f)
        private val take = WordButton(ctx, strong = true).apply { text = "Take over" }
        private val back = GradientDrawable()

        /** The finger is on the window. */
        var held = false
            private set
        private val far = ViewConfiguration.get(ctx).scaledTouchSlop
        private var speed: VelocityTracker? = null
        private var fromX = 0f
        private var fromY = 0f
        private var startX = 0
        private var startY = 0
        private var drags = false

        init {
            addView(inside)
            for (part in listOf(picture, line, take, less, stop)) inside.addView(part)
            inside.background = back
            inside.clipToOutline = true
            less.contentDescription = "Make small"
            picture.contentDescription = "What Mesa does on its second screen"
            stop.setOnClickListener {
                if (busy) {
                    on.stopSecond()
                } else {
                    closed = true
                    remove()
                }
            }
            less.setOnClickListener { go(Form.SMALL) }
            take.setOnClickListener { on.takeOver() }
            // For everybody who does not use a finger on the picture itself.
            picture.setOnClickListener { tapped() }
            look()
            told()
        }

        fun look() {
            val palette = MesaLook.palette(ctx)
            back.setColor(palette.glass)
            back.cornerRadius = ctx.dp(26f)
            back.setStroke(ctx.dpi(1f), palette.line)
            line.setTextColor(palette.on)
            stop.look(palette.glassIn, palette.on)
            less.look(palette.glassIn, palette.on)
            take.look(palette)
            take.corners(ctx.dp(22f))
        }

        fun told() {
            val big = form == Form.BIG
            line.text = words.ifEmpty { "Ready" }
            line.visibility = if (big) GONE else VISIBLE
            take.visibility = if (big) VISIBLE else GONE
            less.visibility = if (big) VISIBLE else GONE
            stop.contentDescription = if (busy) "Stop" else "Close"
            stop.show(if (busy) R.drawable.ic_dock_stop else R.drawable.ic_dock_close)
            inside.requestLayout()
        }

        private fun tapped() = go(if (form == Form.EDGE) Form.SMALL else Form.BIG)

        override fun onMeasure(w: Int, h: Int) {
            setMeasuredDimension(MeasureSpec.getSize(w), MeasureSpec.getSize(h))
            inside.measure(exactly(glass.width()), exactly(glass.height()))
        }

        override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
            val (x, y) = glass.left - params.x to glass.top - params.y
            inside.layout(x, y, x + glass.width(), y + glass.height())
        }

        override fun onConfigurationChanged(next: Configuration) {
            super.onConfigurationChanged(next)
            measure()
            put(place(form))
            look()
        }

        /** Buttons keep their taps. As soon as the finger moves, it moves the window. */
        override fun onInterceptTouchEvent(event: MotionEvent): Boolean {
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> begin(event)
                MotionEvent.ACTION_MOVE -> if (isFar(event) && form != Form.BIG) {
                    drags = true
                    return true
                }
                MotionEvent.ACTION_UP -> {
                    end()
                    // So quick that Android told of no movement on the way.
                    if (isFar(event) && form == Form.SMALL) {
                        follow(event)
                        drop(0f)
                        return true
                    }
                }
                MotionEvent.ACTION_CANCEL -> end()
            }
            return form == Form.EDGE
        }

        private fun follow(event: MotionEvent) =
            move(startX + (event.rawX - fromX).roundToInt(), startY + (event.rawY - fromY).roundToInt())

        private fun begin(event: MotionEvent) {
            held = true
            drags = false
            fromX = event.rawX
            fromY = event.rawY
            startX = params.x
            startY = params.y
            speed = VelocityTracker.obtain()
        }

        private fun isFar(event: MotionEvent) = hypot(event.rawX - fromX, event.rawY - fromY) > far

        private fun end() {
            held = false
            speed?.recycle()
            speed = null
        }

        override fun onTouchEvent(event: MotionEvent): Boolean {
            // The window moves with the finger, so only its place on the screen counts.
            val seen = MotionEvent.obtain(event)
            seen.setLocation(event.rawX, event.rawY)
            speed?.addMovement(seen)
            seen.recycle()
            when (event.actionMasked) {
                MotionEvent.ACTION_MOVE -> {
                    drags = drags || (isFar(event) && form != Form.BIG)
                    if (drags) {
                        follow(event)
                    }
                }
                MotionEvent.ACTION_UP -> {
                    speed?.computeCurrentVelocity(1000)
                    val flung = speed?.xVelocity ?: 0f
                    val moved = drags
                    end()
                    if (moved) drop(flung) else if (form == Form.EDGE) tapped()
                }
                MotionEvent.ACTION_CANCEL -> {
                    end()
                    if (drags) drop(0f)
                }
            }
            return true
        }
    }

    /** The screen itself, and a ring wherever the assistant touches it. */
    @SuppressLint("ViewConstructor")
    private inner class Picture : View(ctx) {
        private val paint = Paint(Paint.FILTER_BITMAP_FLAG)
        private val ring = Paint(Paint.ANTI_ALIAS_FLAG)
        private val whole = Rect()
        private var shown: Bitmap? = null
        private var touchX = 0f
        private var touchY = 0f
        private var touchedAt = 0L

        init {
            clipToOutline = true
            outlineProvider = object : ViewOutlineProvider() {
                override fun getOutline(view: View, outline: Outline) =
                    outline.setRoundRect(0, 0, view.width, view.height, ctx.dp(20f))
            }
        }

        fun show(next: Bitmap) {
            shown = next
            invalidate()
        }

        fun touch(x: Float, y: Float) {
            touchX = x
            touchY = y
            touchedAt = SystemClock.uptimeMillis()
            invalidate()
        }

        override fun onDraw(canvas: Canvas) {
            val picture = shown ?: return
            whole.set(0, 0, width, height)
            canvas.drawBitmap(picture, null, whole, paint)
            val share = (SystemClock.uptimeMillis() - touchedAt) / TOUCH_MS
            if (touchedAt == 0L || share >= 1f) return
            ring.color = Color.WHITE
            ring.alpha = ((1 - share) * 200).toInt()
            canvas.drawCircle(touchX * width, touchY * height, ctx.dp(6f) + ctx.dp(16f) * share, ring)
            ring.color = MesaLook.palette(ctx).p
            ring.alpha = ((1 - share) * 255).toInt()
            canvas.drawCircle(touchX * width, touchY * height, ctx.dp(5f), ring)
            postInvalidateOnAnimation()
        }
    }

    private companion object {
        const val TAG = "SecondWindow"

        // In dp: around the picture, the bars below it, and what stays free above and below.
        const val EDGE = 6f
        const val BAR = 46f
        const val BIG_BAR = 64f
        const val TOP = 56f
        const val BOTTOM = 96f

        /** What can still be seen of it at the edge. */
        const val STRIP = 26f

        /** From this speed on, in dp a second, a finger throws the window. */
        const val FLING = 900f
        const val TOUCH_MS = 650f
        val EASE = PathInterpolator(0.2f, 0f, 0f, 1f)

        fun exactly(size: Int) = View.MeasureSpec.makeMeasureSpec(size.coerceAtLeast(0), View.MeasureSpec.EXACTLY)
    }
}
