package com.thamir.mesa

import android.annotation.SuppressLint
import android.app.Dialog
import android.content.Context
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.ColorFilter
import android.graphics.Outline
import android.graphics.Paint
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.drawable.Drawable
import android.os.Build
import android.os.SystemClock
import android.util.DisplayMetrics
import android.util.Log
import android.view.ContextThemeWrapper
import android.view.Gravity
import android.view.MotionEvent
import android.view.VelocityTracker
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowManager
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * The glass over other apps that holds [DockPill] or [DockPanel].
 *
 * Moving a window every frame stutters. So before a movement the window takes all the room
 * the movement needs, the glass then moves inside it on the graphics chip, and at the end
 * the window closes in on the glass again: outside of it every touch belongs to the app
 * below. Blur follows the window's edge and not the glass, so it rests during a movement.
 */
internal class DockWindow(private val ctx: Context, private val host: Host) {
    /** What the window tells. */
    interface Host : DockPill.Actions, DockPanel.Actions {
        /** Where it takes touches on the screen, or null once it is gone. */
        fun covers(place: Rect?)
        fun touched()
    }

    val pill = DockPill(ctx, host)
    val panel = DockPanel(ctx, host)
    private val glass = Glass()
    private var dialog: Dialog? = null
    private val screen = Rect()
    private val bars = Rect()

    /** The side it lives on, and how far its lower edge is from the bottom of the screen. */
    private var atRight = true
    private var above = 0f

    /** Kept free at the bottom: the bar of Mesa's own page. */
    var lift = 0f

    /** Whether it grows downwards: it stands in the upper half. */
    private var down = false
    private var leaving = false

    /** Small and out of the way while Mesa presses something under it. */
    private var tucked: RectF? = null
    var open = false
        private set

    val showing: Boolean
        get() = dialog != null && !leaving

    init {
        val saved = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        atRight = saved.getBoolean("right", true)
        above = saved.getFloat("above", HOME_ABOVE)
    }

    /** Put it on the screen. False: Android does not allow it. */
    fun show(): Boolean {
        if (dialog != null) {
            if (leaving) {
                leaving = false
                glass.stay()
                refit()
            }
            return true
        }
        val made = Dialog(ContextThemeWrapper(ctx, R.style.Theme_Mesa_Dock))
        val window = made.window ?: return false
        window.setType(WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY)
        window.addFlags(
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
                WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH or
                WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED,
        )
        window.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) window.setDecorFitsSystemWindows(false)
        window.setBackgroundDrawable(Edge(0f))
        made.setCanceledOnTouchOutside(false)
        made.setCancelable(false)
        (glass.parent as? ViewGroup)?.removeView(glass)
        made.setContentView(glass, ViewGroup.LayoutParams(MATCH, MATCH))
        measureScreen()
        val place = RectF()
        pillPlace(place)
        glass.begin(place)
        val whole = Rect()
        place.roundOut(whole)
        held.set(whole)
        window.attributes = window.attributes.also { at(it, whole) }
        try {
            made.show()
        } catch (err: RuntimeException) {
            Log.w(TAG, "assistant refused: ${err.javaClass.simpleName}")
            return false
        }
        dialog = made
        look()
        glass.arrive()
        return true
    }

    fun hide() {
        val gone = dialog ?: return
        if (leaving) return
        leaving = true
        host.covers(null)
        glass.leave {
            leaving = false
            dialog = null
            open = false
            tucked = null
            try {
                gone.dismiss()
            } catch (err: RuntimeException) {
                Log.w(TAG, "assistant already gone: ${err.javaClass.simpleName}")
            }
        }
    }

    /** Mesa's own page shows the assistant itself. */
    fun setVisible(visible: Boolean) {
        val decor = dialog?.window?.decorView ?: return
        decor.visibility = if (visible) View.VISIBLE else View.GONE
        report()
    }

    fun look() {
        val palette = MesaLook.palette(ctx)
        pill.look(palette)
        panel.look(palette)
        glass.look(palette)
        refit()
    }

    /** The contents changed: take the size they need. */
    fun refit() {
        if (!showing) return
        val place = RectF()
        if (open) panelPlace(place) else pillPlace(place)
        tucked?.let { if (!open) place.set(it) }
        glass.moveTo(place)
    }

    fun openPanel() {
        if (open || !showing) return
        open = true
        tucked = null
        val place = RectF()
        panelPlace(place)
        glass.unfold(place)
        panel.arrive()
    }

    fun closePanel() {
        if (!open) return
        open = false
        val place = RectF()
        pillPlace(place)
        glass.fold(place)
    }

    /** Free the point [x], [y] at once: Mesa is about to press what lies there. */
    fun makeWay(x: Int, y: Int) {
        if (!showing) return
        if (open) {
            open = false
            glass.showPill()
        }
        val side = ctx.dp(68f)
        val rest = RectF()
        pillPlace(rest)
        val low = rest.bottom - side
        val left = ctx.dp(MARGIN) + bars.left
        val far = screen.right - bars.right - ctx.dp(MARGIN) - side
        val near = if (atRight) far else left
        val other = if (atRight) left else far
        val spots = listOf(near to low, other to low, near to low - 3 * side, other to low - 3 * side)
        val room = ctx.dp(10f)
        val (sx, sy) = spots.firstOrNull { (sx, sy) ->
            x < sx - room || x > sx + side + room || y < sy - room || y > sy + side + room
        } ?: spots.last()
        val spot = RectF(sx, sy, sx + side, sy + side)
        tucked = spot
        glass.removeCallbacks(untuck)
        glass.postDelayed(untuck, TUCK_MS)
        glass.jump(spot)
    }

    private val untuck = Runnable {
        tucked = null
        refit()
    }

    private fun pillPlace(into: RectF) {
        val margin = ctx.dp(MARGIN)
        val left = bars.left + margin
        val end = screen.right - bars.right - margin
        val (width, height) = pill.sizeIn(min(end - left, ctx.dp(WIDEST)).toInt())
        glass.pillSize(width, height)
        val rest = ctx.dp(68f)
        val lowest = screen.bottom - bars.bottom - ctx.dp(8f)
        val highest = bars.top + ctx.dp(8f)
        var bottom = screen.bottom - bars.bottom - ctx.dp(max(above, lift))
        bottom = bottom.coerceIn(highest + rest, max(highest + rest, lowest))
        // In the upper half it grows down, so that its button stays where it is.
        down = bottom < (screen.top + screen.bottom) / 2f
        var top = if (down) bottom - rest else bottom - height
        top = top.coerceIn(highest, max(highest, lowest - height))
        if (atRight) into.set(end - width, top, end, top + height) else into.set(left, top, left + width, top + height)
    }

    private fun panelPlace(into: RectF) {
        val margin = ctx.dp(8f)
        val room = screen.width() - bars.left - bars.right - 2 * margin
        val width = min(room, ctx.dp(WIDEST))
        val height = panel.heightIn(width.toInt(), (screen.height() * TALLEST).toInt())
        val middle = bars.left + margin + room / 2f
        val bottom = screen.bottom - bars.bottom - max(margin, ctx.dp(lift))
        into.set(middle - width / 2f, bottom - height, middle + width / 2f, bottom)
    }

    private fun measureScreen() {
        val manager = ctx.getSystemService(Context.WINDOW_SERVICE) as WindowManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val metrics = manager.maximumWindowMetrics
            screen.set(metrics.bounds)
            val kinds = WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout()
            val insets = metrics.windowInsets.getInsetsIgnoringVisibility(kinds)
            bars.set(insets.left, insets.top, insets.right, insets.bottom)
        } else {
            val metrics = DisplayMetrics()
            @Suppress("DEPRECATION")
            manager.defaultDisplay.getRealMetrics(metrics)
            screen.set(0, 0, metrics.widthPixels, metrics.heightPixels)
            bars.set(0, ctx.dpi(32f), 0, ctx.dpi(48f))
        }
    }

    private fun at(attributes: WindowManager.LayoutParams, place: Rect) {
        attributes.gravity = Gravity.TOP or Gravity.LEFT
        attributes.x = place.left
        attributes.y = place.top
        attributes.width = place.width()
        attributes.height = place.height()
        attributes.format = PixelFormat.TRANSLUCENT
        attributes.windowAnimations = 0
        withoutSliding(attributes)
        attributes.layoutInDisplayCutoutMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            attributes.fitInsetsTypes = 0
            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        } else {
            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
    }

    /** Android would let the window slide to its new place, on top of the glass's own movement. */
    private fun withoutSliding(attributes: WindowManager.LayoutParams) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            attributes.setCanPlayMoveAnimation(false)
            return
        }
        try {
            val flags = WindowManager.LayoutParams::class.java.getField("privateFlags")
            flags.setInt(attributes, flags.getInt(attributes) or NO_MOVE_ANIMATION)
        } catch (_: ReflectiveOperationException) {
            // Only less smooth.
        }
    }

    private val held = Rect()

    /** Give the window exactly this place. */
    private fun hold(place: Rect) {
        val window = dialog?.window ?: return
        if (place == held && window.attributes.width == place.width()) return
        held.set(place)
        try {
            window.attributes = window.attributes.also { at(it, place) }
        } catch (err: RuntimeException) {
            Log.w(TAG, "assistant could not move: ${err.javaClass.simpleName}")
        }
        report()
    }

    /** Tell where touches are taken, once the window is really there. */
    private fun report() {
        val decor = dialog?.window?.decorView
        if (!showing || decor == null || decor.visibility != View.VISIBLE) {
            host.covers(null)
            return
        }
        glass.postOnAnimation {
            glass.post {
                if (showing && dialog?.window?.decorView?.visibility == View.VISIBLE) host.covers(Rect(held))
            }
        }
    }

    private fun canBlur(): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || !MesaLook.blur) return false
        val manager = ctx.getSystemService(Context.WINDOW_SERVICE) as WindowManager
        return manager.isCrossWindowBlurEnabled
    }

    private fun setBlur(radius: Float?) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val window = dialog?.window ?: return
        if (radius != null) window.setBackgroundDrawable(Edge(radius))
        window.setBackgroundBlurRadius(if (radius == null) 0 else ctx.dpi(BLUR))
    }

    /** Draws nothing. Android takes the round corners of the blur from it. */
    private class Edge(private val radius: Float) : Drawable() {
        override fun draw(canvas: Canvas) = Unit
        override fun setAlpha(alpha: Int) = Unit
        override fun setColorFilter(filter: ColorFilter?) = Unit
        override fun getOutline(outline: Outline) = outline.setRoundRect(bounds, radius)

        @Deprecated("Deprecated in Java")
        override fun getOpacity(): Int = PixelFormat.TRANSLUCENT
    }

    /** The glass itself, with the pill and the panel on it. */
    private inner class Glass : ViewGroup(ctx) {
        private val sides = List(4) { Spring() }
        private val corner = Spring()

        // Shares from 0 to 100, so that one spring fits all.
        private val panelShare = Spring(FADE, 1f)
        private val there = Spring(FADE, 1f)
        private val clear = Spring(FADE, 1f)
        private val all = sides + listOf(corner, panelShare, there, clear)

        /** Where the pill's contents stand while the panel folds into it. */
        private val pillSpot = RectF()
        private val panelSpot = RectF()
        private var pillWidth = 0
        private var pillHeight = 0
        private var folding = false
        private var moving = false
        private var blurred = false
        private var last = 0L
        private var afterwards: (() -> Unit)? = null

        private val at = IntArray(2)
        private val box = RectF()
        private val shape = Path()
        private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
        private val line = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
        private var solid = 0
        private var frosted = 0

        private val slop = ViewConfiguration.get(ctx).scaledTouchSlop
        private var pull = Pull.NONE
        private var downX = 0f
        private var downY = 0f
        private val from = RectF()
        private var speeds: VelocityTracker? = null

        init {
            setWillNotDraw(false)
            clipChildren = false
            addView(pill)
            addView(panel)
            panel.visibility = INVISIBLE
        }

        fun look(palette: MesaLook.Palette) {
            solid = palette.glass
            frosted = palette.glassOverBlur
            line.color = palette.line
            line.strokeWidth = ctx.dp(1f)
            if (blurred && !canBlur()) thicken()
            invalidate()
        }

        fun begin(place: RectF) {
            set(place)
            corner.jump(ctx.dp(PILL_CORNER))
            panelShare.jump(0f)
            folding = false
            panel.visibility = INVISIBLE
            pill.visibility = VISIBLE
        }

        private fun set(place: RectF) {
            sides[0].jump(place.left)
            sides[1].jump(place.top)
            sides[2].jump(place.right)
            sides[3].jump(place.bottom)
        }

        private fun goal() = RectF(sides[0].goal, sides[1].goal, sides[2].goal, sides[3].goal)

        /** It grows out of its lower corner when it first appears. */
        fun arrive() {
            val place = goal()
            there.jump(0f)
            there.goal = 100f
            val small = RectF(place)
            val cut = place.width() * 0.3f
            if (atRight) small.left += cut else small.right -= cut
            small.top += place.height() * 0.3f
            small.offset(0f, ctx.dp(40f))
            set(small)
            moveTo(place)
        }

        fun leave(then: () -> Unit) {
            there.goal = 0f
            val small = goal()
            small.offset(0f, ctx.dp(24f))
            aim(small)
            afterwards = then
            // Whatever happens to the frames, the window must go.
            postDelayed(gone, LEAVE_MS)
        }

        private val gone = Runnable {
            val then = afterwards ?: return@Runnable
            afterwards = null
            moving = false
            then()
        }

        /** It is wanted again before it was gone. */
        fun stay() {
            removeCallbacks(gone)
            afterwards = null
            there.goal = 100f
        }

        fun pillSize(width: Int, height: Int) {
            if (width == pillWidth && height == pillHeight) return
            pillWidth = width
            pillHeight = height
            requestLayout()
        }

        fun moveTo(place: RectF) {
            pillSpot.set(place)
            if (open) panelSpot.set(place)
            requestLayout()
            if (place == goal() && !moving) return
            aim(place)
        }

        fun jump(place: RectF) {
            set(place)
            corner.jump(ctx.dp(PILL_CORNER))
            pillSpot.set(place)
            thicken()
            requestLayout()
            there.jump(50f)
            there.goal = 100f
            settleWindow()
            start()
        }

        fun showPill() {
            panelShare.jump(0f)
            folding = false
            panel.visibility = INVISIBLE
            pill.visibility = VISIBLE
        }

        fun unfold(place: RectF) {
            now(pillSpot)
            panelSpot.set(place)
            folding = true
            panelShare.goal = 100f
            panel.visibility = VISIBLE
            corner.goal = ctx.dp(PANEL_CORNER)
            requestLayout()
            aim(place)
        }

        fun fold(place: RectF) {
            now(panelSpot)
            pillSpot.set(place)
            folding = true
            panelShare.goal = 0f
            pill.visibility = VISIBLE
            corner.goal = ctx.dp(PILL_CORNER)
            requestLayout()
            aim(place)
        }

        /** Start towards [place], in a window that has room for the whole way. */
        private fun aim(place: RectF) {
            thicken()
            sides[0].goal = place.left
            sides[1].goal = place.top
            sides[2].goal = place.right
            sides[3].goal = place.bottom
            if (MesaLook.still) {
                set(place)
                corner.jump(corner.goal)
            }
            now(box)
            val way = RectF(box).apply { union(place) }
            // A spring passes its goal a little.
            val more = ctx.dp(3f) + max(abs(place.width() - box.width()), abs(place.height() - box.height())) * 0.06f
            way.inset(-more, -more)
            val whole = Rect()
            way.roundOut(whole)
            hold(whole)
            start()
        }

        private fun start() {
            if (!moving) last = 0L
            moving = true
            postInvalidateOnAnimation()
        }

        private fun now(into: RectF) {
            into.set(sides[0].at, sides[1].at, sides[2].at, sides[3].at)
        }

        private fun settleWindow() {
            val whole = Rect()
            goal().roundOut(whole)
            hold(whole)
        }

        /** Blur ends at once. The glass becomes dense in the same moment. */
        private fun thicken() {
            clear.goal = 0f
            if (!blurred) return
            blurred = false
            setBlur(null)
        }

        private fun step() {
            val time = SystemClock.uptimeMillis()
            val seconds = if (last == 0L) 0.008f else (time - last) / 1000f
            last = time
            all.forEach { it.step(seconds) }
            if (afterwards != null) {
                if (there.at < 8f) {
                    removeCallbacks(gone)
                    post(gone)
                } else {
                    postInvalidateOnAnimation()
                }
                return
            }
            val arrived = sides.all { it.resting } && corner.resting && panelShare.resting
            if (arrived && moving && pull == Pull.NONE) {
                moving = false
                folding = false
                panel.visibility = if (panelShare.at > 50f) VISIBLE else INVISIBLE
                pill.visibility = if (panelShare.at > 50f) INVISIBLE else VISIBLE
                settleWindow()
                if (canBlur()) {
                    blurred = true
                    setBlur(corner.at)
                    clear.goal = 100f
                }
            }
            if (moving || all.any { !it.resting }) postInvalidateOnAnimation()
        }

        override fun onMeasure(widthSpec: Int, heightSpec: Int) {
            val exact = { size: Float -> MeasureSpec.makeMeasureSpec(size.roundToInt(), MeasureSpec.EXACTLY) }
            pill.measure(exact(pillWidth.toFloat()), exact(pillHeight.toFloat()))
            if (panelSpot.width() > 0) panel.measure(exact(panelSpot.width()), exact(panelSpot.height()))
            setMeasuredDimension(MeasureSpec.getSize(widthSpec), MeasureSpec.getSize(heightSpec))
        }

        override fun onLayout(changed: Boolean, l: Int, t: Int, r: Int, b: Int) {
            pill.layout(0, 0, pill.measuredWidth, pill.measuredHeight)
            panel.layout(0, 0, panel.measuredWidth, panel.measuredHeight)
        }

        /** Where the contents of the pill are on the screen: they ride on the glass's left edge. */
        private fun pillLeft() = if (folding) pillSpot.left else box.left

        private fun pillTop(): Float {
            val place = if (folding) pillSpot else box
            return if (down) place.top else place.bottom - pill.height
        }

        /** The panel's buttons keep their place under the thumb when it becomes taller. */
        private fun panelLeft() = if (folding) panelSpot.left else box.left

        private fun panelTop() = (if (folding) panelSpot else box).bottom - panel.height

        override fun dispatchDraw(canvas: Canvas) {
            step()
            now(box)
            getLocationOnScreen(at)
            val dx = -at[0].toFloat()
            val dy = -at[1].toFloat()
            val share = panelShare.at / 100f
            val shown = there.at / 100f
            alpha = shown.coerceIn(0f, 1f)
            canvas.save()
            canvas.translate(dx, dy)
            val round = min(corner.at, min(box.width(), box.height()) / 2f)
            fill.color = blend(solid, frosted, clear.at / 100f)
            canvas.drawRoundRect(box, round, round, fill)
            canvas.save()
            shape.rewind()
            shape.addRoundRect(box, round, round, Path.Direction.CW)
            canvas.clipPath(shape)
            val time = drawingTime
            if (pill.visibility == VISIBLE && share < 0.98f) {
                pill.alpha = (1f - share * 2.2f).coerceIn(0f, 1f)
                pill.follow(if (folding) pill.width.toFloat() else box.width())
                canvas.save()
                canvas.translate(pillLeft(), pillTop())
                drawChild(canvas, pill, time)
                canvas.restore()
            }
            if (panel.visibility == VISIBLE && share > 0.02f) {
                panel.alpha = (share * 1.6f - 0.3f).coerceIn(0f, 1f)
                canvas.save()
                canvas.translate(panelLeft(), panelTop())
                drawChild(canvas, panel, time)
                canvas.restore()
            }
            canvas.restore()
            val half = line.strokeWidth / 2f
            box.inset(half, half)
            canvas.drawRoundRect(box, round - half, round - half, line)
            canvas.restore()
        }

        private fun blend(a: Int, b: Int, part: Float): Int {
            fun one(shift: Int): Int {
                val x = a ushr shift and 0xFF
                val y = b ushr shift and 0xFF
                return (x + (y - x) * part).roundToInt().coerceIn(0, 255) shl shift
            }
            return one(24) or one(16) or one(8) or one(0)
        }

        // ---- fingers ----

        override fun dispatchTouchEvent(event: MotionEvent): Boolean {
            if (event.actionMasked == MotionEvent.ACTION_OUTSIDE) {
                if (open) host.makeSmall()
                return false
            }
            host.touched()
            // Contents are laid out at 0, 0 and drawn where the glass is.
            getLocationOnScreen(at)
            now(box)
            val x = at[0] - if (open) panelLeft() else pillLeft()
            val y = at[1] - if (open) panelTop() else pillTop()
            val moved = MotionEvent.obtain(event)
            moved.offsetLocation(x, y)
            val taken = super.dispatchTouchEvent(moved)
            moved.recycle()
            return taken
        }

        override fun onInterceptTouchEvent(event: MotionEvent): Boolean = follow(event)

        @SuppressLint("ClickableViewAccessibility")
        override fun onTouchEvent(event: MotionEvent): Boolean {
            follow(event)
            return true
        }

        /** Whether the finger moves the glass. */
        private fun follow(event: MotionEvent): Boolean {
            val dx = event.rawX - downX
            val dy = event.rawY - downY
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX
                    downY = event.rawY
                    now(from)
                    pull = Pull.NONE
                    speeds?.recycle()
                    speeds = VelocityTracker.obtain()
                    track(event)
                }
                MotionEvent.ACTION_MOVE -> {
                    track(event)
                    if (pull == Pull.NONE && max(abs(dx), abs(dy)) > slop) {
                        pull = when {
                            open -> if (abs(dy) > abs(dx)) Pull.PANEL else return false
                            // A quick flick up opens it. Anything slower carries it along.
                            dy < -abs(dx) * 1.2f && event.eventTime - event.downTime < FLICK_MS -> Pull.OPENING
                            else -> Pull.PILL
                        }
                        if (pull != Pull.OPENING) grab()
                    }
                    drag(dx, dy)
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    track(event)
                    if (pull != Pull.NONE) release(dx, dy, event.actionMasked == MotionEvent.ACTION_UP)
                    pull = Pull.NONE
                    speeds?.recycle()
                    speeds = null
                }
            }
            return pull != Pull.NONE
        }

        private fun track(event: MotionEvent) {
            val raw = MotionEvent.obtain(event)
            raw.setLocation(event.rawX, event.rawY)
            speeds?.addMovement(raw)
            raw.recycle()
        }

        /** The window gets the whole screen's height or width that the finger may need. */
        private fun grab() {
            folding = false
            thicken()
            val whole = Rect(screen)
            if (pull == Pull.PANEL) whole.top = (from.top - ctx.dp(40f)).toInt().coerceAtLeast(screen.top)
            hold(whole)
            start()
        }

        private fun drag(dx: Float, dy: Float) {
            when (pull) {
                Pull.PANEL -> {
                    // Down it comes along. Up it only gives a little.
                    val way = if (dy > 0) dy else dy * 0.18f
                    set(RectF(from).apply { offset(0f, way) })
                }
                Pull.PILL -> set(RectF(from).apply { offset(dx, dy) })
                Pull.OPENING, Pull.NONE -> return
            }
            postInvalidateOnAnimation()
        }

        private fun release(dx: Float, dy: Float, up: Boolean) {
            speeds?.computeCurrentVelocity(1000)
            val vx = speeds?.xVelocity ?: 0f
            val vy = speeds?.yVelocity ?: 0f
            val was = pull
            pull = Pull.NONE
            when (was) {
                Pull.OPENING -> if (up && dy < -ctx.dp(22f)) host.openPanel(listen = false)
                Pull.PANEL -> {
                    sides.forEachIndexed { i, side -> if (i % 2 == 1) side.speed = vy }
                    if (up && (dy > ctx.dp(90f) || vy > ctx.dp(900f))) host.makeSmall() else refit()
                }
                Pull.PILL -> {
                    now(box)
                    // Where a throw would take it decides the side.
                    val to = box.centerX() + vx * 0.12f
                    atRight = to > screen.exactCenterX()
                    val low = if (down) box.top + ctx.dp(68f) else box.bottom
                    above = (screen.bottom - bars.bottom - low - vy * 0.06f) / resources.displayMetrics.density
                    above = above.coerceIn(8f, screen.height() / resources.displayMetrics.density)
                    ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
                        .putBoolean("right", atRight).putFloat("above", above).apply()
                    sides.forEachIndexed { i, side -> side.speed = if (i % 2 == 0) vx else vy }
                    refit()
                }
                Pull.NONE -> return
            }
        }

        override fun onConfigurationChanged(newConfig: Configuration) {
            super.onConfigurationChanged(newConfig)
            post {
                if (!showing) return@post
                measureScreen()
                this@DockWindow.look()
            }
        }
    }

    /** What the finger is doing. */
    private enum class Pull { NONE, OPENING, PILL, PANEL }

    private companion object {
        const val TAG = "AssistantDock"
        const val PREFS = "mesa_dock"
        const val MATCH = ViewGroup.LayoutParams.MATCH_PARENT
        const val MARGIN = 12f

        /** Above the row of buttons that most apps have at the bottom. */
        const val HOME_ABOVE = 72f
        const val WIDEST = 460f
        const val TALLEST = 0.56f
        const val PILL_CORNER = 36f
        const val PANEL_CORNER = 40f
        const val BLUR = 26f
        const val FADE = 18f
        const val FLICK_MS = 260L
        const val TUCK_MS = 1100L
        const val LEAVE_MS = 420L

        /** `PRIVATE_FLAG_NO_MOVE_ANIMATION`, public since Android 14 by another name. */
        const val NO_MOVE_ANIMATION = 0x40
    }
}
