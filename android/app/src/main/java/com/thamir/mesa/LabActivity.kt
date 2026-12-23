package com.thamir.mesa

import android.app.Activity
import android.content.Intent
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.Gravity
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView

/** Plays every state of the floating assistant over a page that looks like a video app. */
class LabActivity : Activity() {
    private val main = Handler(Looper.getMainLooper())
    private var dark = true

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        dark = intent.getStringExtra("theme") != "light"
        MesaLook.start(this)
        val hue = if (dark) "345" else "165"
        MesaLook.Bridge(this).set("$hue 1 ${if (dark) "dark" else "light"} plum 1 0 0 0")
        val list = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val colours = listOf("#D9663C", "#2F6C8F", "#5B7A3A", "#6A4C93", "#1F7A8C", "#A23B72")
        list.setPadding(0, 120, 0, 200)
        colours.forEachIndexed { i, c ->
            val art = TextView(this)
            art.background = GradientDrawable(GradientDrawable.Orientation.TL_BR, intArrayOf(Color.parseColor(c), Color.parseColor(colours[(i + 2) % 6])))
            list.addView(art, ViewGroup.LayoutParams.MATCH_PARENT, 560)
            val name = TextView(this)
            name.text = "Oud by the river, ${i + 2} hours\n890K views, ${i + 1} years ago"
            name.textSize = 16f
            name.setTextColor(if (dark) Color.WHITE else Color.BLACK)
            name.setPadding(48, 30, 48, 50)
            list.addView(name)
        }
        val page = ScrollView(this)
        page.setBackgroundColor(if (dark) Color.parseColor("#141214") else Color.WHITE)
        page.addView(list)
        setContentView(page)
        list.gravity = Gravity.TOP
        val wm = getSystemService(WINDOW_SERVICE) as android.view.WindowManager
        Log.i("DOCK", "blur ${wm.isCrossWindowBlurEnabled}")
    }

    override fun onNewIntent(next: Intent) {
        super.onNewIntent(next)
        if (next.getStringExtra("play") == "touch") {
            val dock = AssistantDockOverlay.get(this)
            dock.updateStatus(AssistantDockOverlay.Status("Listening", "Act", true, false, ownVoice = false, planner = true))
            return
        }
        LabPace.by = if (next.getStringExtra("play") == "moves") 6000f else 1000f
        if (next.getBooleanExtra("go", false)) if (next.getStringExtra("play") == "moves") moves() else play()
    }

    private fun moves() {
        val dock = AssistantDockOverlay.get(this)
        fun status(label: String) = dock.updateStatus(AssistantDockOverlay.Status(label, "Act", true, true, ownVoice = true, planner = true))
        var t = 200L
        fun at(gap: Long, what: () -> Unit) { t += gap; main.postDelayed(what, t) }
        at(0) { status("Listening") }
        at(4500) { dock.say("user\t0\tOpen YouTube and search for relaxing oud music") }
        at(4500) { dock.say("user\t0\t"); dock.say("user\t1\tOpen YouTube"); status("Thinking"); dock.say("step\t0\tOpen YouTube") }
        at(2000) { dock.openPanel(listen = false) }
        at(5000) { dock.say("step\t0\tSearch for relaxing oud music") }
        at(4500) { dock.makeSmall() }
        at(5000) { dock.say("assistant\t1\tHere you go"); status("Listening") }
        at(9000) { dock.hide() }
    }

    private fun play() {
        val dock = AssistantDockOverlay.get(this)
        fun status(label: String, mic: Boolean = true, error: String = "") =
            dock.updateStatus(AssistantDockOverlay.Status(label, "Act", true, mic, ownVoice = true, planner = true, error = error))
        var t = 200L
        fun at(gap: Long, what: () -> Unit) { t += gap; main.postDelayed(what, t) }
        fun mark(name: String) = at(0) { Log.i("DOCK", "MARK $name ${t}") }
        fun speak(text: String) {
            val words = text.split(' ')
            for (i in 1..words.size) {
                at(170) { dock.say("user\t0\t" + words.take(i).joinToString(" ")) }
                for (k in 0..3) at(12) { dock.setAudioLevel(0.35f + 0.6f * ((i * 7 + k * 5) % 10) / 10f) }
            }
            at(250) { dock.say("user\t0\t"); dock.say("user\t1\t$text"); status("Thinking") }
        }
        at(0) { status("Listening") }
        at(1600) {}
        speak("Open YouTube and search for relaxing oud music")
        at(500) { dock.say("step\t0\tOpen YouTube") }
        at(900) { dock.say("step\t0\tSearch for relaxing oud music") }
        at(1100) { dock.say("assistant\t1\tHere you go"); status("Listening") }
        at(4200) {}
        speak("How tall is Mount Everest?")
        at(900) { dock.say("assistant\t1\tIt is 8,849 metres tall. People first reached the top in 1953."); status("Listening") }
        at(4000) { dock.say("user\t0\tWrite"); }
        at(300) { dock.say("user\t0\tWrite to Sara that I am on my way") }
        at(400) { dock.say("user\t0\t"); dock.say("user\t1\tWrite to Sara that I am on my way"); status("Thinking"); dock.say("step\t0\tOpen Messages") }
        at(800) { dock.say("step\t0\tWrite “I am on my way”") }
        at(900) { status("Confirming"); dock.applyConfirm("c1\t60\tPress Send\tThis sends a message to Sara.") }
        at(2600) { dock.answer(true); dock.applyConfirm(""); status("Thinking"); dock.say("step\t0\tPress Send") }
        at(900) { dock.openPanel(listen = false) }
        at(2200) { dock.say("assistant\t1\tSent to Sara."); status("Listening") }
        at(1800) { dock.say("user\t0\tWhat is") }
        at(300) { dock.say("user\t0\tWhat is on my calendar") }
        at(400) { dock.say("user\t0\t"); dock.say("user\t1\tWhat is on my calendar today?"); status("Thinking") }
        at(700) { dock.say("step\t0\tOpen Calendar") }
        at(900) { dock.say("assistant\t1\tTwo things: a site visit at ten, and dinner with your brother at seven."); status("Listening") }
        at(2500) { dock.makeSmall() }
        at(5000) { status("Thinking"); dock.say("step\t0\tScroll down") }
        at(900) { dock.moveAside("900\t2100") }
        at(2500) { dock.setKeyboard("1500") }
        at(2500) { dock.setKeyboard("0"); status("Listening") }
        at(1500) { status("Ready", mic = false, error = "The model stopped. Try again.") }
        at(3000) { dock.hide() }
    }
}
