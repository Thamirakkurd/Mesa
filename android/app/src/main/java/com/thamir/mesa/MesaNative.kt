package com.thamir.mesa

/** JNI facade. Names map to Java_com_thamir_mesa_MesaNative_* Rust exports. */
object MesaNative {
    init {
        System.loadLibrary("mesa_daemon")
    }

    @JvmStatic
    external fun nativeStart(service: MesaService, dbPath: String): Boolean

    /** Report the concrete application id so the daemon can label dev builds. */
    @JvmStatic
    external fun nativeSetAppId(appId: String)

    @JvmStatic
    external fun nativeStop()

    @JvmStatic
    external fun nativeAttachClient(): Long

    @JvmStatic
    external fun nativeOnMessage(frame: ByteArray): Boolean

    /** True when the bundled Alpine rootfs must be staged from the APK asset. */
    @JvmStatic
    external fun nativeBundledRootfsNeeded(filesDir: String): Boolean

    /**
     * Stage/extract the rootfs (when needed) and configure the PRoot shell.
     * An empty result means ready, any other text is an error, and null means
     * the JNI call itself failed.
     */
    @JvmStatic
    external fun nativeBootstrapShell(
        nativeLibDir: String,
        filesDir: String,
        cacheDir: String
    ): String?

    /** Report rootfs/launcher setup progress to the HUD; false without a daemon. */
    @JvmStatic
    external fun nativeReportShellSetup(status: String): Boolean

    @JvmStatic
    external fun nativeReportHostStatus(
        uiForeground: Boolean,
        batteryExempt: Boolean,
        fgsActive: Boolean
    )

    @JvmStatic
    external fun nativeRecordExitReason(
        reason: Int,
        status: Int,
        timestampMs: Long,
        description: String
    )

    /** Report an Android host action result back to the daemon (non-secret). */
    @JvmStatic
    external fun nativeReportHostNotice(scope: String, ok: Boolean, text: String): Boolean

    /** Load a host-decrypted provider key into the daemon's in-memory vault. */
    @JvmStatic
    external fun nativeSetProviderKey(providerId: String, apiKey: String): Boolean

    /** Report an SAF-picked file that the shell copied into app storage. */
    @JvmStatic
    external fun nativeOnFilePicked(
        requestId: String,
        path: String,
        name: String,
        mime: String,
    ): Boolean

    /**
     * Forward a pilot notification/pill action (`stop` / `back_to_mesa`)
     * to the daemon. Non-secret, non-blocking.
     */
    @JvmStatic
    external fun nativePilotAction(action: String)

    /**
     * Relay one preview WebView console line to the daemon as a plain string.
     * No parsing happens on either side of this seam beyond line bounding.
     */
    @JvmStatic
    external fun nativePreviewConsole(lines: String)

    /**
     * Relay one voice-to-prompt callback (`partial` | `final` | `error`)
     * from the SpeechRecognizer shim to Rust as plain strings.
     */
    @JvmStatic
    external fun nativeSpeechEvent(kind: String, text: String)

    /**
     * Relay one Full Device Self-Test host-probe verdict (`keystore` /
     * `frames`) to the daemon as plain strings. The detail is a
     * non-secret verdict/counts string; key material never crosses here.
     */
    @JvmStatic
    external fun nativeDeviceSelfTestResult(kind: String, ok: Boolean, detail: String)

    /**
     * Stream one microphone chunk (16 kHz PCM16 mono) to the assistant. By then the speaker has
     * played [spokenMs] of the assistant's voice, which the microphone may hear too.
     * Returns false when the assistant is not running, so the shim can stop
     * capturing instead of holding the microphone.
     */
    @JvmStatic
    external fun nativeAssistantAudioIn(pcm: ByteArray, spokenMs: Int): Boolean

    /**
     * Hand one MediaProjection JPEG frame to the assistant. Returns false
     * when the frame was rejected (too large, undecodable, or not running).
     */
    @JvmStatic
    external fun nativeAssistantFrame(jpeg: ByteArray, width: Int, height: Int): Boolean

    /** Answer a risky-action confirmation (`approved` = false denies). */
    @JvmStatic
    external fun nativeAssistantConfirm(confirmId: String, approved: Boolean)

    /** Text typed or dictated in the floating dock; true when it was queued. */
    @JvmStatic
    external fun nativeAssistantText(text: String): Boolean

    /** Report real Android microphone/AudioRecord state directly to the daemon actor. */
    @JvmStatic
    external fun nativeAssistantAudioState(
        runId: Long,
        requestId: Long,
        state: String,
        message: String,
    )

    /** Blocks until teardown finishes (up to ~3 s); never call on the main thread. */
    @JvmStatic
    external fun nativeStopSessions(): Int
}
