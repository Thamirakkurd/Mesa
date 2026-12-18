package com.thamir.mesa

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Bundle
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.util.Log
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import java.io.File
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Thin OS shim for voice-to-prompt. It only hosts Android speech APIs:
 * `SpeechRecognizer` partial/final/error callbacks are forwarded to Rust
 * as plain strings (`partial` | `final` | `error`) through
 * `MesaNative.nativeSpeechEvent`, and the Whisper path records a 16 kHz
 * mono WAV with `AudioRecord` (`MediaRecorder` cannot emit WAV) to the
 * app-private path Rust supplies. No transcript parsing, networking or
 * business logic lives here; start/stop must be called on the main
 * thread because `SpeechRecognizer` requires it.
 */
object SpeechShim {
    private const val TAG = "MesaVoice"
    private const val REQUEST_RECORD_AUDIO = 7
    private const val SAMPLE_RATE = 16000
    private const val WAV_HEADER_BYTES = 44
    private const val RECORD_JOIN_MS = 750L

    private var recognizer: SpeechRecognizer? = null

    /**
     * The callback of the live speech session. Cleared on final/error and on
     * mic release so a torn-down recognizer can never deliver a late event
     * to a stale (Activity-capturing) callback.
     */
    @Volatile
    private var activeSpeechCallback: ((String, String) -> Unit)? = null

    /** One recording attempt: its thread and its private stop flag. */
    private class ActiveRecording(val thread: Thread, val stop: AtomicBoolean)

    /**
     * The live recording. Replaced atomically by [beginRecording] so a
     * fast stop/start can never resurrect the old thread's loop.
     */
    @Volatile
    private var activeRecording: ActiveRecording? = null

    /**
     * The just-stopped recording. [beginRecording] joins it (bounded) on a
     * background thread before reopening the microphone, so the old
     * thread's `AudioRecord.release()` always finishes first.
     */
    @Volatile
    private var lastRecording: ActiveRecording? = null

    /**
     * Start generation. A start captures its generation and refuses to
     * begin when a stop (or newer start) bumped it meanwhile.
     */
    private val recordGen = AtomicLong(0)

    /** Serializes background start attempts so two cannot race the mic. */
    private val recordStartLock = Any()

    /** An action deferred until the microphone permission is granted. */
    private class Pending(
        val context: Context,
        val kind: String,
        val arg: String,
        val onEvent: (String, String) -> Unit,
    )

    @Volatile
    private var pending: Pending? = null

    private fun hasMicPermission(context: Context): Boolean =
        ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    /**
     * Start the `SpeechRecognizer` shim. An empty `lang` keeps the device
     * default; `RECORD_AUDIO` is requested at runtime when missing.
     */
    fun startSpeech(activity: Activity, lang: String, onEvent: (String, String) -> Unit) {
        if (!hasMicPermission(activity)) {
            pending = Pending(activity.applicationContext, "speech", lang, onEvent)
            ActivityCompat.requestPermissions(
                activity,
                arrayOf(Manifest.permission.RECORD_AUDIO),
                REQUEST_RECORD_AUDIO,
            )
            return
        }
        beginSpeech(activity.applicationContext, lang, onEvent)
    }

    /** Stop listening; a trailing final result may still be delivered. */
    fun stopSpeech() {
        recognizer?.stopListening()
    }

    /**
     * Start recording a 16 kHz mono WAV at `path` for the Whisper engine.
     * The path is app-private and supplied verbatim by Rust.
     */
    fun startRecording(activity: Activity, path: String, onEvent: (String, String) -> Unit) {
        if (!hasMicPermission(activity)) {
            pending = Pending(activity.applicationContext, "record", path, onEvent)
            ActivityCompat.requestPermissions(
                activity,
                arrayOf(Manifest.permission.RECORD_AUDIO),
                REQUEST_RECORD_AUDIO,
            )
            return
        }
        beginRecording(path, onEvent)
    }

    /**
     * Signal the record thread to stop. It patches the WAV header and
     * closes the file itself, then reports `recorded` through the event
     * callback — never join here: this runs on the main thread, and Rust
     * must wait for `recorded` before transcribing the file.
     */
    fun stopRecording() {
        // Signal only this recording's thread; never join here (main thread).
        // The generation bump invalidates any start still waiting on a join,
        // and the thread reference moves to lastRecording so the next start
        // can wait for its release() on a background thread.
        recordGen.incrementAndGet()
        val current = activeRecording
        activeRecording = null
        current?.stop?.set(false)
        if (current != null) lastRecording = current
    }

    /** Resume a permission-deferred start, or report the denial to Rust. */
    fun onPermissionResult(requestCode: Int, granted: Boolean) {
        if (requestCode != REQUEST_RECORD_AUDIO) return
        val waiting = pending ?: return
        pending = null
        if (!granted) {
            waiting.onEvent("error", "Microphone permission denied")
            return
        }
        when (waiting.kind) {
            "record" -> beginRecording(waiting.arg, waiting.onEvent)
            else -> beginSpeech(waiting.context, waiting.arg, waiting.onEvent)
        }
    }

    /**
     * Release the microphone when the Activity stops: end any live WAV
     * recording (its thread still reports `recorded`) and cancel the
     * recognizer so nothing keeps listening in the background.
     */
    fun releaseMicrophone() {
        stopRecording()
        pending = null
        // Cancel the recognizer and tell Rust the session is gone, so a
        // wedged recognizer (one that never delivers onResults/onError)
        // cannot leave the UI stuck in "listening".
        val cb = activeSpeechCallback
        activeSpeechCallback = null
        if (recognizer != null) {
            recognizer?.cancel()
            cb?.invoke("cancelled", "")
        }
    }

    /** Tear down the recognizer and any live recording (Activity destroy). */
    fun destroy() {
        stopRecording()
        activeSpeechCallback = null
        recognizer?.cancel()
        recognizer?.destroy()
        recognizer = null
        pending = null
    }

    private fun beginSpeech(
        context: Context,
        lang: String,
        onEvent: (String, String) -> Unit,
    ) {
        if (!SpeechRecognizer.isRecognitionAvailable(context)) {
            onEvent("error", "Speech recognition is not available on this device")
            return
        }
        val current = recognizer ?: SpeechRecognizer.createSpeechRecognizer(context).also { created ->
            recognizer = created
        }
        // Always rebind the listener: a reused recognizer would otherwise
        // keep the first start's callback (and its captured Activity).
        activeSpeechCallback = onEvent
        current.setRecognitionListener(speechListener(onEvent))
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
            putExtra(
                RecognizerIntent.EXTRA_LANGUAGE_MODEL,
                RecognizerIntent.LANGUAGE_MODEL_FREE_FORM,
            )
            putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
            if (lang.isNotBlank()) putExtra(RecognizerIntent.EXTRA_LANGUAGE, lang)
        }
        try {
            current.startListening(intent)
        } catch (err: Exception) {
            Log.w(TAG, "startListening failed: ${err.javaClass.simpleName}")
            onEvent("error", "Speech recognition could not start")
        }
    }

    private fun speechListener(onEvent: (String, String) -> Unit): RecognitionListener =
        object : RecognitionListener {
            override fun onResults(results: Bundle?) {
                activeSpeechCallback = null
                onEvent("final", firstResult(results))
            }

            override fun onPartialResults(partialResults: Bundle?) {
                onEvent("partial", firstResult(partialResults))
            }

            override fun onError(error: Int) {
                activeSpeechCallback = null
                recognizer?.destroy()
                recognizer = null
                onEvent("error", errorLabel(error))
            }

            override fun onReadyForSpeech(params: Bundle?) = Unit

            override fun onBeginningOfSpeech() = Unit

            override fun onRmsChanged(rmsdB: Float) = Unit

            override fun onBufferReceived(buffer: ByteArray?) = Unit

            override fun onEndOfSpeech() = Unit

            override fun onEvent(eventType: Int, params: Bundle?) = Unit
        }

    private fun firstResult(results: Bundle?): String =
        results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)
            ?.firstOrNull()
            .orEmpty()

    private fun errorLabel(error: Int): String = when (error) {
        SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> "Microphone permission denied"
        SpeechRecognizer.ERROR_NETWORK,
        SpeechRecognizer.ERROR_NETWORK_TIMEOUT -> "Network error during speech recognition"
        SpeechRecognizer.ERROR_SPEECH_TIMEOUT -> "No speech heard"
        SpeechRecognizer.ERROR_NO_MATCH -> "No speech recognized"
        SpeechRecognizer.ERROR_RECOGNIZER_BUSY -> "Speech recognizer is busy"
        else -> "Speech recognition error $error"
    }

    private fun beginRecording(path: String, onEvent: (String, String) -> Unit) {
        stopRecording()
        val myGen = recordGen.incrementAndGet()
        val myStop = AtomicBoolean(true)
        // Joining the stopped thread must not block the main thread, so the
        // wait and the reopen run on a short-lived background thread (which
        // then also owns the new recording thread).
        Thread {
            synchronized(recordStartLock) {
                val previous = lastRecording
                previous?.thread?.join(RECORD_JOIN_MS)
                // A start that raced ahead of this one may already own the
                // live recording; stop and join that thread too before
                // reopening the microphone.
                val raced = activeRecording?.takeIf { it !== previous }
                raced?.let {
                    it.stop.set(false)
                    it.thread.join(RECORD_JOIN_MS)
                }
                // A stop (or newer start) landed while we waited: do not
                // start, and emit nothing the caller no longer expects.
                if (recordGen.get() != myGen) return@synchronized
                val busy = previous?.thread?.isAlive == true || raced?.thread?.isAlive == true
                if (busy) {
                    onEvent("error", "Microphone still busy")
                } else if (myStop.get()) {
                    val thread = recordThread(path, onEvent, myStop) ?: return@synchronized
                    // A stop may have landed while the AudioRecord was
                    // opening: honour it now so nobody records unstopped.
                    if (recordGen.get() != myGen) myStop.set(false)
                    val rec = ActiveRecording(thread, myStop)
                    activeRecording = rec
                    thread.start()
                }
            }
        }.apply {
            name = "mesa-voice-record-start"
            isDaemon = true
            start()
        }
    }

    /**
     * Open the microphone and build (but do not start) the record loop
     * thread; returns null when the device cannot record. The caller
     * registers the thread as [activeRecording] before starting it, so a
     * concurrent stop always sees it.
     */
    private fun recordThread(
        path: String,
        onEvent: (String, String) -> Unit,
        stopFlag: AtomicBoolean,
    ): Thread? {
        val minBuffer = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBuffer <= 0) {
            onEvent("error", "Recording is not available on this device")
            return null
        }
        val record = AudioRecord(
            MediaRecorder.AudioSource.MIC,
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
            minBuffer,
        )
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            onEvent("error", "Microphone is unavailable")
            record.release()
            return null
        }
        val file = File(path)
        file.parentFile?.mkdirs()
        return Thread {
            var raf: RandomAccessFile? = null
            var completed = false
            try {
                raf = RandomAccessFile(file, "rw")
                raf.setLength(0)
                raf.write(ByteArray(WAV_HEADER_BYTES))
                record.startRecording()
                val buffer = ByteArray(minBuffer)
                var dataBytes = 0L
                while (stopFlag.get()) {
                    val read = record.read(buffer, 0, buffer.size)
                    if (read > 0) {
                        raf.write(buffer, 0, read)
                        dataBytes += read.toLong()
                    } else if (read < 0) {
                        // AudioRecord error (ERROR_INVALID_OPERATION /
                        // ERROR_BAD_VALUE): the read will never succeed
                        // again — bail out instead of spinning hot while
                        // the user thinks recording is live (and the WAV
                        // header patch below would publish garbage).
                        Log.w(TAG, "AudioRecord.read failed: $read")
                        onEvent("error", "Recording failed")
                        // No WAV header, no `completed`, no `recorded`: the
                        // file is garbage. `finally` still closes and releases.
                        return@Thread
                    }
                }
                record.stop()
                raf.seek(0)
                raf.write(wavHeader(dataBytes))
                completed = true
            } catch (err: Exception) {
                Log.w(TAG, "recording failed: ${err.javaClass.simpleName}")
                onEvent("error", "Recording failed")
            } finally {
                try {
                    raf?.close()
                } catch (err: Exception) {
                    Log.w(TAG, "recording close failed: ${err.javaClass.simpleName}")
                }
                record.release()
                // Detach only if no newer recording has taken over the slot.
                if (activeRecording?.stop === stopFlag) {
                    activeRecording = null
                }
                if (completed) {
                    onEvent("recorded", path)
                }
            }
        }.apply {
            name = "mesa-voice-record"
            isDaemon = true
        }
    }

    /** Standard 44-byte little-endian PCM WAV header for the recording. */
    private fun wavHeader(dataBytes: Long): ByteArray {
        val header = ByteBuffer.allocate(WAV_HEADER_BYTES).order(ByteOrder.LITTLE_ENDIAN)
        header.put("RIFF".toByteArray(Charsets.US_ASCII))
        header.putInt((36L + dataBytes).toInt())
        header.put("WAVE".toByteArray(Charsets.US_ASCII))
        header.put("fmt ".toByteArray(Charsets.US_ASCII))
        header.putInt(16)
        header.putShort(1)
        header.putShort(1)
        header.putInt(SAMPLE_RATE)
        header.putInt(SAMPLE_RATE * 2)
        header.putShort(2)
        header.putShort(16)
        header.put("data".toByteArray(Charsets.US_ASCII))
        header.putInt(dataBytes.toInt())
        return header.array()
    }
}
