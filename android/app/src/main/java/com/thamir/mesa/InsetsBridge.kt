package com.thamir.mesa

import android.view.View
import android.webkit.WebView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsAnimationCompat
import androidx.core.view.WindowInsetsCompat

/** Pushes CSS-px insets to the bridge; consumes system insets at the root. */
class InsetsBridge(private val root: View, private val activeWebView: () -> WebView?) {
    private var imeAnimating = false

    /**
     * Android does not always say that the keyboard has arrived, such as when it goes from one screen
     * to another. Then the text box would stay behind it.
     */
    private val arrived = Runnable { finish() }

    init {
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            applyInsets(insets)
            WindowInsetsCompat.CONSUMED
        }
        ViewCompat.setWindowInsetsAnimationCallback(
            root,
            object : WindowInsetsAnimationCompat.Callback(
                WindowInsetsAnimationCompat.Callback.DISPATCH_MODE_STOP
            ) {
                override fun onPrepare(animation: WindowInsetsAnimationCompat) {
                    val mask = animation.typeMask and WindowInsetsCompat.Type.ime()
                    if (mask == 0) return
                    imeAnimating = true
                    expectEnd()
                }

                override fun onProgress(
                    insets: WindowInsetsCompat,
                    runningAnimations: MutableList<WindowInsetsAnimationCompat>,
                ): WindowInsetsCompat {
                    // Only IME animations drive --ime; status/nav bar animations
                    // must not reset the composer offset mid-flight.
                    if (runningAnimations.any { it.typeMask and WindowInsetsCompat.Type.ime() != 0 }) {
                        push(insets, "progress", includeIme = true)
                        expectEnd()
                    }
                    return insets
                }

                override fun onEnd(animation: WindowInsetsAnimationCompat) {
                    if (animation.typeMask and WindowInsetsCompat.Type.ime() == 0) return
                    finish()
                }
            },
        )
    }

    private fun expectEnd() {
        root.removeCallbacks(arrived)
        root.postDelayed(arrived, QUIET_MS)
    }

    private fun finish() {
        root.removeCallbacks(arrived)
        imeAnimating = false
        ViewCompat.getRootWindowInsets(root)?.let { push(it, "end", includeIme = true) }
    }

    /** Re-push after a page finishes or a WebView is rebuilt. */
    fun repush() {
        ViewCompat.getRootWindowInsets(root)?.let { applyInsets(it) }
    }

    private fun applyInsets(insets: WindowInsetsCompat) {
        if (imeAnimating) {
            // Bars may change mid-animation, but pushing ime here would reset
            // both --ime and --ime-committed and snap the composer mid-flight.
            push(insets, "bars", includeIme = false)
        } else {
            push(insets, "apply", includeIme = true)
        }
    }

    private fun push(insets: WindowInsetsCompat, phase: String, includeIme: Boolean) {
        val bars = insets.getInsets(
            WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
        )
        val density = root.resources.displayMetrics.density.coerceAtLeast(0.01f)
        val sat = bars.top / density
        val sab = bars.bottom / density
        // From the edge of the screen, like the bars: the pages take the larger of the two.
        val keyboard = insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
        val ime = if (includeIme) keyboard / density else 0f
        activeWebView()?.evaluateJavascript(
            "window.mesaBridge&&window.mesaBridge.setInsets($sat,$sab,$ime,'$phase')",
            null,
        )
    }

    private companion object {
        /** Longest pause between two steps of the keyboard on its way. */
        const val QUIET_MS = 700L
    }
}
