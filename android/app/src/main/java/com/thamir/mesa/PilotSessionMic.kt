package com.thamir.mesa

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.util.Log
import androidx.core.content.ContextCompat

/**
 * The Hands-free microphone, in two steps that Rust drives. [prepare] only checks
 * the permission and reports it; nothing is recorded. [begin] starts the recorder
 * and reports `session_mic_started`, and only Rust calls it, after the app is
 * bound and any consent passed. Audio is 16 kHz mono PCM16 in 3200-sample chunks.
 * Kotlin keeps no audio state beyond the recorder, and never interprets samples.
 */
object PilotSessionMic {
    private const val TAG = "PilotSessionMic"
    private const val SAMPLE_RATE = 16_000
    private const val CHUNK_SAMPLES = 3_200
    private const val JOIN_MS = 500L

    @Volatile private var runId: String? = null
    @Volatile private var recorder: AudioRecord? = null
    private var reader: Thread? = null

    /** Whether Android already lets Mesa record. Never starts anything. */
    fun permitted(context: Context): Boolean =
        ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    /**
     * Prepare [run] only: report `session_mic_ready` when the permission is held,
     * or `session_mic_denied` when it is not. The recorder is not touched.
     */
    fun prepare(context: Context, run: String): Boolean {
        if (!permitted(context)) {
            MesaNative.nativePilotAction("session_mic_denied:$run")
            return false
        }
        MesaNative.nativePilotAction("session_mic_ready:$run")
        return true
    }

    /**
     * Start the recorder for [run]. Returns false after reporting the cause to
     * Rust (`session_mic_denied` or `session_mic_failed`), so the run ends there.
     * `session_mic_started` is sent before the reader thread runs, so no audio
     * can reach Rust ahead of the confirmation.
     */
    @Synchronized
    fun begin(context: Context, run: String): Boolean {
        stop()
        if (!permitted(context)) {
            MesaNative.nativePilotAction("session_mic_denied:$run")
            return false
        }
        val minBuffer = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBuffer <= 0) return fail(run)
        val record = try {
            AudioRecord(
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                maxOf(minBuffer, CHUNK_SAMPLES * 2 * 4),
            )
        } catch (err: SecurityException) {
            Log.w(TAG, "microphone denied: ${err.javaClass.simpleName}")
            MesaNative.nativePilotAction("session_mic_denied:$run")
            return false
        }
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            record.release()
            return fail(run)
        }
        try {
            record.startRecording()
        } catch (err: IllegalStateException) {
            Log.w(TAG, "microphone did not start: ${err.javaClass.simpleName}")
            record.release()
            return fail(run)
        }
        runId = run
        recorder = record
        MesaNative.nativePilotAction("session_mic_started:$run")
        reader = Thread({ pump(record, run) }, "mesa-pilot-mic").apply { start() }
        return true
    }

    /** Stop the recorder and release it. Safe to call when idle; keeps no run. */
    @Synchronized
    fun stop() {
        runId = null
        val record = recorder ?: return
        recorder = null
        try {
            record.stop()
        } catch (err: IllegalStateException) {
            Log.w(TAG, "microphone stop: ${err.javaClass.simpleName}")
        }
        reader?.join(JOIN_MS)
        reader = null
        record.release()
    }

    private fun pump(record: AudioRecord, run: String) {
        val samples = ShortArray(CHUNK_SAMPLES)
        while (recorder === record && runId == run) {
            val read = record.read(samples, 0, samples.size)
            if (read < 0) {
                // A failed read ends the run only while it is still this run.
                if (runId == run) MesaNative.nativePilotAction("session_mic_failed:$run")
                return
            }
            if (read == 0) continue
            val bytes = ByteArray(read * 2)
            for (i in 0 until read) {
                val value = samples[i].toInt()
                bytes[2 * i] = value.toByte()
                bytes[2 * i + 1] = (value shr 8).toByte()
            }
            MesaNative.nativePilotAudio(run, bytes)
        }
    }

    private fun fail(run: String): Boolean {
        MesaNative.nativePilotAction("session_mic_failed:$run")
        return false
    }
}
