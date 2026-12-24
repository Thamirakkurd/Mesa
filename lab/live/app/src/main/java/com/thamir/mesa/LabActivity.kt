package com.thamir.mesa

import android.app.Activity
import android.graphics.Color
import android.os.Bundle
import android.util.Log
import android.view.MotionEvent
import android.view.WindowManager
import android.webkit.WebView
import android.widget.FrameLayout

/** Mesa's window in small: a web page with a gap, and below it the screen of the real app. */
class LabActivity : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        WebView.setWebContentsDebuggingEnabled(true)
        val app = intent.getStringExtra("app") ?: "com.android.settings/.Settings"
        val metrics = windowManager.currentWindowMetrics.bounds
        val d = resources.displayMetrics.density
        val stage = android.graphics.Rect((14 * d).toInt(), (104 * d).toInt(), metrics.width() - (14 * d).toInt(), metrics.height() - (112 * d).toInt())
        val live = LiveView(this, app)
        val page = WebView(this)
        page.setBackgroundColor(Color.TRANSPARENT)
        page.settings.javaScriptEnabled = true
        val root = object : FrameLayout(this) {
            private var toLive = false
            // A finger that comes down on the app belongs to the app until it leaves.
            override fun dispatchTouchEvent(event: MotionEvent): Boolean {
                if (event.actionMasked == MotionEvent.ACTION_DOWN) {
                    toLive = !sheet && stage.contains(event.x.toInt(), event.y.toInt())
                }
                if (!toLive) return super.dispatchTouchEvent(event)
                event.offsetLocation(-stage.left.toFloat(), -stage.top.toFloat())
                return live.onTouchEvent(event)
            }
        }
        root.setBackgroundColor(0xFFE9ECF8.toInt())
        root.addView(live, FrameLayout.LayoutParams(stage.width(), stage.height()).apply { leftMargin = stage.left; topMargin = stage.top })
        root.addView(page, FrameLayout.LayoutParams(-1, -1))
        setContentView(root)
        window.setFlags(WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS, WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS)
        page.addJavascriptInterface(object { @android.webkit.JavascriptInterface fun sheet(on: Boolean) { sheet = on } }, "lab")
        page.loadDataWithBaseURL("https://lab/", HTML, "text/html", "utf-8", null)
        LiveLink.onScreens = { runOnUiThread { live.open() } }
        Log.i("LIVE", "stage $stage")
    }

    @Volatile private var sheet = false

    companion object {
        // The corners are painted by the page, in the color of what lies around the app.
        const val HTML = """<!doctype html><meta name=viewport content="width=device-width,initial-scale=1"><style>
body{margin:0;height:100vh;font:600 17px sans-serif;color:#1b1f33;overflow:hidden}
.head{position:fixed;left:14px;top:44px;padding:14px 20px;border-radius:27px;background:#cfd5ea}
.gap{position:fixed;left:14px;right:14px;top:104px;bottom:112px;border-radius:30px;box-shadow:0 0 0 40px #e9ecf8}
.box{position:fixed;left:14px;right:14px;bottom:30px;padding:22px;border-radius:33px;background:#cfd5ea;font-weight:400}
input{all:unset;width:100%}
.up{position:fixed;left:24px;right:24px;bottom:120px;padding:26px;border-radius:28px;background:#dfe4f6;box-shadow:0 8px 40px #0006;display:none}
</style><div class=gap></div><div class=head onclick="up(!on)">Draft UI</div><div class=box><input placeholder="Ask for a change" id=q></div><div class=up>A sheet of the page lies above the app</div>
<script>let on=false;function up(to){on=to;document.querySelector('.up').style.display=on?'block':'none';lab.sheet(on)}</script>"""
    }
}
