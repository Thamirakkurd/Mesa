package com.thamir.mesa

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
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
 */
object PilotSpeaker {
    private var engine: TextToSpeech? = null
    private var ready = false
    private var audio: AudioManager? = null
    private var pendingRun: String? = null
    private var pendingText: String? = null
    private var activeRun: String? = null
    private var focus: AudioFocusRequest? = null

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
            engine = TextToSpeech(app) { status ->
                ready = status == TextToSpeech.SUCCESS
                if (ready) speakPending() else reportFailed(pendingRun)
            }
            return
        }
        if (ready) speakPending() else reportFailed(pendingRun)
    }

    /** Stop the speech now (Pause, Stop, the end of the run). Nothing is reported. */
    fun stop() {
        cancel(null)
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
        tts.voice = voice
        activeRun = run
        tts.setOnUtteranceProgressListener(
            object : UtteranceProgressListener() {
                override fun onStart(utteranceId: String?) = Unit

                override fun onDone(utteranceId: String?) {
                    if (activeRun == run) finish("session_speak_done", run)
                }

                @Deprecated("Deprecated in Java")
                override fun onError(utteranceId: String?) {
                    if (activeRun == run) finish("session_speak_failed", run)
                }
            },
        )
        tts.speak(text, TextToSpeech.QUEUE_FLUSH, null, run)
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
        releaseFocus()
        activeRun = null
        MesaNative.nativePilotAction("$kind:$run")
    }

    private fun reportFailed(run: String?) {
        releaseFocus()
        activeRun = null
        if (run != null) MesaNative.nativePilotAction("session_speak_failed:$run")
    }

    private fun cancel(kind: String?) {
        val run = activeRun
        engine?.stop()
        releaseFocus()
        activeRun = null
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
