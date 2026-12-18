package com.thamir.mesa

import android.graphics.Bitmap
import android.graphics.Color
import android.content.pm.ActivityInfo
import android.os.Bundle
import android.util.Log
import android.view.Gravity
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.webkit.ConsoleMessage
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import java.io.ByteArrayInputStream

/**
 * Thin OS shim: a second WebView for local `http://127.0.0.1:<port>` dev
 * servers running inside PRoot. It only hosts the WebView and relays console
 * lines back to Rust as plain strings (`nativePreviewConsole`); there is no
 * HTTP client, JSON parsing or business logic here. The URL was already
 * validated loopback-only by Rust, and cleartext is permitted solely for
 * those hosts by `preview_network_security.xml`.
 */
class PreviewActivity : ComponentActivity() {
    private lateinit var webView: WebView
    private lateinit var backButton: Button
    private lateinit var forwardButton: Button
    private lateinit var titleView: TextView
    private lateinit var backCallback: OnBackPressedCallback
    /** The one host:port Rust opened for this preview. */
    private var previewHost: String = ""
    private var previewPort: Int = -1
    /** Optional Dioxus live-reload port, only when explicitly passed. */
    private var livePort: Int = -1

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        enableEdgeToEdge()
        // The toolbar below is dark (#111315) and sits in the status-bar
        // inset region, so the status icons must be the light appearance —
        // otherwise dark icons vanish against the dark toolbar.
        WindowInsetsControllerCompat(window, window.decorView).apply {
            isAppearanceLightStatusBars = false
            isAppearanceLightNavigationBars = false
        }
        val url = intent.getStringExtra(EXTRA_URL)
        if (url.isNullOrEmpty()) {
            Log.w(TAG, "preview opened without a url")
            finish()
            return
        }
        val desktop = intent.getBooleanExtra(EXTRA_DESKTOP, false)
        // Pin the preview to exactly the loopback host:port Rust opened.
        val parsed = android.net.Uri.parse(url)
        previewHost = parsed.host ?: ""
        previewPort = if (parsed.port == -1) 80 else parsed.port
        livePort = intent.getIntExtra(EXTRA_LIVE_PORT, -1)
        if (parsed.scheme != "http" || previewHost.isEmpty() || previewPort <= 0 ||
            (previewHost != "localhost" && previewHost != "127.0.0.1")
        ) {
            Log.w(TAG, "preview url is not a loopback http url")
            finish()
            return
        }
        if (livePort == previewPort) livePort = -1

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#000000"))
        }
        // Edge-to-edge on Android 16: keep the toolbar clear of the status
        // bar and camera cutout by padding the root with the system-bar and
        // display-cutout insets instead of drawing underneath them.
        ViewCompat.setOnApplyWindowInsetsListener(root) { view, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or
                    WindowInsetsCompat.Type.displayCutout() or
                    WindowInsetsCompat.Type.ime(),
            )
            view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            WindowInsetsCompat.CONSUMED
        }
        val toolbar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.parseColor("#111315"))
        }
        backButton = barButton("‹") { if (webView.canGoBack()) webView.goBack() }
        forwardButton = barButton("›") { if (webView.canGoForward()) webView.goForward() }
        barButton("↻") { webView.reload() }.also { toolbar.addView(it) }
        toolbar.addView(backButton, 0)
        toolbar.addView(forwardButton, 1)
        titleView = TextView(this).apply {
            setTextColor(Color.parseColor("#ECEDEE"))
            textSize = 12f
            maxLines = 1
            ellipsize = android.text.TextUtils.TruncateAt.MIDDLE
        }
        toolbar.addView(
            titleView,
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f),
        )
        barButton("✕") { finish() }.also { toolbar.addView(it) }
        root.addView(toolbar)

        webView = WebView(this).apply {
            settings.apply {
                javaScriptEnabled = true
                domStorageEnabled = true
                allowFileAccess = false
                allowContentAccess = false
                loadsImagesAutomatically = true
                cacheMode = WebSettings.LOAD_DEFAULT
                if (desktop) {
                    userAgentString = DESKTOP_UA
                    useWideViewPort = true
                    loadWithOverviewMode = true
                }
            }
            webChromeClient = object : WebChromeClient() {
                override fun onConsoleMessage(message: ConsoleMessage?): Boolean {
                    if (message != null) {
                        val line = "[${message.messageLevel()}] ${message.sourceId()}:" +
                            "${message.lineNumber()} ${message.message()}"
                        relayConsole(line.take(MAX_CONSOLE_CHARS))
                    }
                    return true
                }
            }
            webViewClient = object : WebViewClient() {
                // Main-frame navigations stay pinned to the loopback dev
                // server Rust validated; anything else is relayed to the
                // console and blocked instead of leaving the preview.
                override fun shouldOverrideUrlLoading(
                    view: WebView?,
                    request: WebResourceRequest?,
                ): Boolean {
                    val url = request?.url ?: return true
                    // Main frame and sub-frame (<iframe>) navigations alike
                    // must stay on loopback.
                    if (!isLoopback(url)) {
                        relayConsole("blocked navigation to $url".take(MAX_CONSOLE_CHARS))
                        return true
                    }
                    return false
                }

                // Subresources and iframe loads never go through
                // shouldOverrideUrlLoading for the initial request, so
                // refuse every non-loopback fetch here.
                override fun shouldInterceptRequest(
                    view: WebView?,
                    request: WebResourceRequest?,
                ): WebResourceResponse? {
                    val url = request?.url ?: return null
                    if (isLoopback(url) || url.scheme == "data" || url.scheme == "blob" ||
                        url.scheme == "about"
                    ) {
                        return null
                    }
                    relayConsole("blocked request to $url".take(MAX_CONSOLE_CHARS))
                    return WebResourceResponse(
                        "text/plain",
                        "utf-8",
                        403,
                        "Blocked",
                        emptyMap(),
                        ByteArrayInputStream(ByteArray(0)),
                    )
                }

                // A crashing preview page must not take Mesa's process (and
                // its daemon) down with it: close the preview instead.
                override fun onRenderProcessGone(
                    view: WebView?,
                    detail: RenderProcessGoneDetail?,
                ): Boolean {
                    Log.w(TAG, "preview renderer gone didCrash=${detail?.didCrash()}")
                    relayConsole("preview renderer crashed".take(MAX_CONSOLE_CHARS))
                    finish()
                    return true
                }

                override fun onPageStarted(view: WebView?, pageUrl: String?, favicon: Bitmap?) {
                    super.onPageStarted(view, pageUrl, favicon)
                    if (!pageUrl.isNullOrEmpty()) titleView.text = pageUrl
                    updateNav()
                }

                override fun onPageFinished(view: WebView?, pageUrl: String?) {
                    super.onPageFinished(view, pageUrl)
                    updateNav()
                }

                override fun onReceivedError(
                    view: WebView?,
                    request: WebResourceRequest?,
                    error: WebResourceError?
                ) {
                    super.onReceivedError(view, request, error)
                    if (request?.isForMainFrame == true) {
                        relayConsole(
                            "error ${request.url} ${error?.description}".take(MAX_CONSOLE_CHARS),
                        )
                    }
                }
            }
        }
        root.addView(
            webView,
            LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f),
        )
        setContentView(root)

        // Enabled only while the WebView has history to pop (see updateNav);
        // otherwise the system default (predictive back / finish) applies.
        backCallback = object : OnBackPressedCallback(false) {
            override fun handleOnBackPressed() {
                if (isFinishing || isDestroyed) return
                if (webView.canGoBack()) {
                    webView.goBack()
                } else {
                    isEnabled = false
                    finish()
                }
            }
        }
        onBackPressedDispatcher.addCallback(this, backCallback)
        titleView.text = url
        webView.loadUrl(url)
        updateNav()
    }

    override fun onDestroy() {
        if (::webView.isInitialized) {
            webView.stopLoading()
            (webView.parent as? ViewGroup)?.removeView(webView)
            webView.destroy()
        }
        super.onDestroy()
    }

    /**
     * Pinned loopback check: only the exact (host, port) Rust opened is
     * reachable, so a preview page can never address another local service
     * (mesa-pilot, llama-server, the draft server, …) on a different port.
     * The single Dioxus live port is allowed only when Rust passed it in
     * [EXTRA_LIVE_PORT] (hot reload), never implicitly.
     */
    private fun isLoopback(url: android.net.Uri): Boolean {
        if (url.scheme != "http") return false
        val host = url.host ?: return false
        if (host != previewHost && host != "localhost" && host != "127.0.0.1") return false
        val port = if (url.port == -1) 80 else url.port
        return port == previewPort || port == livePort
    }

    private fun barButton(label: String, onClick: () -> Unit): Button {
        return Button(this).apply {
            text = label
            textSize = 16f
            setTextColor(Color.parseColor("#ECEDEE"))
            setBackgroundColor(Color.TRANSPARENT)
            minWidth = 0
            minimumWidth = 0
            setPadding(28, 16, 28, 16)
            setOnClickListener { onClick() }
        }
    }

    private fun updateNav() {
        if (!::webView.isInitialized) return
        backButton.isEnabled = webView.canGoBack()
        forwardButton.isEnabled = webView.canGoForward()
        if (::backCallback.isInitialized) backCallback.isEnabled = webView.canGoBack()
    }

    /** Relay one plain console line to Rust; never lets a dead daemon crash us. */
    private fun relayConsole(line: String) {
        try {
            MesaNative.nativePreviewConsole(line)
        } catch (err: Exception) {
            Log.w(TAG, "preview console relay failed: ${err.javaClass.simpleName}")
        }
    }

    companion object {
        const val EXTRA_URL = "url"
        const val EXTRA_DESKTOP = "desktop"

        /** Optional Dioxus live-reload port; only honoured when passed. */
        const val EXTRA_LIVE_PORT = "live_port"

        private const val TAG = "MesaPreview"
        private const val MAX_CONSOLE_CHARS = 500
        private const val DESKTOP_UA =
            "Mozilla/5.0 (Linux; Android 16; Mesa Preview) " +
                "AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0 Safari/537.36"
    }
}
