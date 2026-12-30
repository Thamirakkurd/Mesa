package com.thamir.mesa

import android.content.Context
import android.graphics.Color
import android.graphics.LinearGradient
import android.graphics.PixelFormat
import android.graphics.Shader
import android.hardware.input.InputManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.WindowManager
import android.widget.TextView

/**
 * One phrase for the person holding the phone. Separate from the progress pill
 * so using the Assistant dock or taking a screenshot leaves the words visible.
 * All window changes, including replacement and expiry, run on the main thread.
 */
internal class PilotText(private val context: Context) {
    private val main = Handler(Looper.getMainLooper())
    private var label: View? = null
    private var closed = false
    private val expire = Runnable { remove() }

    /** Rust sends id, lifetime in seconds, position and UTF-8 text. */
    fun request(payload: String) {
        val parts = payload.split('\t', limit = 4)
        val id = parts.firstOrNull()?.toLongOrNull() ?: return
        val deadline = SystemClock.uptimeMillis() + 2500
        main.post {
            val status = try {
                if (closed || parts.size != 4 || SystemClock.uptimeMillis() > deadline) {
                    "failed"
                } else {
                    show(parts[3], parts[2], parts[1].toLong().coerceIn(1, 120))
                }
            } catch (_: RuntimeException) {
                "failed"
            }
            MesaNative.nativePilotAction("pilot_text_reply\t$id\t$status")
        }
    }

    fun clear() {
        main.post { remove() }
    }

    fun close() {
        closed = true
        main.removeCallbacksAndMessages(null)
        remove()
    }

    private fun remove() {
        main.removeCallbacks(expire)
        val view = label ?: return
        label = null
        view.visibility = View.GONE
        try {
            context.getSystemService(WindowManager::class.java).removeViewImmediate(view)
        } catch (_: IllegalArgumentException) {
            // Android may already have detached the window on a permission change.
        }
    }

    private fun show(words: String, position: String, seconds: Long): String {
        remove()
        if (words.isBlank()) return "cleared"
        if (!Settings.canDrawOverlays(context)) return "permission"
        val params = WindowManager.LayoutParams(
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
            PixelFormat.TRANSLUCENT,
        ).apply {
            gravity = when (position) {
                "bottom" -> Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL
                "center" -> Gravity.CENTER
                else -> Gravity.TOP or Gravity.CENTER_HORIZONTAL
            }
            y = when {
                position == "center" -> 0
                position == "top" && PilotOverlay.enabled -> context.dpi(108f)
                else -> context.dpi(20f)
            }
            // Android 12+ blocks touches through opaque application overlays.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                alpha = context.getSystemService(InputManager::class.java).maximumObscuringOpacityForTouch
            }
        }
        val view = Phrase(context, words)
        context.getSystemService(WindowManager::class.java).addView(view, params)
        label = view
        main.postDelayed(expire, seconds * 1000)
        return "shown"
    }

    private class Phrase(ctx: Context, words: String) : TextView(ctx) {
        init {
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            textDirection = View.TEXT_DIRECTION_FIRST_STRONG
            gravity = Gravity.CENTER
            maxWidth = minOf(ctx.dpi(540f), resources.displayMetrics.widthPixels - ctx.dpi(28f))
            val horizontal = ctx.dpi(16f)
            val vertical = ctx.dpi(10f)
            setPadding(horizontal, vertical, horizontal, vertical)
            background = round(0xFF0C1023.toInt(), ctx.dp(18f))
            typeface = MesaLook.face(ctx, 750)
            val size = when {
                words.length > 100 -> 19f
                words.length > 54 -> 22f
                else -> 27f
            }
            setTextSize(TypedValue.COMPLEX_UNIT_PX, ctx.letters(size))
            setTextColor(Color.WHITE)
            text = words
        }

        override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
            super.onSizeChanged(w, h, oldw, oldh)
            val width = (w - paddingLeft - paddingRight).coerceAtLeast(1).toFloat()
            paint.shader = LinearGradient(
                0f, 0f, width, 0f,
                intArrayOf(0xFF65FFE2.toInt(), 0xFF99D9FF.toInt(), 0xFFF2B1FF.toInt(), 0xFFFFDA83.toInt()),
                null, Shader.TileMode.CLAMP,
            )
        }
    }
}
