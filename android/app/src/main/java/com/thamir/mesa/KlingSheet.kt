package com.thamir.mesa

import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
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
import android.webkit.ValueCallback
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
 * Isolated in-app Kling AI WebView sheet hosted over [MainActivity].
 *
 * Uses its own Android WebView profile (`"kling"`) so consumer login cookies stay
 * persistent across restarts and isolated from Mesa's own page and Draft UI.
 * Closing the sheet hides it (`View.GONE`) without destroying the WebView, so
 * session refreshes and Phase-2 MCP calls stay warm.
 */
@SuppressLint("SetJavaScriptEnabled")
class KlingSheet(
    private val activity: Activity,
    private val launchFileChooser: (Intent, ValueCallback<Array<Uri>>) -> Boolean,
) {
    private var container: LinearLayout? = null
    private var toolbar: LinearLayout? = null
    private var divider: View? = null
    private var titleView: TextView? = null
    private var subtitleView: TextView? = null
    private var backBtn: TextView? = null
    private var reloadBtn: TextView? = null
    private var doneBtn: TextView? = null
    private var webHolder: FrameLayout? = null
    private var webView: WebView? = null
    private var popupWebView: WebView? = null
    private var loadedOnce = false
    private var oauthCallbackPort = 0
    private var lastSubtitle = "Sign in to your Kling account"

    val isVisible: Boolean
        get() = container?.visibility == View.VISIBLE

    /** Handle one daemon host request (`open` | `refresh` | `sign_out` | `close` | `authorize\t<url>`). */
    fun handle(command: String) {
        if (command.startsWith("authorize\t")) {
            val url = command.substringAfter('\t')
            authorize(url)
            return
        }
        when (command) {
            "open" -> open()
            "refresh" -> refresh()
            "sign_out" -> signOut()
            "close" -> {
                oauthCallbackPort = 0
                hide()
            }
            else -> Log.w(TAG, "unknown kling command: $command")
        }
    }

    /** Open the official Kling OAuth 2.1 authorize page inside the signed-in Kling WebView. */
    private fun authorize(url: String) {
        val parsed = try {
            Uri.parse(url)
        } catch (_: Exception) {
            return
        }
        val redirect = parsed.getQueryParameter("redirect_uri")
        oauthCallbackPort = redirect?.let { Uri.parse(it).port }?.takeIf { it > 0 } ?: 0
        ensureUi()
        applyLook()
        applyInsets()
        container?.visibility = View.VISIBLE
        container?.bringToFront()
        updateSubtitle("Authorize Mesa to use Kling credits")
        val view = ensureWebView()
        loadedOnce = true
        view.loadUrl(url)
    }

    /** Show the Kling sheet on top of Mesa and load Kling if not yet opened. */
    fun open() {
        ensureUi()
        applyLook()
        applyInsets()
        container?.visibility = View.VISIBLE
        container?.bringToFront()
        val view = ensureWebView()
        if (!loadedOnce || view.url.isNullOrBlank() || view.url == "about:blank") {
            loadedOnce = true
            view.loadUrl(KLING_HOME_URL)
        } else {
            injectObserver(view)
        }
    }

    /** Reload Kling in place (hidden or visible) to refresh session & quota. */
    fun refresh() {
        ensureUi()
        val view = ensureWebView()
        loadedOnce = true
        if (view.url.isNullOrBlank() || view.url == "about:blank") {
            view.loadUrl(KLING_HOME_URL)
        } else {
            view.reload()
        }
    }

    /** Clear cookies and storage in the isolated `"kling"` profile and hide. */
    fun signOut() {
        closePopup()
        val profile = klingProfile()
        if (profile != null) {
            profile.cookieManager.removeAllCookies(null)
            profile.cookieManager.flush()
            profile.webStorage.deleteAllData()
        } else {
            CookieManager.getInstance().removeAllCookies(null)
            CookieManager.getInstance().flush()
            WebStorage.getInstance().deleteAllData()
        }
        webView?.apply {
            clearCache(true)
            clearHistory()
            loadUrl("about:blank")
        }
        loadedOnce = false
        lastSubtitle = "Signed out"
        subtitleView?.text = lastSubtitle
        hide()
    }

    /** Hide the sheet while keeping the signed-in WebView warm. */
    fun hide() {
        closePopup()
        container?.visibility = View.GONE
    }

    /** Handle Android Back: close OAuth popup, go back in Kling, or close sheet. */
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
        val view = webView
        if (view != null && view.canGoBack()) {
            view.goBack()
            return true
        }
        hide()
        return true
    }

    /** Refresh native toolbar colors when Mesa's palette changes. */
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

    /** Destroy WebViews when [MainActivity] is torn down. */
    fun destroy() {
        closePopup()
        webView?.let { view ->
            (view.parent as? ViewGroup)?.removeView(view)
            view.stopLoading()
            view.destroy()
        }
        webView = null
        container?.let { root ->
            (root.parent as? ViewGroup)?.removeView(root)
        }
        container = null
        toolbar = null
        divider = null
        titleView = null
        subtitleView = null
        backBtn = null
        reloadBtn = null
        doneBtn = null
        webHolder = null
        loadedOnce = false
    }

    private fun ensureUi() {
        if (container != null) return
        val content = activity.findViewById<ViewGroup>(android.R.id.content) ?: return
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
            val active = popupWebView ?: webView
            active?.reload()
        }
        val titleCol = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(10), 0, dp(10), 0)
        }
        val title = TextView(activity).apply {
            text = "Kling AI"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            setTypeface(Typeface.DEFAULT_BOLD)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        }
        val subtitle = TextView(activity).apply {
            text = lastSubtitle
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

    private fun klingProfile(): Profile? =
        if (WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            ProfileStore.getInstance().getOrCreateProfile(PROFILE)
        } else {
            null
        }

    private fun configureWebView(view: WebView, isPopup: Boolean) {
        val profile = klingProfile()
        if (profile != null) {
            WebViewCompat.setProfile(view, PROFILE)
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
            allowContentAccess = true
            mediaPlaybackRequiresUserGesture = false
            mixedContentMode = WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE
            setSupportMultipleWindows(true)
            javaScriptCanOpenWindowsAutomatically = true
            // Strip the embedded "; wv" token so Google/Apple OAuth login works normally.
            userAgentString = userAgentString.replace("; wv", "")
        }
        if (!isPopup) {
            view.addJavascriptInterface(KlingJsBridge(), "MesaKling")
        }
        view.webChromeClient = object : WebChromeClient() {
            override fun onCreateWindow(
                parent: WebView,
                isDialog: Boolean,
                isUserGesture: Boolean,
                resultMsg: Message?,
            ): Boolean {
                val transport = resultMsg?.obj as? WebView.WebViewTransport ?: return false
                openPopup(transport, resultMsg)
                return true
            }

            override fun onCloseWindow(window: WebView?) {
                if (window === popupWebView) {
                    closePopup()
                }
            }

            override fun onShowFileChooser(
                webView: WebView?,
                filePathCallback: ValueCallback<Array<Uri>>?,
                fileChooserParams: FileChooserParams?,
            ): Boolean {
                if (filePathCallback == null) return false
                val intent = try {
                    fileChooserParams?.createIntent() ?: Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                        addCategory(Intent.CATEGORY_OPENABLE)
                        type = "*/*"
                    }
                } catch (_: Exception) {
                    Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                        addCategory(Intent.CATEGORY_OPENABLE)
                        type = "*/*"
                    }
                }
                return launchFileChooser(intent, filePathCallback)
            }
        }
        view.webViewClient = object : WebViewClient() {
            override fun shouldOverrideUrlLoading(
                view: WebView,
                request: WebResourceRequest,
            ): Boolean {
                val url = request.url
                val scheme = url.scheme?.lowercase().orEmpty()
                if (scheme != "https" && scheme != "http") {
                    return true
                }
                val host = url.host?.lowercase().orEmpty()
                if (scheme == "http" && host == "127.0.0.1" && oauthCallbackPort > 0 && url.port == oauthCallbackPort) {
                    return false
                }
                if (isAllowedInSheet(host)) {
                    return false
                }
                if (request.isForMainFrame && request.hasGesture()) {
                    try {
                        activity.startActivity(Intent(Intent.ACTION_VIEW, url))
                    } catch (_: ActivityNotFoundException) {
                        Log.w(TAG, "no browser for external link from Kling")
                    }
                }
                return true
            }

            override fun onPageFinished(view: WebView, url: String?) {
                if (!isPopup && isKlingUrl(url)) {
                    injectObserver(view)
                }
            }

            override fun onReceivedError(
                view: WebView,
                request: WebResourceRequest,
                error: WebResourceError,
            ) {
                if (request.isForMainFrame && !isPopup && isKlingUrl(request.url.toString())) {
                    val msg = "Kling load error (${error.errorCode})"
                    updateSubtitle(msg)
                    MesaNative.nativeKlingEvent(
                        "status",
                        JSONObject().put("detail", msg).toString(),
                    )
                }
            }

            override fun onRenderProcessGone(
                view: WebView,
                detail: RenderProcessGoneDetail,
            ): Boolean {
                Log.w(TAG, "Kling WebView renderer exited (crash=${detail.didCrash()})")
                if (view === popupWebView) {
                    closePopup()
                } else if (view === webView) {
                    (view.parent as? ViewGroup)?.removeView(view)
                    view.destroy()
                    webView = null
                    loadedOnce = false
                }
                return true
            }
        }
    }

    private fun ensureWebView(): WebView {
        webView?.let { return it }
        val view = WebView(activity)
        configureWebView(view, isPopup = false)
        webHolder?.addView(view, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        webView = view
        return view
    }

    private fun openPopup(transport: WebView.WebViewTransport, resultMsg: Message) {
        closePopup()
        val popup = WebView(activity)
        configureWebView(popup, isPopup = true)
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

    private fun injectObserver(view: WebView) {
        view.evaluateJavascript(OBSERVER_JS, null)
    }

    private fun updateSubtitle(text: String) {
        lastSubtitle = text
        activity.runOnUiThread {
            subtitleView?.text = text
        }
    }

    private fun isKlingUrl(url: String?): Boolean {
        val host = url?.let { Uri.parse(it).host }?.lowercase().orEmpty()
        return host == "klingai.com" ||
            host.endsWith(".klingai.com") ||
            host == "kling.ai" ||
            host.endsWith(".kling.ai")
    }

    private fun isAllowedInSheet(host: String): Boolean {
        if (host.isEmpty()) return false
        return ALLOWED_HOST_SUFFIXES.any { suffix ->
            host == suffix || host.endsWith(".$suffix")
        }
    }

    private fun dp(value: Int): Int =
        (value * activity.resources.displayMetrics.density).roundToInt()

    /** JS→Kotlin bridge receiving strictly non-secret status & sanitized route shapes. */
    private inner class KlingJsBridge {
        @JavascriptInterface
        fun reportStatus(json: String) {
            if (json.isBlank() || json.length > MAX_BRIDGE_CHARS) return
            try {
                val obj = JSONObject(json)
                val signedIn = obj.optBoolean("signed_in", false)
                val needsAttention = obj.optBoolean("needs_attention", false)
                val credits = if (obj.has("credits_remaining") && !obj.isNull("credits_remaining")) {
                    obj.optLong("credits_remaining")
                } else {
                    null
                }
                val label = when {
                    needsAttention -> "Needs sign-in or verification"
                    signedIn && credits != null -> "Signed in · $credits cr"
                    signedIn -> "Signed in"
                    else -> "Sign in to your Kling account"
                }
                updateSubtitle(label)
            } catch (_: Exception) {
                return
            }
            MesaNative.nativeKlingEvent("status", json)
        }

        @JavascriptInterface
        fun reportTrace(json: String) {
            if (json.isBlank() || json.length > MAX_BRIDGE_CHARS) return
            MesaNative.nativeKlingEvent("trace", json)
        }
    }

    companion object {
        private const val TAG = "KlingSheet"
        private const val PROFILE = "kling"
        private const val KLING_HOME_URL = "https://kling.ai/app"
        private const val MAX_BRIDGE_CHARS = 65_536

        private val ALLOWED_HOST_SUFFIXES = listOf(
            "klingai.com",
            "kling.ai",
            "kuaishou.com",
            "kwai.com",
            "kwai-pro.com",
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
        )

        /**
         * Non-invasive same-origin observer installed on klingai.com pages.
         *
         * Hooks `fetch` and `XMLHttpRequest` read-only to:
         * 1) detect live sign-in status, plan tier and remaining consumer credits, and
         * 2) record sanitized JSON endpoint schemas (redacting any auth/PII keys)
         *    so Phase-2 MCP adapters bind to verified live routes.
         */
        private val OBSERVER_JS = """
            (function() {
              if (window.__mesaKlingObserved) {
                if (typeof window.__mesaKlingScan === 'function') window.__mesaKlingScan();
                return;
              }
              window.__mesaKlingObserved = true;
              var SECRET_RE = /token|auth|cookie|secret|passw|session|jwt|apikey|api_key|signature|nonce|csrf|email|phone|mobile|credential|ticket/i;
              var STATIC_RE = /\.(js|css|png|jpg|jpeg|webp|gif|svg|woff2?|ttf|ico|mp4|webm|m3u8)(\?|$)/i;
              var state = {
                signed_in: false,
                needs_attention: false,
                plan: '',
                credits_remaining: null,
                quota_summary: '',
                account_label: '',
                detail: ''
              };
              var lastStatusJson = '';
              var sentRoutes = {};

              function isKlingHost(host) {
                host = (host || '').toLowerCase();
                return host === 'klingai.com' || host.endsWith('.klingai.com') ||
                  host === 'kling.ai' || host.endsWith('.kling.ai');
              }

              function sanitize(val, depth) {
                if (depth >= 5) return '<depth>';
                if (val === null || val === undefined) return null;
                var t = typeof val;
                if (t === 'boolean' || t === 'number') return val;
                if (t === 'string') {
                  return val.length > 100 ? '<string:' + val.length + '>' : val;
                }
                if (Array.isArray(val)) {
                  var out = [];
                  for (var i = 0; i < val.length && i < 3; i++) {
                    out.push(sanitize(val[i], depth + 1));
                  }
                  return out;
                }
                if (t === 'object') {
                  var obj = {};
                  var keys = Object.keys(val);
                  for (var k = 0; k < keys.length && k < 28; k++) {
                    var key = keys[k];
                    obj[key] = SECRET_RE.test(key) ? '<redacted>' : sanitize(val[key], depth + 1);
                  }
                  return obj;
                }
                return null;
              }

              function emitStatus() {
                if (!window.MesaKling) return;
                var next = JSON.stringify(state);
                if (next === lastStatusJson) return;
                lastStatusJson = next;
                try { window.MesaKling.reportStatus(next); } catch (_) {}
              }

              function numOrNull(v) {
                if (typeof v === 'number' && isFinite(v)) return Math.round(v);
                if (typeof v === 'string' && /^\d+(\.\d+)?$/.test(v.trim())) {
                  return Math.round(parseFloat(v.trim()));
                }
                return null;
              }

              function walkQuota(obj, depth, hints) {
                if (!obj || typeof obj !== 'object' || depth > 5) return;
                if (Array.isArray(obj)) {
                  for (var i = 0; i < obj.length && i < 12; i++) walkQuota(obj[i], depth + 1, hints);
                  return;
                }
                var keys = Object.keys(obj);
                for (var k = 0; k < keys.length; k++) {
                  var key = keys[k];
                  var low = key.toLowerCase();
                  var val = obj[key];
                  if (val && typeof val === 'object') {
                    walkQuota(val, depth + 1, hints);
                    continue;
                  }
                  if ((low === 'userid' || low === 'user_id' || low === 'uid') && typeof val === 'number' && val > 0) {
                    hints.signedIn = true;
                  }
                  if ((low === 'username' || low === 'nickname' || low === 'nick_name') &&
                      typeof val === 'string' && val.trim() && !hints.label) {
                    hints.label = val.trim().slice(0, 48);
                  }
                  if ((low.indexOf('plan') >= 0 || low.indexOf('tier') >= 0 || low.indexOf('member') >= 0 || low.indexOf('vip') >= 0) &&
                      typeof val === 'string' && val.trim() && val.length < 40 && !hints.plan) {
                    hints.plan = val.trim();
                  }
                  if (low === 'total' || low === 'totalpoint' || low === 'total_point' ||
                      low === 'totalcredits' || low === 'total_credits' ||
                      low === 'remaining' || low === 'remain' || low === 'remainpoint' ||
                      low === 'remain_point' || low === 'balance' || low === 'points' ||
                      low === 'credits' || low === 'credit' || low === 'available') {
                    var n = numOrNull(val);
                    if (n !== null && n >= 0 && hints.credits === null) {
                      hints.credits = n;
                    }
                  }
                }
              }

              function inspectResponse(method, rawUrl, status, reqBody, resJson) {
                var parsed;
                try { parsed = new URL(rawUrl, location.href); } catch (_) { return; }
                if (!isKlingHost(parsed.host)) return;
                if (STATIC_RE.test(parsed.pathname)) return;

                var queryKeys = [];
                parsed.searchParams.forEach(function(_, k) {
                  if (queryKeys.indexOf(k) < 0 && queryKeys.length < 32) queryKeys.push(k);
                });
                var reqShape = null;
                if (typeof reqBody === 'string' && reqBody.trim().startsWith('{')) {
                  try { reqShape = sanitize(JSON.parse(reqBody), 0); } catch (_) {}
                }
                var resShape = resJson ? sanitize(resJson, 0) : null;
                var routeKey = method + ' ' + parsed.host + parsed.pathname;
                var now = Date.now();
                if (!sentRoutes[routeKey] || now - sentRoutes[routeKey] > 4000) {
                  sentRoutes[routeKey] = now;
                  if (window.MesaKling) {
                    try {
                      window.MesaKling.reportTrace(JSON.stringify({
                        method: method,
                        host: parsed.host,
                        path: parsed.pathname,
                        query_keys: queryKeys,
                        status: status || 0,
                        request_shape: reqShape,
                        response_shape: resShape
                      }));
                    } catch (_) {}
                  }
                }

                var pathLow = parsed.pathname.toLowerCase();
                var isAccountRoute = /\/user\/(login_status|profile_and_features)|\/account|\/point|\/credit|\/member|\/benefit|\/quota|\/wallet/.test(pathLow);
                if (!isAccountRoute || !resJson || typeof resJson !== 'object') return;

                var code = resJson.result !== undefined ? resJson.result :
                  (resJson.code !== undefined ? resJson.code : resJson.status);
                if (status === 401 || code === 401 || code === 40100) {
                  state.signed_in = false;
                  state.needs_attention = true;
                  state.detail = 'Session requires sign-in on kling.ai';
                  emitStatus();
                  return;
                }
                if (resJson.data && typeof resJson.data.login === 'boolean') {
                  state.signed_in = resJson.data.login;
                  state.needs_attention = false;
                  state.detail = resJson.data.login ? ('Signed in on ' + parsed.host) : ('Not signed in on ' + parsed.host);
                  if (resJson.data.userProfile && resJson.data.userProfile.userName) {
                    state.account_label = String(resJson.data.userProfile.userName).slice(0, 48);
                  }
                  emitStatus();
                  if (!resJson.data.login) return;
                }

                var hints = { signedIn: false, credits: null, plan: '', label: '' };
                walkQuota(resJson.data !== undefined ? resJson.data : resJson, 0, hints);
                var changed = false;
                if (hints.signedIn || hints.credits !== null) {
                  state.signed_in = true;
                  state.needs_attention = false;
                  state.detail = 'Connected to ' + parsed.host;
                  changed = true;
                }
                if (hints.credits !== null) {
                  state.credits_remaining = hints.credits;
                  state.quota_summary = hints.credits + ' credits available';
                  changed = true;
                }
                if (hints.plan) {
                  state.plan = hints.plan;
                  changed = true;
                }
                if (hints.label) {
                  state.account_label = hints.label;
                  changed = true;
                }
                if (changed) emitStatus();
              }

              var origFetch = window.fetch;
              if (typeof origFetch === 'function') {
                window.fetch = function(input, init) {
                  var url = typeof input === 'string' ? input : (input && input.url ? input.url : '');
                  var method = ((init && init.method) || (input && input.method) || 'GET').toUpperCase();
                  var reqBody = init && typeof init.body === 'string' ? init.body : null;
                  return origFetch.apply(this, arguments).then(function(res) {
                    try {
                      var ct = (res.headers && res.headers.get('content-type')) || '';
                      if (ct.indexOf('json') >= 0) {
                        res.clone().json().then(function(data) {
                          inspectResponse(method, url, res.status, reqBody, data);
                        }).catch(function() {});
                      }
                    } catch (_) {}
                    return res;
                  });
                };
              }

              var XHR = window.XMLHttpRequest;
              if (XHR && XHR.prototype) {
                var origOpen = XHR.prototype.open;
                var origSend = XHR.prototype.send;
                XHR.prototype.open = function(method, url) {
                  this.__mkMethod = (method || 'GET').toUpperCase();
                  this.__mkUrl = typeof url === 'string' ? url : String(url || '');
                  return origOpen.apply(this, arguments);
                };
                XHR.prototype.send = function(body) {
                  var self = this;
                  var reqBody = typeof body === 'string' ? body : null;
                  self.addEventListener('load', function() {
                    try {
                      var ct = (self.getResponseHeader && self.getResponseHeader('content-type')) || '';
                      if (ct.indexOf('json') >= 0 && typeof self.responseText === 'string' && self.responseText.length < 524288) {
                        var data = JSON.parse(self.responseText);
                        inspectResponse(self.__mkMethod || 'GET', self.__mkUrl || '', self.status, reqBody, data);
                      }
                    } catch (_) {}
                  });
                  return origSend.apply(this, arguments);
                };
              }

              window.__mesaKlingScan = function() {
                try {
                  var captcha = document.querySelector('iframe[src*="turnstile"],iframe[src*="captcha"],iframe[src*="hcaptcha"]');
                  if (captcha) {
                    state.needs_attention = true;
                    state.detail = 'Verification check visible on Kling page';
                    emitStatus();
                  }
                } catch (_) {}
              };
              setTimeout(window.__mesaKlingScan, 1500);
            })();
        """.trimIndent()
    }
}
