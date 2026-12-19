package com.thamir.mesa

import android.app.PendingIntent
import android.content.Intent
import android.graphics.drawable.Icon
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import androidx.annotation.RequiresApi

/**
 * Quick Settings tile: toggles the assistant when Mesa is running, otherwise
 * opens it. Pure routing - the toggle decision is made in Rust.
 */
@RequiresApi(Build.VERSION_CODES.N)
class AssistantTileService : TileService() {
    override fun onStartListening() {
        super.onStartListening()
        qsTile?.let { tile ->
            tile.state = if (MesaService.assistantRunning) Tile.STATE_ACTIVE else Tile.STATE_INACTIVE
            tile.label = "Mesa Assistant"
            tile.updateTile()
        }
    }

    override fun onClick() {
        super.onClick()
        if (MesaService.assistantRunning) {
            MesaNative.nativePilotAction("assistant_toggle")
            return
        }
        val intent = Intent(this, MainActivity::class.java).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            putExtra(MainActivity.EXTRA_OPEN_ASSISTANT, true)
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startActivityAndCollapse(
                PendingIntent.getActivity(
                    this,
                    0,
                    intent,
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                ),
            )
        } else {
            @Suppress("DEPRECATION")
            startActivityAndCollapse(intent)
        }
    }

    /** Unused icon hook kept for future themed tiles. */
    internal fun icon(): Icon? = qsTile?.icon
}
