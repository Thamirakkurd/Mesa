package com.thamir.mesa

import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import androidx.core.content.IntentCompat

/** Receives PackageInstaller commit results and reports them to the daemon. */
class UpdateStatusReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.getIntExtra(
            PackageInstaller.EXTRA_STATUS,
            PackageInstaller.STATUS_FAILURE,
        )) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirmation = IntentCompat.getParcelableExtra(
                    intent,
                    Intent.EXTRA_INTENT,
                    Intent::class.java,
                )
                if (confirmation == null) {
                    UpdateInstaller.report(false, "Install confirmation was unavailable")
                    return
                }
                confirmation.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                try {
                    context.startActivity(confirmation)
                } catch (err: ActivityNotFoundException) {
                    UpdateInstaller.report(false, "Install confirmation could not be opened")
                } catch (err: SecurityException) {
                    UpdateInstaller.report(false, "Install confirmation was blocked")
                }
            }
            PackageInstaller.STATUS_SUCCESS -> {
                UpdateInstaller.report(true, "Update installed")
            }
            else -> {
                val message = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)
                    ?: "Install failed"
                UpdateInstaller.report(false, message)
            }
        }
    }
}
