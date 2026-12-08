package com.thamir.mesa

import android.content.Context
import android.util.Log
import java.io.File
import java.io.FileOutputStream
import java.io.IOException

/** Installs the bundled Alpine minirootfs once, then configures the PRoot shell. */
object RootfsInstaller {
    const val ROOTFS_VERSION = "alpine-3.21.3"
    const val ASSET = "rootfs/alpine-minirootfs.tar.gz"

    /** Native extraction and asset I/O must never run on the main thread. */
    fun installAsync(ctx: Context) {
        Thread({ install(ctx) }, "mesa-rootfs").start()
    }

    private fun install(ctx: Context) {
        val dest = File(ctx.filesDir, "rootfs")
        val marker = File(dest, ".mesa-rootfs")
        try {
            if (!marker.isFile || marker.readText().trim() != ROOTFS_VERSION) {
                Log.i(TAG, "installing rootfs $ROOTFS_VERSION from $ASSET")
                val tar = File(ctx.cacheDir, "rootfs.tar.gz")
                ctx.assets.open(ASSET).use { input ->
                    FileOutputStream(tar).use { output -> input.copyTo(output) }
                }
                if (!MesaNative.nativeExtractRootfs(
                        tar.absolutePath,
                        dest.absolutePath,
                        ROOTFS_VERSION,
                    )
                ) {
                    Log.e(TAG, "rootfs extraction failed")
                    return
                }
                if (!tar.delete()) Log.w(TAG, "could not remove temporary rootfs archive")
            } else {
                Log.i(TAG, "rootfs already installed: $ROOTFS_VERSION")
            }

            val tmp = File(ctx.cacheDir, "proot-tmp")
            if (!tmp.isDirectory && !tmp.mkdirs()) {
                Log.e(TAG, "could not create ${tmp.absolutePath}")
                return
            }
            val nativeDir = ctx.applicationInfo.nativeLibraryDir
            val configured = MesaNative.nativeConfigureShell(
                "$nativeDir/libproot.so",
                "$nativeDir/libproot_loader.so",
                dest.absolutePath,
                tmp.absolutePath,
            )
            Log.i(
                TAG,
                "shell configured=$configured rootfs=${dest.absolutePath} " +
                    "tmp=${tmp.absolutePath}",
            )
        } catch (err: IOException) {
            Log.e(TAG, "rootfs install failed: ${err.message}")
        }
    }

    private const val TAG = "MesaSpike"
}
