package com.thamir.mesa

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.WindowManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.WindowInsetsControllerCompat
import android.net.Uri
import androidx.browser.customtabs.CustomTabsIntent
import androidx.webkit.WebViewAssetLoader

class MainActivity : ComponentActivity() {
    private var webView: WebView? = null
    private var connectedView: WebView? = null
    private lateinit var root: FrameLayout
    private lateinit var assetLoader: WebViewAssetLoader
    private lateinit var portBridge: PortBridge
    private lateinit var insets: InsetsBridge
    private lateinit var monitor: FrameMonitor

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
        )
        window.isStatusBarContrastEnforced = false
        window.isNavigationBarContrastEnforced = false
        // Frame 0 is always dark; the palette is applied from JS before paint.
        applyAppearance(THEME_DARK)
        root = FrameLayout(this)
        root.setBackgroundColor(CANVAS)
        setContentView(root)

        portBridge = PortBridge()
        portBridge.crashHandler = { runOnUiThread { webView?.loadUrl("chrome://crash") } }
        portBridge.hostEventHandler = { kind, _ ->
            when (kind) {
                MesaService.HOST_EVENT_REQUEST_BATTERY_EXEMPTION ->
                    runOnUiThread { HostStatusProbe.requestBatteryExemption(this) }
            }
        }
        portBridge.hostRequestHandler = { kind, payload ->
            when (kind) {
                "install_update" -> runOnUiThread { UpdateInstaller.install(this, payload) }
                "open_url" -> runOnUiThread { openExternalUrl(payload) }
                "set_theme" -> runOnUiThread { applyAppearance(payload) }
                else -> Log.i(TAG, "unhandled host request: $kind")
            }
        }
        MesaService.sink = portBridge
        ContextCompat.startForegroundService(this, Intent(this, MesaService::class.java))

        if (Build.VERSION.SDK_INT >= 33 &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            ActivityCompat.requestPermissions(
                this,
                arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                REQUEST_NOTIFICATIONS,
            )
        }

        assetLoader = WebViewAssetLoader.Builder()
            .addPathHandler("/assets/", WebViewAssetLoader.AssetsPathHandler(this))
            .build()
        insets = InsetsBridge(root) { webView }
        monitor = FrameMonitor()
        monitor.start((getSystemService(Context.WINDOW_SERVICE) as WindowManager).defaultDisplay)
        buildWebView()
    }

    /**
     * Flip the system bar icons without touching the transparent edge-to-edge
     * bars: no dim, no scrim and no opaque bar background is ever added.
     */
    private fun applyAppearance(mode: String) {
        val light = when (mode) {
            THEME_LIGHT -> true
            THEME_SYSTEM -> (resources.configuration.uiMode and
                Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_NO
            else -> false
        }
        WindowInsetsControllerCompat(window, window.decorView).apply {
            isAppearanceLightStatusBars = light
            isAppearanceLightNavigationBars = light
        }
    }

    /** Open an allow-listed sign-in URL in a Custom Tab; no token is proxied. */
    private fun openExternalUrl(payload: String) {
        val uri = try {
            Uri.parse(payload)
        } catch (err: Exception) {
            Log.w(TAG, "open_url invalid: ${err.javaClass.simpleName}")
            return
        }
        val host = uri.host ?: ""
        val allowed = host == "accounts.google.com" ||
            host == "claude.ai" || host == "console.anthropic.com"
        if (uri.scheme != "https" || !allowed) {
            Log.w(TAG, "open_url blocked: $host")
            return
        }
        try {
            CustomTabsIntent.Builder()
                .setColorScheme(CustomTabsIntent.COLOR_SCHEME_DARK)
                .build()
                .launchUrl(this, uri)
        } catch (err: Exception) {
            Log.w(TAG, "open_url failed: ${err.javaClass.simpleName}")
        }
    }

    private fun buildWebView() {
        val view = WebView(this)
        view.setBackgroundColor(CANVAS)
        view.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
        }
        WebView.setWebContentsDebuggingEnabled(
            (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        )
        view.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(
                view: WebView?,
                request: WebResourceRequest,
            ): WebResourceResponse? = assetLoader.shouldInterceptRequest(request.url)

            /** Markdown links open in the browser; asset links stay in this WebView. */
            override fun shouldOverrideUrlLoading(
                view: WebView?,
                request: WebResourceRequest,
            ): Boolean {
                if (request.url.host == ASSET_HOST) return false
                try {
                    startActivity(Intent(Intent.ACTION_VIEW, request.url))
                } catch (err: Exception) {
                    Log.w(TAG, "external link ignored: ${err.javaClass.simpleName}")
                }
                return true
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                insets.repush()
                val ready = view ?: return
                // A single renderer load can finish twice; attach only once per
                // WebView so client_epoch advances exactly once per load/recover.
                if (connectedView !== ready) {
                    portBridge.connect(ready)
                    attach()
                    connectedView = ready
                }
            }

            override fun onRenderProcessGone(
                view: WebView?,
                detail: RenderProcessGoneDetail,
            ): Boolean {
                Log.w(TAG, "renderer gone didCrash=${detail.didCrash()}")
                recover(view ?: return true)
                return true
            }
        }
        webView = view
        root.addView(view, ViewGroup.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        view.loadUrl(APP_URL)
    }

    private fun attach(attempt: Int = 0) {
        if (MesaNative.nativeAttachClient() == 0L) {
            if (attempt >= MAX_ATTACH_RETRIES) {
                Log.e(TAG, "daemon attach never became ready")
                return
            }
            webView?.postDelayed({ attach(attempt + 1) }, RETRY_DELAY_MS)
            return
        }
        // The daemon may have started after onStart/onResume's early reports
        // were dropped; mirror current lifecycle flags now that it can accept
        // them so the first HUD frame is not stuck with stale defaults.
        reportHost(true)
        // Idempotent when the marker matches; re-sends the launcher if the
        // daemon restarted while the service kept running.
        RootfsInstaller.installAsync(applicationContext)
    }

    private fun recover(dead: WebView) {
        portBridge.disconnect()
        connectedView = null
        root.removeView(dead)
        dead.destroy()
        webView = null
        buildWebView()
    }

    override fun onNewIntent(intent: Intent) {
        // An incoming deep link must not reload the WebView or reset client_epoch.
        super.onNewIntent(intent)
    }

    override fun onStart() {
        super.onStart()
        reportHost(true)
    }

    override fun onResume() {
        super.onResume()
        reportHost(true)
    }

    override fun onStop() {
        reportHost(false)
        super.onStop()
    }

    private fun reportHost(fg: Boolean) = MesaNative.nativeReportHostStatus(
        fg,
        HostStatusProbe.isBatteryExempt(this),
        MesaService.running,
    )

    override fun onDestroy() {
        MesaService.sink = null
        portBridge.quit()
        monitor.stop()
        webView?.destroy()
        webView = null
        if (isFinishing && MesaService.activeSessions == 0) {
            stopService(Intent(this, MesaService::class.java))
        }
        super.onDestroy()
    }

    companion object {
        private const val TAG = "MesaSpike"
        private const val CANVAS = 0xFF0D0F10.toInt()
        private const val ASSET_HOST = "appassets.androidplatform.net"
        private const val APP_URL = "https://appassets.androidplatform.net/assets/index.html"
        private const val REQUEST_NOTIFICATIONS = 1
        private const val THEME_DARK = "dark"
        private const val THEME_LIGHT = "light"
        private const val THEME_SYSTEM = "system"
        private const val MAX_ATTACH_RETRIES = 50
        private const val RETRY_DELAY_MS = 100L
    }
}
