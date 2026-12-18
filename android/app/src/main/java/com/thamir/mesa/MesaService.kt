package com.thamir.mesa

import android.Manifest
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.io.File

/** Bridge from the native daemon's outbound pump to the current renderer. */
interface FrameSink {
    fun onFrame(frame: ByteArray)
    fun onCrashRequested()
    fun onHostEvent(kind: Int, value: Int)
    fun onHostRequest(kind: String, payload: String)
}

class MesaService : Service() {
    private lateinit var keeper: SessionKeeper
    private lateinit var pilotNotifier: PilotProgressNotifier

    /**
     * Set when the task was removed while a run was live: the service
     * stays up for the run, then stops itself once the last run ends
     * (see [stopIfTaskRemovedAndIdle]). Cleared on the next explicit
     * start command (the user relaunched the app).
     */
    @Volatile
    private var taskRemovedPendingStop = false

    /** The run whose Hands-free microphone is recording, or null when idle. */
    @Volatile
    private var micRunId: String? = null
    /** The run the microphone may be prepared for. A late grant for another run is ignored. */
    private var sessionMicRun: String? = null

    /** Screen-off receiver for the Hands-free run; null when no run listens. */
    private var lockReceiver: BroadcastReceiver? = null

    override fun onCreate() {
        super.onCreate()
        val channel = NotificationChannelCompat
            .Builder(CHANNEL_ID, NotificationManagerCompat.IMPORTANCE_LOW)
            .setName("Mesa runtime")
            .build()
        NotificationManagerCompat.from(this).createNotificationChannel(channel)
        // Daemon alerts need their own, non-muted channel: the FGS channel is
        // IMPORTANCE_LOW so its runtime notification stays quiet.
        val alerts = NotificationChannelCompat
            .Builder(ALERT_CHANNEL_ID, NotificationManagerCompat.IMPORTANCE_DEFAULT)
            .setName("Mesa alerts")
            .build()
        NotificationManagerCompat.from(this).createNotificationChannel(alerts)
        // Live pilot progress gets its own channel (Mesa Pilot / mesa_pilot).
        pilotNotifier = PilotProgressNotifier(this)
        pilotNotifier.ensureChannel()

        keeper = SessionKeeper(this, CHANNEL_ID)
        promoteForeground(0)

        // Report the concrete flavor id before the daemon exists so the
        // `.dev` `rish` script is generated correctly from the first boot;
        // the JNI layer buffers it until daemon creation. The call after
        // nativeStart re-applies it once the daemon is live.
        MesaNative.nativeSetAppId(BuildConfig.APPLICATION_ID)
        // A previous instance's teardown runs off-main (see onDestroy); give
        // it a bounded moment so the new daemon never races the old one.
        stopThread?.let {
            try {
                it.join(STOP_JOIN_MS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }
        MesaNative.nativeStart(this, File(filesDir, "mesa.db").absolutePath)
        MesaNative.nativeSetAppId(BuildConfig.APPLICATION_ID)
        running = true
        // A command given before the daemon existed is delivered now, in order, and
        // a floating mic left on comes back without waiting for any screen.
        AssistantEvents.flush()
        FloatingMic.restore(this)
        // Keys are decrypted by AndroidKeyStore on the host and loaded into the
        // daemon's in-memory vault; they never enter SQLite or a daemon frame.
        // Decryption can block for hundreds of ms (secure-element round-trip),
        // so it runs off the main thread. The results are applied in ONE batch
        // on the main thread, and the Activity does not attach a client until
        // `keysLoaded` flips (see MainActivity.attach): the first AppSnapshot
        // therefore already reports has_api_key, early shells get GH_TOKEN, and
        // no client sees N intermediate publishes.
        keysLoaded = false
        persistedDuringLoad.clear()
        Thread {
            var loaded: Map<String, String> = emptyMap()
            try {
                loaded = ProviderKeyStore.loadAll(this)
                // Best-effort removal of a stale OAuth entry left by an
                // older build.
                if (loaded.containsKey("gemini_oauth")) {
                    try {
                        ProviderKeyStore.put(this, "gemini_oauth", "")
                    } catch (err: Exception) {
                        Log.w(TAG, "stale OAuth key cleanup failed: ${err.javaClass.simpleName}")
                    }
                }
            } catch (err: Exception) {
                Log.w(TAG, "provider key load failed: ${err.javaClass.simpleName}")
            }
            val batch = loaded
            Handler(Looper.getMainLooper()).post {
                for ((id, key) in batch) {
                    // A key the user saved meanwhile (onPersistProviderKey)
                    // is newer than this decrypted snapshot: never overwrite.
                    if (id == "gemini_oauth" || persistedDuringLoad.contains(id)) continue
                    MesaNative.nativeSetProviderKey(id, key)
                }
                persistedDuringLoad.clear()
                keysLoaded = true
            }
        }.start()
        // nativeStart creates the daemon; report lifecycle flags now, because
        // the Activity's earlier onStart/onResume reports were dropped while
        // global::current() was still None.
        MesaNative.nativeReportHostStatus(true, HostStatusProbe.isBatteryExempt(this), true)
        RootfsInstaller.installAsync(this)
        HostStatusProbe.forwardLatestExitReason(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // An explicit start (relaunch / notification action) cancels
        // any pending swipe-away stop.
        taskRemovedPendingStop = false
        val action = intent?.action
        if (action != ACTION_STOP) {
            promoteForeground(activeSessions)
        }
        when (action) {
            // The Activity asked for the permission and got it: prepare only.
            ACTION_SESSION_MIC_PREPARE -> prepareSessionMic(
                intent?.getStringExtra(EXTRA_RUN_ID).orEmpty(),
            )
            ACTION_STOP -> {
                // Teardown blocks until the process group is reaped; never on main.
                Thread { MesaNative.nativeStopSessions(); stopSelf() }.start()
            }
            // Pilot notification/pill actions: Rust owns the decision, the
            // JNI call itself is a non-blocking actor hop.
            ACTION_PILOT_STOP -> MesaNative.nativePilotAction("stop")
            ACTION_PILOT_BACK -> MesaNative.nativePilotAction("back_to_mesa")
        }
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // A live agent/pilot run keeps the service (and its WakeLock) up
        // even when the task is swiped away; the pending stop then
        // fires from the host-event edges when the last run ends
        // (stopIfTaskRemovedAndIdle), instead of stranding the service.
        // An enabled floating mic is the person's own choice to keep Mesa running
        // after the chat is closed, so closing the chat never removes it. Turning
        // the mic off, or Stop in the notification, ends the service as before.
        if (FloatingMic.wanted(this)) {
            taskRemovedPendingStop = false
        } else if (activeSessions == 0 && !keeper.pilotActive) {
            stopSelf()
        } else {
            taskRemovedPendingStop = true
        }
        super.onTaskRemoved(rootIntent)
    }

    /**
     * After a swipe-away during a live run, stop once nothing is live
     * any more. Called on the `pilotActive` / session-count edges;
     * returns true when it stopped the service.
     */
    private fun stopIfTaskRemovedAndIdle(): Boolean {
        if (!taskRemovedPendingStop) return false
        if (activeSessions > 0 || keeper.pilotActive) return false
        if (FloatingMic.wanted(this)) {
            taskRemovedPendingStop = false
            return false
        }
        taskRemovedPendingStop = false
        stopSelf()
        return true
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        releaseSessionMic()
        PilotSpeaker.shutdown()
        PilotOverlay.hide(this)
        PilotOverlay.hideAllLive(this)
        FloatingMic.hide(this)
        if (::pilotNotifier.isInitialized) pilotNotifier.clear()
        keeper.release()
        liveRunActive = false
        running = false
        keysLoaded = false
        // nativeStop blocks until the daemon is reaped (2.5 s+); never on main.
        stopThread = Thread({ MesaNative.nativeStop() }, "mesa-native-stop").also {
            it.isDaemon = true
            it.start()
        }
        super.onDestroy()
    }

    /** Called from a permanently attached native JVM daemon thread. */
    fun onDaemonFrame(frame: ByteArray) {
        sink?.onFrame(frame)
    }

    /** Called from the daemon when the UI requests a synthetic renderer crash. */
    fun onRendererCrashRequested() {
        sink?.onCrashRequested()
    }

    /** Called from the native daemon when a host side-effect is requested. */
    fun onHostRequest(kind: String, payload: String) {
        // The assistant never depends on a renderer: its requests are handled
        // here, with or without a sink, and never reach the WebView.
        if (AssistantHostRequests.handles(kind)) {
            AssistantHostRequests.handle(applicationContext, kind, payload)
            return
        }
        // Notifications must not depend on a live renderer: onDestroy clears
        // the Activity's sink, so handle these two kinds here first.
        when (kind) {
            "notify" -> {
                // Daemon sends "title\nbody"; no JSON or extra fields.
                val parts = payload.split('\n', limit = 2)
                if (parts.size == 2) onNotify(parts[0], parts[1])
            }
            "clear_notifications" -> onClearNotifications()
            // Live pilot progress must not depend on a live renderer either:
            // the notification and the pill are rendered here, without a sink.
            "pilot_status" -> onPilotStatus(payload)
            "pilot_clear" -> {
                pilotNotifier.clear()
                PilotOverlay.hide(this)
            }
            "pilot_overlay_hide" -> PilotOverlay.suppressForCapture(this)
            "pilot_overlay_show" -> PilotOverlay.resumeAfterCapture(this)
            "pilot_overlay" -> onPilotOverlayToggle(payload)
            // Pilot Live (Preview): Rust owns the run; these only draw and report.
            "pilot_live_show" -> PilotOverlay.showLive(this, payload)
            "pilot_live_hide" -> PilotOverlay.hideLive(this, payload)
            "pilot_live_outline" -> PilotOverlay.drawLiveOutline(this, payload)
            // The assistant's own flashed outline: same ring, no second pill,
            // and never the session outline's view.
            "assistant_outline" -> PilotOverlay.drawAssistantOutline(this, payload)
            "assistant_outline_clear" -> PilotOverlay.clearAssistantOutline(this, payload)
            // Pilot Live session: same ownership rules; presses come back as
            // `session_<verb>:<run>` through MesaNative.nativePilotAction.
            "pilot_session_show" -> PilotOverlay.showSession(this, payload)
            "pilot_session_note" -> PilotOverlay.updateSessionNote(payload)
            "pilot_session_hide" -> PilotOverlay.hideSession(this, payload)
            "pilot_session_outline" -> PilotOverlay.drawSessionOutline(this, payload)
            "pilot_session_outline_clear" -> PilotOverlay.clearSessionOutline(this, payload)
            // Hands-free microphone, in the order Rust drives it: prepare (permission
            // and service, no audio), start (recorder, after binding and consent),
            // release (recorder only, on Pause) and stop (everything, on run end).
            "pilot_session_mic_prepare" -> requestSessionMic(payload)
            "pilot_session_mic_start" -> beginSessionMic(payload)
            "pilot_session_mic_release" -> PilotSessionMic.stop()
            "pilot_session_mic_stop" -> stopSessionMic()
            // Speak results: one verified outcome as `run\ntext`, and its stop.
            "pilot_speak" -> PilotSpeaker.speak(this, payload)
            "pilot_speak_stop" -> PilotSpeaker.stop()
            // Settings asks whether Android already allows the microphone. It never prompts.
            "speech_mic_status" -> MesaNative.nativeSpeechEvent("mic_status", micStatusAnswer())
            // Full Device Self-Test Keystore probe: handled here (like
            // notify) so it survives a destroyed Activity; the crypto runs
            // on a background thread (see runKeystoreSelfTest).
            "selftest_keystore" -> runKeystoreSelfTest()
            else -> sink?.onHostRequest(kind, payload)
        }
    }

    /** Run the Keystore sentinel probe off the native callback thread. */
    private fun runKeystoreSelfTest() {
        Thread {
            val failure = ProviderKeyStore.selfTest()
            if (failure == null) {
                MesaNative.nativeDeviceSelfTestResult(
                    "keystore",
                    true,
                    "sentinel encrypt/read/delete ok",
                )
            } else {
                MesaNative.nativeDeviceSelfTestResult("keystore", false, failure)
            }
        }.start()
    }

    /** Called from a permanently attached native JVM daemon thread. */
    fun onHostEvent(kind: Int, value: Int) {
        when (kind) {
            HOST_EVENT_SESSIONS -> onSessions(value)
            HOST_EVENT_REQUEST_BATTERY_EXEMPTION -> sink?.onHostEvent(kind, value)
            HOST_EVENT_PILOT_ACTIVE -> onPilotActive(value)
            else -> Log.i(TAG, "unhandled host event $kind=$value")
        }
    }

    /**
     * Apply Rust's agent-run keep-alive edge (`1` = a generation, harness
     * or self-test run started, `0` = the last one ended). Thin boolean
     * handling only: the keeper re-evaluates the WakeLock, and the ongoing
     * foreground notification is re-posted so it shows "Agent running"
     * before `launch_app` can background Mesa — and the idle text again
     * once the run ends, instead of stranding a stale label.
     */
    private fun foregroundServiceType(): Int {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return 0
        var type = ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        // The microphone type is held only while a Hands-free run records, so
        // Android 14+ lets the capture continue from the background.
        if (micRunId != null) type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        return type
    }

    /** Promote to the foreground. False when the system refused it. */
    private fun promoteForeground(sessionCount: Int): Boolean {
        val notification = keeper.buildNotification(sessionCount)
        try {
            ServiceCompat.startForeground(
                this,
                NOTIFICATION_ID,
                notification,
                foregroundServiceType(),
            )
            return true
        } catch (err: SecurityException) {
            Log.w(TAG, "cannot promote foreground: ${err.javaClass.simpleName}")
            postNotificationFallback(notification)
        } catch (err: IllegalStateException) {
            // Covers Android 12+/14+ ForegroundServiceStartNotAllowedException.
            Log.w(TAG, "cannot promote foreground: ${err.javaClass.simpleName}")
            postNotificationFallback(notification)
        }
        return false
    }

    /**
     * Hands-free microphone prepare from Rust. Without the permission, the
     * Activity is asked to prompt; with no Activity, the run is refused. The run
     * becomes the only one a late grant may prepare.
     */
    private fun requestSessionMic(run: String) {
        if (run.isEmpty()) return
        sessionMicRun = run
        if (PilotSessionMic.permitted(this)) {
            prepareSessionMic(run)
            return
        }
        val activity = sink
        // The assistant's visible surface asks for the permission itself, before it
        // asks Rust to listen. If it is gone now, the answer is simply no.
        if (activity == null || run.startsWith("assist-")) {
            MesaNative.nativePilotAction("session_mic_denied:$run")
        } else {
            activity.onHostRequest("pilot_session_mic_prompt", run)
        }
    }

    /**
     * Promote the service with the microphone type, register the screen-off
     * receiver and report readiness. Records nothing. A grant for any run other
     * than the current one changes nothing.
     */
    private fun prepareSessionMic(run: String) {
        if (run.isEmpty() || run != sessionMicRun) {
            Log.i(TAG, "ignoring a microphone grant for a run that is not current")
            return
        }
        micRunId = run
        if (!promoteForeground(activeSessions)) {
            micRunId = null
            MesaNative.nativePilotAction("session_mic_failed:$run")
            return
        }
        if (!PilotSessionMic.prepare(this, run)) {
            releaseSessionMic()
            return
        }
        registerLockReceiver(run)
    }

    /** Start the recorder for a prepared run. Stale or unprepared runs are refused. */
    private fun beginSessionMic(payload: String) {
        // Rust sends the run and the capture id it minted for this recorder.
        val parts = payload.split('\t', limit = 2)
        val run = parts[0]
        val capture = parts.getOrNull(1)?.toLongOrNull() ?: 0L
        if (run.isEmpty() || run != sessionMicRun || micRunId != run) {
            Log.i(TAG, "ignoring a microphone start for a run that is not prepared")
            return
        }
        if (!PilotSessionMic.begin(this, run, capture)) releaseSessionMic()
    }

    /** A locked screen ends a Hands-free run, so it never keeps listening. */
    private fun registerLockReceiver(run: String) {
        if (lockReceiver != null) return
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                if (intent?.action == Intent.ACTION_SCREEN_OFF) {
                    MesaNative.nativePilotAction("session_locked:$run")
                }
            }
        }
        ContextCompat.registerReceiver(
            this,
            receiver,
            IntentFilter(Intent.ACTION_SCREEN_OFF),
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        lockReceiver = receiver
    }

    /** Microphone permission as the speech setup reads it. Never prompts. */
    private fun micStatusAnswer(): String =
        if (PilotSessionMic.permitted(this)) "allowed" else "ask_on_start"

    private fun stopSessionMic() {
        val wasActive = micRunId != null
        releaseSessionMic()
        // Drop the microphone type from the foreground service once it is idle.
        if (wasActive) promoteForeground(activeSessions)
    }

    /** Release the microphone and its screen receiver without promoting. */
    private fun releaseSessionMic() {
        micRunId = null
        sessionMicRun = null
        lockReceiver?.let { receiver ->
            try {
                unregisterReceiver(receiver)
            } catch (err: IllegalArgumentException) {
                Log.w(TAG, "screen receiver already gone: ${err.message}")
            }
        }
        lockReceiver = null
        PilotSessionMic.stop()
    }

    private fun postNotificationFallback(notification: android.app.Notification) {
        try {
            NotificationManagerCompat.from(this).notify(NOTIFICATION_ID, notification)
        } catch (err: SecurityException) {
            // Notifications may be denied; the FGS itself stays alive.
            Log.w(TAG, "cannot update notification: ${err.message}")
        }
    }

    private fun onPilotActive(value: Int) {
        val wasActive = keeper.pilotActive
        val isActive = value == 1
        keeper.setPilotActive(isActive)
        // Mirror the keeper edge for MainActivity: it must not stop this
        // service on destroy while an agent/pilot run is live.
        liveRunActive = keeper.pilotActive
        // A swipe-away during this run stops the service now that the
        // run has ended (the notification re-post below is moot then).
        if (stopIfTaskRemovedAndIdle()) return
        if (isActive && !wasActive) {
            promoteForeground(activeSessions)
        } else {
            postNotificationFallback(keeper.buildNotification(activeSessions))
        }
    }

    /** Persist a key change requested by the daemon; never log the value. */
    fun onPersistProviderKey(providerId: String, apiKey: String) {
        // Mark first: a save during the initial load must beat the stale batch.
        if (!keysLoaded) persistedDuringLoad.add(providerId)
        try {
            ProviderKeyStore.put(this, providerId, apiKey)
        } catch (err: Exception) {
            Log.w(TAG, "onPersistProviderKey failed: ${err.javaClass.simpleName}")
        }
    }

    /** Post a bounded, non-secret notification from the daemon. */
    fun onNotify(title: String, body: String) {
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val open = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val notice = NotificationCompat.Builder(this, ALERT_CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle(title)
            .setContentText(body)
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        try {
            NotificationManagerCompat.from(this).notify(NOTICE_ID, notice)
        } catch (err: SecurityException) {
            Log.w(TAG, "cannot post notice: ${err.javaClass.simpleName}")
        }
    }

    fun onClearNotifications() {
        NotificationManagerCompat.from(this).cancel(NOTICE_ID)
    }

    /**
     * Render one Rust pilot-status payload. The only parsing is the tab
     * split framing (`active \t current \t total \t step`); every label
     * and number stays Rust-owned.
     */
    private fun onPilotStatus(payload: String) {
        val parts = payload.split('\t')
        if (parts.firstOrNull() != "1") {
            pilotNotifier.clear()
            PilotOverlay.hide(this)
            return
        }
        val current = parts.getOrNull(1)?.toIntOrNull() ?: -1
        val total = parts.getOrNull(2)?.toIntOrNull() ?: -1
        val step = parts.getOrNull(3)?.takeIf { it.isNotBlank() } ?: "Pilot: Working"
        pilotNotifier.show(step, current, total)
        PilotOverlay.showIfEnabled(this, step)
    }

    /** Apply the pill opt-in toggle; missing permission routes to settings. */
    private fun onPilotOverlayToggle(payload: String) {
        val on = payload == "1"
        val allowed = PilotOverlay.setEnabled(this, on)
        if (on && !allowed) {
            // The Activity owns the settings screen; without one there is
            // simply nothing to open (the next toggle retries).
            sink?.onHostRequest("open_overlay_settings", "")
        }
    }

    private fun onSessions(count: Int) {
        val wasIdle = activeSessions == 0
        activeSessions = count
        keeper.update(count)
        if (stopIfTaskRemovedAndIdle()) return
        if (wasIdle && count > 0) {
            promoteForeground(count)
        } else {
            postNotificationFallback(keeper.buildNotification(count))
        }
    }

    companion object {
        @Volatile
        var sink: FrameSink? = null

        @Volatile
        var activeSessions = 0

        /**
         * Whether any agent, Orchestrator, Table or pilot run is live.
         * Mirrors [SessionKeeper.pilotActive] on every
         * [HOST_EVENT_PILOT_ACTIVE] edge so [MainActivity] can refuse to
         * stop this service while a run would be killed with it.
         */
        @Volatile
        var liveRunActive = false

        @Volatile
        var running = false

        /**
         * True once the initial AndroidKeyStore batch reached the daemon.
         * [MainActivity] does not attach a client before this.
         */
        @Volatile
        var keysLoaded = false

        /** Ids the daemon asked to persist while the initial load was running. */
        private val persistedDuringLoad: MutableSet<String> =
            java.util.concurrent.ConcurrentHashMap.newKeySet()

        @Volatile
        private var stopThread: Thread? = null
        private const val STOP_JOIN_MS = 1500L

        const val ACTION_STOP = "com.thamir.mesa.STOP_SESSIONS"
        const val ACTION_PILOT_STOP = "com.thamir.mesa.PILOT_STOP"
        const val ACTION_PILOT_BACK = "com.thamir.mesa.PILOT_BACK"
        const val ACTION_SESSION_MIC_PREPARE = "com.thamir.mesa.SESSION_MIC_PREPARE"
        const val EXTRA_RUN_ID = "com.thamir.mesa.RUN_ID"
        const val HOST_EVENT_SESSIONS = 1
        const val HOST_EVENT_REQUEST_BATTERY_EXEMPTION = 2
        // 3 reserved (removed Google OAuth); 4 reserved (unused).
        const val HOST_EVENT_PILOT_ACTIVE = 5

        private const val TAG = "MesaSpike"
        private const val CHANNEL_ID = "mesa-runtime"
        private const val ALERT_CHANNEL_ID = "mesa-alerts"
        private const val NOTIFICATION_ID = 1
        private const val NOTICE_ID = 2
    }
}
