package com.thamir.mesa

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.BitmapFactory
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.graphics.Rect
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Base64
import android.widget.Toast
import java.util.Locale

/**
 * The floating assistant over other apps: a round button that becomes a pill while it
 * hears, works, answers or asks, and a panel of almost half a screen when it is opened.
 *
 * It only shows. The engine tells what is heard and done, every touch goes back to it, and
 * it alone decides, also about what needs a yes and when that expires.
 */
internal class AssistantDockOverlay private constructor(private val ctx: Context) :
    DockWindow.Host,
    LensOverlay.Host,
    SecondWindow.Actions {
    private val main = Handler(Looper.getMainLooper())
    private val window by lazy { DockWindow(ctx, this) }
    private val lens by lazy { LensOverlay(ctx, this) }
    private val chips by lazy { DockChips(ctx, ::choose) }
    private val second by lazy { SecondWindow(ctx, this) }

    // What the engine told. Everything here lives on the main thread.
    private var running = false
    private var label = ""
    private var mode = ""
    private var mic = false
    private var ownVoice = false
    private var planner = true
    private var hearing = ""
    private val talk = ArrayList<Said>()
    private var lastError = ""
    private var began = 0L
    private var ended = 0L
    private val steps = ArrayList<DockStep>()
    private var card: Card? = null
    private var told: Told? = null
    private var usedAt = 0L

    /** Just opened: until then it says what can be done. */
    private var freshUntil = 0L

    /** The power button opened it, and it does not hear yet. */
    private var awaited = false

    /** The buttons beside the pill, and until when they are offered. */
    private var offered: List<DockChips.Chip> = emptyList()
    private var offeredUntil = 0L

    /** The translation on the page. */
    private var to = ""
    private var from = ""
    private var translatingNow = false
    private var lensProblem = ""

    /** The pill tells about the translation. It gets small once the user reads. */
    private var lensWide = false

    /** How many words are marked, or -1 while none can be marked. */
    private var marked = -1

    /** Mesa plays a game: how it goes. */
    private var game: PillWords? = null

    /** The game is not on the screen, and Mesa waits for it. */
    private var gameWaits = false

    /** The app that is open is a game. */
    private var isGame = false

    /** The answers are about words on the screen, and the panel stays open for more. */
    private var asking = false

    /** The user made the panel small, and it must not open again by itself. */
    private var dismissed = false

    private var sheetOpen = false

    @Volatile private var mesaInFront = false
    private var shown: Shown? = null

    /** A step that needs the user's yes. */
    private class Card(val id: String, val words: String, val reason: String, val until: Long) {
        val since = SystemClock.uptimeMillis()
    }

    /** A result or an answer. It stays for as long as it takes to read. */
    private class Told(val kind: Pill, val words: String, val note: String, var until: Long)

    private data class Shown(val kind: Pill, val text: PillWords)

    init {
        MesaLook.start(ctx)
        MesaLook.listen {
            window.lift = if (mesaInFront) MesaLook.pageBar else 0f
            if (window.showing) {
                window.look()
                lens.look()
                second.look()
            }
        }
    }

    fun isMesaInFront(): Boolean = mesaInFront

    /** Show the assistant. It can be called again at any time. */
    fun show() {
        main.post {
            window.lift = if (mesaInFront) MesaLook.pageBar else 0f
            if (window.showing) return@post
            stand()
        }
    }

    private fun stand(): Boolean {
        shown = null
        render(now = true)
        // Under the glass, so it has to be there first.
        lens.stand()
        if (!window.show()) return false
        stepAside()
        PilotOverlay.suppressForDock(ctx, true)
        return true
    }

    /** The user holds the power button. Be there at once, while the engine gets ready. */
    fun welcome() {
        main.post {
            window.lift = if (mesaInFront) MesaLook.pageBar else 0f
            awaited = !mic
            freshUntil = SystemClock.uptimeMillis() + if (awaited) START_MS else FRESH_MS
            if (label.isEmpty() || !running) label = "Starting"
            isGame = false
            offer(first())
            if (!window.showing && !stand()) return@post
            if (window.open) window.closePanel()
            render(now = true)
            later(FRESH_MS + 20L)
        }
    }

    private fun offer(next: List<DockChips.Chip>) {
        val time = if (awaited) START_MS else FRESH_MS
        offered = next
        offeredUntil = SystemClock.uptimeMillis() + time
        later(time + 20L)
    }

    /** What is offered when the assistant opens. */
    private fun first() = if (isGame) listOf(DockChips.PLAY) + DockChips.FIRST else DockChips.FIRST

    /** The engine's `assistant_app`: the app that is open. */
    fun openApp(name: String) {
        val found = try {
            ctx.packageManager.getApplicationInfo(name, 0).category == ApplicationInfo.CATEGORY_GAME
        } catch (_: PackageManager.NameNotFoundException) {
            false
        }
        main.post {
            if (isGame == found) return@post
            val before = first()
            isGame = found
            if (offered != before) return@post
            offered = first()
            render()
        }
    }

    /** The engine's `assistant_game`: "on" or "away" and a tab before the words, or nothing. */
    fun playing(line: String) {
        main.post {
            gameWaits = line.startsWith("away\t")
            game = if (line.isEmpty()) {
                null
            } else {
                PillWords(if (gameWaits) "Paused" else "Playing", line.substringAfter('\t'))
            }
            if (game != null) {
                freshUntil = 0L
                offered = emptyList()
                told = null
                hearing = ""
                if (shown?.kind != Pill.GAME && window.open) window.closePanel()
            }
            window.pill.keepScreenOn = game != null && !gameWaits
            render()
        }
    }

    /** The engine's `assistant_chips`: a choice, such as the languages. */
    fun choice(lines: String) {
        val next = DockChips.read(lines)
        main.post {
            if (window.open) window.closePanel()
            offer(next)
            render()
        }
    }

    override fun choose(chip: DockChips.Chip) {
        offered = emptyList()
        freshUntil = 0L
        if (window.open) makeSmall()
        action(chip.action)
        render()
    }

    // ---- the words on the page ----

    fun translation(payload: String) = main.post { if (running) lens.show(payload) }

    fun translationMoves() = main.post { lens.moving() }

    fun translationOver() = main.post { lens.hide() }

    fun markWords(payload: String) = main.post { if (running) lens.mark(payload) }

    override fun translating(to: String, from: String, busy: Boolean, problem: String) {
        if (this.to.isEmpty()) lensWide = true
        this.to = to
        this.from = from
        translatingNow = busy
        lensProblem = problem
        render()
    }

    override fun translationEnded() {
        to = ""
        from = ""
        translatingNow = false
        lensProblem = ""
        lensWide = false
        render()
    }

    override fun markingChanged(on: Boolean) {
        marked = if (on) 0 else -1
        if (on && window.open) window.closePanel()
        offered = emptyList()
        render()
    }

    override fun marked(text: String, done: Boolean) {
        marked = text.split(WORDS_APART).count { it.isNotEmpty() }
        if (done) action("lens\tmarked\t$text")
        render()
    }

    override fun translateMarked() = action("lens\ttranslate")

    override fun copyMarked(text: String) = copy(text)

    override fun askMarked() {
        openPanel(listen = false)
        startTyping()
    }

    override fun leaveMarking() {
        action("lens\tmarked\t")
        lens.endMarking()
    }

    override fun copy(words: String) {
        val board = ctx.getSystemService(ClipboardManager::class.java)
        board.setPrimaryClip(ClipData.newPlainText("Mesa", words))
        // Newer versions of Android show what was copied.
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            Toast.makeText(ctx, "Copied", Toast.LENGTH_SHORT).show()
        }
    }

    override fun speak(words: String) = action("lens\tspeak\t$words")

    override fun translate(words: String) = action("lens\tturn\t$words")

    fun hide() {
        main.post {
            main.removeCallbacksAndMessages(LATER)
            hearing = ""
            told = null
            card = null
            mic = false
            asking = false
            game = null
            window.pill.keepScreenOn = false
            freshUntil = 0L
            offered = emptyList()
            talk.clear()
            chips.hide()
            second.show(null)
            if (!window.showing) return@post
            lens.remove()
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

    private fun stepAside() {
        window.setVisible(!(sheetOpen && mesaInFront))
        second.setCovered(sheetOpen && mesaInFront)
        render()
    }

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
            hears(status.mic)
            ownVoice = status.ownVoice
            planner = status.planner
            if (busy() && !wasBusy) begin()
            if (!busy() && wasBusy) {
                finishStep()
                ended = SystemClock.uptimeMillis()
                second.tell("", isBusy = false)
            }
            if (status.error.isNotEmpty() && status.error != lastError && status.error != talk.lastOrNull()?.words) {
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
                    if (hearing.isNotBlank() || last) {
                        freshUntil = 0L
                        offered = emptyList()
                    }
                    if (last) {
                        talk.add(Said(mine = true, words = text))
                        if (talk.size > MOST_SAID) talk.removeAt(0)
                        told = null
                        asking = false
                        dismissed = false
                    }
                }
                "step" -> {
                    // It works in the app now, and the user wants to see that.
                    if (window.open && asking) makeSmall()
                    asking = false
                    step(text)
                }
                "answer" -> {
                    asking = true
                    said(Said(mine = false, words = text, live = true))
                    if (!window.open && card == null && !dismissed) openPanel(listen = false)
                }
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
        second.tell(words, isBusy = true)
    }

    /** The second screen as a JPEG in base64, or nothing when there is none any more. */
    fun secondScreen(jpeg: String) {
        val picture = if (jpeg.isEmpty()) {
            null
        } else {
            val bytes = Base64.decode(jpeg, Base64.NO_WRAP)
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size) ?: return
        }
        main.post { if (picture == null || running) second.show(picture) }
    }

    /** Mesa touches "display<tab>x<tab>y<tab>width<tab>height", and the user wants to see it. */
    fun touching(place: String) {
        val (display, x, y, width, height) = place.split('\t').map { it.toFloatOrNull() ?: 0f }
        if (display == 0f) {
            AssistantDrawOverlay.get(ctx).touch(x, y)
        } else if (width > 0f && height > 0f) {
            main.post { second.touch(x / width, y / height) }
        }
    }

    override fun stopSecond() = action("second_stop")

    override fun takeOver() = action("second_take_over")

    /** What Mesa says. The end of an answer takes the place of what there was of it. */
    private fun said(next: Said) {
        val last = talk.lastOrNull()
        if (last != null && !last.mine && (last.live || last.words == next.words)) talk.removeAt(talk.lastIndex)
        talk.add(next)
        if (talk.size > MOST_SAID) talk.removeAt(0)
    }

    private fun finishStep() {
        val step = steps.lastOrNull() ?: return
        if (step.took < 0) step.took = SystemClock.uptimeMillis() - step.began
    }

    private fun tell(kind: Pill, words: String, bad: Boolean = false, forGood: Boolean = false) {
        if (words.isBlank()) return
        val now = SystemClock.uptimeMillis()
        if (kind == Pill.TELL || !words.startsWith("Stopped")) {
            said(Said(mine = false, words = words, wrong = bad || words.startsWith("Voice error"), live = forGood))
        }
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
            hears(on)
            render()
        }
    }

    private fun hears(on: Boolean) {
        mic = on
        if (!on || !awaited) return
        // The time to say something begins now, however long the start took.
        awaited = false
        if (freshUntil == 0L) return
        freshUntil = SystemClock.uptimeMillis() + FRESH_MS
        offer(first())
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
            return Shown(Pill.ASK, PillWords(ask.words + "?", warning.ifEmpty { ask.reason }))
        }
        // The microphone hears the game, too, so what it understands is not shown.
        game?.let { return Shown(Pill.GAME, it) }
        if (hearing.isNotBlank()) return Shown(Pill.HEAR, PillWords(hearing.trim()))
        told?.let { return Shown(it.kind, PillWords(it.words, it.note)) }
        if (label == "Paused") return Shown(Pill.WORK, PillWords("Paused", "Say “continue”"))
        if (busy()) {
            val heard = heard()
            val step = steps.lastOrNull().takeUnless { asking } ?: return Shown(Pill.WORK, PillWords("Thinking", heard))
            val note = if (steps.size > 1) "Step ${steps.size}" else heard
            return Shown(Pill.WORK, PillWords(step.words, note))
        }
        if (marked >= 0) {
            val text = if (marked == 0) {
                PillWords("Tap a paragraph", "Pull over words to mark some of them")
            } else {
                PillWords(selected(), "Say or type what to do with them")
            }
            return Shown(Pill.MARK, text)
        }
        if (to.isNotEmpty() && lensWide) {
            val note = when {
                lensProblem.isNotEmpty() -> lensProblem
                translatingNow -> "Translating…"
                from.isEmpty() -> ""
                else -> "From $from"
            }
            return Shown(Pill.LENS, PillWords("To $to", note, if (lens.original) to else "Original"))
        }
        if (freshUntil > now) {
            val words = when {
                mic -> "Listening"
                label == "Starting" || label == "Idle" -> "Starting…"
                else -> "Ready"
            }
            return Shown(Pill.OPEN, PillWords(words, "Say what you need, or tap a button"))
        }
        return Shown(Pill.REST, PillWords(""))
    }

    private fun selected() = if (marked == 1) "1 word selected" else "$marked words selected"

    /** What the user said last. */
    private fun heard() = talk.lastOrNull { it.mine }?.words.orEmpty()

    /** Bring the glass up to date. Going back to the button waits a moment: more may follow. */
    private fun render(now: Boolean = false) {
        main.removeCallbacksAndMessages(REST)
        val next = most()
        if (window.open) showPanel()
        showChips(next.kind)
        if (next == shown) return
        if (!now && next.kind == Pill.REST && shown != null) {
            main.postDelayed({ draw(most()) }, REST, REST_MS)
            return
        }
        draw(next)
    }

    /** The buttons stand beside the pill for as long as nothing else happens. */
    private fun showChips(kind: Pill) {
        val now = SystemClock.uptimeMillis()
        val calm = kind == Pill.OPEN || kind == Pill.REST || kind == Pill.LENS || kind == Pill.MARK
        val place = window.place()
        if (offered.isEmpty() || offeredUntil <= now || !calm || window.open || place == null) {
            chips.hide()
        } else {
            chips.show(offered, place)
        }
    }

    private fun draw(next: Shown) {
        if (next == shown) return
        shown = next
        window.pill.show(next.kind, next.text, describe())
        // The small button still tells that a translation lies on the page.
        if (next.kind == Pill.REST && to.isNotEmpty()) window.pill.shape.picture = R.drawable.ic_dock_translate
        window.pill.shape.working = if (game != null) !gameWaits else busy() && label != "Paused"
        if (!window.open) window.refit()
        if (chips.showing) chips.follow(window.place())
    }

    private fun showPanel() {
        val busy = busy()
        val paused = label == "Paused"
        val (quiet, strong) = when {
            card != null -> "No" to "Yes"
            game != null -> null to "Stop"
            paused -> "Stop" to "Continue"
            busy -> (if (planner) "Pause" else null) to "Stop"
            else -> "Turn off" to if (mic) "Mute" else "Talk"
        }
        val ask = card
        val said = ArrayList(talk)
        if (hearing.isNotBlank()) said.add(Said(mine = true, words = hearing.trim(), live = true))
        if (ask != null) said.add(Said(mine = false, words = "${ask.words}? ${ask.reason}", live = true))
        window.panel.show(
            PanelState(
                title = title(),
                note = when {
                    marked > 0 -> "Say or type what to do with them"
                    ownVoice -> "Only your voice"
                    else -> manner()
                },
                talk = said,
                steps = if (asking) emptyList() else steps,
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
        game != null -> game?.words.orEmpty()
        hearing.isNotBlank() -> "Listening"
        label == "Thinking" && steps.isNotEmpty() -> "Working"
        label == "Transcribing" -> "Thinking"
        label == "Error" -> "Something went wrong"
        marked > 0 && !busy() -> selected()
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
        offered = emptyList()
        freshUntil = 0L
        window.openPanel()
        render()
    }

    override fun shapeTapped() {
        when {
            to.isNotEmpty() && !lensWide -> {
                lensWide = true
                render()
            }
            marked >= 0 || lensWide -> toggleVoice()
            else -> openPanel(listen = true)
        }
    }

    override fun wordsTapped() {
        // "To French" is also the place to choose another language.
        if (shown?.kind == Pill.LENS) action("lens\tlanguages") else openPanel(listen = false)
    }

    override fun buttonTapped() {
        lens.turn()
        render()
    }

    override fun startWriting() {
        openPanel(listen = false)
        startTyping()
    }

    /** Whoever touches the page wants to read or use it. */
    override fun outside(x: Int, y: Int) {
        // On the buttons beside it, or on the words to mark.
        if (chips.holds(x, y) || marked >= 0) return
        lens.touched()
        if (freshUntil == 0L && offered.isEmpty() && !lensWide) return
        freshUntil = 0L
        offered = emptyList()
        if (!translatingNow) lensWide = false
        render()
    }

    override fun makeSmall() {
        dismissed = asking || busy()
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
        // More about the same words: the answer comes here.
        if (asking || marked > 0) window.stopTyping() else makeSmall()
        MesaNative.nativeAssistantText(text)
    }

    override fun toggleVoice() = action("assistant_toggle_mic")

    override fun stopTask() = when {
        game != null -> action("game\tstop")
        else -> stopShown()
    }

    private fun stopShown() = when (shown?.kind) {
        Pill.LENS -> action("lens\toriginal")
        Pill.MARK -> leaveMarking()
        else -> action("assistant_cancel_task")
    }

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
        lens.leaveFree(window.place(), window.corner)
        chips.follow(window.place())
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

        /** How long it waits, wide open, for the first words. */
        private const val FRESH_MS = 12_000L

        /** The most that a start may take. */
        private const val START_MS = 20_000L
        private const val MOST_SAID = 24
        private val WORDS_APART = Regex("\\s+")
        private val WARNINGS = intArrayOf(10, 5)

        @Volatile private var instance: AssistantDockOverlay? = null

        @Synchronized
        fun get(ctx: Context): AssistantDockOverlay {
            return instance ?: AssistantDockOverlay(ctx.applicationContext).also { instance = it }
        }
    }
}
