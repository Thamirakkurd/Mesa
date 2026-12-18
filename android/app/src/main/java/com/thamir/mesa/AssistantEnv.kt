package com.thamir.mesa

import android.Manifest
import android.app.role.RoleManager
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.core.content.ContextCompat
import org.json.JSONObject

/**
 * What Android currently allows for the assistant, as plain flags. Rust turns
 * them into the Settings rows. Reading them never prompts and changes nothing.
 */
object AssistantEnv {
    fun json(context: Context): String =
        JSONObject()
            .put("overlay", Settings.canDrawOverlays(context))
            .put(
                "mic",
                ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) ==
                    PackageManager.PERMISSION_GRANTED,
            )
            .put("role", role(context))
            .toString()

    private fun role(context: Context): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return "unavailable"
        val manager = context.getSystemService(RoleManager::class.java) ?: return "unavailable"
        if (!manager.isRoleAvailable(RoleManager.ROLE_ASSISTANT)) return "unavailable"
        return if (manager.isRoleHeld(RoleManager.ROLE_ASSISTANT)) "held" else "not_held"
    }

    /** Report the flags to Rust. Call it off the UI thread when a host is at hand. */
    fun report(context: Context) {
        val host = context.assistantHost()
        host.executor.execute { host.native.event("env", "", json(context)) }
    }
}
