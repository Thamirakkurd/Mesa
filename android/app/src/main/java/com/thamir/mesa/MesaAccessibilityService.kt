package com.thamir.mesa

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Path
import android.media.AudioManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
import android.provider.AlarmClock
import android.util.Base64
import android.view.Display
import android.view.KeyEvent
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import androidx.annotation.RequiresApi
import com.thamir.mesa.driver.ScreenState
import java.io.ByteArrayOutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * Mesa's hands on phones where Shizuku is not running.
 *
 * It answers the same one-line commands as the Shizuku driver (see
 * `driver/Main.java`): reading the screen, tapping, typing, keys, opening apps
 * and screenshots. Rust decides what to do; nothing here does.
 *
 * It only listens to every screen change while Mesa is using it. Otherwise it
 * would cost battery all day.
 */
class MesaAccessibilityService : AccessibilityService() {

    private val screen = ScreenState(object : ScreenState.Source {
        override fun windows(displayId: Int): List<AccessibilityWindowInfo> = windows
        override fun activeRoot(): AccessibilityNodeInfo? = rootInActiveWindow
        override fun refresh() {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) clearCache()
        }
        override fun isApp(name: String) = PhoneApps.isApp(name)
    })
    private val thread = HandlerThread("mesa-a11y").apply { start() }
    private val handler = Handler(thread.looper)

    /** Screenshots are slow, so they never stand in the way of a tap. */
    private val cameraThread = HandlerThread("mesa-a11y-frames").apply { start() }
    private val camera = Handler(cameraThread.looper)

    @Volatile
    private var listening = false
    private val goIdle = Runnable { listen(false) }

    @Volatile
    private var noticePending = false

    /** The last [ScreenState.moves] that was told. */
    private var moved = 0L

    /** Upper edge of the keyboard, as last told to the floating assistant. */
    private var keyboard = 0
    private val sendNotice = Runnable {
        noticePending = false
        MesaNative.nativePilotAction("a11y_changed\t${screen.version()}")
        val edge = screen.keyboard()
        if (edge != keyboard) {
            keyboard = edge
            mainExecutor.execute { AssistantDockOverlay.get(this).setKeyboard(edge) }
        }
    }

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
        reportState()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        screen.onEvent(event)
        if (!listening) return
        // Not on the thread of the other notices, which may be reading a page for seconds.
        val moves = screen.moves()
        if (moves != moved) {
            moved = moves
            MesaNative.nativePilotAction("a11y_moved\t$moves")
        }
        if (!noticePending) {
            noticePending = true
            handler.postDelayed(sendNotice, NOTICE_GAP_MS)
        }
    }

    override fun onInterrupt() {
        // Nothing is spoken or vibrated, so there is nothing to interrupt.
    }

    override fun onUnbind(intent: Intent?): Boolean {
        disconnected()
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        disconnected()
        thread.quitSafely()
        cameraThread.quitSafely()
        super.onDestroy()
    }

    private fun disconnected() {
        if (instance === this) {
            instance = null
            mainExecutor.execute { ClearPane.serviceGone() }
            reportState()
        }
    }

    /** Run one command from Rust and send its answer back under the same id. */
    fun submit(id: String, command: String) {
        val worker = if (command.startsWith("FRAME ")) camera else handler
        worker.post {
            if (worker === handler) wake()
            val answer = try {
                val parts = command.split(' ')
                screen.lockApps(PhoneApps.locked)
                screen.refusal(parts.toTypedArray()) ?: run(parts)
            } catch (err: Exception) {
                "ERR ${err.message ?: err.javaClass.simpleName}".replace('\n', ' ')
            }
            reply(id, answer)
        }
    }

    /** Listen to screen changes from now until Mesa has been quiet for a while. */
    private fun wake() {
        if (!listening) {
            listen(true)
            screen.forgetWindows()
            // The starting point for the changes that follow.
            sendNotice.run()
        }
        handler.removeCallbacks(goIdle)
        handler.postDelayed(goIdle, IDLE_AFTER_MS)
    }

    private fun listen(on: Boolean) {
        listening = on
        val info = serviceInfo ?: return
        info.eventTypes =
            if (on) ScreenState.CHANGE_EVENTS else AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED
        info.notificationTimeout = if (on) 0 else IDLE_EVENT_GAP_MS
        serviceInfo = info
    }

    private fun run(parts: List<String>): String = when (parts[0]) {
        "TREE" -> "TREE " + screen.dump(0)
        "TEXT" -> "TEXT " + screen.texts(0, parts.getOrNull(2) == "1")
        "TAP" -> {
            screen.onPress(parts[1].toFloat().toInt(), parts[2].toFloat().toInt())
            touch(point(parts, 1), TAP_MS)
        }
        "DOUBLE_TAP" -> {
            val spot = Path().apply { moveTo(parts[1].toFloat(), parts[2].toFloat()) }
            gesture(
                GestureDescription.Builder()
                    .addStroke(GestureDescription.StrokeDescription(spot, 0, TAP_MS))
                    .addStroke(GestureDescription.StrokeDescription(spot, DOUBLE_TAP_GAP_MS, TAP_MS))
                    .build(),
                DOUBLE_TAP_GAP_MS + TAP_MS,
            )
        }
        "SWIPE" -> {
            val path = point(parts, 1)
            if (parts[1] != parts[3] || parts[2] != parts[4]) {
                path.lineTo(parts[3].toFloat(), parts[4].toFloat())
            }
            touch(path, parts[5].toLong().coerceIn(20, 10_000))
        }
        "TRACE" -> {
            val path = point(parts, 3)
            for (at in 5 until parts.size - 1 step 2) {
                path.lineTo(parts[at].toFloat(), parts[at + 1].toFloat())
            }
            touch(path, parts[1].toLong().coerceIn(20, 10_000))
        }
        "KEY" -> key(parts[1].toInt())
        "SET_TEXT" -> {
            val text = String(Base64.decode(parts[1], Base64.DEFAULT), Charsets.UTF_8)
            val box = screen.awaitBox(0)
            done(box != null && ScreenState.write(box, text), "no text box took the text")
        }
        "OPEN" -> {
            val intent = packageManager.getLaunchIntentForPackage(parts[1])
            if (intent == null) "ERR ${parts[1]} cannot be opened" else open(intent)
        }
        "INTENT" -> {
            val data = String(Base64.decode(parts.getOrElse(2) { "" }, Base64.DEFAULT), Charsets.UTF_8)
            when {
                // Only Mesa writes these, to give the clock app its numbers.
                parts[1] in CLOCK_ACTIONS -> {
                    val extras = Intent.parseUri(data, Intent.URI_INTENT_SCHEME).extras
                    open(Intent(parts[1]).putExtras(extras ?: Bundle()))
                }
                data.isEmpty() -> open(Intent(parts[1]))
                else -> open(Intent(parts[1], Uri.parse(data)))
            }
        }
        "FRAME" -> frame(parts[1].toInt(), parts[2].toInt())
        // A locked app was answered before.
        "FRONT" -> "OK"
        else -> "ERR ${parts[0]} needs Shizuku"
    }

    private fun done(ok: Boolean, reason: String) = if (ok) "OK" else "ERR $reason"

    private fun point(parts: List<String>, at: Int) =
        Path().apply { moveTo(parts[at].toFloat(), parts[at + 1].toFloat()) }

    private fun touch(path: Path, durationMs: Long): String = gesture(
        GestureDescription.Builder()
            .addStroke(GestureDescription.StrokeDescription(path, 0, durationMs))
            .build(),
        durationMs,
    )

    /** Play a gesture and wait until it is over. */
    private fun gesture(gesture: GestureDescription, durationMs: Long): String {
        val finished = CountDownLatch(1)
        val outcome = AtomicReference("ERR the touch did not finish")
        val callback = object : GestureResultCallback() {
            override fun onCompleted(description: GestureDescription?) {
                outcome.set("OK")
                finished.countDown()
            }

            override fun onCancelled(description: GestureDescription?) {
                outcome.set("ERR the touch was interrupted")
                finished.countDown()
            }
        }
        // The camera thread is used for the callback, since this one is waiting.
        if (!dispatchGesture(gesture, callback, camera)) return "ERR Android refused the touch"
        finished.await(durationMs + GESTURE_GRACE_MS, TimeUnit.MILLISECONDS)
        return outcome.get()
    }

    private fun key(code: Int): String {
        val action = when (code) {
            KeyEvent.KEYCODE_BACK -> GLOBAL_ACTION_BACK
            KeyEvent.KEYCODE_HOME -> GLOBAL_ACTION_HOME
            KeyEvent.KEYCODE_APP_SWITCH -> GLOBAL_ACTION_RECENTS
            KeyEvent.KEYCODE_NOTIFICATION -> GLOBAL_ACTION_NOTIFICATIONS
            KeyEvent.KEYCODE_POWER, KeyEvent.KEYCODE_SLEEP -> GLOBAL_ACTION_LOCK_SCREEN
            KeyEvent.KEYCODE_SYSRQ -> GLOBAL_ACTION_TAKE_SCREENSHOT
            else -> null
        }
        if (action != null) return done(performGlobalAction(action), "Android refused the key")
        val audio = getSystemService(AudioManager::class.java)
        val volume = when (code) {
            KeyEvent.KEYCODE_VOLUME_UP -> AudioManager.ADJUST_RAISE
            KeyEvent.KEYCODE_VOLUME_DOWN -> AudioManager.ADJUST_LOWER
            KeyEvent.KEYCODE_VOLUME_MUTE -> AudioManager.ADJUST_TOGGLE_MUTE
            else -> null
        }
        return when {
            volume != null -> {
                // Left to choose, Android only shows the slider while nothing plays.
                audio.adjustStreamVolume(
                    AudioManager.STREAM_MUSIC,
                    volume,
                    AudioManager.FLAG_SHOW_UI,
                )
                "OK"
            }
            code in MEDIA_KEYS -> {
                audio.dispatchMediaKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, code))
                audio.dispatchMediaKeyEvent(KeyEvent(KeyEvent.ACTION_UP, code))
                "OK"
            }
            code == KeyEvent.KEYCODE_ENTER -> done(pressEnter(), "no text box has the cursor")
            code == KeyEvent.KEYCODE_DEL -> done(deleteLast(), "no text box has the cursor")
            else -> "ERR this key needs Shizuku"
        }
    }

    private fun pressEnter(): Boolean {
        val box = screen.focusedBox(0) ?: return false
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
            box.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id)
        ) {
            return true
        }
        return box.isMultiLine && ScreenState.write(box, "${ScreenState.written(box)}\n")
    }

    private fun deleteLast(): Boolean {
        val box = screen.focusedBox(0) ?: return false
        val text = ScreenState.written(box)
        if (text.isEmpty()) return true
        // Remove one visible character, also when it is an emoji of several parts.
        val edges = java.text.BreakIterator.getCharacterInstance()
        edges.setText(text)
        edges.last()
        return ScreenState.write(box, text.substring(0, edges.previous().coerceAtLeast(0)))
    }

    private fun open(intent: Intent): String {
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (intent.component?.packageName == SETTINGS ||
            intent.action?.startsWith("android.settings.") == true
        ) {
            // Settings would come back on whatever page was left open.
            intent.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TASK)
        }
        startActivity(intent)
        return "OK"
    }

    private fun frame(maxEdge: Int, quality: Int): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return "ERR screenshots need Android 11"
        var shot = takeShot()
        if (shot.second == ERROR_TAKE_SCREENSHOT_INTERVAL_TIME_SHORT) {
            // Android allows about three screenshots a second.
            SystemClock.sleep(SHOT_GAP_MS)
            shot = takeShot()
        }
        val full = shot.first ?: return "ERR Android refused the screenshot (${shot.second})"
        val scale = minOf(1f, maxEdge.toFloat() / maxOf(full.width, full.height))
        val width = maxOf(1, Math.round(full.width * scale))
        val height = maxOf(1, Math.round(full.height * scale))
        val small = Bitmap.createScaledBitmap(full, width, height, true)
        val jpeg = ByteArrayOutputStream(64 * 1024)
        small.compress(Bitmap.CompressFormat.JPEG, quality.coerceIn(30, 95), jpeg)
        if (small !== full) small.recycle()
        full.recycle()
        return "FRAME $width $height " + Base64.encodeToString(jpeg.toByteArray(), Base64.NO_WRAP)
    }

    /** One screenshot, or the error code Android gave. */
    @RequiresApi(Build.VERSION_CODES.R)
    private fun takeShot(): Pair<Bitmap?, Int> {
        val finished = CountDownLatch(1)
        val result = AtomicReference<Pair<Bitmap?, Int>>(null to 0)
        takeScreenshot(
            Display.DEFAULT_DISPLAY,
            { it.run() },
            object : TakeScreenshotCallback {
                override fun onSuccess(shot: ScreenshotResult) {
                    val bitmap = shot.hardwareBuffer.use { buffer ->
                        Bitmap.wrapHardwareBuffer(buffer, shot.colorSpace)
                            ?.copy(Bitmap.Config.ARGB_8888, false)
                    }
                    result.set(bitmap to 0)
                    finished.countDown()
                }

                override fun onFailure(errorCode: Int) {
                    result.set(null to errorCode)
                    finished.countDown()
                }
            },
        )
        finished.await(SHOT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        return result.get()
    }

    companion object {
        /** `KeyEvent.isMediaSessionKey` needs Android 12. */
        private val CLOCK_ACTIONS =
            setOf(AlarmClock.ACTION_SET_ALARM, AlarmClock.ACTION_SET_TIMER)
        private val MEDIA_KEYS = setOf(
            KeyEvent.KEYCODE_MEDIA_PLAY,
            KeyEvent.KEYCODE_MEDIA_PAUSE,
            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE,
            KeyEvent.KEYCODE_MEDIA_STOP,
            KeyEvent.KEYCODE_MEDIA_NEXT,
            KeyEvent.KEYCODE_MEDIA_PREVIOUS,
            KeyEvent.KEYCODE_MEDIA_FAST_FORWARD,
            KeyEvent.KEYCODE_MEDIA_REWIND,
        )

        private const val SETTINGS = "com.android.settings"
        private const val TAP_MS = 40L
        private const val DOUBLE_TAP_GAP_MS = 120L
        private const val GESTURE_GRACE_MS = 1_500L
        private const val NOTICE_GAP_MS = 12L
        private const val IDLE_AFTER_MS = 30_000L
        private const val IDLE_EVENT_GAP_MS = 100L
        private const val SHOT_GAP_MS = 350L
        private const val SHOT_TIMEOUT_MS = 2_000L

        @Volatile
        private var instance: MesaAccessibilityService? = null

        /** Its windows may lie over every app and still let touches through. */
        fun context(): Context? = instance

        /** Tell Rust whether the user has this service turned on. */
        fun reportState() {
            // The service can run while Mesa is closed. Mesa asks again when it starts.
            if (MesaService.running) {
                MesaNative.nativePilotAction("a11y_state\t${if (instance != null) 1 else 0}")
            }
        }

        /** Handle the host request `a11y` with the payload `<id>\t<command>`. */
        fun submit(payload: String) {
            val id = payload.substringBefore('\t')
            val service = instance
            if (service == null) {
                reply(id, "ERR the accessibility service is off")
            } else {
                service.submit(id, payload.substringAfter('\t'))
            }
        }

        private fun reply(id: String, answer: String) =
            MesaNative.nativePilotAction("a11y_reply\t$id\t$answer")
    }
}
