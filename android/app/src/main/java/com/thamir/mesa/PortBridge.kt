package com.thamir.mesa

import android.net.Uri
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import android.webkit.WebView
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebMessagePortCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature

/** Owns the binary WebMessagePort and measures postMessage contention. */
class PortBridge : FrameSink {
    private val thread = HandlerThread("mesa-port").also { it.start() }
    private val bgHandler = Handler(thread.looper)

    @Volatile
    private var port: WebMessagePortCompat? = null

    /** Installed by MainActivity; invoked on the port handler. */
    var crashHandler: (() -> Unit)? = null

    /** Installed by MainActivity for Spike 2 host events (battery exemption). */
    var hostEventHandler: ((Int, Int) -> Unit)? = null

    /** Installed by MainActivity for daemon host requests (install, open_url). */
    var hostRequestHandler: ((String, String) -> Unit)? = null

    private var frames = 0L
    private var rejected = 0L
    private var dropped = 0L
    private var totalMicros = 0L
    private var maxMicros = 0L
    private var lastLogMs = SystemClock.elapsedRealtime()

    fun supported(): Boolean = REQUIRED_FEATURES.all { WebViewFeature.isFeatureSupported(it) }

    /** Whether the React Native JS port is currently attached and usable. */
    fun isConnected(): Boolean = port != null

    fun connect(webView: WebView): Boolean {
        if (!supported()) {
            Log.e(TAG, "array-buffer WebMessagePort is not supported")
            return false
        }
        val ports = WebViewCompat.createWebMessageChannel(webView)
        val daemonPort = ports[0]
        daemonPort.setWebMessageCallback(
            bgHandler,
            object : WebMessagePortCompat.WebMessageCallbackCompat() {
                override fun onMessage(port: WebMessagePortCompat, message: WebMessageCompat?) {
                    if (message?.type == WebMessageCompat.TYPE_ARRAY_BUFFER) {
                        message.arrayBuffer?.let { MesaNative.nativeOnMessage(it) }
                    } else {
                        rejected += 1
                    }
                }
            },
        )
        retirePort(port)
        port = daemonPort
        WebViewCompat.postWebMessage(
            webView,
            WebMessageCompat("mesa-port", arrayOf(ports[1])),
            Uri.parse("https://appassets.androidplatform.net"),
        )
        return true
    }

    override fun onFrame(frame: ByteArray) {
        bgHandler.post {
            val active = port
            if (active == null) {
                dropped += 1
                return@post
            }
            val start = System.nanoTime()
            try {
                active.postMessage(WebMessageCompat(frame))
                val micros = (System.nanoTime() - start) / 1000
                frames += 1
                totalMicros += micros
                maxMicros = maxOf(maxMicros, micros)
            } catch (err: Exception) {
                // chrome://crash can kill the renderer between the null check
                // and postMessage; a dead port must not take down this thread.
                dropped += 1
                if (port === active) port = null
                Log.w(TAG, "postMessage failed: ${err.message}")
            }
            maybeLog()
        }
    }

    override fun onCrashRequested() {
        bgHandler.post { crashHandler?.invoke() }
    }

    override fun onHostEvent(kind: Int, value: Int) {
        hostEventHandler?.invoke(kind, value)
    }

    override fun onHostRequest(kind: String, payload: String) {
        hostRequestHandler?.invoke(kind, payload)
    }

    fun disconnect() {
        val previous = port
        port = null
        retirePort(previous)
    }

    fun quit() {
        disconnect()
        thread.quitSafely()
    }

    /** Close on the port handler so a dead renderer cannot race the UI thread. */
    private fun retirePort(previous: WebMessagePortCompat?) {
        if (previous == null) return
        bgHandler.post {
            try {
                previous.close()
            } catch (ignored: Exception) {
                // Already closed by the renderer teardown.
            }
        }
    }

    private fun maybeLog() {
        val now = SystemClock.elapsedRealtime()
        if (now - lastLogMs < LOG_INTERVAL_MS) return
        val average = if (frames == 0L) 0L else totalMicros / frames
        Log.i(
            TAG,
            "postMessage frames=$frames dropped=$dropped rejected=$rejected avgUs=$average maxUs=$maxMicros",
        )
        frames = 0
        dropped = 0
        rejected = 0
        totalMicros = 0
        maxMicros = 0
        lastLogMs = now
    }

    companion object {
        private const val TAG = "MesaSpike"
        private const val LOG_INTERVAL_MS = 2000L
        private val REQUIRED_FEATURES = listOf(
            WebViewFeature.CREATE_WEB_MESSAGE_CHANNEL,
            WebViewFeature.POST_WEB_MESSAGE,
            WebViewFeature.WEB_MESSAGE_PORT_SET_MESSAGE_CALLBACK,
            WebViewFeature.WEB_MESSAGE_PORT_POST_MESSAGE,
            WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER,
        )
    }
}
