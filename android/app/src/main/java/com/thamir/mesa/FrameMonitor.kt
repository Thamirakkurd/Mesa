package com.thamir.mesa

import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.Choreographer
import android.view.Display

/** Counts frames and jank during the IME animation stress test. */
class FrameMonitor : Choreographer.FrameCallback {
    private var frames = 0L
    private var janky = 0L
    // Self-test counters: never zeroed by the 2 s log window below.
    private var testFrames = 0L
    private var testJanky = 0L
    private var lastFrame = 0L
    private var periodNs = DEFAULT_PERIOD_NS
    private var lastLogMs = SystemClock.elapsedRealtime()

    fun start(display: Display?) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && display != null) {
            val hz = display.refreshRate
            if (hz > 0f) periodNs = (1_000_000_000.0 / hz).toLong()
        }
        Choreographer.getInstance().postFrameCallback(this)
    }

    fun stop() {
        Choreographer.getInstance().removeFrameCallback(this)
    }

    /**
     * Zero the counters (Full Device Self-Test frame flood). Main-thread
     * confined like [doFrame]: callers route through the UI thread.
     */
    fun resetCounters() {
        testFrames = 0
        testJanky = 0
        lastFrame = 0
    }

    /** Current `(frames, janky)` since the last reset. Main-thread confined. */
    fun snapshot(): Pair<Long, Long> = Pair(testFrames, testJanky)

    override fun doFrame(frameTimeNanos: Long) {
        if (lastFrame != 0L) {
            val late = frameTimeNanos - lastFrame > 2 * periodNs
            frames += 1
            testFrames += 1
            if (late) {
                janky += 1
                testJanky += 1
            }
        }
        lastFrame = frameTimeNanos
        maybeLog()
        Choreographer.getInstance().postFrameCallback(this)
    }

    private fun maybeLog() {
        val now = SystemClock.elapsedRealtime()
        if (now - lastLogMs < LOG_INTERVAL_MS) return
        Log.i(TAG, "choreographer frames=$frames janky=$janky periodNs=$periodNs")
        frames = 0
        janky = 0
        lastLogMs = now
    }

    companion object {
        private const val TAG = "MesaSpike"
        private const val LOG_INTERVAL_MS = 2000L
        private const val DEFAULT_PERIOD_NS = 16_666_667L
    }
}
