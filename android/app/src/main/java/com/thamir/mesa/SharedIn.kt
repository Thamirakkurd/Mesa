package com.thamir.mesa

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import java.util.concurrent.atomic.AtomicLong

/** What another app hands over through Android's share menu. */
internal class SharedIn private constructor(
    private val subject: String,
    private val text: String,
    private val files: List<Uri>,
) {
    /**
     * Open a new chat with it. The engine hears of the chat first, so that the files find it.
     * [stage] copies a file and hands it over; it must run in the order it is asked.
     */
    fun deliver(stage: (String, Uri) -> Unit) {
        val id = "shared-${System.currentTimeMillis()}-${count.incrementAndGet()}"
        MesaNative.nativePilotAction("share\t$id\t${subject.replace('\t', ' ')}\t$text")
        for (file in files) stage(id, file)
    }

    companion object {
        private const val MAX_FILES = 10
        private const val MAX_TEXT = 200_000
        private val count = AtomicLong(0)

        /** Null: [intent] shares nothing, or only was looked at again in the recent apps. */
        fun from(ctx: Context, intent: Intent?): SharedIn? {
            val action = intent?.action
            if (action != Intent.ACTION_SEND && action != Intent.ACTION_SEND_MULTIPLE) return null
            if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return null
            val files = streams(intent).filter { isForeign(ctx, it) }.take(MAX_FILES)
            val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString().orEmpty().take(MAX_TEXT)
            val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)
                ?: intent.getStringExtra(Intent.EXTRA_TITLE)
            if (files.isEmpty() && text.isBlank()) return null
            return SharedIn(subject.orEmpty().take(200), text, files)
        }

        private fun streams(intent: Intent): List<Uri> {
            val many = intent.action == Intent.ACTION_SEND_MULTIPLE
            return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                if (many) {
                    intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
                } else {
                    listOfNotNull(intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java))
                }
            } else {
                @Suppress("DEPRECATION")
                if (many) {
                    intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
                } else {
                    listOfNotNull(intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM))
                }
            }
        }

        /**
         * Mesa reads the file with its own rights. Another app must not make it read Mesa's own
         * files that way, so only files that other apps offer are taken.
         */
        private fun isForeign(ctx: Context, uri: Uri): Boolean =
            uri.scheme == ContentResolver.SCHEME_CONTENT &&
                uri.authority?.substringAfterLast('@')?.startsWith(ctx.packageName) == false
    }
}
