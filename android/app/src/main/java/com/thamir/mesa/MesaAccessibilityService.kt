package com.thamir.mesa

import android.accessibilityservice.AccessibilityService
import android.graphics.Rect
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo

/**
 * Thin OS shim exposing the active window's accessibility hierarchy to Rust
 * on demand so Assistant does not stall on `uiautomator dump` in video or
 * animated apps (e.g. YouTube). Contains no parser or business logic.
 */
class MesaAccessibilityService : AccessibilityService() {

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event?.eventType != AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) return
        val pkg = event.packageName?.toString()?.trim().orEmpty()
        val cls = event.className?.toString()?.trim().orEmpty()
        if (pkg.isNotEmpty() && cls.isNotEmpty() && !cls.startsWith("android.widget.")) {
            lastActivity = "$pkg/$cls"
        } else if (pkg.isNotEmpty() && lastActivity.isEmpty()) {
            lastActivity = pkg
        }
    }

    override fun onInterrupt() {
        // No continuous feedback.
    }

    override fun onUnbind(intent: android.content.Intent?): Boolean {
        if (instance === this) instance = null
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    /** Serialize `rootInActiveWindow` as bounded XML matching `ui_tree::parse_ui_xml`. */
    fun dumpSnapshot(): Pair<String, String>? {
        val root = rootInActiveWindow ?: return null
        val pkg = root.packageName?.toString()?.trim().orEmpty()
        val activity = when {
            pkg.isNotEmpty() && lastActivity.startsWith("$pkg/") -> lastActivity
            pkg.isNotEmpty() -> pkg
            else -> lastActivity
        }
        val sb = StringBuilder(16_384)
        val rect = Rect()
        val counter = IntArray(1)
        sb.append("<hierarchy>")
        appendNode(root, sb, rect, counter, 0)
        sb.append("</hierarchy>")
        return activity to sb.toString()
    }

    companion object {
        private const val MAX_NODES = 600
        private const val MAX_DEPTH = 40
        private const val MAX_ATTR_CHARS = 240

        @Volatile
        var instance: MesaAccessibilityService? = null
            private set

        @Volatile
        var lastActivity: String = ""
            private set

        private fun appendNode(
            node: AccessibilityNodeInfo?,
            sb: StringBuilder,
            rect: Rect,
            counter: IntArray,
            depth: Int,
        ) {
            if (node == null || depth > MAX_DEPTH || counter[0] >= MAX_NODES) return
            if (!node.isVisibleToUser) return
            counter[0] += 1
            node.getBoundsInScreen(rect)
            sb.append("<node text=\"")
            appendEscaped(sb, node.text)
            sb.append("\" resource-id=\"")
            appendEscaped(sb, node.viewIdResourceName)
            sb.append("\" class=\"")
            appendEscaped(sb, node.className)
            sb.append("\" content-desc=\"")
            appendEscaped(sb, node.contentDescription)
            sb.append("\" clickable=\"").append(node.isClickable)
            sb.append("\" long-clickable=\"").append(node.isLongClickable)
            sb.append("\" scrollable=\"").append(node.isScrollable)
            sb.append("\" focusable=\"").append(node.isFocusable)
            sb.append("\" enabled=\"").append(node.isEnabled)
            sb.append("\" checked=\"").append(node.isChecked)
            sb.append("\" focused=\"").append(node.isFocused)
            sb.append("\" password=\"").append(node.isPassword)
            sb.append("\" bounds=\"[").append(rect.left).append(',').append(rect.top)
                .append("][").append(rect.right).append(',').append(rect.bottom)
                .append("]\"/>")
            val count = node.childCount
            for (i in 0 until count) {
                if (counter[0] >= MAX_NODES) break
                appendNode(node.getChild(i), sb, rect, counter, depth + 1)
            }
        }

        private fun appendEscaped(sb: StringBuilder, raw: CharSequence?) {
            if (raw.isNullOrEmpty()) return
            val len = minOf(raw.length, MAX_ATTR_CHARS)
            for (i in 0 until len) {
                when (val c = raw[i]) {
                    '&' -> sb.append("&amp;")
                    '<' -> sb.append("&lt;")
                    '>' -> sb.append("&gt;")
                    '"' -> sb.append("&quot;")
                    '\n' -> sb.append("&#10;")
                    '\r' -> sb.append("&#13;")
                    '\t' -> sb.append("&#9;")
                    else -> if (c >= ' ') sb.append(c)
                }
            }
        }
    }
}
