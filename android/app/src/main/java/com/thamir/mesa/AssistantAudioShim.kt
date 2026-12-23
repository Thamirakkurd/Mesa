package com.thamir.mesa

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.util.Log
import androidx.core.content.ContextCompat
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Full-duplex audio for the assistant, owned by [MesaService].
 *
 * Because the service - not an Activity - holds it, navigating away or
 * backgrounding Mesa never kills the microphone mid-turn. All this shim does is
 * move bytes between Android's audio APIs and [MesaNative]; no policy lives
 * here.
 */
object AssistantAudioShim {
    private const val TAG = "AssistantAudio"
    private const val SAMPLE_RATE = 16000
    private const val OUT_RATE = 24000
    private const val CHUNK_MS = 20
    /** How often to look whether this phone plays something: twice a second. */
    private const val ECHO_CHECK_CHUNKS = 25
    /** Services send a whole answer at once, far faster than it plays. */
    private const val MAX_PLAYBACK_QUEUE = 4096

    private val capturing = AtomicBoolean(false)
    private val playing = AtomicBoolean(false)
    private val recordLock = Any()
    @Volatile private var appCtx: Context? = null
    @Volatile private var captureThread: Thread? = null
    @Volatile private var playbackThread: Thread? = null
    @Volatile private var record: AudioRecord? = null
    @Volatile private var track: AudioTrack? = null
    @Volatile private var echoCanceler: AcousticEchoCanceler? = null
    private var playbackQueue: LinkedBlockingQueue<ByteArray>? = null

    /** Samples that the speaker played before it was last emptied. */
    private var playedBefore = 0L
    private val speakerLock = Any()

    private fun openRecorder(duplex: Boolean, bufferBytes: Int): AudioRecord? {
        // Planner speech recognition needs full-gain VOICE_RECOGNITION audio
        // without VoIP handset attenuation. Live duplex keeps VOICE_COMMUNICATION
        // for hardware echo cancellation during simultaneous playback.
        val sources = if (duplex) {
            intArrayOf(
                MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                MediaRecorder.AudioSource.MIC,
            )
        } else {
            intArrayOf(
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                MediaRecorder.AudioSource.MIC,
            )
        }
        for (source in sources) {
            val candidate = try {
                AudioRecord(
                    source,
                    SAMPLE_RATE,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                    bufferBytes,
                )
            } catch (err: Exception) {
                Log.w(TAG, "AudioRecord source=$source unavailable: ${err.javaClass.simpleName}")
                null
            }
            if (candidate != null) {
                if (candidate.state == AudioRecord.STATE_INITIALIZED) {
                    return candidate
                }
                candidate.release()
            }
        }
        return null
    }

    /** Without this, a video or a song on this phone is heard as if somebody spoke. */
    private fun cancelEcho(on: Boolean) = synchronized(recordLock) {
        echoCanceler?.let { if (it.enabled != on) it.enabled = on }
    }

    private fun releaseRecorder() {
        synchronized(recordLock) {
            record?.let { recorder ->
                try {
                    recorder.stop()
                } catch (_: IllegalStateException) {
                }
                recorder.release()
            }
            record = null
            echoCanceler?.release()
            echoCanceler = null
        }
        appCtx?.let { safeCtx ->
            AssistantDockOverlay.get(safeCtx).setAudioLevel(0f)
        }
    }

    /**
     * Open the microphone and stream 20 ms chunks to Rust.
     *
     * Returns false when RECORD_AUDIO is missing or the device refuses the
     * record; the caller then leaves the assistant in text-only mode.
     */
    fun startCapture(ctx: Context, duplex: Boolean = false): Boolean {
        if (capturing.getAndSet(true)) return true
        appCtx = ctx.applicationContext
        if (ContextCompat.checkSelfPermission(ctx, Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            capturing.set(false)
            Log.w(TAG, "RECORD_AUDIO not granted; capture stays off")
            return false
        }
        val minBuf = AudioRecord.getMinBufferSize(
            SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        if (minBuf <= 0) {
            capturing.set(false)
            return false
        }
        val chunkBytes = SAMPLE_RATE * 2 * CHUNK_MS / 1000
        releaseRecorder()
        val recorder = openRecorder(duplex, maxOf(minBuf, chunkBytes * 4))
        if (recorder == null) {
            capturing.set(false)
            return false
        }
        synchronized(recordLock) {
            record = recorder
            // It weakens a normal voice on some phones. Outside of a live conversation
            // it is therefore only on while the phone itself plays something.
            if (AcousticEchoCanceler.isAvailable()) {
                echoCanceler = AcousticEchoCanceler.create(recorder.audioSessionId)?.apply {
                    enabled = duplex
                }
            }
        }
        try {
            recorder.startRecording()
        } catch (err: Exception) {
            Log.w(TAG, "startRecording failed: ${err.javaClass.simpleName}")
            releaseRecorder()
            capturing.set(false)
            return false
        }
        if (recorder.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
            Log.w(TAG, "AudioRecord did not enter RECORDSTATE_RECORDING")
            releaseRecorder()
            capturing.set(false)
            return false
        }
        startPlayback()
        val audio = ctx.getSystemService(AudioManager::class.java)
        val thread = Thread {
            val buffer = ByteArray(chunkBytes)
            var zeroReads = 0
            var chunks = 0
            try {
                while (capturing.get()) {
                    val read = recorder.read(buffer, 0, buffer.size)
                    when {
                        read > 0 -> {
                            zeroReads = 0
                            if (!duplex && chunks++ % ECHO_CHECK_CHUNKS == 0) {
                                cancelEcho(audio.isMusicActive)
                            }
                            // Drive the floating orb's live grow/glow animation
                            // directly from the 20 ms PCM16 RMS level (zero JNI cost).
                            appCtx?.let { safeCtx ->
                                AssistantDockOverlay.get(safeCtx)
                                    .setAudioLevel(computeRmsLevel(buffer, read))
                            }
                            // Rust returns false once the assistant stopped or closed.
                            if (!MesaNative.nativeAssistantAudioIn(buffer.copyOf(read), spokenMs())) {
                                capturing.set(false)
                            }
                        }
                        read == 0 -> {
                            zeroReads += 1
                            if (zeroReads >= 50) {
                                Log.w(TAG, "AudioRecord returned 50 consecutive empty reads; stopping")
                                MesaNative.nativeAssistantAudioState(
                                    0L,
                                    0L,
                                    "read_failed",
                                    "AudioRecord returned 50 consecutive empty reads",
                                )
                                capturing.set(false)
                            }
                        }
                        else -> {
                            Log.w(TAG, "AudioRecord read error code=$read; stopping")
                            MesaNative.nativeAssistantAudioState(
                                0L,
                                0L,
                                "read_failed",
                                "AudioRecord read error (code $read)",
                            )
                            capturing.set(false)
                        }
                    }
                }
            } catch (err: Exception) {
                Log.w(TAG, "capture stopped: ${err.javaClass.simpleName}")
            } finally {
                capturing.set(false)
                releaseRecorder()
            }
        }
        thread.name = "mesa-assistant-mic"
        thread.start()
        captureThread = thread
        return true
    }

    /** Open the low-latency playback track. */
    private fun startPlayback() {
        if (playing.getAndSet(true)) return
        val minBuf = AudioTrack.getMinBufferSize(
            OUT_RATE,
            AudioFormat.CHANNEL_OUT_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        val player = try {
            AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_ASSISTANT)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build(),
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(OUT_RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .build(),
                )
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(maxOf(minBuf, 4096) * 2)
                .build()
        } catch (err: Exception) {
            Log.w(TAG, "AudioTrack unavailable: ${err.javaClass.simpleName}")
            playing.set(false)
            return
        }
        track = player
        val queue = LinkedBlockingQueue<ByteArray>(MAX_PLAYBACK_QUEUE)
        playbackQueue = queue
        player.play()
        val thread = Thread {
            try {
                while (playing.get()) {
                    val chunk = queue.take()
                    player.write(chunk, 0, chunk.size)
                }
            } catch (err: Exception) {
                if (playing.get()) Log.w(TAG, "playback stopped: ${err.javaClass.simpleName}")
            }
        }
        thread.name = "mesa-assistant-speaker"
        thread.start()
        playbackThread = thread
    }

    /** Queue model speech (24 kHz PCM16). It also plays while the microphone is off. */
    fun enqueueAudio(pcm24k: ByteArray) {
        startPlayback()
        val queue = playbackQueue ?: return
        if (!queue.offer(pcm24k)) Log.w(TAG, "speech dropped: the queue is full")
    }

    private fun played(player: AudioTrack): Long = try {
        player.playbackHeadPosition.toLong() and 0xffffffffL
    } catch (_: IllegalStateException) {
        0L
    }

    /** How much speech the speaker has played in all. */
    private fun spokenMs(): Int = synchronized(speakerLock) {
        val now = track?.let(::played) ?: 0L
        ((playedBefore + now) * 1000 / OUT_RATE).toInt()
    }

    /** Barge-in: drop everything queued and everything already buffered. */
    fun flushPlayback() {
        playbackQueue?.clear()
        val player = track ?: return
        try {
            synchronized(speakerLock) {
                player.pause()
                playedBefore += played(player)
                // Its count begins anew, too.
                player.flush()
            }
            player.play()
        } catch (err: Exception) {
            Log.w(TAG, "flush failed: ${err.javaClass.simpleName}")
        }
    }

    /** Stop the microphone and playback, releasing every resource. */
    fun stopAll() {
        capturing.set(false)
        captureThread?.let { thread ->
            try {
                thread.join(700)
            } catch (_: InterruptedException) {
            }
        }
        captureThread = null
        releaseRecorder()
        playing.set(false)
        playbackQueue?.clear()
        playbackThread?.interrupt()
        playbackThread = null
        track?.let { player ->
            try {
                player.stop()
            } catch (_: IllegalStateException) {
            }
            player.release()
        }
        track = null
    }

    /** Compute normalized RMS amplitude (`0f..1f`) from little-endian PCM16. */
    private fun computeRmsLevel(buf: ByteArray, length: Int): Float {
        val sampleCount = length / 2
        if (sampleCount <= 0) return 0f
        var sumSq = 0.0
        var i = 0
        while (i + 1 < length) {
            val lo = buf[i].toInt() and 0xFF
            val hi = buf[i + 1].toInt()
            val sample = ((hi shl 8) or lo).toShort().toDouble()
            sumSq += sample * sample
            i += 2
        }
        val rms = kotlin.math.sqrt(sumSq / sampleCount) / 32768.0
        // Boost normal speech loudness into a responsive visual range aligned with Rust VAD.
        return ((rms - 0.006) / 0.10).toFloat().coerceIn(0f, 1f)
    }
}
