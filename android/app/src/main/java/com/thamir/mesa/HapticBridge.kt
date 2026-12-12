package com.thamir.mesa

import android.os.Build
import android.view.HapticFeedbackConstants
import android.view.View
import android.webkit.JavascriptInterface

/**
 * Haptic ticks for the paper touch effect. The page calls `MesaHaptics.tick`
 * on every pointer-down. Only Mesa's own asset page runs in this WebView
 * (external links and previews open elsewhere), so the interface is not
 * reachable from web content.
 */
class HapticBridge(private val view: View) {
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
}
