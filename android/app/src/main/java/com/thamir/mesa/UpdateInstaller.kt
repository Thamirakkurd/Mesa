package com.thamir.mesa

import android.app.Activity
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.PackageInstaller
import android.net.Uri
import android.os.Build
import android.provider.Settings
import java.io.File

/** Streams the verified APK into Android's PackageInstaller session. */
object UpdateInstaller {
    private const val TAG = "MesaUpdate"

    fun install(activity: Activity, path: String) {
        val allowed = File(activity.filesDir, "updates").canonicalFile
        val apk = try {
            File(path).canonicalFile
        } catch (err: Exception) {
            report(false, err.javaClass.simpleName)
            return
        }
        if (!apk.toPath().startsWith(allowed.toPath()) || !apk.isFile) {
            report(false, "Update file is outside Mesa storage")
            return
        }
        if (!activity.packageManager.canRequestPackageInstalls()) {
            val settings = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${activity.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            activity.startActivity(settings)
            report(false, "Allow installs from Mesa, then tap Install update again")
            return
        }
        Thread { commit(activity, apk) }.start()
    }

    private fun commit(activity: Activity, apk: File) {
        val params = PackageInstaller.SessionParams(
            PackageInstaller.SessionParams.MODE_FULL_INSTALL,
        ).apply {
            setAppPackageName(activity.packageName)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            }
        }
        val installer = activity.packageManager.packageInstaller
        val sessionId = try {
            installer.createSession(params)
        } catch (err: Exception) {
            report(false, err.javaClass.simpleName)
            return
        }
        val session = try {
            installer.openSession(sessionId)
        } catch (err: Exception) {
            report(false, err.javaClass.simpleName)
            return
        }
        try {
            val callback = Intent(activity, UpdateStatusReceiver::class.java)
            val pending = PendingIntent.getBroadcast(
                activity,
                sessionId,
                callback,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
            )
            session.openWrite("mesa-arm64.apk", 0, apk.length()).use { out ->
                apk.inputStream().use { input -> input.copyTo(out) }
                session.fsync(out)
            }
            session.commit(pending.intentSender)
        } catch (err: Exception) {
            try {
                session.abandon()
            } catch (ignored: Exception) {
                // The session may already have been dropped by the system.
            }
            report(false, err.javaClass.simpleName)
        } finally {
            session.close()
        }
    }

    /** Report a non-secret install result back to the daemon. */
    fun report(ok: Boolean, text: String) {
        try {
            MesaNative.nativeReportHostNotice("update", ok, text)
        } catch (err: Exception) {
            android.util.Log.w(TAG, "report failed: ${err.javaClass.simpleName}")
        }
    }
}
