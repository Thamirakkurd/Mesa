package com.thamir.mesa

import android.content.Context
import android.graphics.Rect
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import java.util.Locale

/**
 * The floating assistant over other apps: a round button that becomes a pill while it
 * hears, works, answers or asks, and a panel of almost half a screen when it is opened.
 *
 * It only shows. The engine tells what is heard and done, every touch goes back to it, and
 * it alone decides, also about what needs a yes and when that expires.
 */
internal class AssistantDockOverlay private constructor(private val ctx: Context) : DockWindow.Host {
    private val main = Handler(Looper.getMainLooper())
    private val window by lazy { DockWindow(ctx, this) }

    // What the engine told. Everything here lives on the main thread.
    private var running = false
    private var label = ""
    private var mode = ""
    private var mic = false
    private var ownVoice = false
    private var planner = true
    private var hearing = ""
    private var heard = ""
    private var answer = ""
    private var wrong = false
    private var lastError = ""
    private var began = 0L
    private var ended = 0L
    private val steps = ArrayList<DockStep>()
    private var card: Card? = null
    private var told: Told? = null
    private var usedAt = 0L

    private var sheetOpen = false

    @Volatile private var mesaInFront = false
    private var shown: Shown? = null

    /** A step that needs the user's yes. */
    private class Card(val id: String, val words: String, val reason: String, val until: Long) {
        val since = SystemClock.uptimeMillis()
    }

    /** A result or an answer. It stays for as long as it takes to read. */
    private class Told(val kind: Pill, val words: String, val note: String, var until: Long)

    private data class Shown(val kind: Pill, val words: String, val note: String)

    init {
        MesaLook.start(ctx)
        MesaLook.listen {
            window.lift = if (mesaInFront) MesaLook.pageBar else 0f
            if (window.showing) window.look()
        }
    }

    fun isMesaInFront(): Boolean = mesaInFront

    /** Show the assistant. It can be called again at any time. */
    fun show() {
        main.post {
            window.lift = if (mesaInFront) MesaLook.pageBar else 0f
            if (window.showing) return@post
            shown = null
            render(now = true)
            if (!window.show()) return@post
            stepAside()
            PilotOverlay.suppressForDock(ctx, true)
        }
    }

    fun hide() {
        main.post {
            main.removeCallbacksAndMessages(LATER)
            hearing = ""
            told = null
            card = null
            mic = false
            if (!window.showing) return@post
            window.hide()
            PilotOverlay.suppressForDock(ctx, false)
        }
    }

    /** The assistant's page in Mesa has the same buttons, and this would lie on top of them. */
    fun setSheetOpen(open: Boolean) {
        main.post {
            sheetOpen = open
            stepAside()
        }
    }

    /** Whether Mesa itself is on the screen, rather than another app. */
    fun setMesaInFront(inFront: Boolean) {
        mesaInFront = inFront
        main.post {
            window.lift = if (inFront) MesaLook.pageBar else 0f
            window.refit()
            stepAside()
        }
    }

    private fun stepAside() = window.setVisible(!(sheetOpen && mesaInFront))

    /** Mesa is about to press the point "x<tab>y". */
    fun moveAside(point: String) {
        val (x, y) = point.split('\t').mapNotNull(String::toIntOrNull).takeIf { it.size == 2 } ?: return
        main.post { window.makeWay(x, y) }
    }

    /** The upper edge of the keyboard on the screen, or 0 while there is none. */
    fun setKeyboard(edge: Int) {
        main.post {
            window.keyboardAt(edge)
        }
    }

    /** The engine's `assistant_status`. */
    fun updateStatus(status: Status) {
        main.post {
            val wasBusy = busy()
            running = status.running
            label = status.label
            mode = status.mode
            mic = status.mic
            ownVoice = status.ownVoice
            planner = status.planner
            if (busy() && !wasBusy) begin()
            if (!busy() && wasBusy) {
                finishStep()
                ended = SystemClock.uptimeMillis()
            }
            if (status.error.isNotEmpty() && status.error != lastError && status.error != answer) {
                tell(Pill.TELL, status.error, bad = true)
            }
            lastError = status.error
            if (running) {
                show()
                render()
            } else {
                hide()
            }
        }
    }

    /** Something new is being done. The parts of one sentence follow each other at once. */
    private fun begin() {
        told = null
        val now = SystemClock.uptimeMillis()
        if (now - ended < SAME_TASK_MS && steps.isNotEmpty()) return
        steps.clear()
        began = now
    }

    /** One `assistant_status` message. */
    class Status(
        val label: String,
        val mode: String,
        val running: Boolean,
        val mic: Boolean,
        val ownVoice: Boolean = false,
        val planner: Boolean = true,
        val error: String = "",
    )

    /** One line "role<tab>last<tab>text": what was heard, said or is being done. */
    fun say(line: String) {
        val parts = line.split('\t', limit = 3)
        if (parts.size < 3) return
        val (role, end, text) = parts
        val last = end == "1"
        main.post {
            when (role) {
                "user" -> {
                    hearing = if (last) "" else text
                    if (last) {
                        heard = text
                        answer = ""
                        told = null
                    }
                }
                "step" -> step(text)
                "assistant" -> {
                    finishStep()
                    val short = steps.isNotEmpty() && text.length <= SHORT
                    tell(if (short) Pill.DONE else Pill.TELL, text, forGood = !last)
                }
                "system" -> if (last && text != "Approved") tell(Pill.DONE, text)
            }
            render()
        }
    }

    private fun step(words: String) {
        finishStep()
        told = null
        // A page that is scrolled ten times is one step for the user.
        if (steps.lastOrNull()?.words == words) steps.removeAt(steps.lastIndex)
        steps.add(DockStep(words, SystemClock.uptimeMillis()))
    }

    private fun finishStep() {
        val step = steps.lastOrNull() ?: return
        if (step.took < 0) step.took = SystemClock.uptimeMillis() - step.began
    }

    private fun tell(kind: Pill, words: String, bad: Boolean = false, forGood: Boolean = false) {
        if (words.isBlank()) return
        val now = SystemClock.uptimeMillis()
        answer = words
        wrong = bad || words.startsWith("Voice error")
        val note = if (kind != Pill.DONE || steps.isEmpty()) {
            ""
        } else {
            val count = if (steps.size == 1) "1 step" else "${steps.size} steps"
            "%s, %.1f s".format(Locale.ROOT, count, (now - began) / 1000f)
        }
        val time = if (kind == Pill.DONE) 2000L + 45L * words.length else 3500L + 60L * words.length
        told = Told(kind, words, note, if (forGood) Long.MAX_VALUE else now + time.coerceAtMost(LONGEST))
        later(time.coerceAtMost(LONGEST) + 20L)
    }

    /** Show (or clear) a step that needs a yes: id, seconds, step and reason. */
    fun applyConfirm(payload: String) {
        val fields = payload.split('\t')
        val seconds = (fields.getOrNull(1)?.toIntOrNull() ?: 60).coerceAtLeast(1)
        main.post {
            card = if (payload.isBlank()) {
                null
            } else {
                Card(
                    id = fields[0],
                    words = fields.getOrElse(2) { "" },
                    reason = fields.getOrElse(3) { "" },
                    until = SystemClock.uptimeMillis() + seconds * 1000L,
                )
            }
            if (card != null) {
                show()
                if (window.open) window.closePanel()
                // It says so when the time is almost over, and the engine ends it.
                for (left in WARNINGS) later((seconds - left) * 1000L)
                later(seconds * 1000L + 20L)
            }
            render()
        }
    }

    fun setMic(on: Boolean) {
        main.post {
            if (mic == on) return@post
            mic = on
            render()
        }
    }

    /** How loud the voice is, from 0 to 1. */
    fun setAudioLevel(level: Float) {
        if (level < 0.02f) return
        main.post {
            if (!mic || !window.showing) return@post
            (if (window.open) window.panel.shape else window.pill.shape).hear(level)
        }
    }

    private fun busy() = label == "Thinking" || label == "Transcribing" || label == "Paused"

    private fun later(delay: Long) {
        main.postDelayed({ render() }, LATER, delay.coerceAtLeast(0L))
    }

    /** What matters most right now. */
    private fun most(): Shown {
        val now = SystemClock.uptimeMillis()
        if ((told?.until ?: 0L) <= now && !window.open) told = null
        if ((card?.until ?: Long.MAX_VALUE) <= now) card = null
        card?.let { ask ->
            val left = ((ask.until - now + 500L) / 1000L).toInt()
            val warning = if (left <= WARNINGS[0]) "$left seconds left" else ""
            return Shown(Pill.ASK, ask.words + "?", warning.ifEmpty { ask.reason })
        }
        if (hearing.isNotBlank()) return Shown(Pill.HEAR, hearing.trim(), "")
        told?.let { return Shown(it.kind, it.words, it.note) }
        if (label == "Paused") return Shown(Pill.WORK, "Paused", "Say “continue”")
        if (busy()) {
            val step = steps.lastOrNull() ?: return Shown(Pill.WORK, "Thinking", heard)
            val note = if (steps.size > 1) "Step ${steps.size}" else heard
            return Shown(Pill.WORK, step.words, note)
        }
        return Shown(Pill.REST, "", "")
    }

    /** Bring the glass up to date. Going back to the button waits a moment: more may follow. */
    private fun render(now: Boolean = false) {
        main.removeCallbacksAndMessages(REST)
        val next = most()
        if (window.open) showPanel()
        if (next == shown) return
        if (!now && next.kind == Pill.REST && shown != null) {
            main.postDelayed({ draw(most()) }, REST, REST_MS)
            return
        }
        draw(next)
    }

    private fun draw(next: Shown) {
        if (next == shown) return
        shown = next
        window.pill.show(next.kind, next.words, next.note, describe())
        window.pill.shape.working = busy() && label != "Paused"
        if (!window.open) window.refit()
    }

    private fun showPanel() {
        val busy = busy()
        val paused = label == "Paused"
        val (quiet, strong) = when {
            card != null -> "No" to "Yes"
            paused -> "Stop" to "Continue"
            busy -> (if (planner) "Pause" else null) to "Stop"
            else -> "Turn off" to if (mic) "Mute" else "Talk"
        }
        val ask = card
        window.panel.show(
            PanelState(
                title = title(),
                note = if (ownVoice) "Only your voice" else manner(),
                heard = hearing.trim().ifEmpty { heard },
                answer = ask?.let { "${it.words}? ${it.reason}" } ?: answer,
                wrong = wrong && ask == null,
                steps = steps,
                working = busy && !paused && ask == null,
                quiet = quiet,
                strong = strong,
                asks = ask != null,
            ),
        )
        window.refit()
    }

    private fun title(): String = when {
        card != null -> "Waiting for your yes"
        hearing.isNotBlank() -> "Listening"
        label == "Thinking" && steps.isNotEmpty() -> "Working"
        label == "Transcribing" -> "Thinking"
        label == "Error" -> "Something went wrong"
        label == "Ready" && mic -> "Listening"
        else -> label
    }

    /** What the chosen mode means. */
    private fun manner(): String = when (mode) {
        "Act" -> "Does it for you"
        "Guide" -> "Shows you where"
        "Dry" -> "Only says what it would do"
        else -> mode
    }

    private fun describe(): String {
        val ears = if (mic) "The microphone is on" else "The microphone is off"
        return "Mesa Assistant. ${title()}. $ears. Tap to open, hold to turn off."
    }

    // ---- what the user does ----

    override fun openPanel(listen: Boolean) {
        if (listen && !mic && !busy() && card == null) action("assistant_toggle_mic")
        window.panel.look(MesaLook.palette(ctx))
        window.openPanel()
        render()
    }

    override fun makeSmall() {
        window.closePanel()
        shown = null
        render(now = true)
    }

    /** Whoever writes does not want to be overheard. */
    override fun startTyping() {
        if (mic && !busy()) toggleVoice()
        window.startTyping()
    }

    /** The app is needed now, for the task and to watch it. */
    override fun send(words: String) {
        val text = words.trim()
        if (text.isEmpty()) return
        window.panel.field.text.clear()
        makeSmall()
        MesaNative.nativeAssistantText(text)
    }

    override fun toggleVoice() = action("assistant_toggle_mic")

    override fun stopTask() = action("assistant_cancel_task")

    override fun turnOff() = action("assistant_stop")

    override fun press(word: String) {
        when (word) {
            "Yes" -> answer(true)
            "No" -> answer(false)
            "Stop" -> stopTask()
            "Pause" -> action("assistant_pause")
            "Continue" -> {
                action("assistant_continue")
                makeSmall()
            }
            "Turn off" -> turnOff()
            "Mute", "Talk" -> toggleVoice()
        }
    }

    override fun answer(yes: Boolean) {
        val ask = card ?: return
        // A card that has just appeared under a finger was not read yet.
        if (yes && SystemClock.uptimeMillis() - ask.since < READ_MS) return
        MesaNative.nativeAssistantConfirm(ask.id, yes)
        card = null
        render()
    }

    override fun touched() {
        val now = SystemClock.uptimeMillis()
        told?.let {
            if (it.until < now + HOLD_MS) {
                it.until = now + HOLD_MS
                later(HOLD_MS + 20L)
            }
        }
        inUse(now)
    }

    override fun typed() = inUse(SystemClock.uptimeMillis())

    /** Mesa's own finger waits while the user's is on the open panel. */
    private fun inUse(now: Long) {
        if (!window.open || now < usedAt + USED_MS) return
        usedAt = now
        action("dock_open")
    }

    /** While it is open, Mesa keeps its hands off what lies under it. */
    override fun opened(open: Boolean) = action(if (open) "dock_open" else "dock_closed")

    override fun covers(place: Rect?) {
        val sides = place?.let { "${it.left}\t${it.top}\t${it.right}\t${it.bottom}" }.orEmpty()
        action("dock_bounds\t$sides")
    }

    private fun action(name: String) {
        MesaNative.nativePilotAction(name)
    }

    companion object {
        /** Marks of delayed work on the main thread, to take it back. */
        private val LATER = Any()
        private val REST = Any()

        /** A result this short is a line and no text to read. */
        private const val SHORT = 60
        private const val REST_MS = 280L
        private const val SAME_TASK_MS = 1200L
        private const val READ_MS = 450L
        private const val HOLD_MS = 4000L
        private const val USED_MS = 1000L
        private const val LONGEST = 20_000L
        private val WARNINGS = intArrayOf(10, 5)

        @Volatile private var instance: AssistantDockOverlay? = null

        @Synchronized
        fun get(ctx: Context): AssistantDockOverlay {
            return instance ?: AssistantDockOverlay(ctx.applicationContext).also { instance = it }
        }
    }
}
