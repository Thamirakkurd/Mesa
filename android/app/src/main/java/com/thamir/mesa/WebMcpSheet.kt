package com.thamir.mesa

import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.Message
import android.text.TextUtils
import android.util.Log
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.webkit.CookieManager
import android.webkit.JavascriptInterface
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebSettings
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.webkit.Profile
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject
import kotlin.math.roundToInt

/**
 * Isolated multi-site WebView sheet and background RPC runner for Mesa's built-in
 * Reddit, X (Twitter) and YouTube research MCP servers.
 *
 * Each site owns a separate Android WebView [ProfileStore] profile so sign-in
 * cookies stay isolated and persistent. Inactive WebViews stay attached inside an
 * invisible full-size container so SPAs (such as X) still lay out virtualized feeds
 * cleanly when serving background MCP tool calls without intercepting user touches.
 */
@SuppressLint("SetJavaScriptEnabled")
class WebMcpSheet(private val activity: Activity) {
    private enum class Site(
        val key: String,
        val title: String,
        val profileName: String,
        val homeUrl: String,
        val hostSuffixes: List<String>,
        val defaultSubtitle: String,
    ) {
        REDDIT(
            key = "reddit",
            title = "Reddit",
            profileName = "mesa_reddit",
            homeUrl = "https://www.reddit.com/",
            hostSuffixes = listOf("reddit.com", "redd.it", "redditmedia.com"),
            defaultSubtitle = "Sign in to Reddit for live search & comments",
        ),
        X(
            key = "x",
            title = "X (Twitter)",
            profileName = "mesa_x",
            homeUrl = "https://x.com/home",
            hostSuffixes = listOf("x.com", "twitter.com", "twimg.com"),
            defaultSubtitle = "Sign in to X for live search & threads",
        ),
        YOUTUBE(
            key = "youtube",
            title = "YouTube",
            profileName = "mesa_youtube",
            homeUrl = "https://www.youtube.com/",
            hostSuffixes = listOf("youtube.com", "youtu.be", "ytimg.com"),
            defaultSubtitle = "Guest mode ready (optional sign-in)",
        );

        companion object {
            fun fromKey(key: String): Site? = entries.firstOrNull { it.key == key.trim().lowercase() }
        }
    }

    private data class PendingRpc(
        val reqId: String,
        val site: Site,
        val action: String,
        val args: JSONObject,
    )

    private class SiteSlot(val site: Site) {
        var webView: WebView? = null
        var loadedOnce = false
        var originReady = false
        var xBusy = false
        var xActiveReqId = ""
        var xWatchdog: Runnable? = null
        var subtitle = site.defaultSubtitle
        val queuedRpcs = ArrayDeque<PendingRpc>()
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val slots = Site.entries.associateWith { SiteSlot(it) }
    private var bgHolder: FrameLayout? = null
    private var container: LinearLayout? = null
    private var toolbar: LinearLayout? = null
    private var divider: View? = null
    private var titleView: TextView? = null
    private var subtitleView: TextView? = null
    private var backBtn: TextView? = null
    private var reloadBtn: TextView? = null
    private var doneBtn: TextView? = null
    private var webHolder: FrameLayout? = null
    private var activeSite: Site? = null
    private var popupWebView: WebView? = null

    val isVisible: Boolean
        get() = container?.visibility == View.VISIBLE

    /** Handle `"<site>\topen|refresh|sign_out"`. */
    fun handleCommand(payload: String) {
        val parts = payload.split('\t', limit = 2)
        if (parts.size != 2) return
        val site = Site.fromKey(parts[0]) ?: return
        when (parts[1]) {
            "open" -> open(site)
            "refresh" -> refresh(site)
            "sign_out" -> signOut(site)
            else -> Log.w(TAG, "unknown web_mcp command: ${parts[1]}")
        }
    }

    /** Handle one JSON RPC request `{ id, site, action, args }` from Rust. */
    fun handleRpc(payload: String) {
        val obj = try {
            JSONObject(payload)
        } catch (err: Exception) {
            Log.w(TAG, "malformed web_mcp_rpc payload: ${err.message}")
            return
        }
        val reqId = obj.optString("id")
        val site = Site.fromKey(obj.optString("site"))
        val action = obj.optString("action")
        val args = obj.optJSONObject("args") ?: JSONObject()
        if (reqId.isBlank() || site == null || action.isBlank()) {
            if (reqId.isNotBlank()) {
                MesaNative.nativeWebMcpRpcResult(reqId, false, "invalid web_mcp RPC request")
            }
            return
        }
        ensureUi()
        val slot = slots.getValue(site)
        val view = ensureWebView(slot)
        val rpc = PendingRpc(reqId, site, action, args)
        if (site == Site.X) {
            slot.queuedRpcs.addLast(rpc)
            if (!slot.xBusy) {
                pumpNextXRpc(slot, view)
            }
            return
        }
        if (slot.originReady && isSiteUrl(site, view.url)) {
            executeSameOriginRpc(slot, view, rpc)
        } else {
            slot.queuedRpcs.addLast(rpc)
            if (!slot.loadedOnce || view.url.isNullOrBlank() || view.url == "about:blank") {
                slot.loadedOnce = true
                view.loadUrl(site.homeUrl)
            }
        }
    }

    /** Show one site's isolated WebView sheet on top of Mesa. */
    private fun open(site: Site) {
        ensureUi()
        val slot = slots.getValue(site)
        val view = ensureWebView(slot)
        if (activeSite != null && activeSite != site) {
            moveActiveToBackground()
        }
        closePopup()
        activeSite = site
        attachToVisible(view)
        titleView?.text = site.title
        subtitleView?.text = slot.subtitle
        applyLook()
        applyInsets()
        container?.visibility = View.VISIBLE
        container?.bringToFront()
        if (!slot.loadedOnce || view.url.isNullOrBlank() || view.url == "about:blank") {
            slot.loadedOnce = true
            view.loadUrl(site.homeUrl)
        } else {
            probeSiteStatus(slot, view)
        }
    }

    /** Reload one site in place (hidden or visible) to refresh its status. */
    private fun refresh(site: Site) {
        ensureUi()
        val slot = slots.getValue(site)
        val view = ensureWebView(slot)
        slot.loadedOnce = true
        if (view.url.isNullOrBlank() || view.url == "about:blank") {
            view.loadUrl(site.homeUrl)
        } else if (isSiteUrl(site, view.url)) {
            probeSiteStatus(slot, view)
            view.reload()
        } else {
            view.loadUrl(site.homeUrl)
        }
    }

    /** Clear cookies and storage in the site's isolated profile. */
    private fun signOut(site: Site) {
        val slot = slots.getValue(site)
        if (activeSite == site) {
            hide()
        }
        val profile = siteProfile(site)
        if (profile != null) {
            profile.cookieManager.removeAllCookies(null)
            profile.cookieManager.flush()
            profile.webStorage.deleteAllData()
        } else {
            CookieManager.getInstance().removeAllCookies(null)
            CookieManager.getInstance().flush()
            WebStorage.getInstance().deleteAllData()
        }
        slot.webView?.apply {
            clearCache(true)
            clearHistory()
            loadUrl("about:blank")
        }
        slot.loadedOnce = false
        slot.originReady = false
        resetXQueueState(slot)
        slot.subtitle = "Signed out"
        failQueuedRpcs(slot, "Signed out of ${site.title}")
    }

    /** Hide the visible sheet while keeping every site's WebView warm in the background. */
    fun hide() {
        closePopup()
        activeSite?.let { pauseSiteMedia(slots.getValue(it)) }
        moveActiveToBackground()
        activeSite = null
        container?.visibility = View.GONE
    }

    /** Handle Android Back: close OAuth popup, go back in the site, or close the sheet. */
    fun handleBack(): Boolean {
        if (!isVisible) return false
        val popup = popupWebView
        if (popup != null) {
            if (popup.canGoBack()) {
                popup.goBack()
            } else {
                closePopup()
            }
            return true
        }
        val site = activeSite
        val view = site?.let { slots.getValue(it).webView }
        if (view != null && view.canGoBack()) {
            view.goBack()
            return true
        }
        hide()
        return true
    }

    /** Refresh native toolbar palette when Mesa's appearance changes. */
    fun applyLook() {
        val root = container ?: return
        val pal = MesaLook.palette(activity)
        root.setBackgroundColor(pal.bg)
        toolbar?.setBackgroundColor(pal.bg)
        divider?.setBackgroundColor(pal.line)
        titleView?.setTextColor(pal.on)
        subtitleView?.setTextColor(pal.soft)
        styleChipButton(backBtn, pal.glassIn, pal.on)
        styleChipButton(reloadBtn, pal.glassIn, pal.on)
        styleChipButton(doneBtn, pal.p, pal.onP)
    }

    /** Destroy all site WebViews when [MainActivity] is destroyed. */
    fun destroy() {
        closePopup()
        for (slot in slots.values) {
            failQueuedRpcs(slot, "Mesa closed")
            slot.webView?.let { view ->
                (view.parent as? ViewGroup)?.removeView(view)
                view.stopLoading()
                view.destroy()
            }
            slot.webView = null
            slot.loadedOnce = false
            slot.originReady = false
            resetXQueueState(slot)
        }
        container?.let { (it.parent as? ViewGroup)?.removeView(it) }
        bgHolder?.let { (it.parent as? ViewGroup)?.removeView(it) }
        container = null
        bgHolder = null
        toolbar = null
        divider = null
        titleView = null
        subtitleView = null
        backBtn = null
        reloadBtn = null
        doneBtn = null
        webHolder = null
        activeSite = null
    }

    private fun ensureUi() {
        if (container != null) return
        val content = activity.findViewById<ViewGroup>(android.R.id.content) ?: return

        // Invisible full-size background holder so SPAs (like X) keep real layout bounds
        // while serving background MCP research queries without drawing or taking touches.
        val hidden = FrameLayout(activity).apply {
            visibility = View.INVISIBLE
            isClickable = false
            isFocusable = false
        }
        content.addView(hidden, 0, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))

        val root = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
            isClickable = true
            isFocusable = true
            elevation = dp(16).toFloat()
        }
        val bar = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(12), dp(8), dp(12), dp(8))
        }
        val back = makeButton("←") { handleBack() }
        val reload = makeButton("↻") {
            val active = popupWebView ?: activeSite?.let { slots.getValue(it).webView }
            active?.reload()
        }
        val titleCol = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(10), 0, dp(10), 0)
        }
        val title = TextView(activity).apply {
            text = "Web MCP"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            setTypeface(Typeface.DEFAULT_BOLD)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        val subtitle = TextView(activity).apply {
            text = ""
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12f)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        titleCol.addView(title, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        titleCol.addView(subtitle, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        val done = makeButton("Done") { hide() }

        bar.addView(back, LinearLayout.LayoutParams(WRAP_CONTENT, dp(40)).apply {
            marginEnd = dp(6)
        })
        bar.addView(reload, LinearLayout.LayoutParams(WRAP_CONTENT, dp(40)))
        bar.addView(titleCol, LinearLayout.LayoutParams(0, WRAP_CONTENT, 1f))
        bar.addView(done, LinearLayout.LayoutParams(WRAP_CONTENT, dp(40)))

        val line = View(activity)
        val holder = FrameLayout(activity)

        root.addView(bar, LinearLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        root.addView(line, LinearLayout.LayoutParams(MATCH_PARENT, dp(1).coerceAtLeast(1)))
        root.addView(holder, LinearLayout.LayoutParams(MATCH_PARENT, 0, 1f))

        content.addView(root, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))

        bgHolder = hidden
        container = root
        toolbar = bar
        divider = line
        titleView = title
        subtitleView = subtitle
        backBtn = back
        reloadBtn = reload
        doneBtn = done
        webHolder = holder

        applyLook()
        applyInsets()
    }

    private fun applyInsets() {
        val root = container ?: return
        val insets = ViewCompat.getRootWindowInsets(root)
            ?: ViewCompat.getRootWindowInsets(activity.window.decorView)
            ?: return
        val bars = insets.getInsets(
            WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.ime(),
        )
        root.setPadding(bars.left, bars.top, bars.right, bars.bottom)
    }

    private fun makeButton(label: String, onClick: () -> Unit): TextView =
        TextView(activity).apply {
            text = label
            gravity = Gravity.CENTER
            minWidth = dp(40)
            setPadding(dp(12), 0, dp(12), 0)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f)
            setTypeface(Typeface.DEFAULT_BOLD)
            setOnClickListener { onClick() }
        }

    private fun styleChipButton(view: TextView?, bg: Int, fg: Int) {
        val button = view ?: return
        button.setTextColor(fg)
        button.background = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dp(12).toFloat()
            setColor(bg)
        }
    }

    private fun siteProfile(site: Site): Profile? =
        if (WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            ProfileStore.getInstance().getOrCreateProfile(site.profileName)
        } else {
            null
        }

    private fun ensureWebView(slot: SiteSlot): WebView {
        slot.webView?.let { return it }
        val view = WebView(activity)
        configureWebView(slot, view, isPopup = false)
        bgHolder?.addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        slot.webView = view
        return view
    }

    private fun attachToVisible(view: WebView) {
        val holder = webHolder ?: return
        if (view.parent === holder) return
        (view.parent as? ViewGroup)?.removeView(view)
        holder.addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
    }

    private fun moveActiveToBackground() {
        val site = activeSite ?: return
        val view = slots.getValue(site).webView ?: return
        val hidden = bgHolder ?: return
        if (view.parent === hidden) return
        (view.parent as? ViewGroup)?.removeView(view)
        hidden.addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
    }

    private fun configureWebView(slot: SiteSlot, view: WebView, isPopup: Boolean) {
        val profile = siteProfile(slot.site)
        if (profile != null) {
            WebViewCompat.setProfile(view, slot.site.profileName)
            profile.cookieManager.setAcceptCookie(true)
            profile.cookieManager.setAcceptThirdPartyCookies(view, true)
        } else {
            val cookies = CookieManager.getInstance()
            cookies.setAcceptCookie(true)
            cookies.setAcceptThirdPartyCookies(view, true)
        }
        view.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            databaseEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            mediaPlaybackRequiresUserGesture = true
            mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
            setSupportMultipleWindows(true)
            javaScriptCanOpenWindowsAutomatically = true
            // Strip "; wv" so Google/Apple/X OAuth login flows work normally.
            userAgentString = userAgentString.replace("; wv", "")
        }
        if (!isPopup) {
            view.addJavascriptInterface(SiteJsBridge(slot.site), "MesaWebMcp")
            if (slot.site == Site.X &&
                WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)
            ) {
                WebViewCompat.addDocumentStartJavaScript(
                    view,
                    X_OBSERVER_JS,
                    setOf("https://x.com", "https://twitter.com"),
                )
            }
        }
        view.webChromeClient = object : WebChromeClient() {
            override fun onCreateWindow(
                parent: WebView,
                isDialog: Boolean,
                isUserGesture: Boolean,
                resultMsg: Message?,
            ): Boolean {
                val transport = resultMsg?.obj as? WebView.WebViewTransport ?: return false
                if (activeSite == slot.site && isVisible) {
                    openPopup(slot, transport, resultMsg)
                    return true
                }
                return false
            }

            override fun onCloseWindow(window: WebView?) {
                if (window === popupWebView) closePopup()
            }
        }
        view.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(
                view: WebView,
                request: WebResourceRequest,
            ): Boolean {
                val url = request.url
                val scheme = url.scheme?.lowercase().orEmpty()
                if (scheme != "https" && scheme != "http") return true
                val host = url.host?.lowercase().orEmpty()
                if (isAllowedHost(slot.site, host)) return false
                if (request.isForMainFrame && request.hasGesture() && activeSite == slot.site && isVisible) {
                    try {
                        activity.startActivity(Intent(Intent.ACTION_VIEW, url))
                    } catch (_: ActivityNotFoundException) {
                        Log.w(TAG, "no browser for external link from ${slot.site.key}")
                    }
                }
                return true
            }

            override fun onPageStarted(view: WebView, url: String?, favicon: android.graphics.Bitmap?) {
                if (isPopup) return
                if (slot.site == Site.X && isSiteUrl(slot.site, url)) {
                    view.evaluateJavascript(X_OBSERVER_JS, null)
                }
            }

            override fun onPageCommitVisible(view: WebView, url: String?) {
                if (isPopup) return
                if (isSiteUrl(slot.site, url)) {
                    slot.originReady = true
                    if (slot.site == Site.X) {
                        view.evaluateJavascript(X_OBSERVER_JS, null)
                    } else {
                        drainQueuedRpcs(slot, view)
                    }
                }
            }

            override fun onPageFinished(view: WebView, url: String?) {
                if (isPopup) return
                if (isSiteUrl(slot.site, url)) {
                    slot.originReady = true
                    if (slot.site == Site.X) {
                        view.evaluateJavascript(X_OBSERVER_JS, null)
                    }
                    probeSiteStatus(slot, view)
                    if (slot.site != Site.X) {
                        drainQueuedRpcs(slot, view)
                    }
                }
            }

            override fun onReceivedError(
                view: WebView,
                request: WebResourceRequest,
                error: WebResourceError,
            ) {
                if (request.isForMainFrame && !isPopup && isSiteUrl(slot.site, request.url.toString())) {
                    val msg = "${slot.site.title} load error (${error.errorCode})"
                    updateSubtitle(slot, msg)
                    MesaNative.nativeWebMcpEvent(
                        slot.site.key,
                        "status",
                        JSONObject().put("detail", msg).toString(),
                    )
                }
            }

            override fun onRenderProcessGone(
                view: WebView,
                detail: RenderProcessGoneDetail,
            ): Boolean {
                Log.w(TAG, "${slot.site.key} WebView renderer exited (crash=${detail.didCrash()})")
                if (view === popupWebView) {
                    closePopup()
                } else if (view === slot.webView) {
                    (view.parent as? ViewGroup)?.removeView(view)
                    view.destroy()
                    slot.webView = null
                    slot.loadedOnce = false
                    slot.originReady = false
                    resetXQueueState(slot)
                    failQueuedRpcs(slot, "${slot.site.title} WebView restarted; retry the call")
                }
                return true
            }
        }
    }

    private fun openPopup(slot: SiteSlot, transport: WebView.WebViewTransport, resultMsg: Message) {
        closePopup()
        val popup = WebView(activity)
        configureWebView(slot, popup, isPopup = true)
        webHolder?.addView(popup, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        popupWebView = popup
        transport.webView = popup
        resultMsg.sendToTarget()
    }

    private fun closePopup() {
        val popup = popupWebView ?: return
        popupWebView = null
        (popup.parent as? ViewGroup)?.removeView(popup)
        popup.stopLoading()
        popup.destroy()
    }

    private fun drainQueuedRpcs(slot: SiteSlot, view: WebView) {
        while (slot.queuedRpcs.isNotEmpty()) {
            val rpc = slot.queuedRpcs.removeFirst()
            executeSameOriginRpc(slot, view, rpc)
        }
    }

    private fun failQueuedRpcs(slot: SiteSlot, reason: String) {
        while (slot.queuedRpcs.isNotEmpty()) {
            val rpc = slot.queuedRpcs.removeFirst()
            MesaNative.nativeWebMcpRpcResult(rpc.reqId, false, reason)
        }
    }

    private fun probeSiteStatus(slot: SiteSlot, view: WebView) {
        val js = when (slot.site) {
            Site.REDDIT -> REDDIT_STATUS_JS
            Site.X -> X_STATUS_JS
            Site.YOUTUBE -> YOUTUBE_STATUS_JS
        }
        view.evaluateJavascript(js, null)
    }

    private fun executeSameOriginRpc(slot: SiteSlot, view: WebView, rpc: PendingRpc) {
        val reqJson = JSONObject.quote(rpc.reqId)
        val actionJson = JSONObject.quote(rpc.action)
        val argsJson = rpc.args.toString()
        val script = when (slot.site) {
            Site.REDDIT -> "$REDDIT_RPC_LIB\nwindow.__mesaRedditRpc($reqJson, $actionJson, $argsJson);"
            Site.YOUTUBE -> "$YOUTUBE_RPC_LIB\nwindow.__mesaYoutubeRpc($reqJson, $actionJson, $argsJson);"
            Site.X -> return
        }
        view.evaluateJavascript(script, null)
    }

    private fun pauseSiteMedia(slot: SiteSlot) {
        val view = slot.webView ?: return
        view.evaluateJavascript(PAUSE_MEDIA_JS, null)
    }

    private fun resetXQueueState(slot: SiteSlot) {
        slot.xWatchdog?.let { mainHandler.removeCallbacks(it) }
        slot.xWatchdog = null
        slot.xBusy = false
        slot.xActiveReqId = ""
    }

    private fun pumpNextXRpc(slot: SiteSlot, view: WebView) {
        if (slot.xBusy) return
        val rpc = slot.queuedRpcs.removeFirstOrNull() ?: return
        slot.xBusy = true
        slot.xActiveReqId = rpc.reqId
        val watchdog = Runnable {
            if (slot.xActiveReqId == rpc.reqId) {
                if (!isVisible || activeSite != Site.X) {
                    pauseSiteMedia(slot)
                }
                resetXQueueState(slot)
                slot.webView?.let { pumpNextXRpc(slot, it) }
            }
        }
        slot.xWatchdog = watchdog
        mainHandler.postDelayed(watchdog, X_RPC_WATCHDOG_MS)
        executeXRpc(slot, view, rpc)
    }

    private fun executeXRpc(slot: SiteSlot, view: WebView, rpc: PendingRpc) {
        val targetUrl = buildXUrl(rpc.action, rpc.args)
        if (targetUrl == null) {
            MesaNative.nativeWebMcpRpcResult(rpc.reqId, false, "invalid X arguments for ${rpc.action}")
            resetXQueueState(slot)
            pumpNextXRpc(slot, view)
            return
        }
        slot.loadedOnce = true
        view.loadUrl(targetUrl)
        val reqJson = JSONObject.quote(rpc.reqId)
        val actionJson = JSONObject.quote(rpc.action)
        val argsJson = rpc.args.toString()
        // Wait for the SPA navigation to commit, then poll inside the X WebView for tweets or login wall.
        mainHandler.postDelayed({
            val current = slot.webView
            if (current == null) {
                MesaNative.nativeWebMcpRpcResult(rpc.reqId, false, "X WebView unavailable")
                resetXQueueState(slot)
            } else if (slot.xActiveReqId == rpc.reqId) {
                val script = "$X_OBSERVER_JS\n$X_RPC_LIB\nwindow.__mesaXRpc($reqJson, $actionJson, $argsJson);"
                current.evaluateJavascript(script, null)
            }
        }, X_NAV_SETTLE_MS)
    }

    private fun buildXUrl(action: String, args: JSONObject): String? =
        when (action) {
            "x_search" -> {
                val q = args.optString("query").trim()
                if (q.isEmpty()) {
                    null
                } else {
                    val tab = args.optString("tab", "top").lowercase()
                    val encoded = Uri.encode(q)
                    if (tab == "latest") {
                        "https://x.com/search?q=$encoded&src=typed_query&f=live"
                    } else {
                        "https://x.com/search?q=$encoded&src=typed_query"
                    }
                }
            }
            "x_thread" -> {
                val raw = args.optString("url_or_id").trim()
                val match = Regex("""(?:status|statuses)/(\d+)""").find(raw)
                val id = match?.groupValues?.get(1) ?: raw.takeIf { it.all(Char::isDigit) && it.length >= 5 }
                if (id != null) "https://x.com/i/web/status/$id" else null
            }
            "x_profile" -> {
                val handle = args.optString("username").trim().removePrefix("@")
                if (handle.isNotEmpty() && handle.all { it.isLetterOrDigit() || it == '_' }) {
                    "https://x.com/$handle"
                } else {
                    null
                }
            }
            else -> null
        }

    private fun updateSubtitle(slot: SiteSlot, text: String) {
        slot.subtitle = text
        activity.runOnUiThread {
            if (activeSite == slot.site) {
                subtitleView?.text = text
            }
        }
    }

    private fun isSiteUrl(site: Site, url: String?): Boolean {
        val host = url?.let { Uri.parse(it).host }?.lowercase().orEmpty()
        return site.hostSuffixes.any { suffix -> host == suffix || host.endsWith(".$suffix") }
    }

    private fun isAllowedHost(site: Site, host: String): Boolean {
        if (host.isEmpty()) return false
        val all = site.hostSuffixes + AUTH_HOST_SUFFIXES
        return all.any { suffix -> host == suffix || host.endsWith(".$suffix") }
    }

    private fun dp(value: Int): Int =
        (value * activity.resources.displayMetrics.density).roundToInt()

    private inner class SiteJsBridge(private val site: Site) {
        @JavascriptInterface
        fun reportStatus(json: String) {
            if (json.isBlank() || json.length > MAX_STATUS_CHARS) return
            try {
                val obj = JSONObject(json)
                val signedIn = obj.optBoolean("signed_in", false)
                val needsAttention = obj.optBoolean("needs_attention", false)
                val label = obj.optString("account_label")
                val subtitle = when {
                    needsAttention -> "Needs sign-in or verification"
                    signedIn && label.isNotBlank() -> "Signed in · $label"
                    signedIn -> "Signed in"
                    site == Site.YOUTUBE -> "Guest mode ready (optional sign-in)"
                    else -> site.defaultSubtitle
                }
                updateSubtitle(slots.getValue(site), subtitle)
            } catch (_: Exception) {
                return
            }
            MesaNative.nativeWebMcpEvent(site.key, "status", json)
        }

        @JavascriptInterface
        fun reportRpc(reqId: String, ok: Boolean, payload: String) {
            if (reqId.isBlank()) return
            val bounded = if (payload.length > MAX_RPC_CHARS) {
                payload.take(MAX_RPC_CHARS)
            } else {
                payload
            }
            MesaNative.nativeWebMcpRpcResult(reqId, ok, bounded)
            if (site == Site.X) {
                mainHandler.post {
                    val slot = slots.getValue(Site.X)
                    if (slot.xActiveReqId == reqId) {
                        if (!isVisible || activeSite != Site.X) {
                            pauseSiteMedia(slot)
                        }
                        resetXQueueState(slot)
                        slot.webView?.let { pumpNextXRpc(slot, it) }
                    }
                }
            }
        }
    }

    companion object {
        private const val TAG = "WebMcpSheet"
        private const val X_NAV_SETTLE_MS = 1_600L
        private const val X_RPC_WATCHDOG_MS = 22_000L
        private const val MAX_STATUS_CHARS = 16_384
        private const val MAX_RPC_CHARS = 256 * 1024

        private val PAUSE_MEDIA_JS = """
            (function() {
              try {
                var nodes = document.querySelectorAll('video, audio');
                for (var i = 0; i < nodes.length; i++) {
                  try {
                    nodes[i].pause();
                    nodes[i].muted = true;
                  } catch (_) {}
                }
              } catch (_) {}
            })();
        """.trimIndent()

        private val AUTH_HOST_SUFFIXES = listOf(
            "google.com",
            "gstatic.com",
            "googleapis.com",
            "googleusercontent.com",
            "apple.com",
            "icloud.com",
            "microsoftonline.com",
            "live.com",
            "cloudflare.com",
            "hcaptcha.com",
            "recaptcha.net",
            "arkoselabs.com",
        )

        private val REDDIT_STATUS_JS = """
            (async function() {
              if (!window.MesaWebMcp) return;
              try {
                var res = await fetch('/api/me.json', { credentials: 'include' });
                if (!res.ok) return;
                var json = await res.json();
                var name = json && json.data && json.data.name ? String(json.data.name) : '';
                if (name) {
                  window.MesaWebMcp.reportStatus(JSON.stringify({
                    signed_in: true,
                    needs_attention: false,
                    account_label: 'u/' + name,
                    detail: 'Connected to reddit.com'
                  }));
                } else {
                  window.MesaWebMcp.reportStatus(JSON.stringify({
                    signed_in: false,
                    needs_attention: false,
                    account_label: '',
                    detail: 'Guest session on reddit.com'
                  }));
                }
              } catch (_) {}
            })();
        """.trimIndent()

        private val REDDIT_RPC_LIB = """
            if (!window.__mesaRedditRpc) {
              window.__mesaRedditRpc = async function(reqId, action, args) {
                function reply(ok, data) {
                  if (!window.MesaWebMcp) return;
                  window.MesaWebMcp.reportRpc(reqId, ok, typeof data === 'string' ? data : JSON.stringify(data, null, 2));
                }
                function trim(s, n) {
                  s = String(s || '').replace(/\s+/g, ' ').trim();
                  return s.length > n ? s.slice(0, n) + '…' : s;
                }
                function trimMultiline(s, n) {
                  s = String(s || '').trim();
                  return s.length > n ? s.slice(0, n) + '…' : s;
                }
                function extractRedditMedia(d) {
                  var media = {};
                  var src = d;
                  if ((!src.media || !src.media.reddit_video) && (!src.secure_media || !src.secure_media.reddit_video) &&
                      Array.isArray(d.crosspost_parent_list) && d.crosspost_parent_list[0]) {
                    src = d.crosspost_parent_list[0];
                  }
                  var rv = (src.secure_media && src.secure_media.reddit_video) || (src.media && src.media.reddit_video);
                  if (rv && (rv.fallback_url || rv.hls_url)) {
                    media.video = {
                      mp4_url: (rv.fallback_url || '').replace(/&amp;/g, '&'),
                      hls_url: (rv.hls_url || '').replace(/&amp;/g, '&'),
                      dash_url: (rv.dash_url || '').replace(/&amp;/g, '&'),
                      duration_sec: rv.duration || 0,
                      width: rv.width || 0,
                      height: rv.height || 0,
                      has_audio: rv.has_audio !== undefined ? !!rv.has_audio : !rv.is_gif
                    };
                  }
                  var images = [];
                  if (src.preview && Array.isArray(src.preview.images) && src.preview.images[0] &&
                      src.preview.images[0].source && src.preview.images[0].source.url) {
                    var poster = src.preview.images[0].source.url.replace(/&amp;/g, '&');
                    if (media.video) media.video.poster_url = poster;
                    else images.push(poster);
                  }
                  if (src.media_metadata && typeof src.media_metadata === 'object') {
                    var mKeys = Object.keys(src.media_metadata);
                    for (var k = 0; k < mKeys.length && images.length < 6; k++) {
                      var item = src.media_metadata[mKeys[k]];
                      var u = item && item.s && (item.s.u || item.s.gif || item.s.mp4);
                      if (u) {
                        u = u.replace(/&amp;/g, '&');
                        if (images.indexOf(u) < 0) images.push(u);
                      }
                    }
                  }
                  if (images.length) media.images = images;
                  return media;
                }
                function mapPost(d) {
                  var out = {
                    kind: 'post',
                    id: d.id || '',
                    subreddit: d.subreddit || '',
                    title: trim(d.title, 300),
                    author: d.author || '',
                    score: d.score || 0,
                    upvote_ratio: d.upvote_ratio || null,
                    num_comments: d.num_comments || 0,
                    created_utc: d.created_utc || 0,
                    url: d.url || '',
                    permalink: d.permalink ? 'https://www.reddit.com' + d.permalink : '',
                    selftext: trimMultiline(d.selftext, 1200)
                  };
                  var media = extractRedditMedia(d);
                  if (media.video) out.video = media.video;
                  if (media.images) out.images = media.images;
                  return out;
                }
                function walkComments(children, depth, out, cap) {
                  if (!Array.isArray(children) || out.length >= cap || depth > 4) return;
                  for (var i = 0; i < children.length && out.length < cap; i++) {
                    var node = children[i];
                    if (!node || node.kind !== 't1' || !node.data) continue;
                    var c = node.data;
                    out.push({
                      id: c.id || '',
                      author: c.author || '[deleted]',
                      score: c.score || 0,
                      depth: depth,
                      created_utc: c.created_utc || 0,
                      body: trimMultiline(c.body, 1000)
                    });
                    if (c.replies && c.replies.data && c.replies.data.children) {
                      walkComments(c.replies.data.children, depth + 1, out, cap);
                    }
                  }
                }
                function extractPostId(raw) {
                  raw = String(raw || '').trim();
                  var m = raw.match(/\/comments\/([a-z0-9]+)/i);
                  if (m) return m[1];
                  if (/^t3_[a-z0-9]+$/i.test(raw)) return raw.slice(3);
                  if (/^[a-z0-9]{4,12}$/i.test(raw)) return raw;
                  return '';
                }
                function parseShredditPostEl(el, bodyCap) {
                  var rawId = (el.getAttribute('id') || '').replace(/^t3_/, '');
                  var perm = el.getAttribute('permalink') || '';
                  var sub = (el.getAttribute('subreddit-prefixed-name') || el.getAttribute('subreddit-name') || '').replace(/^r\//i, '');
                  var bodyEl = el.querySelector('[slot="text-body"], [id$="-post-rtjson-content"], .md');
                  var out = {
                    kind: 'post',
                    id: rawId || extractPostId(perm),
                    subreddit: sub,
                    title: trim(el.getAttribute('post-title') || (el.querySelector('h1, [slot="title"]') || {}).textContent || '', 300),
                    author: (el.getAttribute('author') || '').replace(/^u\//i, ''),
                    score: Number(el.getAttribute('score') || 0),
                    num_comments: Number(el.getAttribute('comment-count') || 0),
                    created_utc: el.getAttribute('created-timestamp') || '',
                    url: el.getAttribute('content-href') || (perm ? 'https://www.reddit.com' + perm : ''),
                    permalink: perm ? (perm.startsWith('http') ? perm : 'https://www.reddit.com' + perm) : '',
                    selftext: bodyEl ? trimMultiline(bodyEl.textContent, bodyCap || 1200) : ''
                  };
                  var player = el.querySelector('shreddit-player, shreddit-player-2');
                  if (player) {
                    var src = player.getAttribute('src') || '';
                    var poster = player.getAttribute('poster') || '';
                    var mp4 = '';
                    var pkgRaw = player.getAttribute('packaged-media-json') || '';
                    if (pkgRaw) {
                      try {
                        var pkg = JSON.parse(pkgRaw);
                        var mp4s = pkg && pkg.playbackMp4s && pkg.playbackMp4s.permutations;
                        if (Array.isArray(mp4s) && mp4s.length) {
                          var best = mp4s[mp4s.length - 1];
                          mp4 = (best && best.source && best.source.url) || '';
                        }
                      } catch (_) {}
                    }
                    if (src || mp4) {
                      out.video = {
                        mp4_url: mp4 || (src.indexOf('.mp4') >= 0 ? src : ''),
                        hls_url: src.indexOf('.m3u8') >= 0 ? src : '',
                        poster_url: poster
                      };
                    }
                  }
                  return out;
                }
                function parseShredditComments(doc, cap) {
                  var els = doc.querySelectorAll('shreddit-comment');
                  var out = [];
                  for (var i = 0; i < els.length && out.length < cap; i++) {
                    var el = els[i];
                    var bodyEl = el.querySelector('[slot="comment"], [id$="-comment-rtjson-content"], .md');
                    var body = bodyEl ? trimMultiline(bodyEl.textContent, 1000) : '';
                    if (!body) continue;
                    out.push({
                      id: (el.getAttribute('thingid') || '').replace(/^t1_/, ''),
                      author: el.getAttribute('author') || '[deleted]',
                      score: Number(el.getAttribute('score') || 0),
                      depth: Number(el.getAttribute('depth') || 0),
                      body: body
                    });
                  }
                  return out;
                }
                function parseCompactNum(raw) {
                  var s = String(raw || '').replace(/,/g, '').trim();
                  var m = s.match(/^(-?\d+(?:\.\d+)?)\s*([kKmMbB])?/);
                  if (!m) return 0;
                  var n = parseFloat(m[1]);
                  var suf = (m[2] || '').toLowerCase();
                  if (suf === 'k') n *= 1000;
                  else if (suf === 'm') n *= 1000000;
                  else if (suf === 'b') n *= 1000000000;
                  return Math.round(n);
                }
                function parseSearchCards(doc, limit) {
                  var items = [];
                  var seen = {};
                  var posts = doc.querySelectorAll('shreddit-post');
                  for (var i = 0; i < posts.length && items.length < limit; i++) {
                    var p = parseShredditPostEl(posts[i], 600);
                    if (p.title && !seen[p.permalink || p.title]) {
                      seen[p.permalink || p.title] = true;
                      items.push(p);
                    }
                  }
                  if (items.length > 0) return items;
                  var links = doc.querySelectorAll('a[data-testid="post-title"], a[data-testid="post-title-text"], a[href*="/comments/"]');
                  for (var j = 0; j < links.length && items.length < limit; j++) {
                    var a = links[j];
                    var href = a.getAttribute('href') || '';
                    var pid = extractPostId(href);
                    var title = trim(a.textContent, 300);
                    if (!pid || !title || title.length < 4 || seen[pid]) continue;
                    seen[pid] = true;
                    var subMatch = href.match(/\/r\/([^/]+)\//i);
                    var card = a.closest('[data-testid="search-post-unit"], [data-testid="search-post-with-content-preview"], [data-testid="search-sdui-post"], article, faceplate-tracker[noun="post"]') ||
                      (a.parentElement && a.parentElement.parentElement ? a.parentElement.parentElement.parentElement : a.parentElement);
                    var author = '';
                    var score = 0;
                    var numComments = 0;
                    var created = '';
                    var snippet = '';
                    if (card) {
                      var authorEl = card.querySelector('a[href*="/user/"], a[href*="/u/"], [data-testid="author-name"]');
                      if (authorEl) {
                        var ah = authorEl.getAttribute('href') || '';
                        var am = ah.match(/\/u(?:ser)?\/([^/?#]+)/i);
                        author = am ? am[1] : trim(authorEl.textContent, 64).replace(/^u\//i, '');
                      }
                      var timeEl = card.querySelector('faceplate-timeago[ts], time[datetime]');
                      if (timeEl) created = timeEl.getAttribute('ts') || timeEl.getAttribute('datetime') || '';
                      var fpNums = card.querySelectorAll('faceplate-number');
                      if (fpNums.length >= 1) score = parseCompactNum(fpNums[0].getAttribute('number') || fpNums[0].textContent);
                      if (fpNums.length >= 2) numComments = parseCompactNum(fpNums[1].getAttribute('number') || fpNums[1].textContent);
                      var cardText = trim(card.textContent, 800);
                      if (!score) {
                        var vm = cardText.match(/(-?\d[\d.,]*\s*[kKmM]?)\s*(?:votes?|upvotes?)/i);
                        if (vm) score = parseCompactNum(vm[1]);
                      }
                      if (!numComments) {
                        var cm = cardText.match(/(\d[\d.,]*\s*[kKmM]?)\s*comments?/i);
                        if (cm) numComments = parseCompactNum(cm[1]);
                      }
                      var snipEl = card.querySelector('[data-testid="search-post-snippet"], [data-testid="post-snippet"], p');
                      if (snipEl) {
                        var st = trim(snipEl.textContent, 360);
                        if (st && st !== title) snippet = st;
                      }
                    }
                    items.push({
                      kind: 'post',
                      id: pid,
                      subreddit: subMatch ? subMatch[1] : '',
                      title: title,
                      author: author,
                      score: score,
                      num_comments: numComments,
                      created_utc: created,
                      permalink: href.startsWith('http') ? href : 'https://www.reddit.com' + href,
                      snippet: snippet
                    });
                  }
                  return items;
                }
                async function fetchHtmlFallback(htmlUrl, actionName, limit, cLimit) {
                  var hRes = await fetch(htmlUrl, {
                    credentials: 'include',
                    headers: { 'Accept': 'text/html,application/xhtml+xml' }
                  });
                  if (!hRes.ok) return { ok: false, error: 'Reddit HTML HTTP ' + hRes.status };
                  var html = await hRes.text();
                  var doc = new DOMParser().parseFromString(html, 'text/html');
                  if (actionName === 'reddit_post') {
                    var postEl = doc.querySelector('shreddit-post');
                    var post = postEl ? parseShredditPostEl(postEl, 8000) : null;
                    var comments = parseShredditComments(doc, cLimit);
                    if (!comments.length) {
                      var partial = doc.querySelector('faceplate-partial[src*="/comments/"], faceplate-partial[src*="comment-tree"]');
                      var partialSrc = partial ? partial.getAttribute('src') : '';
                      if (partialSrc) {
                        try {
                          var cRes = await fetch(partialSrc, { credentials: 'include' });
                          if (cRes.ok) {
                            var cDoc = new DOMParser().parseFromString(await cRes.text(), 'text/html');
                            comments = parseShredditComments(cDoc, cLimit);
                          }
                        } catch (_) {}
                      }
                    }
                    if (!post && !comments.length) {
                      return { ok: false, error: 'Could not extract Reddit post content' };
                    }
                    return { ok: true, data: { post: post, comment_count: comments.length, comments: comments } };
                  }
                  var items = parseSearchCards(doc, limit);
                  if (actionName === 'reddit_user' && !items.length) {
                    var uComments = parseShredditComments(doc, limit);
                    if (uComments.length) return { ok: true, data: { count: uComments.length, items: uComments } };
                  }
                  return { ok: true, data: { count: items.length, items: items } };
                }
                try {
                  var limit = Math.min(Math.max(Number(args.limit || 10), 1), 25);
                  var cLimit = Math.min(Math.max(Number(args.comment_limit || 40), 1), 100);
                  var jsonUrl = '';
                  var htmlUrl = '';
                  if (action === 'reddit_search') {
                    var q = encodeURIComponent(String(args.query || ''));
                    var sub = String(args.subreddit || '').trim().replace(/^r\//i, '');
                    var sort = encodeURIComponent(String(args.sort || 'relevance'));
                    var t = encodeURIComponent(String(args.time || 'all'));
                    jsonUrl = sub
                      ? '/r/' + encodeURIComponent(sub) + '/search.json?q=' + q + '&restrict_sr=1&sort=' + sort + '&t=' + t + '&limit=' + limit + '&raw_json=1'
                      : '/search.json?q=' + q + '&sort=' + sort + '&t=' + t + '&limit=' + limit + '&raw_json=1';
                    htmlUrl = sub
                      ? '/r/' + encodeURIComponent(sub) + '/search/?q=' + q + '&sort=' + sort + '&t=' + t
                      : '/search/?q=' + q + '&sort=' + sort + '&t=' + t;
                  } else if (action === 'reddit_subreddit') {
                    var subName = String(args.subreddit || '').trim().replace(/^r\//i, '');
                    var sSort = encodeURIComponent(String(args.sort || 'hot'));
                    var sTime = encodeURIComponent(String(args.time || 'day'));
                    jsonUrl = '/r/' + encodeURIComponent(subName) + '/' + sSort + '.json?t=' + sTime + '&limit=' + limit + '&raw_json=1';
                    htmlUrl = '/r/' + encodeURIComponent(subName) + '/' + sSort + '/?t=' + sTime;
                  } else if (action === 'reddit_post') {
                    var postId = extractPostId(args.url_or_id);
                    if (!postId) { reply(false, 'Could not parse Reddit post id from url_or_id'); return; }
                    var pSort = encodeURIComponent(String(args.sort || 'top'));
                    jsonUrl = '/comments/' + encodeURIComponent(postId) + '.json?sort=' + pSort + '&limit=' + cLimit + '&depth=4&raw_json=1';
                    htmlUrl = '/comments/' + encodeURIComponent(postId) + '/?sort=' + pSort;
                  } else if (action === 'reddit_user') {
                    var user = String(args.username || '').trim().replace(/^u\//i, '');
                    var kind = encodeURIComponent(String(args.kind || 'overview'));
                    jsonUrl = '/user/' + encodeURIComponent(user) + '/' + kind + '.json?limit=' + limit + '&raw_json=1';
                    htmlUrl = '/user/' + encodeURIComponent(user) + '/' + (kind === 'overview' ? '' : kind + '/');
                  } else {
                    reply(false, 'Unknown Reddit action: ' + action);
                    return;
                  }
                  var res = await fetch(jsonUrl, { credentials: 'include', headers: { 'Accept': 'application/json' } });
                  var ct = (res.headers && res.headers.get('content-type')) || '';
                  if (!res.ok || ct.indexOf('json') < 0) {
                    var fb = await fetchHtmlFallback(htmlUrl, action, limit, cLimit);
                    if (fb.ok) { reply(true, fb.data); return; }
                    if (res.status === 401 || res.status === 403) {
                      if (window.MesaWebMcp) {
                        window.MesaWebMcp.reportStatus(JSON.stringify({
                          signed_in: false,
                          needs_attention: true,
                          detail: 'Reddit blocked request (HTTP ' + res.status + '); sign in via MCP menu'
                        }));
                      }
                      reply(false, 'Reddit returned HTTP ' + res.status + ' and HTML fallback failed (' + fb.error + ')');
                      return;
                    }
                    reply(false, fb.error || ('Reddit HTTP ' + res.status));
                    return;
                  }
                  var data = await res.json();
                  if (action === 'reddit_post' && Array.isArray(data) && data.length >= 2) {
                    var postNode = data[0] && data[0].data && data[0].data.children && data[0].data.children[0];
                    var post = postNode && postNode.data ? mapPost(postNode.data) : null;
                    if (post && postNode && postNode.data) post.selftext = trimMultiline(postNode.data.selftext, 8000);
                    var comments = [];
                    if (data[1] && data[1].data && data[1].data.children) {
                      walkComments(data[1].data.children, 0, comments, cLimit);
                    }
                    reply(true, { post: post, comment_count: comments.length, comments: comments });
                    return;
                  }
                  var children = (data && data.data && data.data.children) || [];
                  var items = [];
                  for (var i = 0; i < children.length; i++) {
                    var ch = children[i];
                    if (!ch || !ch.data) continue;
                    if (ch.kind === 't3') items.push(mapPost(ch.data));
                    else if (ch.kind === 't1') {
                      items.push({
                        kind: 'comment',
                        id: ch.data.id || '',
                        subreddit: ch.data.subreddit || '',
                        author: ch.data.author || '',
                        score: ch.data.score || 0,
                        body: trimMultiline(ch.data.body, 1000),
                        permalink: ch.data.permalink ? 'https://www.reddit.com' + ch.data.permalink : ''
                      });
                    }
                  }
                  reply(true, { count: items.length, items: items });
                } catch (err) {
                  reply(false, 'Reddit fetch failed: ' + (err && err.message ? err.message : String(err)));
                }
              };
            }
        """.trimIndent()

        private val YOUTUBE_STATUS_JS = """
            (function() {
              if (!window.MesaWebMcp) return;
              try {
                var logged = !!(window.ytcfg && typeof window.ytcfg.get === 'function' && window.ytcfg.get('LOGGED_IN'));
                window.MesaWebMcp.reportStatus(JSON.stringify({
                  signed_in: logged,
                  needs_attention: false,
                  detail: logged ? 'Signed in to YouTube' : 'Guest mode ready on youtube.com'
                }));
              } catch (_) {}
            })();
        """.trimIndent()

        private val YOUTUBE_RPC_LIB = """
            if (!window.__mesaYoutubeRpc) {
              window.__mesaYoutubeRpc = async function(reqId, action, args) {
                function reply(ok, data) {
                  if (!window.MesaWebMcp) return;
                  window.MesaWebMcp.reportRpc(reqId, ok, typeof data === 'string' ? data : JSON.stringify(data, null, 2));
                }
                function extractVideoId(raw) {
                  raw = String(raw || '').trim();
                  if (/^[A-Za-z0-9_-]{11}$/.test(raw)) return raw;
                  var m = raw.match(/(?:v=|youtu\.be\/|\/shorts\/|\/live\/|\/embed\/)([A-Za-z0-9_-]{11})/);
                  return m ? m[1] : '';
                }
                function decodeSingleQuotedJs(str) {
                  return str.replace(/\\x([0-9A-Fa-f]{2})/g, function(_, h) {
                    return String.fromCharCode(parseInt(h, 16));
                  }).replace(/\\u([0-9A-Fa-f]{4})/g, function(_, h) {
                    return String.fromCharCode(parseInt(h, 16));
                  }).replace(/\\'/g, "'").replace(/\\\\/g, '\\');
                }
                function extractJsonObject(html, markers) {
                  for (var m = 0; m < markers.length; m++) {
                    var idx = html.indexOf(markers[m]);
                    if (idx < 0) continue;
                    var p = idx + markers[m].length;
                    while (p < html.length && html.charCodeAt(p) <= 32) p++;
                    if (html[p] === "'") {
                      var end = p + 1, escQ = false;
                      while (end < html.length) {
                        var c = html.charCodeAt(end);
                        if (escQ) { escQ = false; }
                        else if (c === 92) { escQ = true; }
                        else if (c === 39) { break; }
                        end++;
                      }
                      try { return JSON.parse(decodeSingleQuotedJs(html.slice(p + 1, end))); } catch (_) {}
                      continue;
                    }
                    var start = html.indexOf('{', p);
                    if (start < 0 || start - p > 16) continue;
                    var depth = 0, inStr = false, esc = false;
                    for (var i = start; i < html.length; i++) {
                      var ch = html.charCodeAt(i);
                      if (inStr) {
                        if (esc) { esc = false; }
                        else if (ch === 92) { esc = true; }
                        else if (ch === 34) { inStr = false; }
                      } else {
                        if (ch === 34) { inStr = true; }
                        else if (ch === 123) { depth++; }
                        else if (ch === 125) {
                          depth--;
                          if (depth === 0) {
                            try { return JSON.parse(html.slice(start, i + 1)); } catch (_) { break; }
                          }
                        }
                      }
                    }
                  }
                  return null;
                }
                async function getInnertubeConfig() {
                  for (var wait = 0; wait < 24; wait++) {
                    var key = (window.ytcfg && window.ytcfg.get && window.ytcfg.get('INNERTUBE_API_KEY')) || '';
                    var ctx = (window.ytcfg && window.ytcfg.get && window.ytcfg.get('INNERTUBE_CONTEXT')) || null;
                    if (key && ctx && ctx.client) {
                      ctx = JSON.parse(JSON.stringify(ctx));
                      ctx.client.hl = 'en';
                      return { key: key, context: ctx };
                    }
                    await new Promise(function(r) { setTimeout(r, 150); });
                  }
                  return { key: '', context: null };
                }
                async function innertubePost(endpoint, payload) {
                  var cfg = await getInnertubeConfig();
                  if (!cfg.key || !cfg.context) return null;
                  var body = Object.assign({ context: cfg.context }, payload);
                  var res = await fetch('/youtubei/v1/' + endpoint + '?key=' + encodeURIComponent(cfg.key), {
                    method: 'POST',
                    credentials: 'include',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify(body)
                  });
                  if (!res.ok) return null;
                  return await res.json();
                }
                function extractChapters(desc) {
                  var lines = String(desc || '').split('\n');
                  var chapters = [];
                  for (var i = 0; i < lines.length && chapters.length < 40; i++) {
                    var m = lines[i].trim().match(/^(\d{1,2}:\d{2}(?::\d{2})?)\s+[-–—:]?\s*(.+)$/);
                    if (m) chapters.push({ time: m[1], title: m[2].trim().slice(0, 140) });
                  }
                  return chapters.length >= 2 ? chapters : [];
                }
                function readText(node) {
                  if (!node) return '';
                  if (typeof node === 'string') return node;
                  if (typeof node.simpleText === 'string') return node.simpleText;
                  if (typeof node.content === 'string') return node.content;
                  if (Array.isArray(node.runs)) return node.runs.map(function(r) { return r.text || ''; }).join('');
                  return '';
                }
                function fmtTime(ms) {
                  var total = Math.max(0, Math.floor((ms || 0) / 1000));
                  var h = Math.floor(total / 3600);
                  var m = Math.floor((total % 3600) / 60);
                  var s = total % 60;
                  var mm = (m < 10 && h > 0 ? '0' : '') + m;
                  var ss = (s < 10 ? '0' : '') + s;
                  return h > 0 ? (h + ':' + mm + ':' + ss) : (mm + ':' + ss);
                }
                function collectVideos(obj, out, limit, seen) {
                  if (!obj || typeof obj !== 'object' || out.length >= limit) return;
                  if (Array.isArray(obj)) {
                    for (var i = 0; i < obj.length && out.length < limit; i++) collectVideos(obj[i], out, limit, seen);
                    return;
                  }
                  var vr = obj.videoRenderer || obj.compactVideoRenderer || obj.videoWithContextRenderer;
                  if (vr && vr.videoId && !seen[vr.videoId]) {
                    seen[vr.videoId] = true;
                    out.push({
                      video_id: vr.videoId,
                      title: readText(vr.title || vr.headline),
                      channel: readText(vr.ownerText || vr.longBylineText || vr.shortBylineText),
                      duration: readText(vr.lengthText),
                      views: readText(vr.shortViewCountText || vr.viewCountText),
                      published: readText(vr.publishedTimeText),
                      url: 'https://www.youtube.com/watch?v=' + vr.videoId
                    });
                    return;
                  }
                  var keys = Object.keys(obj);
                  for (var k = 0; k < keys.length && out.length < limit; k++) {
                    collectVideos(obj[keys[k]], out, limit, seen);
                  }
                }
                function findCommentsToken(obj, depth) {
                  if (!obj || typeof obj !== 'object' || depth > 16) return '';
                  if (Array.isArray(obj)) {
                    for (var i = 0; i < obj.length; i++) {
                      var found = findCommentsToken(obj[i], depth + 1);
                      if (found) return found;
                    }
                    return '';
                  }
                  if (obj.sectionIdentifier === 'comment-item-section' ||
                      obj.targetId === 'engagement-panel-comments-section' ||
                      obj.targetId === 'comments-section') {
                    var str = JSON.stringify(obj);
                    var m = str.match(/"token"\s*:\s*"([^"]+)"/);
                    if (m) return m[1];
                  }
                  var keys = Object.keys(obj);
                  for (var k = 0; k < keys.length; k++) {
                    var hit = findCommentsToken(obj[keys[k]], depth + 1);
                    if (hit) return hit;
                  }
                  return '';
                }
                function collectComments(obj, out, limit) {
                  if (!obj || typeof obj !== 'object' || out.length >= limit) return;
                  if (Array.isArray(obj)) {
                    for (var i = 0; i < obj.length && out.length < limit; i++) collectComments(obj[i], out, limit);
                    return;
                  }
                  if (obj.commentEntityPayload) {
                    var p = obj.commentEntityPayload;
                    var text = p.properties && p.properties.content && p.properties.content.content ? p.properties.content.content : '';
                    if (text) {
                      out.push({
                        author: (p.author && p.author.displayName) || '',
                        text: text.slice(0, 1200),
                        likes: (p.toolbar && p.toolbar.likeCountNotliked) || '',
                        published: (p.properties && p.properties.publishedTime) || '',
                        reply_count: (p.toolbar && p.toolbar.replyCount) || ''
                      });
                    }
                    return;
                  }
                  if (obj.commentRenderer) {
                    var c = obj.commentRenderer;
                    var body = readText(c.contentText);
                    if (body) {
                      out.push({
                        author: readText(c.authorText),
                        text: body.slice(0, 1200),
                        likes: readText(c.voteCount),
                        published: readText(c.publishedTimeText),
                        reply_count: c.replyCount || 0
                      });
                    }
                    return;
                  }
                  var keys = Object.keys(obj);
                  for (var k = 0; k < keys.length && out.length < limit; k++) {
                    collectComments(obj[keys[k]], out, limit);
                  }
                }
                function decodeXml(s) {
                  return s.replace(/<[^>]+>/g, '')
                    .replace(/&#x([0-9a-fA-F]+);/g, function(_, h) { return String.fromCharCode(parseInt(h, 16)); })
                    .replace(/&#(\d+);/g, function(_, n) { return String.fromCharCode(parseInt(n, 10)); })
                    .replace(/&amp;/g, '&').replace(/&lt;/g, '<').replace(/&gt;/g, '>')
                    .replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/\s+/g, ' ').trim();
                }
                try {
                  if (action === 'youtube_search') {
                    var query = String(args.query || '');
                    var limit = Math.min(Math.max(Number(args.limit || 10), 1), 20);
                    var sData = await innertubePost('search', { query: query });
                    if (!sData) {
                      var sRes = await fetch('/results?search_query=' + encodeURIComponent(query), { credentials: 'include' });
                      if (!sRes.ok) { reply(false, 'YouTube search HTTP ' + sRes.status); return; }
                      var sHtml = await sRes.text();
                      sData = extractJsonObject(sHtml, ['var ytInitialData = ', 'window["ytInitialData"] = ', 'ytInitialData = ']);
                    }
                    if (!sData) { reply(false, 'Could not parse YouTube search results'); return; }
                    var videos = [];
                    collectVideos(sData, videos, limit, {});
                    reply(true, { query: query, count: videos.length, videos: videos });
                    return;
                  }

                  var vid = extractVideoId(args.url_or_id);
                  if (!vid) { reply(false, 'Could not parse YouTube video id from url_or_id'); return; }
                  var player = await innertubePost('player', { videoId: vid });
                  var initialData = null;
                  var watchHtml = '';
                  if (!player || !player.videoDetails || !player.videoDetails.title) {
                    var wRes = await fetch('/watch?v=' + encodeURIComponent(vid) + '&hl=en', { credentials: 'include' });
                    if (wRes.ok) {
                      watchHtml = await wRes.text();
                      player = extractJsonObject(watchHtml, ['var ytInitialPlayerResponse = ', 'window["ytInitialPlayerResponse"] = ', 'ytInitialPlayerResponse = ']) || player;
                      initialData = extractJsonObject(watchHtml, ['var ytInitialData = ', 'window["ytInitialData"] = ', 'ytInitialData = ']);
                    }
                  }
                  var vd = (player && player.videoDetails) || {};
                  var micro = (player && player.microformat && player.microformat.playerMicroformatRenderer) || {};
                  var tracks = (player && player.captions && player.captions.playerCaptionsTracklistRenderer && player.captions.playerCaptionsTracklistRenderer.captionTracks) || [];
                  if (!tracks.length) {
                    var androidPlayer = await innertubePost('player', {
                      videoId: vid,
                      context: { client: { clientName: 'ANDROID', clientVersion: '20.10.38', hl: 'en' } }
                    });
                    tracks = (androidPlayer && androidPlayer.captions && androidPlayer.captions.playerCaptionsTracklistRenderer && androidPlayer.captions.playerCaptionsTracklistRenderer.captionTracks) || [];
                  }

                  if (action === 'youtube_watch_info') {
                    function pickPlayableFormats(resp) {
                      var sd = (resp && resp.streamingData) || {};
                      function keep(list) {
                        var out = [];
                        if (!Array.isArray(list)) return out;
                        for (var i = 0; i < list.length; i++) {
                          var f = list[i];
                          if (!f || !f.url || String(f.mimeType || '').indexOf('video/') !== 0) continue;
                          out.push({
                            url: f.url,
                            mimeType: f.mimeType || '',
                            width: f.width || 0,
                            height: f.height || 0,
                            contentLength: f.contentLength || ''
                          });
                        }
                        return out;
                      }
                      return {
                        formats: keep(sd.formats),
                        adaptiveFormats: keep(sd.adaptiveFormats),
                        hlsManifestUrl: sd.hlsManifestUrl || ''
                      };
                    }
                    var chosenResp = player;
                    var chosenUa = navigator.userAgent || '';
                    var picked = pickPlayableFormats(chosenResp);
                    if (!picked.formats.length && !picked.adaptiveFormats.length && !picked.hlsManifestUrl) {
                      var altAndroid = await innertubePost('player', {
                        videoId: vid,
                        context: { client: { clientName: 'ANDROID', clientVersion: '20.10.38', androidSdkVersion: 30, hl: 'en' } }
                      });
                      var altPicked = pickPlayableFormats(altAndroid);
                      if (altPicked.formats.length || altPicked.adaptiveFormats.length || altPicked.hlsManifestUrl) {
                        chosenResp = altAndroid;
                        picked = altPicked;
                        chosenUa = 'com.google.android.youtube/20.10.38 (Linux; U; Android 11) gzip';
                      }
                    }
                    var cvd = (chosenResp && chosenResp.videoDetails) || vd || {};
                    reply(true, {
                      playabilityStatus: (chosenResp && chosenResp.playabilityStatus) || (player && player.playabilityStatus) || {},
                      videoDetails: {
                        title: cvd.title || vd.title || '',
                        author: cvd.author || vd.author || '',
                        lengthSeconds: cvd.lengthSeconds || vd.lengthSeconds || '0',
                        isLive: !!cvd.isLive,
                        isLiveContent: !!cvd.isLiveContent
                      },
                      streamingData: picked,
                      user_agent: chosenUa
                    });
                    return;
                  }

                  if (action === 'youtube_video') {
                    var desc = String(vd.shortDescription || '').slice(0, 6000);
                    reply(true, {
                      video_id: vid,
                      url: 'https://www.youtube.com/watch?v=' + vid,
                      title: vd.title || '',
                      channel: vd.author || '',
                      channel_id: vd.channelId || '',
                      length_seconds: Number(vd.lengthSeconds || 0),
                      views: vd.viewCount || '',
                      publish_date: micro.publishDate || '',
                      is_live: !!vd.isLiveContent,
                      description: desc,
                      chapters: extractChapters(desc),
                      caption_languages: tracks.map(function(t) {
                        return { code: t.languageCode || '', name: readText(t.name), auto: t.kind === 'asr' };
                      })
                    });
                    return;
                  }

                  if (action === 'youtube_transcript') {
                    if (!tracks.length) { reply(false, 'No captions/transcript tracks available for video ' + vid); return; }
                    var want = String(args.lang || 'en').trim().toLowerCase();
                    function pickTrack(code) {
                      var exactManual = tracks.find(function(t) { return (t.languageCode || '').toLowerCase() === code && t.kind !== 'asr'; });
                      if (exactManual) return exactManual;
                      var exactAny = tracks.find(function(t) { return (t.languageCode || '').toLowerCase() === code; });
                      if (exactAny) return exactAny;
                      var pref = tracks.find(function(t) { return (t.languageCode || '').toLowerCase().indexOf(code) === 0; });
                      return pref || null;
                    }
                    var chosen = pickTrack(want) || pickTrack('en') || tracks[0];
                    var capUrl = chosen.baseUrl || '';
                    try {
                      var parsedCap = new URL(capUrl, location.href);
                      if (parsedCap.pathname.indexOf('/api/timedtext') === 0) {
                        capUrl = parsedCap.pathname + parsedCap.search;
                      }
                    } catch (_) {}
                    var cRes = await fetch(capUrl, { credentials: 'include' });
                    if (!cRes.ok) { reply(false, 'Transcript fetch HTTP ' + cRes.status); return; }
                    var rawCap = await cRes.text();
                    var lines = [];
                    if (rawCap.trim().startsWith('{')) {
                      var capJson = JSON.parse(rawCap);
                      var evs = capJson.events || [];
                      for (var i = 0; i < evs.length; i++) {
                        var ev = evs[i];
                        if (!ev || !Array.isArray(ev.segs)) continue;
                        var txt = ev.segs.map(function(s) { return s.utf8 || ''; }).join('').replace(/\s+/g, ' ').trim();
                        if (!txt) continue;
                        lines.push('[' + fmtTime(ev.tStartMs || 0) + '] ' + txt);
                      }
                    } else if (rawCap.indexOf('<p ') >= 0 || rawCap.indexOf('<p>') >= 0) {
                      var pRx = /<p\b[^>]*\bt="(\d+)"[^>]*>([\s\S]*?)<\/p>/g;
                      var pMatch;
                      while ((pMatch = pRx.exec(rawCap)) !== null) {
                        var pText = decodeXml(pMatch[2]);
                        if (pText) lines.push('[' + fmtTime(parseInt(pMatch[1], 10)) + '] ' + pText);
                      }
                    } else {
                      var rx = /<text[^>]*start="([^"]+)"[^>]*>([\s\S]*?)<\/text>/g;
                      var match;
                      while ((match = rx.exec(rawCap)) !== null) {
                        var tText = decodeXml(match[2]);
                        if (tText) lines.push('[' + fmtTime(parseFloat(match[1]) * 1000) + '] ' + tText);
                      }
                    }
                    var fullText = lines.join('\n');
                    var offset = Math.max(0, Number(args.offset_chars || 0));
                    var maxChars = Math.min(Math.max(Number(args.max_chars || 24000), 1000), 60000);
                    var end = Math.min(fullText.length, offset + maxChars);
                    if (end < fullText.length) {
                      var nl = fullText.lastIndexOf('\n', end);
                      if (nl > offset + 200) end = nl;
                    }
                    var slice = fullText.slice(offset, end);
                    var hasMore = end < fullText.length;
                    var nextOffset = hasMore ? (fullText[end] === '\n' ? end + 1 : end) : fullText.length;
                    reply(true, {
                      video_id: vid,
                      title: vd.title || '',
                      channel: vd.author || '',
                      language: chosen.languageCode || '',
                      auto_generated: chosen.kind === 'asr',
                      available_languages: tracks.map(function(t) { return t.languageCode || ''; }),
                      total_chars: fullText.length,
                      offset_chars: offset,
                      returned_chars: slice.length,
                      next_offset_chars: nextOffset,
                      has_more: hasMore,
                      transcript: slice
                    });
                    return;
                  }

                  if (action === 'youtube_comments') {
                    var cLimit = Math.min(Math.max(Number(args.limit || 25), 1), 50);
                    var nextPage = await innertubePost('next', { videoId: vid });
                    var token = findCommentsToken(nextPage || initialData, 0);
                    if (!token && !watchHtml) {
                      var cwRes = await fetch('/watch?v=' + encodeURIComponent(vid) + '&hl=en', { credentials: 'include' });
                      if (cwRes.ok) {
                        var cwHtml = await cwRes.text();
                        var cwData = extractJsonObject(cwHtml, ['var ytInitialData = ', 'window["ytInitialData"] = ', 'ytInitialData = ']);
                        token = findCommentsToken(cwData, 0);
                      }
                    }
                    if (!token) { reply(false, 'Comments are disabled or unavailable for video ' + vid); return; }
                    var nJson = await innertubePost('next', { continuation: token });
                    if (!nJson) { reply(false, 'Could not fetch YouTube comments continuation'); return; }
                    var comments = [];
                    collectComments(nJson, comments, cLimit);
                    reply(true, { video_id: vid, title: vd.title || '', count: comments.length, comments: comments });
                    return;
                  }

                  reply(false, 'Unknown YouTube action: ' + action);
                } catch (err) {
                  reply(false, 'YouTube fetch failed: ' + (err && err.message ? err.message : String(err)));
                }
              };
            }
        """.trimIndent()

        private val X_OBSERVER_JS = """
            (function() {
              if (window.__mesaXObserved) return;
              window.__mesaXObserved = true;
              window.__mesaXGraphql = [];
              function capturePayload(url, data) {
                if (!url || !data || typeof data !== 'object') return;
                if (url.indexOf('/i/api/graphql/') < 0) return;
                window.__mesaXGraphql.push({ at: Date.now(), url: url, data: data });
                if (window.__mesaXGraphql.length > 16) window.__mesaXGraphql.shift();
              }
              var origFetch = window.fetch;
              if (typeof origFetch === 'function') {
                window.fetch = function(input) {
                  var url = typeof input === 'string' ? input : (input && input.url ? input.url : '');
                  return origFetch.apply(this, arguments).then(function(res) {
                    try {
                      if (url.indexOf('/i/api/graphql/') >= 0) {
                        res.clone().json().then(function(d) { capturePayload(url, d); }).catch(function() {});
                      }
                    } catch (_) {}
                    return res;
                  });
                };
              }
              var XHR = window.XMLHttpRequest;
              if (XHR && XHR.prototype) {
                var oOpen = XHR.prototype.open;
                var oSend = XHR.prototype.send;
                XHR.prototype.open = function(m, u) {
                  this.__mxUrl = typeof u === 'string' ? u : String(u || '');
                  return oOpen.apply(this, arguments);
                };
                XHR.prototype.send = function() {
                  var self = this;
                  self.addEventListener('load', function() {
                    try {
                      if (self.__mxUrl && self.__mxUrl.indexOf('/i/api/graphql/') >= 0 && self.responseText) {
                        capturePayload(self.__mxUrl, JSON.parse(self.responseText));
                      }
                    } catch (_) {}
                  });
                  return oSend.apply(this, arguments);
                };
              }
            })();
        """.trimIndent()

        private val X_STATUS_JS = """
            (function() {
              if (!window.MesaWebMcp) return;
              setTimeout(function() {
                try {
                  var path = location.pathname || '';
                  if (path.indexOf('/i/flow/login') === 0 || path === '/login') {
                    window.MesaWebMcp.reportStatus(JSON.stringify({
                      signed_in: false,
                      needs_attention: true,
                      account_label: '',
                      detail: 'Sign in on x.com'
                    }));
                    return;
                  }
                  var profileLink = document.querySelector('a[data-testid="AppTabBar_Profile_Link"], a[data-testid="DashButton_ProfileIcon_Link"]');
                  var href = profileLink ? (profileLink.getAttribute('href') || '') : '';
                  var handle = href && href.startsWith('/') ? '@' + href.slice(1).split('/')[0] : '';
                  if (!handle) {
                    var switcher = document.querySelector('[data-testid="SideNav_AccountSwitcher_Button"]');
                    var swText = switcher ? (switcher.innerText || '') : '';
                    var swMatch = swText.match(/@[A-Za-z0-9_]+/);
                    if (swMatch) handle = swMatch[0];
                  }
                  if (!handle && window.__INITIAL_STATE__ && window.__INITIAL_STATE__.entities && window.__INITIAL_STATE__.entities.users) {
                    var curId = window.__INITIAL_STATE__.session && window.__INITIAL_STATE__.session.user_id;
                    var u = curId && window.__INITIAL_STATE__.entities.users.entities && window.__INITIAL_STATE__.entities.users.entities[curId];
                    if (u && u.screen_name) handle = '@' + u.screen_name;
                  }
                  var hasComposer = !!document.querySelector('[data-testid="SideNav_NewTweet_Button"], [data-testid="AppTabBar_Home_Link"], [data-testid="DashButton_ProfileIcon_Link"]');
                  if (handle || hasComposer) {
                    window.MesaWebMcp.reportStatus(JSON.stringify({
                      signed_in: true,
                      needs_attention: false,
                      account_label: handle,
                      detail: 'Connected to x.com'
                    }));
                  }
                } catch (_) {}
              }, 1200);
            })();
        """.trimIndent()

        private val X_RPC_LIB = """
            if (!window.__mesaXRpc) {
              window.__mesaXRpc = function(reqId, action, args) {
                function reply(ok, data) {
                  if (!window.MesaWebMcp) return;
                  window.MesaWebMcp.reportRpc(reqId, ok, typeof data === 'string' ? data : JSON.stringify(data, null, 2));
                }
                function cleanXText(raw) {
                  return String(raw || '')
                    .replace(/\r/g, '')
                    .replace(/([ \t]*)\n+(https?:\/\/)\n+/gi, ' $2')
                    .replace(/(https?:\/\/)\n+/gi, '$1')
                    .replace(/([ \t]*)\n+(@[A-Za-z0-9_]+)\n+([,.;:!?])/g, ' $2$3')
                    .replace(/([ \t]*)\n+(@[A-Za-z0-9_]+)\n+/g, ' $2 ')
                    .replace(/[ \t]+\n/g, '\n')
                    .replace(/\n{3,}/g, '\n\n')
                    .trim();
                }
                function parseGqlMedia(legacy) {
                  var entities = (legacy && legacy.extended_entities && legacy.extended_entities.media) ||
                    (legacy && legacy.entities && legacy.entities.media) || [];
                  var videos = [];
                  var images = [];
                  for (var i = 0; i < entities.length; i++) {
                    var m = entities[i];
                    if (!m) continue;
                    if (m.type === 'video' || m.type === 'animated_gif') {
                      var vi = m.video_info || {};
                      var variants = Array.isArray(vi.variants) ? vi.variants : [];
                      var bestMp4 = null;
                      var watchMp4 = null;
                      var hls = '';
                      var mp4List = [];
                      for (var v = 0; v < variants.length; v++) {
                        var vr = variants[v];
                        if (!vr || !vr.url) continue;
                        if (vr.content_type === 'video/mp4') {
                          mp4List.push(vr);
                          if (!bestMp4 || (vr.bitrate || 0) > (bestMp4.bitrate || 0)) bestMp4 = vr;
                        } else if (vr.content_type === 'application/x-mpegURL' && !hls) {
                          hls = vr.url;
                        }
                      }
                      if (mp4List.length) {
                        mp4List.sort(function(a, b) {
                          var target = 900000;
                          var da = Math.abs((a.bitrate || 0) - target);
                          var db = Math.abs((b.bitrate || 0) - target);
                          return da - db;
                        });
                        watchMp4 = mp4List[0];
                      }
                      videos.push({
                        type: m.type,
                        duration_sec: vi.duration_millis ? Math.round(vi.duration_millis / 1000) : 0,
                        poster_url: m.media_url_https || '',
                        mp4_url: bestMp4 ? bestMp4.url : '',
                        watch_mp4_url: watchMp4 ? watchMp4.url : '',
                        hls_url: hls
                      });
                    } else if (m.media_url_https) {
                      images.push(m.media_url_https);
                    }
                  }
                  return { videos: videos, images: images };
                }
                function parseGqlLinks(res) {
                  var links = [];
                  var seen = {};
                  var legacy = res.legacy || {};
                  var urls = (legacy.entities && legacy.entities.urls) || [];
                  for (var i = 0; i < urls.length; i++) {
                    var u = urls[i];
                    var exp = (u && (u.expanded_url || u.url)) || '';
                    if (!exp || seen[exp]) continue;
                    seen[exp] = true;
                    links.push({ url: exp, text: (u.display_url || exp).slice(0, 200) });
                  }
                  var cardVals = res.card && res.card.legacy && res.card.legacy.binding_values;
                  if (Array.isArray(cardVals)) {
                    var cardUrl = '', cardTitle = '';
                    for (var c = 0; c < cardVals.length; c++) {
                      var bv = cardVals[c];
                      var sv = bv && bv.value && bv.value.string_value;
                      if (!sv) continue;
                      if (bv.key === 'card_url' || bv.key === 'vanity_url') {
                        if (sv.startsWith('http')) cardUrl = sv;
                      } else if (bv.key === 'title') {
                        cardTitle = sv;
                      }
                    }
                    if (cardUrl && !seen[cardUrl]) {
                      seen[cardUrl] = true;
                      links.push({ url: cardUrl, text: (cardTitle || cardUrl).slice(0, 200) });
                    }
                  }
                  return links;
                }
                function indexGraphqlTweets() {
                  var map = {};
                  var payloads = Array.isArray(window.__mesaXGraphql) ? window.__mesaXGraphql : [];
                  function walk(node, depth) {
                    if (!node || typeof node !== 'object' || depth > 18) return;
                    if (Array.isArray(node)) {
                      for (var i = 0; i < node.length; i++) walk(node[i], depth + 1);
                      return;
                    }
                    var r = node.tweet_results && node.tweet_results.result ? node.tweet_results.result : node;
                    if (r && r.tweet && r.tweet.rest_id) r = r.tweet;
                    if (r && r.rest_id && r.legacy) {
                      var id = String(r.rest_id);
                      var noteText = r.note_tweet && r.note_tweet.note_tweet_results &&
                        r.note_tweet.note_tweet_results.result && r.note_tweet.note_tweet_results.result.text;
                      var fullText = noteText || r.legacy.full_text || '';
                      var media = parseGqlMedia(r.legacy);
                      var links = parseGqlLinks(r);
                      var existing = map[id];
                      if (!existing || fullText.length > (existing.full_text || '').length ||
                          (media.videos.length && !(existing.videos && existing.videos.length))) {
                        map[id] = {
                          full_text: fullText,
                          videos: media.videos,
                          images: media.images,
                          links: links
                        };
                      }
                    }
                    var keys = Object.keys(node);
                    for (var k = 0; k < keys.length; k++) walk(node[keys[k]], depth + 1);
                  }
                  for (var p = 0; p < payloads.length; p++) walk(payloads[p].data, 0);
                  return map;
                }
                function readCount(article, testId) {
                  var btn = article.querySelector('[data-testid="' + testId + '"]');
                  if (!btn) return '0';
                  var raw = (btn.innerText || btn.getAttribute('aria-label') || '').trim();
                  var m = raw.match(/^([\d.,]+[KMB]?)/i);
                  return m ? m[1] : (raw || '0');
                }
                function isPromotedTweet(article, hasTime, hasStatusId, isFocal) {
                  if (!hasTime && !hasStatusId && !isFocal) return true;
                  var spans = article.querySelectorAll('span');
                  for (var s = 0; s < spans.length; s++) {
                    var label = (spans[s].textContent || '').trim();
                    if (label === 'Ad' || label === 'Promoted') return true;
                  }
                  return false;
                }
                function extractDomLinks(article) {
                  var links = [];
                  var seen = {};
                  var anchors = article.querySelectorAll('[data-testid="tweetText"] a[href], [data-testid="card.wrapper"] a[href]');
                  for (var i = 0; i < anchors.length && links.length < 8; i++) {
                    var a = anchors[i];
                    var href = a.getAttribute('href') || '';
                    if (!href || href.startsWith('/hashtag/') || href.indexOf('/status/') >= 0) continue;
                    if (href.startsWith('/') && !href.startsWith('//')) continue;
                    var label = cleanXText(a.innerText || a.getAttribute('aria-label') || '');
                    var key = href + '|' + label;
                    if (seen[key]) continue;
                    seen[key] = true;
                    links.push({ url: href, text: label.slice(0, 200) });
                  }
                  return links;
                }
                function extractQuoteTweet(article) {
                  var textNodes = article.querySelectorAll('[data-testid="tweetText"]');
                  if (textNodes.length < 2) return null;
                  var qTextEl = textNodes[1];
                  var qCard = qTextEl.closest('div[role="link"], div[tabindex="0"]') || qTextEl.parentElement;
                  var qUserEl = qCard ? qCard.querySelector('[data-testid="User-Name"]') : null;
                  var qUserRaw = qUserEl ? (qUserEl.innerText || '') : '';
                  var qHandle = qUserRaw.match(/@[A-Za-z0-9_]+/);
                  return {
                    author_name: (qUserRaw.split('\n')[0] || '').trim(),
                    handle: qHandle ? qHandle[0] : '',
                    text: cleanXText(qTextEl.innerText || '').slice(0, 800)
                  };
                }
                function scrapeTweets(limit) {
                  var gqlMap = indexGraphqlTweets();
                  var nodes = document.querySelectorAll('article[data-testid="tweet"]');
                  var out = [];
                  var seen = {};
                  var pageIdMatch = (location.pathname || '').match(/\/status\/(\d+)/);
                  for (var i = 0; i < nodes.length && out.length < limit; i++) {
                    var art = nodes[i];
                    var timeEl = art.querySelector('time');
                    var linkEl = timeEl ? timeEl.closest('a') : art.querySelector('a[href*="/status/"]');
                    var href = linkEl ? (linkEl.getAttribute('href') || '') : '';
                    var idMatch = href.match(/\/status\/(\d+)/);
                    var isFocal = (i === 0 && !!pageIdMatch);
                    if (isPromotedTweet(art, !!timeEl, !!idMatch, isFocal)) continue;
                    var id = idMatch ? idMatch[1] : (isFocal ? pageIdMatch[1] : ('dom_' + i));
                    if (seen[id]) continue;
                    seen[id] = true;
                    var textEl = art.querySelector('[data-testid="tweetText"]');
                    var userEl = art.querySelector('[data-testid="User-Name"]');
                    var userRaw = userEl ? (userEl.innerText || '') : '';
                    var handleMatch = userRaw.match(/@[A-Za-z0-9_]+/);
                    var authorName = userRaw.split('\n')[0] || '';
                    var postUrl = href ? 'https://x.com' + href : (isFocal ? location.href : '');
                    var gql = gqlMap[id] || null;
                    var domText = textEl ? cleanXText(textEl.innerText || '') : '';
                    var bestText = (gql && gql.full_text && gql.full_text.length > domText.length) ? gql.full_text : domText;
                    var links = (gql && gql.links && gql.links.length) ? gql.links : extractDomLinks(art);
                    var quote = extractQuoteTweet(art);
                    var item = {
                      id: id,
                      url: postUrl,
                      author_name: authorName.trim(),
                      handle: handleMatch ? handleMatch[0] : '',
                      timestamp: timeEl ? (timeEl.getAttribute('datetime') || '') : '',
                      text: bestText.slice(0, 4000),
                      replies: readCount(art, 'reply'),
                      reposts: readCount(art, 'retweet'),
                      likes: readCount(art, 'like'),
                      has_media: !!art.querySelector('[data-testid="tweetPhoto"], video') || !!(gql && ((gql.videos && gql.videos.length) || (gql.images && gql.images.length)))
                    };
                    if (gql && gql.videos && gql.videos.length) item.videos = gql.videos;
                    else {
                      var vidEl = art.querySelector('video');
                      if (vidEl) {
                        var vSrc = vidEl.currentSrc || vidEl.getAttribute('src') || '';
                        var vPoster = vidEl.getAttribute('poster') || '';
                        if (vSrc || vPoster) item.videos = [{ type: 'video', mp4_url: vSrc.startsWith('http') ? vSrc : '', poster_url: vPoster }];
                      }
                    }
                    if (gql && gql.images && gql.images.length) item.images = gql.images;
                    if (links.length) item.links = links;
                    if (quote) item.quote_tweet = quote;
                    if (!gql && art.querySelector('[data-testid="tweet-text-show-more-link"]')) item.truncated = true;
                    out.push(item);
                  }
                  return out;
                }
                function scrapeProfile() {
                  var nameEl = document.querySelector('[data-testid="UserName"]');
                  var bioEl = document.querySelector('[data-testid="UserDescription"]');
                  var raw = nameEl ? (nameEl.innerText || '') : '';
                  var hMatch = raw.match(/@[A-Za-z0-9_]+/);
                  var followersEl = document.querySelector('a[href$="/verified_followers"], a[href$="/followers"]');
                  var followingEl = document.querySelector('a[href$="/following"]');
                  var profile = {
                    name: (raw.split('\n')[0] || '').trim(),
                    handle: hMatch ? hMatch[0] : '',
                    bio: bioEl ? cleanXText(bioEl.innerText || '') : ''
                  };
                  if (followersEl) profile.followers = cleanXText(followersEl.innerText || '');
                  if (followingEl) profile.following = cleanXText(followingEl.innerText || '');
                  return profile;
                }
                var limit = Math.min(Math.max(Number(args.limit || 15), 1), 40);
                var attempts = 0;
                var scrolled = false;
                var timer = setInterval(function() {
                  attempts++;
                  try {
                    var path = location.pathname || '';
                    if (path.indexOf('/i/flow/login') === 0 || path === '/login') {
                      clearInterval(timer);
                      if (window.MesaWebMcp) {
                        window.MesaWebMcp.reportStatus(JSON.stringify({
                          signed_in: false,
                          needs_attention: true,
                          detail: 'X requires sign-in'
                        }));
                      }
                      reply(false, 'X requires sign-in — open X in Mesa MCP menu to sign in');
                      return;
                    }
                    var tweets = scrapeTweets(limit);
                    if (tweets.length > 0 && !scrolled && tweets.length < limit && attempts < 14) {
                      scrolled = true;
                      window.scrollBy(0, 900);
                      return;
                    }
                    if ((tweets.length > 0 && attempts >= 4) || attempts >= 22) {
                      clearInterval(timer);
                      if (!tweets.length) {
                        var loginWall = document.querySelector('[data-testid="loginButton"], a[href*="/i/flow/login"]');
                        if (loginWall) {
                          if (window.MesaWebMcp) {
                            window.MesaWebMcp.reportStatus(JSON.stringify({
                              signed_in: false,
                              needs_attention: true,
                              detail: 'X login required to view this page'
                            }));
                          }
                          reply(false, 'X requires sign-in — open X in Mesa MCP menu to sign in');
                          return;
                        }
                      }
                      var payload = { action: action, url: location.href, count: tweets.length, posts: tweets };
                      if (action === 'x_profile') payload.profile = scrapeProfile();
                      reply(true, payload);
                    }
                  } catch (err) {
                    clearInterval(timer);
                    reply(false, 'X extraction failed: ' + (err && err.message ? err.message : String(err)));
                  }
                }, 650);
              };
            }
        """.trimIndent()
    }
}
