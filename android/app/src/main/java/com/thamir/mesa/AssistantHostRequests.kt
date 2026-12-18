package com.thamir.mesa

import android.app.KeyguardManager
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
    private val main = Handler(Looper.getMainLooper())

    /** Launch request ids already answered with no surface, main thread only. */
    private val spent = HashSet<String>()

    /** The visible command surface, set and cleared on the main thread. */
    @Volatile
    var surface: AssistantCommandActivity? = null

    fun handles(kind: String): Boolean = kind.startsWith("assistant_")

    fun handle(context: Context, kind: String, payload: String) {
        val app = context.applicationContext
        when (kind) {
            // The launcher query runs off the UI thread and answers the ask it was
            // made for. The session can outlive its surface, so the answer does not
            // need one: Rust matches it by number and drops anything it is not
            // waiting for.
            "assistant_inventory" -> {
                val (invocation, query) = twoParts(payload) ?: return
                val number = query.toLongOrNull() ?: return
                val host = app.assistantHost()
                host.executor.execute {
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
            // The model's own `open`. The session carries on after its surface
            // closed, so this needs none: the same checks run here (unlocked phone,
            // one answer per request id) and Rust verifies what is in front.
            "assistant_agent_launch" -> {
                val parts = payload.split('\t')
                if (parts.size != 4) return
                main.post { launchWithoutSurface(app, parts[0], parts[1], parts[2], parts[3]) }
            }
            // The session has work running (1) or none (0): the visible indicator
            // and its Stop follow, whether or not a surface is open.
            "assistant_active" -> main.post { FloatingMic.setActive(app, payload == "1") }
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

    /** One launcher intent for one request id, sent once, never on a locked phone. */
    private fun launchWithoutSurface(
        app: Context,
        invocation: String,
        request: String,
        pkg: String,
        cls: String,
    ) {
        if (!spent.add(request)) return
        if (spent.size > 512) spent.clear()
        val locked = app.getSystemService(KeyguardManager::class.java)?.isKeyguardLocked == true
        val result = if (locked) "locked" else AssistantLauncher.send(app, pkg, cls)
        app.assistantHost().native.event("launch_result", invocation, "$request\t$result")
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
