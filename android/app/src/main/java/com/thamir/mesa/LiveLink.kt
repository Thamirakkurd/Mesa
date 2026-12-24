package com.thamir.mesa

import android.content.ContentProvider
import android.content.ContentValues
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.os.Process

/**
 * The door for Mesa's helper, which runs with the rights of the shell. It leaves its screen for
 * live apps here (`driver/LiveScreen.java`) and tells what happens on it.
 *
 * The manifest asks for a permission that Android gives to no app, only to the shell.
 */
class LiveLink : ContentProvider() {
    override fun onCreate() = true

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle? {
        val caller = Binder.getCallingUid()
        if (caller != Process.SHELL_UID && caller != Process.ROOT_UID) return null
        if (method == "screen") {
            screen = extras?.getBinder("screen")
            onScreen?.invoke()
        } else {
            onNews?.invoke(method, extras?.getString("text").orEmpty(), extras?.getInt("number") ?: 0)
        }
        return Bundle()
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

    companion object {
        /** The helper's end of the screen. It is dead when the helper has gone. */
        @Volatile
        var screen: IBinder? = null
            private set

        /** A new helper is there. */
        @Volatile
        var onScreen: (() -> Unit)? = null

        /** What happened, words about it, and the number of a page. */
        @Volatile
        var onNews: ((String, String, Int) -> Unit)? = null
    }
}
