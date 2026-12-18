package com.thamir.mesa

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Handler
import android.os.Looper
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.speech.tts.Voice
import java.util.Locale

/**
 * Speak results (a thin OS shim). Rust decides what is said: it sends one
 * verified outcome as `run\ntext`, and only after a task's last check passed.
 * This shim picks an installed voice that works offline, takes audio focus, and
 * reports `session_speak_done` or `session_speak_failed` for the run. It keeps no
 * text after the utterance and never records audio.
 *
 * Every utterance has its own id (`run#n`), so a callback for an earlier
 * utterance never settles a later one. The engine's callbacks are bounded: a
 * speech that does not finish in time is stopped and reported as failed.
 */
object PilotSpeaker {
    /** The longest wait for the engine to start, or for one utterance to finish. */
    private const val CALLBACK_WAIT_MS = 15_000L

    private val main = Handler(Looper.getMainLooper())
    private var engine: TextToSpeech? = null
    private var ready = false
    private var audio: AudioManager? = null
    private var pendingRun: String? = null
    private var pendingText: String? = null
    private var activeRun: String? = null
    private var activeUtterance: String? = null
    private var utteranceSeq = 0L
    private var focus: AudioFocusRequest? = null

    private val timeout = Runnable { timedOut() }

    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        // Any loss of focus (a negative change) cancels the speech and reports it.
        if (change < 0) cancel("session_speak_failed")
    }

    /** Speak one outcome. Called from the host dispatcher on the main thread. */
    fun speak(context: Context, payload: String) {
        val split = payload.split("\n", limit = 2)
        if (split.size < 2 || split[0].isEmpty() || split[1].isEmpty()) return
        val app = context.applicationContext
        audio = app.getSystemService(Context.AUDIO_SERVICE) as? AudioManager
        pendingRun = split[0]
        pendingText = split[1]
        if (engine == null) {
            // The engine starts once; the bounded wait covers its start-up too.
            engine = TextToSpeech(app) { status -> onInit(status) }
            main.removeCallbacks(timeout)
            main.postDelayed(timeout, CALLBACK_WAIT_MS)
            return
        }
        // Still starting: the pending text is spoken when the engine is ready.
        if (ready) speakPending()
    }

    /** Stop the speech now (Pause, Stop, the end of the run). Nothing is reported. */
    fun stop() {
        cancel(null)
    }

    /** Release the engine for good. A later speak starts a new one. */
    fun shutdown() {
        main.removeCallbacks(timeout)
        releaseFocus()
        engine?.shutdown()
        engine = null
        ready = false
        activeRun = null
        activeUtterance = null
        pendingRun = null
        pendingText = null
    }

    private fun onInit(status: Int) {
        if (status == TextToSpeech.SUCCESS) {
            ready = true
            main.removeCallbacks(timeout)
            speakPending()
            return
        }
        // The engine failed to start: release it so the next speak can try again.
        val run = pendingRun
        shutdown()
        if (run != null) MesaNative.nativePilotAction("session_speak_failed:$run")
    }

    private fun speakPending() {
        val tts = engine ?: return
        val run = pendingRun ?: return
        val text = pendingText ?: return
        pendingRun = null
        pendingText = null
        val voice = installedOfflineVoice(tts)
        if (voice == null || !requestFocus()) {
            reportFailed(run)
            return
        }
        if (tts.setVoice(voice) != TextToSpeech.SUCCESS) {
            reportFailed(run)
            return
        }
        utteranceSeq += 1
        val utterance = "$run#$utteranceSeq"
        activeRun = run
        activeUtterance = utterance
        tts.setOnUtteranceProgressListener(
            object : UtteranceProgressListener() {
                override fun onStart(utteranceId: String?) = Unit

                override fun onDone(utteranceId: String?) {
                    settle(utteranceId, "session_speak_done")
                }

                @Deprecated("Deprecated in Java")
                override fun onError(utteranceId: String?) {
                    settle(utteranceId, "session_speak_failed")
                }

                override fun onError(utteranceId: String?, errorCode: Int) {
                    settle(utteranceId, "session_speak_failed")
                }
            },
        )
        if (tts.speak(text, TextToSpeech.QUEUE_FLUSH, null, utterance) != TextToSpeech.SUCCESS) {
            reportFailed(run)
            return
        }
        main.removeCallbacks(timeout)
        main.postDelayed(timeout, CALLBACK_WAIT_MS)
    }

    /** A callback settles only the utterance it names. Any other is ignored. */
    private fun settle(utterance: String?, kind: String) {
        val run = activeRun ?: return
        if (utterance == null || utterance != activeUtterance) return
        finish(kind, run)
    }

    /** The bounded wait ran out: stop the speech and report it as failed. */
    private fun timedOut() {
        val run = activeRun ?: pendingRun
        // An engine that never started is released, so the next speak starts a new one.
        if (ready) engine?.stop() else shutdown()
        pendingRun = null
        pendingText = null
        reportFailed(run)
    }

    /**
     * An installed voice that needs no network. A voice in the device language
     * comes first. A voice that is not installed is never chosen.
     */
    private fun installedOfflineVoice(tts: TextToSpeech): Voice? {
        val offline = tts.voices.orEmpty().filter { voice ->
            !voice.isNetworkConnectionRequired &&
                !voice.features.contains(TextToSpeech.Engine.KEY_FEATURE_NOT_INSTALLED)
        }
        val language = Locale.getDefault().language
        return offline.firstOrNull { it.locale.language == language } ?: offline.firstOrNull()
    }

    private fun requestFocus(): Boolean {
        val manager = audio ?: return false
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_ASSISTANCE_ACCESSIBILITY)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                    .build(),
            )
            .setOnAudioFocusChangeListener(focusListener)
            .build()
        val granted = manager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
        if (granted) focus = request
        return granted
    }

    private fun finish(kind: String, run: String) {
        main.removeCallbacks(timeout)
        releaseFocus()
        activeRun = null
        activeUtterance = null
        MesaNative.nativePilotAction("$kind:$run")
    }

    private fun reportFailed(run: String?) {
        main.removeCallbacks(timeout)
        releaseFocus()
        activeRun = null
        activeUtterance = null
        if (run != null) MesaNative.nativePilotAction("session_speak_failed:$run")
    }

    private fun cancel(kind: String?) {
        val run = activeRun
        main.removeCallbacks(timeout)
        engine?.stop()
        releaseFocus()
        activeRun = null
        activeUtterance = null
        pendingRun = null
        pendingText = null
        if (kind != null && run != null) MesaNative.nativePilotAction("$kind:$run")
    }

    private fun releaseFocus() {
        val request = focus ?: return
        audio?.abandonAudioFocusRequest(request)
        focus = null
    }
}
