package com.thamir.mesa

import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.View
import android.webkit.JavascriptInterface

/**
 * Haptic ticks for the paper touch effect. The page calls `MesaHaptics.tick`
 * on every pointer-down. A live block in an answer runs in a locked frame of
 * this WebView and could reach it too, so nothing here may do more than buzz.
 */
class HapticBridge(private val view: View) {
    /** So many live blocks run in the page now. */
    @JavascriptInterface
    fun live(count: Int) {
        liveBlocks = count
    }

    /** `"long"` is a long-press buzz, `"confirm"` a firm tick, anything else a light tap. */
    @JavascriptInterface
    fun tick(kind: String) {
        val constant = when (kind) {
            "long" -> HapticFeedbackConstants.LONG_PRESS
            "confirm" ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    HapticFeedbackConstants.CONFIRM
                } else {
                    HapticFeedbackConstants.VIRTUAL_KEY
                }
            else ->
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
                    HapticFeedbackConstants.KEYBOARD_TAP
                } else {
                    HapticFeedbackConstants.VIRTUAL_KEY
                }
        }
        view.post { view.performHapticFeedback(constant) }
    }

    companion object {
        @Volatile
        var liveBlocks = 0
    }
}
