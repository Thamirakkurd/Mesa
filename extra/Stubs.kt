package com.thamir.mesa

import android.content.Context
import android.util.Log

object MesaNative {
    fun nativePilotAction(name: String) { Log.i("DOCK", "${android.os.SystemClock.uptimeMillis()} $name") }
    fun nativeAssistantText(text: String): Boolean { Log.i("DOCK", "TEXT [$text]"); return true }
    fun nativeAssistantConfirm(id: String, yes: Boolean) { Log.i("DOCK", "confirm $id $yes") }
}

object PilotOverlay {
    fun suppressForDock(ctx: Context, on: Boolean) = Unit
}

object LabPace { var by = 1000f }
