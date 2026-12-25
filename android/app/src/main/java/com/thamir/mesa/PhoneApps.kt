package com.thamir.mesa

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Bitmap
import android.graphics.Canvas
import android.util.Log
import android.webkit.WebResourceResponse
import androidx.core.content.ContextCompat
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream

/**
 * The apps on the phone, and those of them in which Mesa neither looks nor touches anything.
 * Rust decides which those are.
 */
internal object PhoneApps {
    private const val TAG = "MesaApps"

    /** Side of an icon in pixels. The page shows it at 40 dp. */
    private const val ICON = 144

    /** Packages with commas between them. The accessibility service keeps out of them. */
    @Volatile
    var locked = ""

    private val changed = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = tell(context)
    }

    /** Tell Rust which apps there are, now and each time that one comes or goes. */
    fun follow(context: Context) {
        val filter = IntentFilter(Intent.ACTION_PACKAGE_ADDED).apply {
            addAction(Intent.ACTION_PACKAGE_REMOVED)
            addDataScheme("package")
        }
        ContextCompat.registerReceiver(context, changed, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
        tell(context)
    }

    fun leave(context: Context) {
        try {
            context.unregisterReceiver(changed)
        } catch (err: IllegalArgumentException) {
            Log.d(TAG, "nobody was following: ${err.message}")
        }
    }

    /** Names come out of each app's own files, which takes a while. */
    private fun tell(context: Context) {
        val app = context.applicationContext
        Thread({
            val opened = Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
            val names = app.packageManager.queryIntentActivities(opened, 0)
                .filter { it.activityInfo.packageName != app.packageName }
                .associate { it.activityInfo.packageName to it.loadLabel(app.packageManager) }
            val lines = names.map { (id, name) -> "$id\t${name.toString().replace('\n', ' ')}" }
            MesaNative.nativePilotAction("apps\t${lines.joinToString("\n")}")
        }, "mesa-apps").start()
    }

    /** The icon of one app, for a page. */
    fun icon(context: Context, id: String): WebResourceResponse? = try {
        val drawable = context.packageManager.getApplicationIcon(id)
        val bitmap = Bitmap.createBitmap(ICON, ICON, Bitmap.Config.ARGB_8888)
        drawable.setBounds(0, 0, ICON, ICON)
        drawable.draw(Canvas(bitmap))
        val png = ByteArrayOutputStream()
        bitmap.compress(Bitmap.CompressFormat.PNG, 100, png)
        WebResourceResponse("image/png", null, ByteArrayInputStream(png.toByteArray()))
    } catch (err: Exception) {
        Log.d(TAG, "no icon: ${err.javaClass.simpleName}")
        null
    }
}
