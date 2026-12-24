package com.thamir.mesa

import android.app.Activity
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.PackageInstaller
import android.net.Uri
import android.os.Build
import android.provider.Settings
import java.io.File

/**
 * Hands an app over to Android, which installs it: a verified update of Mesa itself, or the
 * test app that Mesa built from a project.
 */
object AppInstaller {
    private const val TAG = "MesaInstall"

    /** What is installed. The daemon knows the answer by [scope]. */
    enum class What(val scope: String, val again: String) {
        UPDATE("update", "Download"),
        TEST_APP("test_app", "Install"),
    }

    fun install(activity: Activity, what: What, path: String) {
        val allowed = File(activity.filesDir, "updates").canonicalFile
        val apk = try {
            File(path).canonicalFile
        } catch (err: Exception) {
            report(what, false, err.javaClass.simpleName)
            return
        }
        if (!apk.toPath().startsWith(allowed.toPath()) || !apk.isFile) {
            report(what, false, "The app is outside of Mesa's storage")
            return
        }
        if (!activity.packageManager.canRequestPackageInstalls()) {
            val settings = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${activity.packageName}"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            activity.startActivity(settings)
            report(what, false, "Allow installs from Mesa, then tap ${what.again} again")
            return
        }
        Thread { commit(activity, what, apk) }.start()
    }

    private fun commit(activity: Activity, what: What, apk: File) {
        val params = PackageInstaller.SessionParams(
            PackageInstaller.SessionParams.MODE_FULL_INSTALL,
        ).apply {
            if (what == What.UPDATE) setAppPackageName(activity.packageName)
            // Android still asks before an app is there for the first time.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            }
        }
        val installer = activity.packageManager.packageInstaller
        val sessionId = try {
            installer.createSession(params)
        } catch (err: Exception) {
            report(what, false, err.javaClass.simpleName)
            return
        }
        val session = try {
            installer.openSession(sessionId)
        } catch (err: Exception) {
            report(what, false, err.javaClass.simpleName)
            return
        }
        try {
            val callback = Intent(activity, InstallStatusReceiver::class.java)
                .putExtra(InstallStatusReceiver.WHAT, what.name)
            val pending = PendingIntent.getBroadcast(
                activity,
                sessionId,
                callback,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
            )
            session.openWrite("app.apk", 0, apk.length()).use { out ->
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
            report(what, false, err.javaClass.simpleName)
        } finally {
            session.close()
        }
    }

    /** Report a non-secret install result back to the daemon. */
    fun report(what: What, ok: Boolean, text: String) {
        try {
            MesaNative.nativeReportHostNotice(what.scope, ok, text)
        } catch (err: Exception) {
            android.util.Log.w(TAG, "report failed: ${err.javaClass.simpleName}")
        }
    }
}
