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

    private var recognizer: SpeechRecognizer? = null
    private var recordThread: Thread? = null

    @Volatile
    private var recording = false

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
        recording = false
        recordThread = null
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

    /** Tear down the recognizer and any live recording (Activity destroy). */
    fun destroy() {
        stopRecording()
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
                onEvent("final", firstResult(results))
            }

            override fun onPartialResults(partialResults: Bundle?) {
                onEvent("partial", firstResult(partialResults))
            }

            override fun onError(error: Int) {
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
        val minBuffer = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBuffer <= 0) {
            onEvent("error", "Recording is not available on this device")
            return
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
            return
        }
        val file = File(path)
        file.parentFile?.mkdirs()
        recording = true
        recordThread = Thread {
            var raf: RandomAccessFile? = null
            var completed = false
            try {
                raf = RandomAccessFile(file, "rw")
                raf.setLength(0)
                raf.write(ByteArray(WAV_HEADER_BYTES))
                record.startRecording()
                val buffer = ByteArray(minBuffer)
                var dataBytes = 0L
                while (recording) {
                    val read = record.read(buffer, 0, buffer.size)
                    if (read > 0) {
                        raf.write(buffer, 0, read)
                        dataBytes += read.toLong()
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
                if (completed) {
                    onEvent("recorded", path)
                }
            }
        }.apply {
            name = "mesa-voice-record"
            isDaemon = true
            start()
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
