package com.thamir.mesa

import android.net.Uri
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.webkit.WebView
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebMessagePortCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature

/** Owns the binary WebMessagePort. */
class PortBridge : FrameSink {
    private val thread = HandlerThread("mesa-port").also { it.start() }
    private val bgHandler = Handler(thread.looper)

    @Volatile
    private var port: WebMessagePortCompat? = null

    /** Installed by MainActivity for daemon host requests (install, open_url). */
    var hostRequestHandler: ((String, String) -> Unit)? = null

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
            val active = port ?: return@post
            try {
                active.postMessage(WebMessageCompat(frame))
            } catch (err: Exception) {
                // The renderer can go between the look at the port and
                // postMessage; a dead port must not take down this thread.
                if (port === active) port = null
                Log.w(TAG, "postMessage failed: ${err.message}")
            }
        }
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

    companion object {
        private const val TAG = "MesaSpike"
        private val REQUIRED_FEATURES = listOf(
            WebViewFeature.CREATE_WEB_MESSAGE_CHANNEL,
            WebViewFeature.POST_WEB_MESSAGE,
            WebViewFeature.WEB_MESSAGE_PORT_SET_MESSAGE_CALLBACK,
            WebViewFeature.WEB_MESSAGE_PORT_POST_MESSAGE,
            WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER,
        )
    }
}
