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
 * The Hands-free microphone: 16 kHz mono PCM16 read in 3200-sample chunks and
 * handed to Rust, which decides what the audio means. Kotlin keeps no audio
 * state beyond the recorder, and never interprets the samples.
 */
object PilotSessionMic {
    private const val TAG = "PilotSessionMic"
    private const val SAMPLE_RATE = 16_000
    private const val CHUNK_SAMPLES = 3_200
    private const val JOIN_MS = 500L

    @Volatile private var runId: String? = null
    @Volatile private var recorder: AudioRecord? = null
    private var reader: Thread? = null

    /**
     * Start capture for [run]. Returns false after reporting the cause to Rust
     * (`session_mic_denied` or `session_mic_failed`), so the run ends there.
     */
    @Synchronized
    fun start(context: Context, run: String): Boolean {
        stop()
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED
        ) {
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
        reader = Thread({ pump(record, run) }, "mesa-pilot-mic").apply { start() }
        return true
    }

    /** Stop capture and release the recorder. Safe to call when idle. */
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
