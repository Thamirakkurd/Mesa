package com.thamir.mesa

import android.content.Context
import android.graphics.PixelFormat
import android.graphics.Rect
import android.os.Build
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.TextView
import com.thamir.mesa.driver.ScreenState
import kotlin.math.max
import kotlin.math.min

/** Buttons beside the pill, for what is asked for most, or for a choice. */
internal class DockChips(private val ctx: Context, private val pressed: (Chip) -> Unit) {
    /** One button. The engine knows what [action] means. */
    class Chip(val words: String, val picture: Int, val action: String)

    private val manager = ctx.getSystemService(Context.WINDOW_SERVICE) as WindowManager
    private val row = LinearLayout(ctx).apply {
        setPadding(ctx.dpi(EDGE), ctx.dpi(6f), ctx.dpi(EDGE), ctx.dpi(10f))
        clipToPadding = false
        clipChildren = false
    }
    private val scroll = HorizontalScrollView(ctx).apply {
        isHorizontalScrollBarEnabled = false
        overScrollMode = View.OVER_SCROLL_NEVER
        clipToPadding = false
        clipChildren = false
        addView(row)
    }
    private val params = WindowManager.LayoutParams(
        WindowManager.LayoutParams.WRAP_CONTENT,
        WindowManager.LayoutParams.WRAP_CONTENT,
        WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
        WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
            WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or
            WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
            WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS or
            WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED,
        PixelFormat.TRANSLUCENT,
    ).apply {
        gravity = Gravity.TOP or Gravity.LEFT
        title = ScreenState.OWN_GLASS
        windowAnimations = 0
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) fitInsetsTypes = 0
    }
    private var chips: List<Chip> = emptyList()
    private val beside = Rect()

    var showing = false
        private set

    /** Show [next] beside the pill, which is at [pill]. */
    fun show(next: List<Chip>, pill: Rect) {
        if (next.isEmpty()) return hide()
        val same = showing && next.map { it.action } == chips.map { it.action }
        beside.set(pill)
        if (same) return place()
        chips = next
        row.removeAllViews()
        for ((i, chip) in next.withIndex()) add(chip, i)
        scroll.scrollTo(0, 0)
        place()
    }

    private fun add(chip: Chip, number: Int) {
        val look = MesaLook.palette(ctx)
        val view = TextView(ctx)
        view.text = chip.words
        view.typeface = MesaLook.face(ctx, 600)
        view.setTextSize(TypedValue.COMPLEX_UNIT_PX, ctx.letters(15.5f))
        view.setTextColor(look.on)
        view.gravity = Gravity.CENTER_VERTICAL
        view.setPadding(ctx.dpi(15f), 0, ctx.dpi(17f), 0)
        view.background = round(look.glass, ctx.dp(22f)).apply { setStroke(ctx.dpi(1f), look.line) }
        view.elevation = ctx.dp(3f)
        if (chip.picture != 0) {
            val icon = ctx.getDrawable(chip.picture)!!.mutate()
            icon.setTint(look.p)
            icon.setBounds(0, 0, ctx.dpi(19f), ctx.dpi(19f))
            view.setCompoundDrawablesRelative(icon, null, null, null)
            view.compoundDrawablePadding = ctx.dpi(8f)
        }
        view.setOnClickListener { pressed(chip) }
        row.addView(
            view,
            LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, ctx.dpi(TALL)).apply {
                if (number > 0) marginStart = ctx.dpi(8f)
            },
        )
        if (MesaLook.still) return
        view.alpha = 0f
        view.translationY = ctx.dp(14f)
        view.animate().alpha(1f).translationY(0f).setStartDelay(35L * min(number, 6)).setDuration(230L).start()
    }

    /** Whether a finger at this point is on them. */
    fun holds(x: Int, y: Int): Boolean = showing &&
        x in params.x..params.x + params.width && y in params.y..params.y + params.height

    /** The pill has moved. */
    fun follow(pill: Rect?) {
        if (!showing || pill == null) return
        beside.set(pill)
        place()
    }

    private fun place() {
        val screen = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            manager.maximumWindowMetrics.bounds
        } else {
            Rect(0, 0, ctx.resources.displayMetrics.widthPixels, ctx.resources.displayMetrics.heightPixels)
        }
        val free = View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED)
        row.measure(free, free)
        val width = min(row.measuredWidth, screen.width())
        val height = row.measuredHeight
        val upper = beside.centerY() < screen.height() / 2
        val left = beside.left - ctx.dpi(EDGE)
        params.width = width
        params.height = height
        // At the side where the pill stands.
        params.x = (if (left + width <= screen.right) left else beside.right + ctx.dpi(EDGE) - width)
            .coerceIn(0, max(0, screen.right - width))
        params.y = if (upper) beside.bottom + ctx.dpi(2f) else beside.top - height
        try {
            if (showing) manager.updateViewLayout(scroll, params) else manager.addView(scroll, params)
            showing = true
        } catch (err: RuntimeException) {
            Log.w("DockChips", "refused: ${err.javaClass.simpleName}")
        }
    }

    fun hide() {
        if (!showing) return
        showing = false
        chips = emptyList()
        try {
            manager.removeViewImmediate(scroll)
        } catch (err: RuntimeException) {
            Log.w("DockChips", "already gone: ${err.javaClass.simpleName}")
        }
    }

    companion object {
        private const val TALL = 44f

        /** Room for the shadow, and for a finger at the edge of the screen. */
        private const val EDGE = 10f

        /** What is offered when the assistant opens. */
        val FIRST = listOf(
            Chip("Translate", R.drawable.ic_dock_translate, "lens\ttranslate"),
            Chip("Select", R.drawable.ic_dock_select, "lens\tselect"),
            Chip("Summarise", R.drawable.ic_dock_sum, "lens\tsummarise"),
        )

        /** The same while a game is open. */
        val PLAY = Chip("Play", R.drawable.ic_dock_play, "game\tstart")

        /** The engine's choice: a line for each, with the words before its action. */
        fun read(lines: String): List<Chip> = lines.lines().mapNotNull { line ->
            val words = line.substringBefore('\t')
            val action = line.substringAfter('\t', "")
            if (words.isBlank() || action.isBlank()) null else Chip(words, 0, action)
        }
    }
}
