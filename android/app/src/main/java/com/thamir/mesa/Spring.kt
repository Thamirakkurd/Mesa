package com.thamir.mesa

import kotlin.math.abs
import kotlin.math.min

/**
 * A value on a spring. Unlike a fixed curve it keeps its speed when its goal changes on the
 * way, and it can take over the speed of a finger.
 */
internal class Spring(private val pull: Float = LIVELY, private val damping: Float = 0.72f) {
    var at = 0f
        private set
    var goal = 0f
    var speed = 0f

    val resting: Boolean
        get() = at == goal && speed == 0f

    fun jump(to: Float) {
        at = to
        goal = to
        speed = 0f
    }

    fun step(seconds: Float) {
        var left = min(seconds, LONGEST)
        while (left > 0f) {
            val dt = min(left, SLICE)
            speed += (pull * pull * (goal - at) - 2f * damping * pull * speed) * dt
            at += speed * dt
            left -= dt
        }
        if (abs(goal - at) < NEAR && abs(speed) < SLOW) jump(goal)
    }

    companion object {
        /** The page's `--spring`: a little too far after a quarter of a second, then back. */
        const val LIVELY = 19.5f

        /** For the way small: quick and without a bounce. */
        const val FIRM = 26f
        private const val SLICE = 0.004f

        /** After a pause of the whole phone, go on where it was instead of jumping. */
        private const val LONGEST = 0.034f
        private const val NEAR = 0.4f
        private const val SLOW = 12f
    }
}
