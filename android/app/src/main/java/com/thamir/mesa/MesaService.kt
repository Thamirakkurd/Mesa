package com.thamir.mesa

import android.Manifest
import android.app.PendingIntent
import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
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
    fun onHostRequest(kind: String, payload: String)
}

class MesaService : Service() {
    private lateinit var keeper: SessionKeeper
    private lateinit var pilotNotifier: PilotProgressNotifier
    private val pilotText = PilotText(this)
    private val speechLock = Any()
    private var speechConn: ServiceConnection? = null
    private val shapeLock = Any()
    private var shapeConn: ServiceConnection? = null

    /**
     * Set when the task was removed while a run was live: the service
     * stays up for the run, then stops itself once the last run ends
     * (see [stopIfTaskRemovedAndIdle]). Cleared on the next explicit
     * start command (the user relaunched the app).
     */
    @Volatile
    private var taskRemovedPendingStop = false

    override fun onCreate() {
        instance = this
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
        MesaNative.nativeSetVersion(BuildConfig.VERSION_CODE, BuildConfig.VERSION_NAME)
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
        MesaAccessibilityService.reportState()
        AssistantRole.report(this)
        PhoneApps.follow(this)
        val spoken = resources.configuration.locales
        val tags = List(spoken.size()) { spoken[it].toLanguageTag() }
        MesaNative.nativePilotAction("lens\tphone\t${tags.joinToString(",")}")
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
                Handler(Looper.getMainLooper()).post {
                    onKeysLoadedListener?.invoke()
                    WakeAlarm.tell()
                    if (AssistantStart.engineReady()) restAfterwards = true
                    if (wokenByAlarm) {
                        wokenByAlarm = false
                        restAfterwards = true
                        // There may be nothing to do.
                        restLater()
                    }
                }
            }
        }.start()
        // nativeStart creates the daemon; report lifecycle flags now, because
        // the Activity's earlier onStart/onResume reports were dropped while
        // global::current() was still None.
        // An alarm starts Mesa too, and then nobody looks at it.
        MesaNative.nativeReportHostStatus(MainActivity.isOnScreen, HostStatusProbe.isBatteryExempt(this), true)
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
            ACTION_STOP -> {
                // Teardown blocks until the process group is reaped; never on main.
                Thread { MesaNative.nativeStopSessions(); stopSelf() }.start()
            }
            // Pilot notification/pill actions: Rust owns the decision, the
            // JNI call itself is a non-blocking actor hop.
            ACTION_PILOT_STOP -> MesaNative.nativePilotAction("stop")
            ACTION_PILOT_BACK -> MesaNative.nativePilotAction("back_to_mesa")
            ApprovalNotice.ACTION_ANSWER -> ApprovalNotice.answered(this, intent)
        }
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // A live agent/pilot run keeps the service (and its WakeLock) up
        // even when the task is swiped away; the pending stop then
        // fires from the host-event edges when the last run ends
        // (stopIfTaskRemovedAndIdle), instead of stranding the service.
        if (activeSessions == 0 && !keeper.pilotActive && !assistantRunning) {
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
        if (activeSessions > 0 || keeper.pilotActive || assistantRunning) return false
        taskRemovedPendingStop = false
        stopSelf()
        return true
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        if (instance === this) instance = null
        PhoneApps.leave(this)
        AssistantAudioShim.stopAll()
        AssistantTtsShim.shutdown()
        ScreenCaptureShim.stop(this)
        AssistantDrawOverlay.get(this).hide()
        AssistantDockOverlay.get(this).hide()
        PilotOverlay.hide(this)
        pilotText.close()
        stopSpeechWorker()
        if (::pilotNotifier.isInitialized) pilotNotifier.clear()
        keeper.release()
        liveRunActive = false
        running = false
        assistantRunning = false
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

    /** Called from the native daemon when a host side-effect is requested. */
    fun onHostRequest(kind: String, payload: String) {
        // Notifications must not depend on a live renderer: onDestroy clears
        // the Activity's sink, so handle these two kinds here first.
        when (kind) {
            "notify" -> {
                // "title\nbody\nchat"; the chat is empty when it is about none.
                val parts = payload.split('\n')
                if (parts.size == 3) onNotify(parts[0], parts[1], parts[2])
            }
            "clear_notifications" -> onClearNotifications(payload)
            "wake_at" -> WakeAlarm.set(this, payload.toLongOrNull() ?: 0)
            // Live pilot progress must not depend on a live renderer either:
            // the notification and the pill are rendered here, without a sink.
            "pilot_status" -> onPilotStatus(payload)
            "pilot_text" -> pilotText.request(payload)
            "pilot_clear" -> {
                pilotText.clear()
                pilotNotifier.clear()
                PilotOverlay.hide(this)
            }
            "pilot_overlay_hide" -> PilotOverlay.suppressForCapture(this)
            "pilot_overlay_show" -> PilotOverlay.resumeAfterCapture(this)
            "pilot_overlay" -> onPilotOverlayToggle(payload)
            // Assistant audio is owned by the service, so it survives the
            // Activity being stopped or destroyed mid-turn.
            "assistant_audio_start" -> onAssistantAudioStart()
            // Push-to-talk from the dock/sheet mic button: the reply tells
            // Rust whether the microphone really opened ("granted"/"denied").
            "assistant_audio" -> onAssistantAudioRequest(payload)
            "assistant_dock_mic_state" ->
                AssistantDockOverlay.get(this).setMic(payload.trim() == "1")
            // Resolve a spoken app name against the real launcher labels.
            // Supports correlated "<req_id>\t<label>" payloads so concurrent
            // lookups for the same name never overwrite each other.
            "resolve_app" -> run {
                val sep = payload.indexOf('\t')
                val (key, label) = if (sep > 0) {
                    payload.substring(0, sep) to payload.substring(sep + 1)
                } else {
                    payload to payload
                }
                val packageName = HostStatusProbe.resolveLauncherPackage(this, label)
                MesaNative.nativePilotAction("resolve_app_reply\t$key\t$packageName")
            }
            "locked_apps" -> PhoneApps.locked = payload
            // One command for the accessibility service, which stands in for Shizuku.
            "a11y" -> MesaAccessibilityService.submit(payload)
            "open_a11y_settings" -> run {
                val intent = Intent(android.provider.Settings.ACTION_ACCESSIBILITY_SETTINGS)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                try {
                    startActivity(intent)
                } catch (_: Throwable) {
                }
            }
            "assistant_audio_stop" -> {
                AssistantAudioShim.stopAll()
                AssistantTtsShim.stop()
                microphoneActive = false
                promoteForeground(activeSessions)
            }
            "assistant_audio_flush" -> {
                AssistantAudioShim.flushPlayback()
                AssistantTtsShim.stop()
            }
            "assistant_tts_speak", "assistant_tts_play_wav" -> {
                val requestId = payload.substringBefore('\t').toLongOrNull() ?: 0L
                val content = payload.substringAfter('\t')
                if (kind == "assistant_tts_speak") {
                    AssistantTtsShim.speak(this, requestId, content)
                } else {
                    AssistantTtsShim.playWavFile(requestId, content)
                }
            }
            "assistant_tts_stop" -> AssistantTtsShim.stop()
            "assistant_capture_stop" -> {
                ScreenCaptureShim.stop(this, notify = false)
                setProjectionActive(false)
            }
            // Base64: the host channel is String-only, so raw bytes would be
            // corrupted by the UTF-16 conversion.
            "assistant_audio_out" -> run {
                val pcm = try {
                    android.util.Base64.decode(payload, android.util.Base64.NO_WRAP)
                } catch (_: IllegalArgumentException) {
                    null
                }
                if (pcm != null) AssistantAudioShim.enqueueAudio(pcm)
            }
            // Overlays are dispatched here as well as to the renderer: they
            // must work with no Activity attached (the dock is the whole UI
            // while the user is in another app).
            "assistant_draw" -> {
                AssistantDrawOverlay.get(this).apply(payload)
                sink?.onHostRequest(kind, payload)
            }
            // The dock must exist before any status/draw line can land on it,
            // so these come from the same channel the overlays use.
            "assistant_dock_show" -> AssistantDockOverlay.get(this).show()
            "assistant_dock_hide" -> AssistantDockOverlay.get(this).hide()
            "assistant_dock_aside" -> AssistantDockOverlay.get(this).moveAside(payload)
            "assistant_dock_keyboard" -> AssistantDockOverlay.get(this).setKeyboard(payload.toIntOrNull() ?: 0)
            "assistant_say" -> AssistantDockOverlay.get(this).say(payload)
            "assistant_chips" -> AssistantDockOverlay.get(this).choice(payload)
            "assistant_app" -> AssistantDockOverlay.get(this).openApp(payload)
            "second_screen" -> AssistantDockOverlay.get(this).secondScreen(payload)
            "assistant_touch" -> AssistantDockOverlay.get(this).touching(payload)
            "assistant_game" -> AssistantDockOverlay.get(this).playing(payload)
            // It could not start, and says why.
            "assistant_page" -> AssistantStart.page(this, payload)
            "assistant_default" -> AssistantRole.choose(this)
            "lens_show" -> AssistantDockOverlay.get(this).translation(payload)
            "lens_moving" -> AssistantDockOverlay.get(this).translationMoves()
            "lens_hide" -> AssistantDockOverlay.get(this).translationOver()
            "lens_select" -> AssistantDockOverlay.get(this).markWords(payload)
            "assistant_dock_sheet" -> AssistantDockOverlay.get(this).setSheetOpen(payload == "1")
            "assistant_confirm" -> {
                val dock = AssistantDockOverlay.get(this)
                dock.applyConfirm(payload)
                ApprovalNotice.apply(this, payload, dock.isMesaInFront())
                sink?.onHostRequest(kind, payload)
            }
            "assistant_status" -> {
                onAssistantStatus(payload)
                sink?.onHostRequest(kind, payload)
            }
            else -> sink?.onHostRequest(kind, payload)
        }
    }

    /**
     * Only the assistant or an alarm started this service, without a page. It stays for a
     * while, so that the next press of the power button is answered at once, and then ends.
     */
    private var restAfterwards = false
    private val rest = Runnable {
        val idle = activeSessions == 0 && !keeper.pilotActive && !assistantRunning
        if (restAfterwards && idle && sink == null) stopSelf()
    }

    private fun restLater() {
        val main = Handler(Looper.getMainLooper())
        main.removeCallbacks(rest)
        if (restAfterwards) main.postDelayed(rest, REST_AFTER_MS)
    }

    private fun onAssistantStatus(payload: String) {
        val json = try {
            org.json.JSONObject(payload)
        } catch (err: org.json.JSONException) {
            Log.w(TAG, "assistant status is no JSON: ${err.message}")
            return
        }
        val running = json.optBoolean("running", false)
        val wasRunning = assistantRunning
        assistantRunning = running
        if (wasRunning && !running) {
            stopIfTaskRemovedAndIdle()
            restLater()
        }
        AssistantDockOverlay.get(this).updateStatus(
            AssistantDockOverlay.Status(
                label = json.optString("label", "Idle"),
                mode = json.optString("mode", "Guide"),
                running = running,
                mic = json.optBoolean("mic", false),
                ownVoice = json.optBoolean("only_my_voice", false),
                planner = json.optString("backend") == "Planner",
                error = json.optString("error"),
            ),
        )
    }

    /** Called from a permanently attached native JVM daemon thread. */
    fun onHostEvent(kind: Int, value: Int) {
        when (kind) {
            HOST_EVENT_SESSIONS -> onSessions(value)
            HOST_EVENT_PILOT_ACTIVE -> onPilotActive(value)
            HOST_EVENT_SPEECH_WORKER -> onSpeechWorker(value)
            HOST_EVENT_SHAPE_WORKER -> onShapeWorker(value == 1)
            else -> Log.i(TAG, "unhandled host event $kind=$value")
        }
    }

    /** Start the helper of the 3D maker, or let it go. `shape/request` says what it needs. */
    private fun onShapeWorker(start: Boolean) {
        synchronized(shapeLock) {
            shapeConn?.let { old ->
                shapeConn = null
                runCatching { unbindService(old) }
            }
            if (!start) return
            val lines = runCatching { File(filesDir, "shape/request").readLines() }
                .getOrDefault(emptyList())
            if (lines.size < 2) {
                Log.w(TAG, "incomplete request for the 3D maker")
                return
            }
            val intent = Intent(this, ShapeWorkerService::class.java)
                .putExtra(ShapeWorkerService.EXTRA_SOCKET, lines[0])
                .putExtra(ShapeWorkerService.EXTRA_DIR, lines[1])
            val conn = object : ServiceConnection {
                override fun onServiceConnected(name: ComponentName?, service: IBinder?) = Unit

                override fun onServiceDisconnected(name: ComponentName?) = onShapeGone(this)
            }
            val bound = runCatching {
                bindService(intent, conn, Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT)
            }
            if (bound.getOrDefault(false)) shapeConn = conn
        }
    }

    /** Android would start it again, and it would have nothing to do. */
    private fun onShapeGone(conn: ServiceConnection) {
        synchronized(shapeLock) {
            if (shapeConn !== conn) return
            shapeConn = null
            runCatching { unbindService(conn) }
        }
    }

    private fun onSpeechWorker(value: Int) {
        if (value == 1) startSpeechWorker() else stopSpeechWorker()
    }

    private fun startSpeechWorker() {
        synchronized(speechLock) {
            unbindSpeechWorkerLocked()
            val lines = try {
                File(filesDir, "speech/request").readLines()
            } catch (err: Exception) {
                Log.w(TAG, "cannot read speech request: ${err.javaClass.simpleName}")
                return
            }
            if (lines.size < 4) {
                Log.w(TAG, "incomplete speech request")
                return
            }
            val intent = Intent(this, SpeechWorkerService::class.java).apply {
                putExtra(SpeechWorkerService.EXTRA_SOCKET, lines[0])
                putExtra(SpeechWorkerService.EXTRA_DIR, lines[1])
                putExtra(SpeechWorkerService.EXTRA_BACKEND, lines[2])
                putExtra(SpeechWorkerService.EXTRA_TEST, lines[3] == "1")
            }
            val conn = object : ServiceConnection {
                override fun onServiceConnected(name: ComponentName?, service: IBinder?) {}
                override fun onServiceDisconnected(name: ComponentName?) {
                    synchronized(speechLock) {
                        if (speechConn === this) speechConn = null
                    }
                }
            }
            val bound = try {
                bindService(intent, conn, Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT)
            } catch (err: Exception) {
                Log.w(TAG, "cannot bind speech worker: ${err.javaClass.simpleName}")
                false
            }
            if (bound) speechConn = conn
        }
    }

    private fun stopSpeechWorker() {
        synchronized(speechLock) {
            unbindSpeechWorkerLocked()
        }
    }

    private fun unbindSpeechWorkerLocked() {
        val conn = speechConn ?: return
        speechConn = null
        try {
            unbindService(conn)
        } catch (_: IllegalArgumentException) {
            // Already unbound or process died.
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
    private fun foregroundServiceType(): Int =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            if (microphoneActive) {
                types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
            }
            if (projectionActive) {
                types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
            }
            types
        } else {
            0
        }

    /**
     * Promote the service with the MICROPHONE type, but only when the
     * permission is actually granted: Android throws otherwise, and the
     * assistant then simply runs without the microphone.
     */
    private fun onAssistantAudioStart() {
        val granted = ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED
        if (!granted) {
            Log.w(TAG, "microphone permission missing; assistant stays text-only")
            MesaNative.nativeAssistantAudioState(0L, 0L, "permission_denied", "RECORD_AUDIO permission not granted")
            return
        }
        microphoneActive = true
        if (!promoteForeground(activeSessions)) {
            microphoneActive = false
            MesaNative.nativeAssistantAudioState(0L, 0L, "promotion_failed", "Foreground microphone promotion rejected by Android")
            return
        }
        if (!AssistantAudioShim.startCapture(this, duplex = true)) {
            microphoneActive = false
            promoteForeground(activeSessions)
            MesaNative.nativeAssistantAudioState(0L, 0L, "init_failed", "AudioRecord failed to initialize")
            return
        }
        MesaNative.nativeAssistantAudioState(0L, 0L, "started", "")
    }

    /**
     * Push-to-talk start/stop from the dock or sheet mic button.
     *
     * Reports real state through `nativeAssistantAudioState` so it never
     * vanishes when the Activity is detached.
     */
    private fun onAssistantAudioRequest(payload: String) {
        when (payload.trim()) {
            "start", "start_asr" -> {
                val duplex = payload.trim() == "start"
                val granted =
                    ContextCompat.checkSelfPermission(this, Manifest.permission.RECORD_AUDIO) ==
                        PackageManager.PERMISSION_GRANTED
                if (!granted) {
                    Log.w(TAG, "push-to-talk denied: RECORD_AUDIO not granted")
                    MesaNative.nativeAssistantAudioState(0L, 0L, "permission_denied", "RECORD_AUDIO permission not granted")
                    return
                }
                microphoneActive = true
                if (!promoteForeground(activeSessions)) {
                    microphoneActive = false
                    MesaNative.nativeAssistantAudioState(0L, 0L, "promotion_failed", "Foreground microphone promotion rejected by Android")
                    return
                }
                if (!AssistantAudioShim.startCapture(this, duplex = duplex)) {
                    microphoneActive = false
                    promoteForeground(activeSessions)
                    MesaNative.nativeAssistantAudioState(0L, 0L, "init_failed", "AudioRecord failed to initialize")
                    return
                }
                MesaNative.nativeAssistantAudioState(0L, 0L, "started", "")
            }
            "stop" -> {
                AssistantAudioShim.stopAll()
                microphoneActive = false
                promoteForeground(activeSessions)
                MesaNative.nativeAssistantAudioState(0L, 0L, "stopped", "")
            }
        }
    }

    /** Called when MediaProjection starts or stops. Returns whether promotion succeeded. */
    fun setProjectionActive(active: Boolean): Boolean {
        val previous = projectionActive
        projectionActive = active
        val ok = promoteForeground(activeSessions)
        if (!ok && active) {
            // Roll back so callers never believe MediaProjection promotion succeeded.
            projectionActive = previous
        }
        return ok
    }

    private fun promoteForeground(sessionCount: Int): Boolean {
        val notification = keeper.buildNotification(sessionCount)
        return try {
            ServiceCompat.startForeground(
                this,
                NOTIFICATION_ID,
                notification,
                foregroundServiceType(),
            )
            true
        } catch (err: SecurityException) {
            Log.w(TAG, "cannot promote foreground: ${err.javaClass.simpleName}")
            postNotificationFallback(notification)
            false
        } catch (err: IllegalStateException) {
            // Covers Android 12+/14+ ForegroundServiceStartNotAllowedException.
            Log.w(TAG, "cannot promote foreground: ${err.javaClass.simpleName}")
            postNotificationFallback(notification)
            false
        }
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
        if (!isActive) restLater()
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
            when (val result = ProviderKeyStore.put(this, providerId, apiKey)) {
                // The reason is a fixed message (never the key itself).
                is ProviderKeyStore.PutResult.Failed ->
                    MesaNative.nativeReportHostNotice("providers", false, result.reason)
                ProviderKeyStore.PutResult.Ok -> Unit
            }
        } catch (err: Exception) {
            Log.w(TAG, "onPersistProviderKey failed: ${err.javaClass.simpleName}")
            MesaNative.nativeReportHostNotice(
                "providers",
                false,
                "Key save failed: ${err.javaClass.simpleName}",
            )
        }
    }

    /** Each [chat] has one notification, and a tap opens it. */
    private fun onNotify(title: String, body: String, chat: String) {
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val open = PendingIntent.getActivity(
            this,
            chat.hashCode(),
            Intent(this, MainActivity::class.java).putExtra(MainActivity.EXTRA_OPEN_CHAT, chat),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val notice = NotificationCompat.Builder(this, ALERT_CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        try {
            NotificationManagerCompat.from(this).notify(chat, NOTICE_ID, notice)
        } catch (err: SecurityException) {
            Log.w(TAG, "cannot post notice: ${err.javaClass.simpleName}")
        }
    }

    /** Of one [chat], or all of them. */
    private fun onClearNotifications(chat: String) {
        val notices = NotificationManagerCompat.from(this)
        notices.activeNotifications
            .filter { it.id == NOTICE_ID && (chat.isEmpty() || it.tag == chat) }
            .forEach { notices.cancel(it.tag, it.id) }
    }

    /**
     * Render one Rust pilot-status payload. The only parsing is the tab
     * split framing (`active \t current \t total \t step`); every label
     * and number stays Rust-owned.
     */
    private fun onPilotStatus(payload: String) {
        val parts = payload.split('\t')
        if (parts.firstOrNull() != "1") {
            pilotText.clear()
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
        @Volatile
        var assistantRunning = false

        /** The live service, if one is started (used for projection promotion). */
        @Volatile
        var instance: MesaService? = null

        /** Microphone is open, so the FGS carries the MICROPHONE type. */
        @Volatile
        var microphoneActive = false

        /** MediaProjection is running, so the FGS carries its type too. */
        @Volatile
        var projectionActive = false

        /**
         * True once the initial AndroidKeyStore batch reached the daemon.
         * [MainActivity] does not attach a client before this.
         */
        @Volatile
        var keysLoaded = false

        /**
         * Invoked on the main looper right after [keysLoaded] flips: the
         * Activity attaches its client then instead of polling.
         */
        @Volatile
        var onKeysLoadedListener: (() -> Unit)? = null

        /** Nobody has opened Mesa: a model asked to be woken. */
        @Volatile
        var wokenByAlarm = false

        /** Ids the daemon asked to persist while the initial load was running. */
        private val persistedDuringLoad: MutableSet<String> =
            java.util.concurrent.ConcurrentHashMap.newKeySet()

        @Volatile
        private var stopThread: Thread? = null
        private const val STOP_JOIN_MS = 3500L
        private const val REST_AFTER_MS = 10 * 60_000L

        const val ACTION_STOP = "com.thamir.mesa.STOP_SESSIONS"
        const val ACTION_PILOT_STOP = "com.thamir.mesa.PILOT_STOP"
        const val ACTION_PILOT_BACK = "com.thamir.mesa.PILOT_BACK"
        const val HOST_EVENT_SESSIONS = 1
        // 2, 3 and 4 are no longer used.
        const val HOST_EVENT_PILOT_ACTIVE = 5
        const val HOST_EVENT_SPEECH_WORKER = 6
        const val HOST_EVENT_SHAPE_WORKER = 7

        private const val TAG = "MesaSpike"
        private const val CHANNEL_ID = "mesa-runtime"
        private const val ALERT_CHANNEL_ID = "mesa-alerts"
        private const val NOTIFICATION_ID = 1
        private const val NOTICE_ID = 2
    }
}
