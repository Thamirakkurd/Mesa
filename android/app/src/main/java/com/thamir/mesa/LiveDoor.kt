package com.thamir.mesa

import android.annotation.SuppressLint
import android.graphics.PixelFormat
import android.graphics.Rect
import android.os.Build
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.view.WindowManager.LayoutParams

/**
 * Takes the touches for the app that is live in Mesa's window.
 *
 * It is a window of its own because the keyboard belongs to the window that was touched last. This
 * one never wants it, so it stays with the app. Through Mesa's own window each touch would take the
 * keyboard away from the app.
 */
@SuppressLint("ViewConstructor")
class LiveDoor(private val owner: View, private val pass: (MotionEvent) -> Unit) : View(owner.context) {
    private var place: Rect? = null

    init {
        setWillNotDraw(true)
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    /** Lie over this part of Mesa's window, or go away. */
    fun lay(next: Rect?) {
        val now = next?.takeIf { !it.isEmpty && owner.isAttachedToWindow }?.let(::Rect)
        if (now == place) return
        val windows = context.getSystemService(WindowManager::class.java)
        when {
            now == null -> windows.removeViewImmediate(this)
            place == null -> windows.addView(this, params(now))
            else -> windows.updateViewLayout(this, params(now))
        }
        place = now
    }

    // The place comes from the page in pixels from the left edge, in every language.
    @SuppressLint("RtlHardcoded")
    private fun params(at: Rect) = LayoutParams(
        at.width(),
        at.height(),
        at.left,
        at.top,
        LayoutParams.TYPE_APPLICATION_PANEL,
        LayoutParams.FLAG_NOT_FOCUSABLE or LayoutParams.FLAG_NOT_TOUCH_MODAL or
            LayoutParams.FLAG_LAYOUT_IN_SCREEN or LayoutParams.FLAG_LAYOUT_NO_LIMITS,
        PixelFormat.TRANSLUCENT,
    ).apply {
        token = owner.windowToken
        gravity = Gravity.TOP or Gravity.LEFT
        softInputMode = LayoutParams.SOFT_INPUT_ADJUST_NOTHING
        title = "Mesa live app"
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) fitInsetsTypes = 0
    }

    // Every touch belongs to the app.
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        pass(event)
        return true
    }
}
