package com.thamir.mesa

import android.content.Context
import android.media.AudioAttributes
import android.media.MediaPlayer
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.util.Log
import java.io.File
import java.util.Locale
import java.util.concurrent.atomic.AtomicLong

/**
 * Thin Android TextToSpeech shim for Planner spoken replies.
 *
 * Holds a single engine instance for the service lifetime, prefers installed
 * offline voices when available, and supports immediate interruption on Mic
 * tap, Stop, or disabling spoken replies. No business logic lives here.
 */
object AssistantTtsShim {
    private const val TAG = "MesaTts"

    @Volatile
    private var engine: TextToSpeech? = null

    @Volatile
    private var ready: Boolean = false

    @Volatile
    private var pendingText: String? = null

    @Volatile
    private var mediaPlayer: MediaPlayer? = null

    private val utteranceSeq = AtomicLong(0L)

    /** Ensure the engine is initialized on the application context. */
    @Synchronized
    fun ensure(context: Context) {
        if (engine != null) return
        val appCtx = context.applicationContext
        engine = TextToSpeech(appCtx) { status ->
            if (status == TextToSpeech.SUCCESS) {
                val tts = engine
                if (tts != null) {
                    val result = tts.setLanguage(Locale.getDefault())
                    if (result == TextToSpeech.LANG_MISSING_DATA ||
                        result == TextToSpeech.LANG_NOT_SUPPORTED
                    ) {
                        Log.w(TAG, "default TTS locale unsupported; continuing without speech")
                        ready = false
                        val hadPending = pendingText != null
                        pendingText = null
                        if (hadPending) {
                            notifyTtsDone()
                        }
                        return@TextToSpeech
                    }
                    // Prefer an installed offline voice when available.
                    val offline = tts.voices?.firstOrNull { voice ->
                        !voice.isNetworkConnectionRequired &&
                            voice.locale.language == Locale.getDefault().language
                    }
                    if (offline != null) {
                        tts.voice = offline
                    }
                    tts.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
                        override fun onStart(utteranceId: String?) {}
                        override fun onDone(utteranceId: String?) {
                            notifyTtsDone()
                        }
                        @Deprecated("Deprecated in Java")
                        override fun onError(utteranceId: String?) {
                            notifyTtsDone()
                        }
                        override fun onError(utteranceId: String?, errorCode: Int) {
                            notifyTtsDone()
                        }
                    })
                }
                ready = true
                val queued = pendingText
                pendingText = null
                if (!queued.isNullOrBlank()) {
                    speakNow(queued)
                }
            } else {
                Log.w(TAG, "TTS initialization failed: status=$status")
                ready = false
                val hadPending = pendingText != null
                pendingText = null
                if (hadPending) {
                    notifyTtsDone()
                }
            }
        }
    }

    private fun notifyTtsDone() {
        MesaNative.nativeAssistantAudioState(0L, 0L, "tts_done", "")
    }

    /** Speak one sanitized reply, replacing any currently queued utterance. */
    fun speak(context: Context, text: String) {
        val trimmed = text.trim()
        if (trimmed.isEmpty()) {
            notifyTtsDone()
            return
        }
        ensure(context)
        if (!ready) {
            pendingText = trimmed
            return
        }
        speakNow(trimmed)
    }

    private fun speakNow(text: String) {
        val tts = engine ?: run {
            notifyTtsDone()
            return
        }
        val id = "mesa-tts-${utteranceSeq.incrementAndGet()}"
        val status = tts.speak(text, TextToSpeech.QUEUE_FLUSH, null, id)
        if (status != TextToSpeech.SUCCESS) {
            notifyTtsDone()
        }
    }

    /**
     * Play one synthesized Neural TTS WAV file (Piper / Kokoro) at its native
     * sample rate, interrupting any prior utterance. Deletes the temp file
     * after playback finishes.
     */
    fun playWavFile(path: String) {
        stop()
        val file = File(path.trim())
        if (!file.isFile || file.length() == 0L) {
            notifyTtsDone()
            return
        }
        try {
            val mp = MediaPlayer().apply {
                setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_ASSISTANT)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build(),
                )
                setDataSource(file.absolutePath)
                setOnCompletionListener { player ->
                    releasePlayer(player)
                    file.delete()
                    notifyTtsDone()
                }
                setOnErrorListener { player, _, _ ->
                    releasePlayer(player)
                    file.delete()
                    notifyTtsDone()
                    true
                }
                prepare()
                start()
            }
            mediaPlayer = mp
        } catch (err: Exception) {
            Log.w(TAG, "neural WAV playback failed: ${err.javaClass.simpleName}")
            file.delete()
            notifyTtsDone()
        }
    }

    private fun releasePlayer(player: MediaPlayer?) {
        if (player == null) return
        if (mediaPlayer === player) mediaPlayer = null
        try {
            player.release()
        } catch (_: Exception) {
        }
    }

    /** Immediately interrupt any active or pending speech (Android TTS or WAV). */
    fun stop() {
        pendingText = null
        mediaPlayer?.let { player ->
            mediaPlayer = null
            try {
                if (player.isPlaying) player.stop()
            } catch (_: IllegalStateException) {
            }
            try {
                player.release()
            } catch (_: Exception) {
            }
        }
        try {
            engine?.stop()
        } catch (err: Exception) {
            Log.w(TAG, "TTS stop failed: ${err.javaClass.simpleName}")
        }
    }

    /** Release the TTS engine on service destruction. */
    @Synchronized
    fun shutdown() {
        pendingText = null
        ready = false
        try {
            engine?.stop()
            engine?.shutdown()
        } catch (err: Exception) {
            Log.w(TAG, "TTS shutdown failed: ${err.javaClass.simpleName}")
        } finally {
            engine = null
        }
    }
}
