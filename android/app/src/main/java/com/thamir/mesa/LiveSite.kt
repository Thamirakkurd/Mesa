package com.thamir.mesa

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.net.Uri
import android.util.Log
import android.webkit.ConsoleMessage
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.ByteArrayInputStream
import org.json.JSONArray
import org.json.JSONTokener

/**
 * The website of a project in Mesa's window, as its own server gives it. The page may use the
 * internet like in any browser. On this phone it reaches only the ports of its own server.
 */
@SuppressLint("ViewConstructor", "SetJavaScriptEnabled")
class LiveSite(
    context: Context,
    private val news: (what: String, text: String, number: Int, picture: Bitmap?) -> Unit,
) : WebView(context) {
    /** Where the site begins, and the ports that belong to it. */
    private var home = ""

    @Volatile
    private var ports: Set<Int> = emptySet()
    private var tries = 0
    private var walk: Walk? = null

    init {
        // Its cookies and what it stores stay apart from Mesa's own page.
        if (WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) {
            ProfileStore.getInstance().getOrCreateProfile(PROFILE)
            WebViewCompat.setProfile(this, PROFILE)
        }
        settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
        }
        webChromeClient = object : WebChromeClient() {
            override fun onConsoleMessage(message: ConsoleMessage): Boolean {
                if (message.messageLevel() == ConsoleMessage.MessageLevel.ERROR) {
                    val place = "${message.sourceId().substringAfter("//").substringAfter('/')}:${message.lineNumber()}"
                    news("mistake", "${message.message().take(MOST_CHARS)} ($place)", 0, null)
                }
                return true
            }
        }
        webViewClient = Client()
    }

    fun open(address: String, ports: Set<Int>) {
        this.ports = ports
        home = address
        tries = 0
        loadUrl(address)
    }

    fun allow(ports: Set<Int>) {
        this.ports = ports
    }

    /** Go back one page. `false`: this is the first one. */
    fun back(): Boolean {
        stopWalk()
        return canGoBack().also { if (it) goBack() }
    }

    private fun isOwn(url: Uri): Boolean {
        val port = if (url.port == -1) DEFAULT_PORT else url.port
        return isOnPhone(url) && port in ports
    }

    private fun isOnPhone(url: Uri) = url.host.orEmpty().lowercase() in PHONE

    private inner class Client : WebViewClient() {
        override fun shouldInterceptRequest(
            view: WebView,
            request: WebResourceRequest,
        ): WebResourceResponse? {
            if (!isOnPhone(request.url) || isOwn(request.url)) return null
            Log.w(TAG, "the site asked for another server of this phone")
            val nothing = ByteArrayInputStream(ByteArray(0))
            return WebResourceResponse("text/plain", "utf-8", 403, "Blocked", emptyMap(), nothing)
        }

        /** Links to elsewhere open in the phone's browser. */
        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest): Boolean {
            val url = request.url
            if (!request.isForMainFrame || isOwn(url)) return false
            val isLink = url.scheme == "https" || url.scheme == "http"
            if (isLink && request.hasGesture() && !isOnPhone(url)) {
                try {
                    context.startActivity(Intent(Intent.ACTION_VIEW, url))
                } catch (err: ActivityNotFoundException) {
                    Log.w(TAG, "no browser for a link")
                }
            }
            return true
        }

        override fun onPageFinished(view: WebView, address: String) {
            tries = 0
            news("address", address, 0, null)
            walk?.onPage()
        }

        /** A server that has just started again is away for a moment. */
        override fun onReceivedError(
            view: WebView,
            request: WebResourceRequest,
            error: WebResourceError,
        ) {
            if (!request.isForMainFrame || !isOwn(request.url) || tries++ >= TRIES) return
            postDelayed({ if (isAttachedToWindow) loadUrl(request.url.toString()) }, AGAIN_MS)
        }

        /** A page that crashes must not take Mesa with it. */
        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
            news("ended", "", 0, null)
            return true
        }
    }

    /** The words that can be read now, one line each. */
    fun words(give: (String) -> Unit) = ask(WORDS) { give(it) }

    private fun ask(script: String, answer: (String) -> Unit) {
        evaluateJavascript(script) { said ->
            val text = try {
                JSONTokener(said ?: "null").nextValue() as? String
            } catch (err: org.json.JSONException) {
                null
            }
            answer(text.orEmpty())
        }
    }

    fun walk() {
        stopWalk()
        walk = Walk(url ?: home).also { it.next() }
    }

    fun stopWalk() {
        walk?.end()
    }

    /** Goes to all pages that the site links to, and takes a picture of each. */
    private inner class Walk(private val before: String) {
        private val known = linkedMapOf(home to "Start")
        private var number = 0
        private val look = Runnable { look() }

        fun next() {
            val address = known.keys.elementAtOrNull(number)
            if (address == null || number >= MOST_PAGES) {
                end()
                return
            }
            loadUrl(address)
            // Some pages never say that they are complete.
            postDelayed(look, SLOWEST_MS)
        }

        fun onPage() {
            removeCallbacks(look)
            postDelayed(look, SETTLE_MS)
        }

        private fun look() {
            if (walk !== this) return
            val name = known.values.elementAt(number)
            news("page", name, number, picture(PICTURE_WIDE))
            ask(LINKS) { links ->
                if (walk === this) {
                    note(links)
                    number++
                    next()
                }
            }
        }

        private fun note(links: String) {
            val all = JSONArray(links.ifEmpty { "[]" })
            for (at in 0 until all.length()) {
                val link = all.getJSONArray(at)
                val address = link.getString(0)
                if (!isOwn(Uri.parse(address)) || HARM.containsMatchIn(address)) continue
                known.putIfAbsent(address, link.getString(1).ifEmpty { Uri.parse(address).path.orEmpty() })
            }
        }

        fun end() {
            if (walk !== this) return
            walk = null
            removeCallbacks(look)
            loadUrl(before)
            // The addresses, so that a tap on a picture finds its page.
            news("walked", known.keys.take(number).joinToString("\n"), 0, null)
        }
    }

    private fun picture(wide: Int): Bitmap? {
        if (width == 0 || height == 0) return null
        val small = Bitmap.createBitmap(wide, wide * height / width, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(small)
        val scale = wide.toFloat() / width
        canvas.scale(scale, scale)
        canvas.translate(-scrollX.toFloat(), -scrollY.toFloat())
        draw(canvas)
        return small
    }

    private companion object {
        const val TAG = "mesa-live"
        const val PROFILE = "sites"
        const val DEFAULT_PORT = 80
        val PHONE = setOf("localhost", "127.0.0.1", "[::1]", "::1", "0.0.0.0")
        const val MOST_CHARS = 400
        const val TRIES = 20
        const val AGAIN_MS = 700L
        const val MOST_PAGES = 24
        const val SETTLE_MS = 900L
        const val SLOWEST_MS = 20_000L
        const val PICTURE_WIDE = 360

        /** Pages that change something only because they are opened. */
        val HARM = Regex(
            "log-?_?out|sign-?_?out|delete|destroy|remove|\\.(pdf|zip|xml|json|png|jpe?g)$",
            RegexOption.IGNORE_CASE,
        )

        /** All links of the page to itself, each with its words. */
        const val LINKS = """(function () {
            var seen = {}, all = [];
            document.querySelectorAll('a[href]').forEach(function (one) {
                var to;
                try { to = new URL(one.href, location.href); } catch (ignored) { return; }
                if (to.origin !== location.origin) { return; }
                // Some apps keep their page behind the #. For others it is a place on the page.
                if (!/^#[!\/]/.test(to.hash)) { to.hash = ''; }
                if (seen[to.href]) { return; }
                seen[to.href] = true;
                var words = one.innerText || one.getAttribute('aria-label') || one.title || '';
                all.push([to.href, words.trim().split('\n')[0].slice(0, 40)]);
            });
            return JSON.stringify(all.slice(0, 60));
        })()"""

        const val WORDS = """(function () {
            var all = [], tree = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
            while (tree.nextNode() && all.length < 60) {
                var text = tree.currentNode.data.trim(), box = tree.currentNode.parentElement.getBoundingClientRect();
                var isSeen = box.width && box.height && box.bottom > 0 && box.top < innerHeight;
                if (text && isSeen && !/^(SCRIPT|STYLE|NOSCRIPT)$/.test(tree.currentNode.parentElement.nodeName)) {
                    all.push(text.split('\n')[0]);
                }
            }
            return all.join('\n');
        })()"""
    }
}
