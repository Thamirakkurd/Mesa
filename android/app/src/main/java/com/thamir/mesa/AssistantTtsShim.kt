package com.thamir.mesa

import android.content.Context
import android.media.AudioAttributes
import android.media.MediaPlayer
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import android.util.Log
import java.io.File
import java.util.Locale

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

    private data class Reply(val requestId: Long, val text: String)

    @Volatile
    private var pending: Reply? = null

    @Volatile
    private var mediaPlayer: MediaPlayer? = null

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
                        val failed = pending
                        pending = null
                        if (failed != null) notifyTtsDone(failed.requestId)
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
                            utteranceId?.toLongOrNull()?.let { notifyTtsDone(it) }
                        }
                        @Deprecated("Deprecated in Java")
                        override fun onError(utteranceId: String?) {
                            utteranceId?.toLongOrNull()?.let { notifyTtsDone(it) }
                        }
                        override fun onError(utteranceId: String?, errorCode: Int) {
                            utteranceId?.toLongOrNull()?.let { notifyTtsDone(it) }
                        }
                    })
                }
                ready = true
                val queued = pending
                pending = null
                if (queued != null) {
                    speakNow(queued)
                }
            } else {
                Log.w(TAG, "TTS initialization failed: status=$status")
                ready = false
                val failed = pending
                pending = null
                if (failed != null) notifyTtsDone(failed.requestId)
            }
        }
    }

    private fun notifyTtsDone(requestId: Long) {
        MesaNative.nativeAssistantAudioState(0L, requestId, "tts_done", "")
    }

    /** Speak one sanitized reply, replacing any currently queued utterance. */
    fun speak(context: Context, requestId: Long, text: String) {
        val trimmed = text.trim()
        if (trimmed.isEmpty()) {
            notifyTtsDone(requestId)
            return
        }
        val reply = Reply(requestId, trimmed)
        ensure(context)
        if (!ready) {
            pending = reply
            return
        }
        speakNow(reply)
    }

    private fun speakNow(reply: Reply) {
        val (requestId, text) = reply
        val tts = engine ?: run {
            notifyTtsDone(requestId)
            return
        }
        val id = requestId.toString()
        val status = tts.speak(text, TextToSpeech.QUEUE_FLUSH, null, id)
        if (status != TextToSpeech.SUCCESS) {
            notifyTtsDone(requestId)
        }
    }

    /**
     * Play one synthesized Neural TTS WAV file (Piper / Kokoro) at its native
     * sample rate, interrupting any prior utterance. Deletes the temp file
     * after playback finishes.
     */
    fun playWavFile(requestId: Long, path: String) {
        stop()
        val file = File(path.trim())
        if (!file.isFile || file.length() == 0L) {
            notifyTtsDone(requestId)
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
                    notifyTtsDone(requestId)
                }
                setOnErrorListener { player, _, _ ->
                    releasePlayer(player)
                    file.delete()
                    notifyTtsDone(requestId)
                    true
                }
                prepare()
                start()
            }
            mediaPlayer = mp
        } catch (err: Exception) {
            Log.w(TAG, "neural WAV playback failed: ${err.javaClass.simpleName}")
            file.delete()
            notifyTtsDone(requestId)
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
        pending = null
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
        pending = null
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
