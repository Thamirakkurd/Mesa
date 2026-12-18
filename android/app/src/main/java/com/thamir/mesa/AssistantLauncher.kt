package com.thamir.mesa

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import org.json.JSONArray
import org.json.JSONObject

/**
 * Thin OS calls for the assistant: one launcher query for the current profile
 * and one launcher intent. App matching and every decision stay in Rust. The
 * query is bounded, keyed to the ask that wanted it and never leaves this
 * process except as the reply to that ask. No QUERY_ALL_PACKAGES, shell, web
 * fallback, arbitrary URI or package taken from another app is involved.
 */
object AssistantLauncher {
    const val MAX_PACKAGES = 2_000
    const val MAX_LAUNCHERS = 8
    private const val MAX_LABEL = 160

    /**
     * Every MAIN + LAUNCHER activity of the current user, grouped by package with
     * its labels, enabled and exported state and the actual launcher component.
     * Blocking: call it off the UI thread.
     */
    fun inventoryJson(context: Context, query: Long): String {
        val pm = context.packageManager
        val probe = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
        val found = if (Build.VERSION.SDK_INT >= 33) {
            pm.queryIntentActivities(
                probe,
                PackageManager.ResolveInfoFlags.of(PackageManager.MATCH_DISABLED_COMPONENTS.toLong()),
            )
        } else {
            @Suppress("DEPRECATION")
            pm.queryIntentActivities(probe, PackageManager.MATCH_DISABLED_COMPONENTS)
        }
        val grouped = LinkedHashMap<String, JSONObject>()
        for (info in found) {
            val activity = info.activityInfo ?: continue
            val pkg = activity.packageName ?: continue
            if (!grouped.containsKey(pkg) && grouped.size >= MAX_PACKAGES) continue
            val app = grouped.getOrPut(pkg) {
                JSONObject()
                    .put("package", pkg)
                    .put("label", bounded(info.loadLabel(pm)?.toString().orEmpty()))
                    .put("app_label", bounded(activity.applicationInfo?.loadLabel(pm)?.toString().orEmpty()))
                    .put("enabled", appEnabled(pm, pkg, activity.applicationInfo?.enabled ?: false))
                    .put("launchers", JSONArray())
            }
            val launchers = app.getJSONArray("launchers")
            if (launchers.length() >= MAX_LAUNCHERS) continue
            launchers.put(
                JSONObject()
                    .put("class", activity.name)
                    .put("exported", activity.exported)
                    .put("enabled", componentEnabled(pm, pkg, activity.name, activity.enabled)),
            )
        }
        return JSONObject()
            .put("query", query)
            .put("apps", JSONArray(grouped.values.toList()))
            .toString()
    }

    private fun bounded(label: String): String =
        label.filter { !it.isISOControl() }.take(MAX_LABEL).trim()

    private fun appEnabled(pm: PackageManager, pkg: String, declared: Boolean): Boolean =
        try {
            when (pm.getApplicationEnabledSetting(pkg)) {
                PackageManager.COMPONENT_ENABLED_STATE_ENABLED -> true
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED_USER,
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED -> false
                else -> declared
            }
        } catch (_: IllegalArgumentException) {
            declared
        }

    private fun componentEnabled(
        pm: PackageManager,
        pkg: String,
        name: String,
        declared: Boolean,
    ): Boolean =
        try {
            when (pm.getComponentEnabledSetting(ComponentName(pkg, name))) {
                PackageManager.COMPONENT_ENABLED_STATE_ENABLED -> true
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED,
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED_USER,
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED_UNTIL_USED -> false
                else -> declared
            }
        } catch (_: IllegalArgumentException) {
            declared
        }

    /** The one outgoing launcher intent for [pkg] and [cls]. Never reads an extra. */
    fun launcherIntent(pkg: String, cls: String): Intent =
        Intent.makeMainActivity(ComponentName(pkg, cls)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    /**
     * Send the launcher intent once from the visible [surface]. The caller has
     * already checked the invocation, the unlocked phone and the single-use
     * request. Returns the answer Rust expects: `sent`, `blocked` or `error`. A
     * sent intent does not prove the app is in front, and nothing here claims it.
     */
    fun send(surface: Activity, pkg: String, cls: String): String =
        try {
            surface.startActivity(launcherIntent(pkg, cls))
            "sent"
        } catch (_: ActivityNotFoundException) {
            "error"
        } catch (_: SecurityException) {
            "blocked"
        }
}
