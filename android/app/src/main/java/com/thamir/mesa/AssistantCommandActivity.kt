package com.thamir.mesa

import android.Manifest
import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Bundle
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import org.json.JSONObject
import java.util.UUID

/**
 * The compact command surface. It is visible, not exported and in its own task
 * (separate affinity, excluded from Recents), so the person sees exactly what
 * runs. It holds no decision: a typed command, a mic press, a choice, an Open
 * press and Stop go to Rust as events keyed to this surface's invocation id, and
 * Rust's answers arrive as [render] and [launch]. It works with no WebView.
 *
 * The surface is not the session. When a model session is working, closing or
 * dismissing the surface (it steps aside so the app underneath is in front, and
 * it finishes when it is no longer visible) tells Rust only that the surface
 * closed. The session, its goal and its memory live in Rust, so a follow-up is
 * answered by whichever surface opens next. Stop on this surface stops the session.
 *
 * [launch] is the only place the launcher intent is sent. It runs on the main
 * thread, only for this invocation, only while this surface is resumed and the
 * phone is unlocked, and only once per request id.
 */
class AssistantCommandActivity : ComponentActivity() {
    /** The id of the live invocation. Rust drops any event for another id. */
    var invocation: String = ""
        private set

    private lateinit var host: AssistantHost
    private lateinit var status: TextView
    private lateinit var input: EditText
    private lateinit var meter: ProgressBar
    private lateinit var choices: LinearLayout
    private lateinit var offer: Button
    private val seenRequests = HashSet<String>()
    private var awaitingPermission = false
    private var screenOff: BroadcastReceiver? = null

    private val micPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            awaitingPermission = false
            send(if (granted) "mic_tap" else "mic_denied", "")
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        host = assistantHost()
        // Small and undimmed: the app underneath stays in view, and no keyboard
        // opens until the person asks to type.
        window.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND)
        window.setSoftInputMode(
            WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN or
                WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE,
        )
        buildUi()
        AssistantHostRequests.surface = this
        beginInvocation(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        beginInvocation(intent)
    }

    override fun onStart() {
        super.onStart()
        registerScreenOff()
        AssistantEnv.report(applicationContext)
    }

    override fun onStop() {
        unregisterScreenOff()
        // A surface the person cannot see is finished: nothing it started keeps
        // running. The permission prompt covers it without ending it.
        if (!awaitingPermission && !isChangingConfigurations && !isFinishing) finish()
        super.onStop()
    }

    override fun onDestroy() {
        if (invocation.isNotEmpty()) send("closed", "")
        if (AssistantHostRequests.surface === this) AssistantHostRequests.surface = null
        super.onDestroy()
    }

    /** A new surface, or the same one shown again, is a new invocation. */
    private fun beginInvocation(from: Intent?) {
        if (invocation.isNotEmpty()) send("closed", "")
        invocation = "assist-" + UUID.randomUUID().toString()
        seenRequests.clear()
        reset()
        send("open", "")
        ContextCompat.startForegroundService(this, Intent(this, MesaService::class.java))
        if (from?.getBooleanExtra(EXTRA_START_MIC, false) == true) micPressed()
    }

    private fun send(kind: String, payload: String) {
        host.native.event(kind, invocation, payload)
    }

    /** Typing is on demand: focus the field and show the keyboard. */
    private fun typePressed() {
        input.requestFocus()
        getSystemService(InputMethodManager::class.java)
            ?.showSoftInput(input, InputMethodManager.SHOW_IMPLICIT)
    }

    private fun submit() {
        val text = input.text.toString().trim()
        if (text.isEmpty()) return
        send("submit", text)
    }

    /** The mic press asks for the permission here, then tells Rust to listen. */
    private fun micPressed() {
        val held = ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED
        if (held) {
            send("mic_tap", "")
        } else {
            awaitingPermission = true
            micPermission.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    /** Draw one state from Rust. Only plain text, and only for this invocation. */
    fun render(state: JSONObject) {
        if (state.optString("invocation") != invocation) return
        val phase = state.optString("phase")
        val text = state.optString("text")
        if (text.isNotEmpty() || phase == "ready") status.text = text.ifEmpty { PROMPT }
        meter.progress = state.optInt("level", 0)
        choices.removeAllViews()
        choices.visibility = View.GONE
        offer.visibility = View.GONE
        if (phase == "choose") {
            val names = state.optJSONArray("choices")
            for (index in 0 until (names?.length() ?: 0)) {
                choices.addView(
                    action(names?.optString(index).orEmpty()) { send("choose", index.toString()) },
                )
            }
            choices.visibility = View.VISIBLE
        }
        if (phase == "blocked") {
            offer.text = state.optString("open_label", "Open")
            offer.visibility = View.VISIBLE
        }
        if (phase == "listening" || phase == "speaking") meter.visibility = View.VISIBLE
        if (state.optBoolean("dismiss")) finish()
    }

    /**
     * Send the launcher intent for one request, once. Anything but the live
     * invocation, a resumed surface, an unlocked phone and a new request id sends
     * nothing. Rust is told what happened, and never told "opened".
     */
    fun launch(forInvocation: String, request: String, pkg: String, cls: String) {
        if (forInvocation != invocation) return
        // A request id answers once. A repeat is dropped without a second start.
        if (!seenRequests.add(request)) return
        val locked = getSystemService(KeyguardManager::class.java)?.isKeyguardLocked == true
        val result = when {
            locked -> "locked"
            !lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED) -> "blocked"
            else -> AssistantLauncher.send(this, pkg, cls)
        }
        send("launch_result", "$request\t$result")
    }

    private fun registerScreenOff() {
        if (screenOff != null) return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                if (intent?.action == Intent.ACTION_SCREEN_OFF) {
                    send("locked", "")
                    finish()
                }
            }
        }
        ContextCompat.registerReceiver(
            this,
            receiver,
            IntentFilter(Intent.ACTION_SCREEN_OFF),
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        screenOff = receiver
    }

    private fun unregisterScreenOff() {
        screenOff?.let {
            try {
                unregisterReceiver(it)
            } catch (_: IllegalArgumentException) {
                // Already gone.
            }
        }
        screenOff = null
    }

    private fun reset() {
        status.text = PROMPT
        meter.progress = 0
        meter.visibility = View.GONE
        choices.removeAllViews()
        choices.visibility = View.GONE
        offer.visibility = View.GONE
        input.setText("")
    }

    private fun dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()

    private fun action(label: String, onTap: () -> Unit): Button =
        Button(this).apply {
            text = label
            minimumHeight = dp(48)
            setOnClickListener { onTap() }
        }

    private fun buildUi() {
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(16), dp(20), dp(12))
        }
        status = TextView(this).apply {
            textSize = 16f
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            text = PROMPT
        }
        meter = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 5
            visibility = View.GONE
        }
        input = EditText(this).apply {
            hint = "Ask, or say what to do"
            maxLines = 1
            inputType = android.text.InputType.TYPE_CLASS_TEXT
            imeOptions = EditorInfo.IME_ACTION_GO
            setOnEditorActionListener { _, actionId, _ ->
                if (actionId == EditorInfo.IME_ACTION_GO) {
                    submit()
                    true
                } else {
                    false
                }
            }
        }
        choices = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            visibility = View.GONE
        }
        offer = action("Open") { send("open_offer", "") }.apply { visibility = View.GONE }
        val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        row.addView(action("Mic") { micPressed() })
        row.addView(action("Type") { typePressed() })
        row.addView(action("Open") { submit() })
        row.addView(action("Stop") { send("stop", "") })
        // What it can do right now comes from Rust, from what is live. Revoke takes
        // every app out of the assistant's reach at once.
        val more = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        more.addView(action("What can you do?") { send("submit", "What can you do here?") })
        more.addView(action("Revoke") { send("revoke", "") })
        column.addView(status)
        column.addView(meter)
        column.addView(input)
        column.addView(choices)
        column.addView(offer)
        column.addView(row)
        column.addView(more)
        // The field does not take the first focus, so nothing opens the keyboard.
        column.isFocusableInTouchMode = true
        setContentView(column)
        column.requestFocus()
    }

    companion object {
        private const val PROMPT = "Ask me anything, or tell me what to do."
        private const val EXTRA_START_MIC = "com.thamir.mesa.assistant.START_MIC"

        /** The explicit intent for this surface. Only Mesa's own code builds it. */
        fun intent(context: Context, startMic: Boolean): Intent =
            Intent(context, AssistantCommandActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra(EXTRA_START_MIC, startMic)
    }
}
