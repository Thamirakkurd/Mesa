package com.thamir.mesa

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Bundle
import org.json.JSONObject

/**
 * The door for the sliders in the test app of a game (`programs/guest/game_tune.gd`). They ask for
 * Mesa's colours, and hand over the numbers that the user keeps.
 *
 * Any app can knock here. Android tells who it is, and an app can only change numbers in the
 * project from which Mesa has made it.
 */
class TuneDoor : ContentProvider() {
    override fun onCreate() = true

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle? {
        val ctx = context ?: return null
        val app = callingPackage?.takeIf { it.endsWith(TEST_APP) } ?: return null
        val text = when (method) {
            "look" -> look(ctx)
            "keep" -> if (MesaNative.nativeKeepNumbers(ctx.filesDir.path, app, arg.orEmpty())) "kept" else ""
            else -> return null
        }
        return Bundle().apply { putString("text", text) }
    }

    private fun look(ctx: Context): String {
        MesaLook.start(ctx)
        // Godot reads the transparent part last, and Android has it first.
        val colours = MesaLook.overGame(ctx).mapValues { (_, argb) ->
            "%08x".format(argb.rotateLeft(8))
        }
        return JSONObject(colours).toString()
    }

    override fun query(
        uri: Uri,
        columns: Array<String>?,
        where: String?,
        args: Array<String>?,
        order: String?,
    ) = null

    override fun getType(uri: Uri) = null

    override fun insert(uri: Uri, values: ContentValues?) = null

    override fun delete(uri: Uri, where: String?, args: Array<String>?) = 0

    override fun update(uri: Uri, values: ContentValues?, where: String?, args: Array<String>?) = 0

    private companion object {
        /** What the names of all test apps end with. */
        const val TEST_APP = ".mesatest"
    }
}
