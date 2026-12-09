package com.thamir.mesa

import android.content.Context
import android.util.Log
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream

/**
 * Minimal OS boundary shim: only Android can read an APK asset and hand the
 * native library / files / cache directories to Rust. All checks, extraction,
 * temp-dir setup and launcher configuration are owned by `mesa-runtime`.
 */
object RootfsInstaller {
    const val ASSET = "rootfs/alpine-minirootfs.tgz"

    /** Native extraction and asset I/O must never run on the main thread. */
    fun installAsync(ctx: Context) {
        Thread({ install(ctx) }, "mesa-rootfs").start()
    }

    @Synchronized
    private fun install(ctx: Context) {
        try {
            if (MesaNative.nativeBundledRootfsNeeded(ctx.filesDir.absolutePath)) {
                val tar = File(ctx.cacheDir, "rootfs.tgz")
                ctx.assets.open(ASSET).use { input ->
                    FileOutputStream(tar).use { output -> input.copyTo(output) }
                }
            }
            val result = MesaNative.nativeBootstrapShell(
                ctx.applicationInfo.nativeLibraryDir,
                ctx.filesDir.absolutePath,
                ctx.cacheDir.absolutePath,
            )
            when {
                result == null -> Log.w(TAG, "shell bootstrap: JNI failure")
                result.isEmpty() -> Log.i(TAG, "shell bootstrap ready")
                else -> Log.w(TAG, "shell bootstrap failed: $result")
            }
        } catch (err: FileNotFoundException) {
            MesaNative.nativeReportShellSetup("rootfs asset missing: $ASSET")
        } catch (err: Exception) {
            MesaNative.nativeReportShellSetup("rootfs install error: ${err.javaClass.simpleName}")
        }
    }

    private const val TAG = "MesaSpike"
}
