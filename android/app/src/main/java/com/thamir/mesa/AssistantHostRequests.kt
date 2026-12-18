package com.thamir.mesa

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import org.json.JSONObject

/**
 * Host requests for the assistant. [MesaService.onHostRequest] hands every
 * `assistant_*` kind here before it looks at the renderer, so they work when no
 * Activity or WebView exists. Each request is plain text from Rust. Android's
 * answers go back as events keyed to the invocation.
 */
object AssistantHostRequests {
    private const val TAG = "MesaAssistant"
    private val main: Handler get() = Handler(Looper.getMainLooper())

    /** The visible command surface, set and cleared on the main thread. */
    @Volatile
    var surface: AssistantCommandActivity? = null

    fun handles(kind: String): Boolean = kind.startsWith("assistant_")

    fun handle(context: Context, kind: String, payload: String) {
        val app = context.applicationContext
        when (kind) {
            // The launcher query runs off the UI thread and answers the ask it was
            // made for. A surface that is no longer live gets no answer.
            "assistant_inventory" -> {
                val (invocation, query) = twoParts(payload) ?: return
                val number = query.toLongOrNull() ?: return
                val host = app.assistantHost()
                host.executor.execute {
                    if (surface?.invocation != invocation) return@execute
                    host.native.event("inventory", invocation, AssistantLauncher.inventoryJson(app, number))
                }
            }
            // Payload: invocation, request id, package, class. The surface sends it
            // on the main thread and only for itself.
            "assistant_launch" -> {
                val parts = payload.split('\t')
                if (parts.size != 4) return
                main.post { surface?.launch(parts[0], parts[1], parts[2], parts[3]) }
            }
            "assistant_ui" -> {
                val json = try {
                    JSONObject(payload)
                } catch (_: org.json.JSONException) {
                    return
                }
                main.post {
                    surface?.render(json)
                    FloatingMic.render(app, json)
                }
            }
            "assistant_env" -> AssistantEnv.report(app)
            "assistant_try" -> main.post { open(app, startMic = false) }
            "assistant_floating" -> FloatingMic.setEnabled(app, payload == "1")
            "assistant_fix" -> main.post { fix(app, payload) }
            else -> Log.i(TAG, "unhandled assistant request")
        }
    }

    private fun twoParts(payload: String): Pair<String, String>? {
        val parts = payload.split('\t')
        return if (parts.size == 2) parts[0] to parts[1] else null
    }

    /** Open the compact command surface, as the floating mic and Try assistant do. */
    fun open(context: Context, startMic: Boolean) {
        try {
            context.startActivity(AssistantCommandActivity.intent(context, startMic))
        } catch (err: Exception) {
            Log.w(TAG, "cannot open the command surface: ${err.javaClass.simpleName}")
        }
    }

    /** Open the Android screen that fixes one thing. It never changes a setting itself. */
    private fun fix(context: Context, what: String) {
        val intent = when (what) {
            "overlay" -> Intent(
                Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
                Uri.parse("package:${context.packageName}"),
            )
            "mic" -> Intent(
                Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                Uri.parse("package:${context.packageName}"),
            )
            "role" -> Intent(Settings.ACTION_VOICE_INPUT_SETTINGS)
            else -> return
        }.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            context.startActivity(intent)
        } catch (err: Exception) {
            Log.w(TAG, "cannot open settings: ${err.javaClass.simpleName}")
        }
    }
}
