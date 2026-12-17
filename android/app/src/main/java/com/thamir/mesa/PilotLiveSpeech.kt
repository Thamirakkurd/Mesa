package com.thamir.mesa

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.util.Log
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat

/**
 * The one-shot microphone for Pilot Live (Preview). It is separate from the
 * chat [SpeechShim]: its own recognizer, its own permission request code and
 * its own capture id, so a chat start can never reuse or cancel it.
 *
 * It only uses the on-device recognizer. On a device without one, or without
 * the language data, it reports an error and never falls back to the default
 * (network) service. Every callback is bound to the capture that started it,
 * so a stale result from an earlier capture is dropped. Labels, transcripts
 * and audio are never logged. Start, stop and release run on the main thread.
 */
object PilotLiveSpeech {
    private const val TAG = "MesaPilotVoice"
    const val REQUEST_RECORD_AUDIO = 8

    /** Longest listen for one capture before it stops on its own. */
    private const val LISTEN_LIMIT_MS = 12_000L

    // Recognizer errors added after API 31, kept as values so this compiles on every API level.
    private const val ERROR_LANGUAGE_NOT_SUPPORTED = 12
    private const val ERROR_LANGUAGE_UNAVAILABLE = 13

    private val main = Handler(Looper.getMainLooper())
    private var recognizer: SpeechRecognizer? = null

    /** The capture that owns the microphone (or waits for permission); empty when idle. */
    private var capture: String = ""

    /** Reports into Rust for [capture] only; replaced on every start. */
    private var sink: ((String, String) -> Unit)? = null
    private var awaitingPermission = false
    private var timeoutTask: Runnable? = null

    /** Start one capture. A capture still running is cancelled first. */
    fun start(activity: Activity, id: String, onEvent: (String, String) -> Unit) {
        cancelQuietly()
        capture = id
        sink = onEvent
        if (!hasMicPermission(activity)) {
            awaitingPermission = true
            ActivityCompat.requestPermissions(
                activity,
                arrayOf(Manifest.permission.RECORD_AUDIO),
                REQUEST_RECORD_AUDIO,
            )
            return
        }
        begin(activity.applicationContext, id)
    }

    /** The user or Rust ended the capture: cancel and destroy the recognizer. */
    fun stop() {
        cancelQuietly()
    }

    /**
     * Backgrounding or teardown. An active capture is ended and reported once
     * as an error, so Rust clears its Listening state and offers typing.
     */
    fun release(reason: String) {
        val id = capture
        val report = sink
        cancelQuietly()
        if (id.isNotEmpty()) report?.invoke("error", reason)
    }

    /** Permission answer for a capture that is waiting. A denial is an error. */
    fun onPermissionResult(activity: Activity, granted: Boolean) {
        if (!awaitingPermission) return
        awaitingPermission = false
        val id = capture
        if (id.isEmpty()) return
        if (!granted) {
            fail(id, "Microphone permission denied")
            return
        }
        begin(activity.applicationContext, id)
    }

    private fun hasMicPermission(context: Context): Boolean =
        ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    /** API 31+ calls are guarded by the SDK checks below; the lint flag is the runtime check. */
    @SuppressLint("NewApi")
    private fun begin(context: Context, id: String) {
        // On-device recognition needs API 31. From API 33 the device must also
        // report that an on-device recognizer is installed; below that the
        // create call itself is the check.
        val supported = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
            (
                Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                    SpeechRecognizer.isOnDeviceRecognitionAvailable(context)
                )
        if (!supported) {
            fail(id, "On-device speech is not available on this device")
            return
        }
        val created = try {
            SpeechRecognizer.createOnDeviceSpeechRecognizer(context)
        } catch (err: Exception) {
            Log.w(TAG, "on-device recognizer unavailable: ${err.javaClass.simpleName}")
            fail(id, "On-device speech is not available on this device")
            return
        }
        recognizer = created
        created.setRecognitionListener(listener(id))
        val intent = Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
            putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
            putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
        }
        val limit = Runnable { fail(id, "No speech heard in time") }
        timeoutTask = limit
        main.postDelayed(limit, LISTEN_LIMIT_MS)
        try {
            created.startListening(intent)
        } catch (err: Exception) {
            Log.w(TAG, "startListening failed: ${err.javaClass.simpleName}")
            fail(id, "Speech recognition could not start")
        }
    }

    private fun listener(id: String): RecognitionListener =
        object : RecognitionListener {
            override fun onResults(results: Bundle?) {
                succeed(id, firstResult(results))
            }

            override fun onPartialResults(partialResults: Bundle?) {
                if (!isCurrent(id)) return
                sink?.invoke("partial", firstResult(partialResults))
            }

            override fun onError(error: Int) {
                fail(id, errorLabel(error))
            }

            override fun onReadyForSpeech(params: Bundle?) = Unit

            override fun onBeginningOfSpeech() = Unit

            override fun onRmsChanged(rmsdB: Float) = Unit

            override fun onBufferReceived(buffer: ByteArray?) = Unit

            override fun onEndOfSpeech() = Unit

            override fun onEvent(eventType: Int, params: Bundle?) = Unit
        }

    private fun isCurrent(id: String): Boolean = id.isNotEmpty() && id == capture

    /** A final transcript for [id], once. Stale captures are ignored. */
    private fun succeed(id: String, heard: String) {
        if (!isCurrent(id)) return
        val report = sink
        cancelQuietly()
        report?.invoke("final", heard)
    }

    /** An error for [id], once. Stale captures are ignored. */
    private fun fail(id: String, reason: String) {
        if (!isCurrent(id)) return
        val report = sink
        cancelQuietly()
        report?.invoke("error", reason)
    }

    /** Forget the capture and destroy its recognizer, without reporting anything. */
    private fun cancelQuietly() {
        timeoutTask?.let { main.removeCallbacks(it) }
        timeoutTask = null
        capture = ""
        sink = null
        awaitingPermission = false
        recognizer?.let { owned ->
            try {
                owned.cancel()
            } finally {
                owned.destroy()
            }
        }
        recognizer = null
    }

    private fun firstResult(results: Bundle?): String =
        results?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)
            ?.firstOrNull()
            .orEmpty()

    private fun errorLabel(error: Int): String = when (error) {
        SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> "Microphone permission denied"
        SpeechRecognizer.ERROR_SPEECH_TIMEOUT,
        SpeechRecognizer.ERROR_NO_MATCH -> "No speech recognized"
        ERROR_LANGUAGE_NOT_SUPPORTED,
        ERROR_LANGUAGE_UNAVAILABLE -> "Speech language data is missing on this device"
        SpeechRecognizer.ERROR_RECOGNIZER_BUSY -> "Speech recognizer is busy"
        else -> "Speech recognition failed"
    }
}
