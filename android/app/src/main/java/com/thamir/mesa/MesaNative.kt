package com.thamir.mesa

/** JNI facade. Names map to Java_com_thamir_mesa_MesaNative_* Rust exports. */
object MesaNative {
    init {
        System.loadLibrary("mesa_daemon")
    }

    @JvmStatic
    external fun nativeStart(service: MesaService, dbPath: String): Boolean

    @JvmStatic
    external fun nativeStop()

    @JvmStatic
    external fun nativeAttachClient(): Long

    @JvmStatic
    external fun nativeOnMessage(frame: ByteArray): Boolean

    @JvmStatic
    external fun nativeConfigureShell(
        prootPath: String,
        loaderPath: String,
        rootfsPath: String,
        tmpDir: String
    ): Boolean

    /** Empty string on success, error text on failure, `null` on JNI failure. */
    @JvmStatic
    external fun nativeExtractRootfs(
        tarGzPath: String,
        destDir: String,
        version: String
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

    /** Blocks until teardown finishes (up to ~3 s); never call on the main thread. */
    @JvmStatic
    external fun nativeStopSessions(): Int
}
