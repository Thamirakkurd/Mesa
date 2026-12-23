package com.thamir.mesa

import android.animation.ValueAnimator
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
import android.graphics.PointF
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.drawable.Drawable
import android.graphics.drawable.LayerDrawable
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.DisplayMetrics
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.SurfaceControl
import android.view.VelocityTracker
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowManager
import android.view.animation.PathInterpolator
import android.view.inputmethod.InputMethodManager
import com.thamir.mesa.driver.ScreenState
import android.widget.FrameLayout
import android.window.SurfaceSyncGroup
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/**
 * The glass over other apps that holds [DockPill] or [DockPanel].
 *
 * It has two windows. While the glass stands still it sits in the *seat*, a window of
 * exactly its size: every touch beside it belongs to the app below, and Android can blur
 * what is behind it. A window that changes its size every frame stutters, so for a movement
 * the glass goes over to the *stage*, a larger window with room for the whole way, and moves
 * inside it on the graphics chip. The blur is a patch in the window that follows the glass.
 * One window gets the glass in the same picture in which the other lets go of it, so nothing
 * flickers in between.
 */
internal class DockWindow(private val ctx: Context, private val host: Host) {
    /** What the window tells. */
    interface Host : DockPill.Actions, DockPanel.Actions {
        /** Where it takes touches on the screen, or null once it is gone. */
        fun covers(place: Rect?)
        /** It was pulled up. [listen]: the user wants to speak. */
        fun openPanel(listen: Boolean)
        /** A finger went down beside the glass. Android tells where only for Mesa's own windows. */
        fun outside(x: Int, y: Int)
        /** The panel is open now, or it is not any more. */
        fun opened(open: Boolean)
        fun touched()
    }

    /** Where the glass is, or on its way to. */
    private enum class Stand { SEATED, TO_STAGE, MOVING, SEAT_READY, TO_SEAT }

    /** What the finger is doing. */
    private enum class Pull { NONE, PILL, PANEL }

    val pill = DockPill(ctx, host)
    val panel = DockPanel(ctx, host)
    private val main = Handler(Looper.getMainLooper())
    private val manager = ctx.getSystemService(Context.WINDOW_SERVICE) as WindowManager
    private val keys = ctx.getSystemService(Context.INPUT_METHOD_SERVICE) as InputMethodManager
    private val glass = Glass()
    private val seat = Holder()
    private val stage = Holder()
    private var seatWindow: Pane? = null
    private var stageWindow: Pane? = null
    private var stand = Stand.SEATED

    /** Counts the changes between the windows: what an older one still had to do is void. */
    private var turn = 0
    private val screen = Rect()
    private val bars = Rect()
    private val seatPlace = Rect()
    private val stagePlace = Rect()

    /** The room the glass needs now, and whether it changes stages for that. */
    private val needed = Rect()
    private var changing = false

    /** The stage is on the screen and can take the glass. */
    private var stageUp = false

    /** The stage was told to hide and may still be seen. */
    private var stageLeaves = false

    /** Counts what the stage was told: what an older order still had to do is void. */
    private var orders = 0

    /** The side it lives on, and how far its lower edge is from the bottom of the screen. */
    private var atRight = true
    private var above = 0f

    /** Whether it grows downwards: it stands in the upper half. */
    private var down = false
    private var leaving = false
    private var visible = true

    /** The user writes: the window has the keyboard, and the glass stays in the seat. */
    private var typing = false
    private var slide: ValueAnimator? = null

    /** Kept free at the bottom: the bar of Mesa's own page. */
    var lift = 0f

    /** The upper edge of an open keyboard, or 0. Nobody can type under the glass. */
    var keyboard = 0

    /** Small and out of the way while Mesa presses something under it. */
    private var tucked: RectF? = null
    var open = false
        private set(value) {
            if (field == value) return
            field = value
            if (!value) tall(false)
            host.opened(value)
        }

    /** How much of the screen the open panel may take. The user can pull it up. */
    private var share = TALLEST

    private fun tall(yes: Boolean) {
        share = if (yes) PULLED_UP else TALLEST
        panel.tall = yes
    }

    private fun grow() {
        tall(true)
        refit()
    }

    val showing: Boolean
        get() = seatWindow != null && !leaving

    init {
        val saved = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        atRight = saved.getBoolean("right", true)
        above = saved.getFloat("above", HOME_ABOVE)
    }

    // ---- what the assistant asks for ----

    /** Put it on the screen. False: Android does not allow it. */
    fun show(): Boolean {
        if (seatWindow != null) {
            if (leaving) {
                leaving = false
                glass.stay()
                refit()
            }
            return true
        }
        measureScreen()
        val place = RectF()
        pillPlace(place)
        place.roundOut(seatPlace)
        stagePlace.set(seatPlace)
        stageUp = false
        val first = Pane(seat, WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH, seatPlace)
        val second = Pane(stage, 0, stagePlace)
        try {
            first.show()
            second.show()
            second.seen(false)
        } catch (err: RuntimeException) {
            Log.w(TAG, "assistant refused: ${err.javaClass.simpleName}")
            first.dismiss()
            return false
        }
        seatWindow = first
        stageWindow = second
        visible = true
        seat.frozen = false
        stage.frozen = false
        stand = Stand.SEATED
        glass.begin(place)
        look()
        glass.arrive()
        return true
    }

    /**
     * One window. Its name is how [com.thamir.mesa.driver.ScreenState] tells Mesa's own glass
     * from the app that Mesa works in.
     */
    private inner class Pane(holder: Holder, flags: Int, place: Rect) : Dialog(ctx, R.style.Theme_Mesa_Dock) {
        private var edge = Edge()
        private var tries = 0

        init {
            setTitle(ScreenState.OWN_GLASS)
            setCanceledOnTouchOutside(false)
            setCancelable(false)
            window?.apply {
                addFlags(FLAGS or flags)
                clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) setDecorFitsSystemWindows(false)
                setBackgroundDrawable(edge)
            }
            holder.pane = this
            holder.leaveParent()
            setContentView(holder, ViewGroup.LayoutParams(MATCH, MATCH))
            put(place)
        }

        fun put(place: Rect) {
            val attributes = window?.attributes ?: return
            put(attributes, place)
            window?.attributes = attributes
        }

        /**
         * Android blurs the whole window behind its background, and keeps the blur as a layer
         * under it. That layer is the only thing here that can follow the glass.
         */
        private fun blurLayer(): Drawable? {
            (edge.callback as? LayerDrawable)?.let { return lowest(it) }
            if (!canBlur() || tries > MOST_TRIES) return null
            if (tries++ == 0) window?.setBackgroundBlurRadius(ctx.dpi(BLUR))
            // It does not come at once, and it lies under the background that is set after it.
            edge = Edge()
            window?.setBackgroundDrawable(edge)
            return (edge.callback as? LayerDrawable)?.let(::lowest)
        }

        private fun lowest(layers: LayerDrawable): Drawable? {
            val decor = window?.decorView ?: return null
            // A new size would spread the layer over the whole window while it is drawn.
            layers.setBounds(0, 0, decor.width, decor.height)
            return if (layers.numberOfLayers > 1) layers.getDrawable(0) else null
        }

        /**
         * Blur what is behind [place] of this window, as strongly as [share] says. False: it
         * cannot be done.
         */
        fun frost(place: Rect, round: Float, share: Float): Boolean {
            val layer = blurLayer() ?: return false
            val can = canBlur()
            edge.round = round
            layer.bounds = place
            layer.alpha = if (can) (share * 255f).roundToInt().coerceIn(0, 255) else 0
            return can
        }

        /** Take the keyboard from the app below, or give it back. */
        fun takeKeys(yes: Boolean) {
            val attributes = window?.attributes ?: return
            val quiet = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
            attributes.flags = if (yes) attributes.flags and quiet.inv() else attributes.flags or quiet
            attributes.softInputMode = if (yes) KEYS else WindowManager.LayoutParams.SOFT_INPUT_STATE_UNSPECIFIED
            window?.attributes = attributes
        }

        override fun onWindowFocusChanged(hasFocus: Boolean) {
            super.onWindowFocusChanged(hasFocus)
            if (hasFocus && typing) keys.showSoftInput(panel.field, 0)
        }

        fun seen(yes: Boolean) {
            window?.decorView?.visibility = if (yes) View.VISIBLE else View.GONE
        }

        private var beside = false

        override fun dispatchTouchEvent(event: MotionEvent): Boolean {
            // With the keyboard, the window also gets the touches beside it.
            if (event.actionMasked == MotionEvent.ACTION_DOWN) {
                beside = typing && !seatPlace.contains(event.rawX.toInt(), event.rawY.toInt())
                if (beside) host.makeSmall()
            }
            if (beside) return true
            if (event.actionMasked != MotionEvent.ACTION_OUTSIDE) return super.dispatchTouchEvent(event)
            host.outside(event.rawX.toInt(), event.rawY.toInt())
            if (open && stand == Stand.SEATED) host.makeSmall()
            return true
        }

        @Deprecated("Deprecated in Java")
        override fun onBackPressed() = host.makeSmall()
    }

    fun hide() {
        if (!showing) return
        stopTyping()
        leaving = true
        host.covers(null)
        glass.leave(::remove)
    }

    private fun remove() {
        turn++
        orders++
        stageUp = false
        stageLeaves = false
        changing = false
        leaving = false
        open = false
        tucked = null
        keyboard = 0
        main.removeCallbacks(untuck)
        glass.leaveParent()
        attempt { stageWindow?.dismiss() }
        attempt { seatWindow?.dismiss() }
        stageWindow = null
        seatWindow = null
        stand = Stand.SEATED
    }

    /** Mesa's own page shows the assistant itself. */
    fun setVisible(show: Boolean) {
        if (seatWindow == null || visible == show) return
        visible = show
        stopTyping()
        if (!show) sitAtOnce(glass.goal())
        seatWindow?.seen(show)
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
        if (typing) return slideTo(place)
        if (visible) glass.moveTo(place) else sitAtOnce(place)
    }

    /** Where the glass stands, or is going to. */
    fun place(): Rect? {
        if (!showing || !visible) return null
        return Rect().also { glass.goal().roundOut(it) }
    }

    /** How round its corners are. */
    val corner: Float
        get() = ctx.dp(if (open) PANEL_CORNER else PILL_CORNER)

    fun openPanel() {
        if (open || !showing || !visible) return
        open = true
        tucked = null
        val place = RectF()
        panelPlace(place)
        glass.unfold(place)
    }

    /**
     * Write in the panel. The window takes the keyboard, and the glass must not go over to
     * the stage: the text box would lose its cursor. The window itself moves instead.
     */
    fun startTyping() {
        if (typing || !open || !showing || !visible) return
        if (stand != Stand.SEATED || !glass.isStill()) sitAtOnce(glass.goal())
        typing = true
        seatWindow?.takeKeys(true)
        panel.field.requestFocus()
        keys.showSoftInput(panel.field, 0)
    }

    fun stopTyping() {
        if (!typing) return
        keys.hideSoftInputFromWindow(seat.windowToken, 0)
        slide?.cancel()
        typing = false
        panel.field.clearFocus()
        seatWindow?.takeKeys(false)
        // It is on its way out, and nothing should wait for it.
        keyboard = 0
        glass.sit(RectF(seatPlace))
    }

    /** The upper edge of the keyboard, or 0. */
    fun keyboardAt(edge: Int) {
        if (keyboard == edge) return
        val closed = typing && edge == 0
        keyboard = edge
        if (closed) stopTyping()
        refit()
    }

    /** Move the window, and the glass with it. */
    private fun slideTo(place: RectF) {
        if (place == glass.goal()) return
        slide?.cancel()
        val to = Rect()
        place.roundOut(to)
        val from = Rect(to).apply { offsetTo(to.left, seatPlace.bottom - to.height()) }
        glass.sit(place)
        placeSeat(from)
        slide = ValueAnimator.ofInt(from.top, to.top).apply {
            duration = if (MesaLook.still) 0L else SLIDE_MS
            interpolator = GLIDE
            addUpdateListener {
                val top = it.animatedValue as Int
                placeSeat(Rect(to).apply { offsetTo(to.left, top) })
                if (top == to.top) report()
            }
            start()
        }
    }

    /** Where the keyboard is, as Android tells the window that has it. */
    private fun watchKeyboard(insets: WindowInsets) {
        if (!typing || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        val covered = insets.getInsets(WindowInsets.Type.ime()).bottom
        val seen = insets.isVisible(WindowInsets.Type.ime())
        val at = IntArray(2)
        seat.getLocationOnScreen(at)
        val edge = at[1] + seat.height - covered
        when {
            seen && covered > 0 && abs(edge - keyboard) > ctx.dp(12f) -> main.post { if (typing) keyboardAt(edge) }
            !seen && keyboard > 0 -> main.post { if (typing) keyboardAt(0) }
        }
    }

    fun closePanel() {
        if (!open) return
        stopTyping()
        open = false
        val place = RectF()
        pillPlace(place)
        glass.fold(place)
    }

    /** Free the point [x], [y] at once: Mesa is about to press what lies there. */
    fun makeWay(x: Int, y: Int) {
        if (!showing || !visible) return
        stopTyping()
        open = false
        val side = ctx.dp(68f)
        val rest = RectF()
        pillPlace(rest)
        val low = if (down) rest.top else rest.bottom - side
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
        val same = tucked == spot && stand == Stand.SEATED
        tucked = spot
        main.removeCallbacks(untuck)
        main.postDelayed(untuck, TUCK_MS)
        if (same) return
        sitAtOnce(spot)
        glass.appear()
    }

    private val untuck = Runnable {
        tucked = null
        refit()
    }

    // ---- places ----

    private fun pillPlace(into: RectF) {
        val margin = ctx.dp(MARGIN)
        val left = bars.left + margin
        val end = screen.right - bars.right - margin
        val (width, height) = pill.sizeIn(min(end - left, ctx.dp(WIDEST)).toInt())
        glass.pillSize(width, height)
        val rest = ctx.dp(68f)
        val lowest = screen.bottom - bars.bottom - ctx.dp(8f)
        val highest = bars.top + ctx.dp(8f)
        var bottom = min(floor(), screen.bottom - bars.bottom - ctx.dp(max(above, lift)))
        bottom = bottom.coerceIn(highest + rest, max(highest + rest, lowest))
        // In the upper half it grows down, so that its button stays where it is.
        down = bottom < (screen.top + screen.bottom) / 2f
        var top = if (down) bottom - rest else bottom - height
        top = top.coerceIn(highest, max(highest, lowest - height))
        if (atRight) into.set(end - width, top, end, top + height) else into.set(left, top, left + width, top + height)
        into.roundOff()
    }

    private fun panelPlace(into: RectF) {
        val margin = ctx.dp(8f)
        val room = screen.width() - bars.left - bars.right - 2 * margin
        val width = min(room, ctx.dp(WIDEST))
        val middle = bars.left + margin + room / 2f
        val bottom = min(floor(), screen.bottom - bars.bottom - max(margin, ctx.dp(lift)))
        val most = min(screen.height() * share, bottom - bars.top - margin)
        val height = panel.heightIn(width.toInt(), most.toInt())
        into.set(middle - width / 2f, bottom - height, middle + width / 2f, bottom)
        into.roundOff()
    }

    /** Nothing goes lower than this. */
    private fun floor(): Float =
        (if (keyboard > 0) min(keyboard, screen.bottom) else screen.bottom) - ctx.dp(8f)

    /** Whole pixels: the seat has no others. */
    private fun RectF.roundOff() = set(
        left.roundToInt().toFloat(),
        top.roundToInt().toFloat(),
        right.roundToInt().toFloat(),
        bottom.roundToInt().toFloat(),
    )

    private fun measureScreen() {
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

    // ---- the two windows ----

    private fun put(attributes: WindowManager.LayoutParams, place: Rect) {
        attributes.type = WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
        attributes.gravity = Gravity.TOP or Gravity.LEFT
        attributes.x = place.left
        attributes.y = place.top
        attributes.width = place.width()
        attributes.height = place.height()
        attributes.format = PixelFormat.TRANSLUCENT
        attributes.windowAnimations = 0
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            attributes.setCanPlayMoveAnimation(false)
        }
        attributes.layoutInDisplayCutoutMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            attributes.fitInsetsTypes = 0
            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        } else {
            WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
    }

    private fun placeSeat(place: Rect) {
        if (place == seatPlace) return
        seatPlace.set(place)
        attempt { seatWindow?.put(place) }
    }

    private fun placeStage(place: Rect) {
        if (place == stagePlace) return
        stagePlace.set(place)
        attempt { stageWindow?.put(place) }
    }

    private inline fun attempt(change: () -> Unit) {
        try {
            change()
        } catch (err: RuntimeException) {
            Log.w(TAG, "assistant could not move: ${err.javaClass.simpleName}")
        }
    }

    /** The glass is about to move through [area]. */
    private fun toStage(area: Rect) {
        needed.set(area)
        when (stand) {
            Stand.SEATED -> {
                stand = Stand.TO_STAGE
                raiseStage()
            }
            // The stage looks at what is needed when it is up.
            Stand.TO_STAGE -> return
            Stand.MOVING -> {
                if (!stagePlace.contains(area)) changeStage()
                return
            }
            Stand.SEAT_READY -> {
                if (changing) return
                turn++
                stand = Stand.MOVING
                toStage(area)
                return
            }
            // It goes on as soon as the glass has arrived in the seat.
            Stand.TO_SEAT -> return
        }
        report()
    }

    /** A finger is down, and most fingers want to move something: be ready for it. */
    private fun warmStage(area: Rect) {
        main.removeCallbacks(cool)
        if (stand != Stand.SEATED || stageUp || stageLeaves || typing) return
        needed.set(area)
        raiseStage()
        report()
    }

    /** Nothing moved: the app below gets its touches back. */
    private val cool = Runnable {
        if (stand == Stand.SEATED) clearStage()
    }

    /** Get the stage on the screen, still empty, and then the glass onto it. */
    private fun raiseStage() {
        // It comes back here when it is gone.
        if (stageLeaves) return
        if (stageUp) {
            if (stagePlace.contains(needed)) enterStage() else clearStage()
            return
        }
        placeStage(needed)
        stage.frozen = false
        stageWindow?.seen(true)
        val mine = ++orders
        var tries = 0
        fun look() {
            if (mine != orders) return
            if (!stage.isAt(stagePlace) && tries++ < MOST_TRIES) {
                stage.postOnAnimation(::look)
                return
            }
            afterFrame(stage, { mine == orders }) {
                stageUp = true
                raiseStage()
            }
        }
        look()
    }

    private fun enterStage() {
        if (stand != Stand.TO_STAGE) return
        handOver(seat, stage, early = true) {
            stand = Stand.MOVING
            if (stagePlace.contains(needed)) glass.invalidate() else changeStage()
        }
    }

    /**
     * It needs more room than the stage has. A stage that is seen cannot change: the glass
     * waits a blink in the seat, just where it is, and goes on from there on a larger one.
     */
    private fun changeStage() {
        val here = Rect()
        glass.here(here)
        toSeat(here)
        changing = stand == Stand.SEAT_READY || stand == Stand.TO_SEAT
    }

    /** The glass stands still at [place]. */
    private fun toSeat(place: Rect) {
        stand = Stand.SEAT_READY
        placeSeat(place)
        val mine = ++turn
        var tries = 0
        // The seat is empty. Only once Android has it in its new place does it get the glass.
        fun look() {
            if (mine != turn) return
            if (!seat.isAt(place) && tries++ < MOST_TRIES) {
                seat.postOnAnimation(::look)
                return
            }
            afterFrame(seat, { mine == turn }) {
                stand = Stand.TO_SEAT
                handOver(stage, seat, early = false) {
                    stand = Stand.SEATED
                    changing = false
                    clearStage()
                    glass.seated()
                    report()
                }
            }
        }
        look()
    }

    /**
     * Hide the stage. Android shows it for a frame or two longer, and moved in that time it
     * would show its old picture in the new place.
     */
    private fun clearStage() {
        main.removeCallbacks(cool)
        stageWindow?.seen(false)
        stageUp = false
        stageLeaves = true
        val mine = ++orders
        var frames = 0
        fun next() {
            if (mine != orders) return
            if (++frames < FRAMES_TO_HIDE) {
                seat.postOnAnimation(::next)
                return
            }
            stageLeaves = false
            if (stand == Stand.TO_STAGE) raiseStage() else report()
        }
        seat.postOnAnimation(::next)
    }

    /** Without a movement: the glass is in its seat at [place]. */
    private fun sitAtOnce(place: RectF) {
        turn++
        changing = false
        glass.sit(place)
        val whole = Rect()
        place.roundOut(whole)
        placeSeat(whole)
        seat.frozen = false
        seat.take()
        stand = Stand.SEATED
        clearStage()
        report()
    }

    /**
     * The glass goes from one window to the other. Android shows both changes in one picture,
     * so not even clear glass is seen twice or not at all. [early]: go on as soon as that
     * picture is on its way.
     */
    private fun handOver(from: Holder, to: Holder, early: Boolean, then: () -> Unit) {
        to.frozen = false
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            val both = SurfaceSyncGroup(TAG)
            val one = from.rootSurfaceControl
            val other = to.rootSurfaceControl
            if (one != null && other != null && both.add(one, null) && both.add(other, null)) {
                to.take()
                from.invalidate()
                val mine = ++turn
                val mark = SurfaceControl.Transaction()
                if (!early) whenShown(mark, { mine == turn }, then)
                both.addTransaction(mark)
                both.markSyncReady()
                if (early) then()
                return
            }
            both.markSyncReady()
        }
        // The old picture stays until the new one is there. It is the same, and not clear.
        from.frozen = true
        to.take()
        val mine = ++turn
        afterFrame(to, { mine == turn }) {
            from.frozen = false
            from.invalidate()
            then()
        }
    }

    /** Do something once what [view] draws next is on the screen, if it is still [wanted]. */
    private fun afterFrame(view: View, wanted: () -> Boolean, then: () -> Unit) {
        val root = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) view.rootSurfaceControl else null
        if (root != null) {
            val mark = SurfaceControl.Transaction()
            whenShown(mark, wanted, then)
            root.applyTransactionOnDraw(mark)
        } else {
            val once = once(wanted, then)
            view.viewTreeObserver.registerFrameCommitCallback {
                view.postOnAnimation { view.postOnAnimation(once) }
            }
        }
        view.invalidate()
    }

    /** Android says when it has taken the picture with this [mark] to the screen. */
    private fun whenShown(mark: SurfaceControl.Transaction, wanted: () -> Boolean, then: () -> Unit) {
        val once = once(wanted, then)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            mark.addTransactionCommittedListener({ main.post(it) }) { once.run() }
        }
    }

    /** A picture that never comes must not leave the glass between two windows. */
    private fun once(wanted: () -> Boolean, then: () -> Unit): Runnable {
        var done = false
        val run = Runnable {
            if (!done) {
                done = true
                if (wanted()) then()
            }
        }
        main.postDelayed(run, FRAME_LIMIT_MS)
        return run
    }

    /** One window's side of it: it holds the glass or nothing, and passes on every finger. */
    @SuppressLint("ViewConstructor")
    private inner class Holder : FrameLayout(ctx) {
        /** Keep the picture that is on the screen, whatever happens to the contents. */
        var frozen = false
        var pane: Pane? = null
        private val at = IntArray(2)

        init {
            clipChildren = false
            setOnApplyWindowInsetsListener { _, insets ->
                watchKeyboard(insets)
                insets
            }
        }

        fun take() {
            if (glass.parent === this) return
            glass.leaveParent()
            addView(glass, LayoutParams(MATCH, MATCH))
        }

        fun isAt(place: Rect): Boolean {
            getLocationOnScreen(at)
            return at[0] == place.left && at[1] == place.top &&
                width == place.width() && height == place.height() && !isLayoutRequested
        }

        override fun onAttachedToWindow() {
            super.onAttachedToWindow()
            viewTreeObserver.addOnPreDrawListener {
                if (!frozen) {
                    if (glass.parent === this) glass.prepare(this) else glass.expect(this)
                }
                !frozen
            }
        }

        override fun dispatchTouchEvent(event: MotionEvent): Boolean {
            glass.finger(event)
            return true
        }
    }

    /** Tell where touches are taken, once the windows are really there. */
    private fun report() {
        if (!showing || !visible) {
            host.covers(null)
            return
        }
        val mine = turn
        seat.postOnAnimation {
            seat.post {
                if (!showing || !visible || mine != turn) return@post
                val seated = stand == Stand.SEATED && !stageUp && !stageLeaves
                host.covers(Rect(if (seated) seatPlace else stagePlace))
            }
        }
    }

    /** Clear glass needs a clean change between the windows, which Android 14 brought. */
    private fun canBlur(): Boolean = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE &&
        MesaLook.blur && manager.isCrossWindowBlurEnabled

    /** Draws nothing. Android takes the round corners of the blur from it. */
    private class Edge : Drawable() {
        var round = 0f

        override fun draw(canvas: Canvas) = Unit
        override fun setAlpha(alpha: Int) = Unit
        override fun setColorFilter(filter: ColorFilter?) = Unit
        override fun getOutline(outline: Outline) = outline.setRoundRect(bounds, round)

        @Deprecated("Deprecated in Java")
        override fun getOpacity(): Int = PixelFormat.TRANSLUCENT
    }

    private fun View.leaveParent() {
        (parent as? ViewGroup)?.removeView(this)
    }

    /** The glass itself, with the pill and the panel on it. All its places are on the screen. */
    private inner class Glass : ViewGroup(ctx) {
        private val sides = List(4) { Spring() }
        private val corner = Spring()

        // Shares from 0 to 100, so that one spring fits all.
        private val panelShare = Spring(FADE, 1f)
        private val there = Spring(FADE, 1f)
        private val all = sides + listOf(corner, panelShare, there)

        /** Where the contents of each stand while one folds into the other. */
        private val pillSpot = RectF()
        private val panelSpot = RectF()
        private var pillWidth = 0
        private var pillHeight = 0
        private var folding = false
        private var arriving = false
        private var moving = false
        private var last = 0L
        private var afterwards: (() -> Unit)? = null

        private val at = IntArray(2)
        private val spot = PointF()
        private val box = RectF()
        private val patch = Rect()
        private var blurred = false
        private val shape = Path()
        private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
        private val line = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
        private var solid = 0
        private var frosted = 0

        private val slop = ViewConfiguration.get(ctx).scaledTouchSlop
        private var pull = Pull.NONE
        private var touching = false
        private var downX = 0f
        private var downY = 0f
        private val from = RectF()
        private var speeds: VelocityTracker? = null

        init {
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
            invalidate()
        }

        fun isStill() = !moving && pull == Pull.NONE

        fun goal() = RectF(sides[0].goal, sides[1].goal, sides[2].goal, sides[3].goal)

        private fun set(place: RectF) {
            sides[0].jump(place.left)
            sides[1].jump(place.top)
            sides[2].jump(place.right)
            sides[3].jump(place.bottom)
        }

        private fun now(into: RectF) {
            into.set(sides[0].at, sides[1].at, sides[2].at, sides[3].at)
        }

        /**
         * Where it is drawn. A finger may be quicker than the stage. The seat has no room to
         * follow it, so until then the glass waits there, whole.
         */
        private fun shown(into: RectF) {
            if (parent === seat && stand == Stand.TO_STAGE) into.set(seatPlace) else now(into)
        }

        /** The whole pixels it covers at this moment. */
        fun here(into: Rect) {
            now(box)
            box.roundOut(into)
        }

        fun begin(place: RectF) {
            set(place)
            showOne()
        }

        /** Only the pill or only the panel, whichever it is now. */
        private fun showOne() {
            if (folding && !open) pill.shape.like(panel.shape)
            folding = false
            pill.shape.lent = false
            panel.shape.lent = false
            panelShare.jump(if (open) 100f else 0f)
            corner.jump(ctx.dp(if (open) PANEL_CORNER else PILL_CORNER))
            panel.visibility = if (open) VISIBLE else INVISIBLE
            pill.visibility = if (open) INVISIBLE else VISIBLE
        }

        /** It grows out of its lower corner when it first appears. */
        fun arrive() {
            arriving = true
            val place = goal()
            there.jump(0f)
            there.goal = 100f
            val small = RectF(place)
            val cut = place.width() * 0.3f
            if (atRight) small.left += cut else small.right -= cut
            small.top += place.height() * 0.3f
            small.offset(0f, ctx.dp(40f))
            set(small)
            aim(place)
        }

        fun appear() {
            there.jump(0f)
            there.goal = 100f
            start()
        }

        fun leave(then: () -> Unit) {
            there.goal = 0f
            afterwards = then
            invalidate()
            // Whatever happens to the frames, the windows must go.
            main.postDelayed(gone, LEAVE_MS)
        }

        private val gone = Runnable {
            val then = afterwards ?: return@Runnable
            afterwards = null
            moving = false
            then()
        }

        /** It is wanted again before it was gone. */
        fun stay() {
            main.removeCallbacks(gone)
            afterwards = null
            there.goal = 100f
            invalidate()
        }

        fun pillSize(width: Int, height: Int) {
            if (width == pillWidth && height == pillHeight) return
            pillWidth = width
            pillHeight = height
            requestLayout()
        }

        fun moveTo(place: RectF) {
            if (open) panelSpot.set(place) else pillSpot.set(place)
            requestLayout()
            if (place != goal()) aim(place)
        }

        /** Be at [place] without a movement. */
        fun sit(place: RectF) {
            set(place)
            if (open) panelSpot.set(place) else pillSpot.set(place)
            showOne()
            requestLayout()
            start()
        }

        fun unfold(place: RectF) {
            now(pillSpot)
            panelSpot.set(place)
            lend()
            panel.shape.like(pill.shape)
            panelShare.goal = 100f
            panel.visibility = VISIBLE
            corner.goal = ctx.dp(PANEL_CORNER)
            requestLayout()
            aim(place)
        }

        /** One shape travels, instead of one that goes and one that comes. */
        private fun lend() {
            folding = true
            pill.shape.lent = true
            panel.shape.lent = true
        }

        fun fold(place: RectF) {
            now(panelSpot)
            pillSpot.set(place)
            lend()
            panelShare.goal = 0f
            pill.visibility = VISIBLE
            corner.goal = ctx.dp(PILL_CORNER)
            requestLayout()
            aim(place)
        }

        /** Start towards [place], on a stage that has room for the whole way. */
        private fun aim(place: RectF) {
            now(box)
            sides[0].goal = place.left
            sides[1].goal = place.top
            sides[2].goal = place.right
            sides[3].goal = place.bottom
            if (MesaLook.still) {
                set(place)
                corner.jump(corner.goal)
            }
            // Beyond the screen there is nothing to see, and Mesa must not take it for screen.
            toStage(room(place).apply { intersect(screen) })
            start()
        }

        /**
         * The part of the screen for the way to [place]. It also has room for what may come
         * next: a stage that changes while it is seen would shift its picture for a moment.
         */
        private fun room(place: RectF): Rect {
            // On its way back to the button nothing follows, and the app below wants its touches.
            // While it still appears, somebody may already be speaking.
            if (place.width() <= ctx.dp(70f) && !arriving) {
                val way = Rect()
                RectF(box).apply { union(place) }.roundOut(way)
                way.inset(-ctx.dpi(48f), -ctx.dpi(48f))
                return way
            }
            val tall = if (open || folding) screen.height() * share + ctx.dp(40f) else ctx.dp(PILL_ROOM)
            val edge = ctx.dp(48f)
            val top = min(box.top, place.top)
            val bottom = max(box.bottom, place.bottom)
            return if (down && !open && !folding) {
                Rect(screen.left, (top - edge).toInt(), screen.right, (max(bottom, top + tall) + edge).toInt())
            } else {
                Rect(screen.left, (min(top, bottom - tall) - edge).toInt(), screen.right, (bottom + edge).toInt())
            }
        }

        private fun start() {
            if (!moving) last = 0L
            moving = true
            postInvalidateOnAnimation()
        }

        /** The glass is in its seat and still. */
        fun seated() {
            now(box)
            if (box != goal() || !corner.resting) {
                // It was sent somewhere else on its way here.
                aim(goal())
                return
            }
            arriving = false
            if (all.any { !it.resting }) postInvalidateOnAnimation()
        }

        /** Everything for the next picture in [holder]. The blur has to know before it is drawn. */
        fun prepare(holder: Holder) {
            step()
            findPatch(holder)
            val had = blurred
            blurred = holder.pane?.frost(patch, roundNow(), there.at / 100f) == true
            if (had != blurred) invalidate()
        }

        /**
         * The same for a window that has no glass. Android learns the place of a blur beside the
         * drawing, now and then a picture late. The window that gets the glass next has one
         * already in the right place, too faint to be seen.
         */
        fun expect(holder: Holder) {
            val next = if (holder === stage) stand != Stand.MOVING else stand == Stand.SEAT_READY
            if (next) findPatch(holder) else patch.setEmpty()
            holder.pane?.frost(patch, roundNow(), if (next) FAINT else 0f)
        }

        private fun findPatch(holder: Holder) {
            if (holder === seat) shown(box) else now(box)
            holder.getLocationOnScreen(at)
            if (typing) {
                // The window is moving with everything in it.
                at[0] = box.left.toInt()
                at[1] = box.top.toInt()
            }
            box.offset(-at[0].toFloat(), -at[1].toFloat())
            box.round(patch)
        }

        private fun roundNow() = min(corner.at, min(box.width(), box.height()) / 2f)

        private fun step() {
            val time = SystemClock.uptimeMillis()
            val seconds = if (last == 0L) 0.008f else (time - last) / 1000f
            last = time
            // While the windows change over, the glass is a still picture.
            if (stand == Stand.TO_SEAT || stand == Stand.TO_STAGE || changing) {
                last = 0L
                return
            }
            all.forEach { it.step(seconds) }
            if (afterwards != null) {
                if (there.at < 8f) {
                    main.removeCallbacks(gone)
                    main.post(gone)
                } else {
                    postInvalidateOnAnimation()
                }
                return
            }
            val arrived = sides.all { it.resting } && corner.resting && panelShare.resting
            if (arrived && moving && pull == Pull.NONE && !touching) {
                if (stand == Stand.MOVING) {
                    moving = false
                    showOne()
                    val whole = Rect()
                    goal().roundOut(whole)
                    // Not in the middle of drawing.
                    main.post { if (!moving && stand == Stand.MOVING) toSeat(whole) }
                } else if (stand == Stand.SEATED) {
                    moving = false
                    main.post(::seated)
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

        /** The contents of the pill ride on the glass's left edge, as those of the panel do. */
        private fun pillLeft() = box.left

        private fun pillTop() = if (down || folding) box.top else box.bottom - pill.height

        private fun panelLeft() = box.left

        private fun panelTop() = box.top

        /** The voice's shape between its place in the button and the one in the panel. */
        private fun drawTraveller(canvas: Canvas) {
            val way = panelSpot.height() - pillSpot.height()
            val part = if (way < 1f) 1f else ((box.height() - pillSpot.height()) / way).coerceIn(0f, 1f)
            val shape = panel.shape
            panel.shapeSpot(spot)
            val small = pill.shape
            val x = small.left + small.width / 2f
            val y = small.top + small.height / 2f
            val size = (small.width + (shape.width - small.width) * part) / max(1, shape.width)
            canvas.save()
            canvas.translate(box.left + x + (spot.x - x) * part, box.top + y + (spot.y - y) * part)
            canvas.scale(size, size)
            canvas.translate(-shape.width / 2f, -shape.height / 2f)
            shape.paint(canvas)
            canvas.restore()
        }

        override fun dispatchDraw(canvas: Canvas) {
            shown(box)
            val share = panelShare.at / 100f
            alpha = (there.at / 100f).coerceIn(0f, 1f)
            canvas.save()
            canvas.translate(-at[0].toFloat(), -at[1].toFloat())
            val round = roundNow()
            fill.color = if (blurred) frosted else solid
            canvas.drawRoundRect(box, round, round, fill)
            canvas.save()
            shape.rewind()
            shape.addRoundRect(box, round, round, Path.Direction.CW)
            canvas.clipPath(shape)
            val time = drawingTime
            if (pill.visibility == VISIBLE && share < 0.98f) {
                pill.alpha = (1f - share * 3.4f).coerceIn(0f, 1f)
                pill.follow(if (folding || tucked != null) pill.width.toFloat() else box.width())
                canvas.save()
                canvas.translate(pillLeft(), pillTop())
                drawChild(canvas, pill, time)
                canvas.restore()
            }
            if (panel.visibility == VISIBLE && share > 0.02f) {
                panel.alpha = (share * 3f - 0.55f).coerceIn(0f, 1f)
                panel.follow(box.height())
                canvas.save()
                canvas.translate(panelLeft(), panelTop())
                drawChild(canvas, panel, time)
                canvas.restore()
            }
            if (folding) drawTraveller(canvas)
            canvas.restore()
            val half = line.strokeWidth / 2f
            box.inset(half, half)
            canvas.drawRoundRect(box, round - half, round - half, line)
            canvas.restore()
        }

        // ---- fingers ----

        /** One touch, from whichever window it came. */
        fun finger(event: MotionEvent) {
            host.touched()
            val action = event.actionMasked
            if (action == MotionEvent.ACTION_DOWN) {
                touching = true
                warmStage(reach())
            }
            val before = pull
            val dragged = before != Pull.NONE || follow(event)
            if (dragged && before != Pull.NONE) follow(event)
            val moved = MotionEvent.obtain(event)
            // It is the glass's from now on, and no longer a tap.
            if (dragged) moved.action = MotionEvent.ACTION_CANCEL
            if (!dragged || before == Pull.NONE) {
                now(box)
                val (left, top) = if (open) panelLeft() to panelTop() else pillLeft() to pillTop()
                moved.setLocation(event.rawX - left, event.rawY - top)
                (if (open) panel else pill).dispatchTouchEvent(moved)
            }
            moved.recycle()
            if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                touching = false
                if (stand == Stand.SEATED) main.postDelayed(cool, COOL_MS)
                if (moving) postInvalidateOnAnimation()
            }
        }

        /** Where this finger may take the glass. */
        private fun reach(): Rect {
            val area = Rect(screen)
            if (open) area.top = (min(goal().top, pillSpot.top) - ctx.dp(60f)).toInt().coerceAtLeast(screen.top)
            return area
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
                    if (pull == Pull.NONE && max(abs(dx), abs(dy)) > slop) pull = meant(dx, dy)
                    drag(dx, dy)
                }
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                    track(event)
                    // On a busy phone the last stretch of the way comes with the letting go.
                    if (event.actionMasked == MotionEvent.ACTION_UP) drag(dx, dy)
                    val was = pull
                    pull = Pull.NONE
                    if (was != Pull.NONE) release(was, dy, event)
                    speeds?.recycle()
                    speeds = null
                }
            }
            return pull != Pull.NONE
        }

        private fun meant(dx: Float, dy: Float): Pull {
            val how = if (open) Pull.PANEL else Pull.PILL
            if (open && (abs(dy) <= abs(dx) || panel.scrollsAt(downY - panelTop(), dy))) return Pull.NONE
            grab()
            return how
        }

        private fun track(event: MotionEvent) {
            val raw = MotionEvent.obtain(event)
            raw.setLocation(event.rawX, event.rawY)
            speeds?.addMovement(raw)
            raw.recycle()
        }

        /** The finger may go anywhere: the stage takes the room for it. */
        private fun grab() {
            if (typing) stopTyping()
            folding = false
            pill.shape.lent = false
            panel.shape.lent = false
            toStage(reach())
            start()
        }

        private fun drag(dx: Float, dy: Float) {
            when (pull) {
                // Down it comes along. Up it only gives a little.
                Pull.PANEL -> set(RectF(from).apply { offset(0f, if (dy > 0) dy else max(dy * 0.18f, -ctx.dp(40f))) })
                Pull.PILL -> set(RectF(from).apply { offset(dx, dy) })
                Pull.NONE -> return
            }
            postInvalidateOnAnimation()
        }

        private fun release(was: Pull, dy: Float, event: MotionEvent) {
            val up = event.actionMasked == MotionEvent.ACTION_UP
            speeds?.computeCurrentVelocity(1000)
            val vx = speeds?.xVelocity ?: 0f
            val vy = speeds?.yVelocity ?: 0f
            when (was) {
                Pull.PANEL -> {
                    sides[1].speed = vy
                    sides[3].speed = vy
                    when {
                        up && (dy > ctx.dp(90f) || vy > ctx.dp(900f)) -> host.makeSmall()
                        up && (dy < -ctx.dp(40f) || vy < -ctx.dp(900f)) -> grow()
                        else -> refit()
                    }
                }
                Pull.PILL -> {
                    // A quick flick or a short pull straight up opens it. Anything else has
                    // carried it somewhere.
                    val time = event.eventTime - event.downTime
                    val rise = max(-vy, -dy * 1000f / max(1L, time))
                    val flick = time < FLICK_MS && rise > ctx.dp(500f) && rise > abs(vx) * 1.2f
                    val lift = time < LIFT_MS && -dy > ctx.dp(24f) && -dy < ctx.dp(LIFT) &&
                        -dy > 2.5f * abs(event.rawX - downX)
                    if (up && (flick || lift)) {
                        host.openPanel(listen = false)
                        return
                    }
                    now(box)
                    // Where a throw would take it decides the side.
                    atRight = box.centerX() + vx * 0.12f > screen.exactCenterX()
                    val low = if (down) box.top + ctx.dp(68f) else box.bottom
                    val density = resources.displayMetrics.density
                    above = (screen.bottom - bars.bottom - low - vy * 0.06f) / density
                    above = above.coerceIn(8f, screen.height() / density)
                    ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
                        .putBoolean("right", atRight).putFloat("above", above).apply()
                    refit()
                    sides.forEachIndexed { i, side -> side.speed = if (i % 2 == 0) vx else vy }
                }
                Pull.NONE -> return
            }
        }

        override fun onConfigurationChanged(newConfig: Configuration) {
            super.onConfigurationChanged(newConfig)
            main.post {
                if (!showing) return@post
                measureScreen()
                this@DockWindow.look()
            }
        }
    }

    private companion object {
        const val TAG = "AssistantDock"
        const val PREFS = "mesa_dock"
        const val MATCH = ViewGroup.LayoutParams.MATCH_PARENT
        const val FLAGS = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
            WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
            WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
            WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED
        const val MARGIN = 12f

        /** Above the row of buttons that most apps have at the bottom. */
        const val HOME_ABOVE = 72f

        /** The tallest pill: an answer of seven lines. */
        const val PILL_ROOM = 210f
        const val WIDEST = 460f
        const val TALLEST = 0.56f
        const val PULLED_UP = 0.88f
        const val PILL_CORNER = 36f
        const val PANEL_CORNER = 40f
        const val BLUR = 26f
        const val FADE = 18f
        const val FLICK_MS = 340L

        /** A pull up that is longer or slower than this moves the button. */
        const val LIFT = 150f
        const val LIFT_MS = 700L
        const val TUCK_MS = 1100L
        const val LEAVE_MS = 420L

        /** Frames to wait for Android to put the empty seat into its place. */
        const val MOST_TRIES = 12
        const val FRAME_LIMIT_MS = 200L

        /** How long the stage waits for something to move after a touch. */
        const val COOL_MS = 300L

        /** Frames until a window that was told to hide is surely gone. */
        const val FRAMES_TO_HIDE = 3

        /** One step above nothing. */
        const val FAINT = 0.004f
        const val SLIDE_MS = 240L
        const val KEYS = WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE or
            WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE
        val GLIDE = PathInterpolator(0.2f, 0.7f, 0.1f, 1f)
    }
}
