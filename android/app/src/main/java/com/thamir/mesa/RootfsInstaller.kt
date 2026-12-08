package com.thamir.mesa

import android.content.Context
import android.util.Log
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream

/** Installs the bundled Alpine minirootfs once, then configures the PRoot shell. */
object RootfsInstaller {
    const val ROOTFS_VERSION = "alpine-3.21.3"
    const val ASSET = "rootfs/alpine-minirootfs.tgz"

    /** Native extraction and asset I/O must never run on the main thread. */
    fun installAsync(ctx: Context) {
        Thread({ install(ctx) }, "mesa-rootfs").start()
    }

    /** Mirror each setup step into logcat and into the HUD status strip. */
    private fun report(ctx: Context, msg: String) {
        Log.i(TAG, "${ctx.javaClass.simpleName}: $msg")
        MesaNative.nativeReportShellSetup(msg)
    }

    @Synchronized
    private fun install(ctx: Context) {
        val dest = File(ctx.filesDir, "rootfs")
        val marker = File(dest, ".mesa-rootfs")
        val busybox = File(dest, "bin/busybox")
        val nativeDir = ctx.applicationInfo.nativeLibraryDir
        try {
            report(ctx, "checking native libs")
            for (name in arrayOf("libproot.so", "libproot_loader.so")) {
                val lib = File(nativeDir, name)
                if (!lib.isFile) {
                    report(ctx, "missing $name in $nativeDir")
                    return
                }
                if (!lib.canExecute()) {
                    report(ctx, "$name not executable at ${lib.absolutePath}")
                    return
                }
            }

            val stale = !marker.isFile || marker.readText().trim() != ROOTFS_VERSION
            if (stale || !busybox.canExecute()) {
                report(ctx, "installing rootfs $ROOTFS_VERSION")
                val tar = File(ctx.cacheDir, "rootfs.tgz")
                ctx.assets.open(ASSET).use { input ->
                    FileOutputStream(tar).use { output -> input.copyTo(output) }
                }
                val err = MesaNative.nativeExtractRootfs(
                    tar.absolutePath,
                    dest.absolutePath,
                    ROOTFS_VERSION,
                )
                if (err == null || err.isNotEmpty()) {
                    report(ctx, "rootfs extract error: ${err ?: "jni failure"}")
                    return
                }
                if (!tar.delete()) Log.w(TAG, "could not remove temporary rootfs archive")
            }

            val tmp = File(ctx.cacheDir, "proot-tmp")
            if (!tmp.isDirectory && !tmp.mkdirs()) {
                report(ctx, "cannot create PROOT_TMP_DIR ${tmp.absolutePath}")
                return
            }

            val configured = MesaNative.nativeConfigureShell(
                File(nativeDir, "libproot.so").absolutePath,
                File(nativeDir, "libproot_loader.so").absolutePath,
                dest.absolutePath,
                tmp.absolutePath,
            )
            if (configured) {
                report(ctx, "ready")
            } else {
                report(ctx, "configure failed: daemon not running")
            }
        } catch (err: FileNotFoundException) {
            report(ctx, "rootfs asset missing: $ASSET")
        } catch (err: Exception) {
            report(ctx, "rootfs install error: ${err.javaClass.simpleName}: ${err.message}")
        }
    }

    private const val TAG = "MesaSpike"
}
