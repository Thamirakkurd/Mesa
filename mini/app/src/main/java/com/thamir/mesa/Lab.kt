package com.thamir.mesa

import android.app.Activity
import android.os.Bundle
import android.util.Log
import java.io.File

object MesaNative {
    @JvmStatic
    fun nativeReportHostNotice(scope: String, ok: Boolean, text: String): Boolean {
        Log.i("LABSAYS", "$scope ok=$ok text=[$text]")
        return true
    }
}

class LabActivity : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        val open = intent.getStringExtra("open")
        if (open != null) {
            packageManager.getLaunchIntentForPackage(open)?.let(::startActivity)
            return
        }
        val from = File(getExternalFilesDir(null), intent.getStringExtra("apk") ?: return)
        val to = File(filesDir, "updates/test-app.apk")
        to.parentFile?.mkdirs()
        from.copyTo(to, overwrite = true)
        AppInstaller.install(this, AppInstaller.What.TEST_APP, to.path)
    }
}
