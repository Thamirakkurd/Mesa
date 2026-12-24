package com.thamir.mesa

import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import androidx.core.content.IntentCompat

/** Hears from Android how installing went, and tells the daemon. */
class InstallStatusReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val what = AppInstaller.What.entries.find { it.name == intent.getStringExtra(WHAT) }
            ?: return
        val status = intent.getIntExtra(
            PackageInstaller.EXTRA_STATUS,
            PackageInstaller.STATUS_FAILURE,
        )
        when (status) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> ask(context, intent, what)
            PackageInstaller.STATUS_SUCCESS -> AppInstaller.report(what, true, "Installed")
            // The user said no and knows it.
            PackageInstaller.STATUS_FAILURE_ABORTED -> AppInstaller.report(what, false, "")
            // It was signed with another key, such as before Ubuntu was installed again.
            PackageInstaller.STATUS_FAILURE_CONFLICT -> AppInstaller.report(
                what,
                false,
                "An older one from elsewhere is on the phone. Remove it, then tap ${what.again} again",
            )
            else -> AppInstaller.report(what, false, message(intent))
        }
    }

    /** Android wants to ask the user. */
    private fun ask(context: Context, intent: Intent, what: AppInstaller.What) {
        val question =
            IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java)
        if (question == null) {
            AppInstaller.report(what, false, "Android's question was not there")
            return
        }
        try {
            context.startActivity(question.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (err: ActivityNotFoundException) {
            AppInstaller.report(what, false, "Android's question could not be opened")
        } catch (err: SecurityException) {
            AppInstaller.report(what, false, "Android's question was blocked")
        }
    }

    private fun message(intent: Intent) =
        intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "It was not installed"

    companion object {
        const val WHAT = "what"
    }
}
