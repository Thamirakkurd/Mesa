package com.thamir.mesa

import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.util.Log
import android.view.Choreographer
import android.view.Display
import android.view.FrameMetrics
import android.view.Window
import java.util.Locale

/**
 * Raw frame telemetry for the IME stress test and the Full Device
 * Self-Test frame flood. This shim records numbers only — frame
 * intervals, FrameMetrics durations and the display rate; all percentile
 * and jank math lives in Rust (`session/frame_stats.rs`).
 */
class FrameMonitor : Choreographer.FrameCallback {
    private var frames = 0L
    private var lastFrame = 0L
    private var periodNs = DEFAULT_PERIOD_NS
    private var lastLogMs = SystemClock.elapsedRealtime()

    // True only while a Diagnostics / self-test capture is running. The
    // 120 Hz choreographer loop and its 2 s log line exist solely for that
    // measurement and stay off otherwise. Main-thread confined.
    private var measuring = false

    // Self-test capture window: armed by resetCounters(), disarmed by
    // snapshotDetail(). Written from the UI thread (Choreographer) and the
    // frame-metrics handler thread, hence the lock.
    //
    // FrameMetrics visibility (`fmSeen`): Android delivers one
    // OnFrameMetricsAvailable callback per *actually rendered* window
    // frame, while Choreographer ticks for every vsync the app posts.
    // Many JS commits coalesce into a single draw (and fully offscreen
    // views produce none), so `fmCount << intervalCount` is expected —
    // e.g. 20 rendered frames vs 293 vsync intervals in the observed
    // 5 s flood — and is not listener-attachment loss. The listener is
    // attached once in onCreate before any flood arms the counters, so
    // the first post-arm rendered frame is always captured.
    private val lock = Any()
    private var armed = false
    private var testFrames = 0L
    private val intervalsUs = IntArray(MAX_SAMPLES)
    private var intervalCount = 0
    private var fmSeen = 0L
    private val fmTotalUs = IntArray(MAX_SAMPLES)
    private val fmDeadlineUs = IntArray(MAX_SAMPLES)
    private var fmCount = 0

    private var metricsWindow: Window? = null
    private var metricsThread: HandlerThread? = null
    private var metricsListener: Window.OnFrameMetricsAvailableListener? = null

    fun start(display: Display?) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && display != null) {
            val hz = display.refreshRate
            if (hz > 0f) periodNs = (1_000_000_000.0 / hz).toLong()
        }
        // Foreground re-arm: only resumes an in-flight measurement.
        if (!measuring) return
        val choreographer = Choreographer.getInstance()
        choreographer.removeFrameCallback(this)
        choreographer.postFrameCallback(this)
    }

    /**
     * Pause sampling without detaching: unregister the frame callback so
     * vsync ticks (and the 2 s log spam) stop while the activity is in
     * the background. [start] re-arms on the next foreground.
     */
    fun pause() {
        Choreographer.getInstance().removeFrameCallback(this)
        lastFrame = 0L
    }

    fun stop() {
        Choreographer.getInstance().removeFrameCallback(this)
        val listener = metricsListener ?: return
        metricsWindow?.removeOnFrameMetricsAvailableListener(listener)
        metricsListener = null
        metricsWindow = null
        metricsThread?.quitSafely()
        metricsThread = null
    }

    /**
     * Attach the FrameMetrics listener on its own handler thread so the
     * callback never runs on the UI thread. Call once after [start].
     */
    fun attach(window: Window) {
        val thread = HandlerThread("mesa-frame-metrics")
        thread.start()
        val listener = Window.OnFrameMetricsAvailableListener { _, metrics, _ ->
            synchronized(lock) {
                if (armed) {
                    fmSeen += 1
                    if (fmCount < MAX_SAMPLES &&
                    metrics.getMetric(FrameMetrics.FIRST_DRAW_FRAME) != 1L
                ) {
                    fmTotalUs[fmCount] =
                        (metrics.getMetric(FrameMetrics.TOTAL_DURATION) / 1000).toInt()
                    fmDeadlineUs[fmCount] =
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                            (metrics.getMetric(FrameMetrics.DEADLINE) / 1000).toInt()
                        } else {
                            0
                        }
                    fmCount += 1
                    }
                }
            }
        }
        metricsWindow = window
        metricsThread = thread
        metricsListener = listener
        window.addOnFrameMetricsAvailableListener(listener, Handler(thread.looper))
    }

    /**
     * Arm a fresh capture window (Full Device Self-Test frame flood).
     * Main-thread confined like [doFrame]: callers route through the UI
     * thread.
     */
    fun resetCounters() {
        measuring = true
        lastLogMs = SystemClock.elapsedRealtime()
        frames = 0
        Choreographer.getInstance().removeFrameCallback(this)
        Choreographer.getInstance().postFrameCallback(this)
        synchronized(lock) {
            testFrames = 0
            intervalCount = 0
            fmSeen = 0
            fmCount = 0
            lastFrame = 0
            armed = true
        }
    }

    /**
     * Disarm and render the raw capture as one detail string:
     * `frames=<n> hz=<f> iv_us=<csv> fm_total_us=<csv> fm_deadline_us=<csv>`.
     * Main-thread confined.
     */
    fun snapshotDetail(display: Display?): String {
        measuring = false
        Choreographer.getInstance().removeFrameCallback(this)
        synchronized(lock) {
            armed = false
            val hz = display?.refreshRate ?: 0f
            val hzText = "%.1f".format(Locale.US, hz)
            return "frames=$testFrames hz=$hzText iv_us=${csv(intervalsUs, intervalCount)}" +
                " fm_seen=$fmSeen fm_total_us=${csv(fmTotalUs, fmCount)}" +
                " fm_deadline_us=${csv(fmDeadlineUs, fmCount)}"
        }
    }

    private fun csv(values: IntArray, count: Int): String {
        val out = StringBuilder()
        for (index in 0 until count) {
            if (index > 0) out.append(',')
            out.append(values[index])
        }
        return out.toString()
    }

    override fun doFrame(frameTimeNanos: Long) {
        if (lastFrame != 0L) {
            frames += 1
            synchronized(lock) {
                if (armed) {
                    testFrames += 1
                    if (intervalCount < MAX_SAMPLES) {
                        intervalsUs[intervalCount] =
                            ((frameTimeNanos - lastFrame) / 1000).toInt()
                        intervalCount += 1
                    }
                }
            }
        }
        lastFrame = frameTimeNanos
        maybeLog()
        Choreographer.getInstance().postFrameCallback(this)
    }

    private fun maybeLog() {
        // Telemetry only exists for a running capture: never log outside the
        // measurement window, so a foregrounded app produces no 2 s spam.
        if (!measuring) return
        val now = SystemClock.elapsedRealtime()
        if (now - lastLogMs < LOG_INTERVAL_MS) return
        Log.i(TAG, "choreographer frames=$frames periodNs=$periodNs")
        frames = 0
        lastLogMs = now
    }

    companion object {
        private const val TAG = "MesaSpike"
        private const val LOG_INTERVAL_MS = 2000L
        private const val DEFAULT_PERIOD_NS = 16_666_667L
        private const val MAX_SAMPLES = 2048
    }
}
