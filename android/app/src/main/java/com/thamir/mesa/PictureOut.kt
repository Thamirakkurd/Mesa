package com.thamir.mesa

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.util.Log
import android.webkit.MimeTypeMap
import android.widget.Toast
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import org.json.JSONObject

/** A file of a chat goes out of Mesa: to the clipboard, to the phone's photos, or to another app. */
object PictureOut {
    private const val TAG = "mesa-picture"

    /** What is on the clipboard is a copy in this folder. Other apps can read nothing else. */
    private const val SHELF = "clipboard"

    /** What the engine lets an answer name, below Mesa's own folder. */
    private val OPEN_FOLDERS = listOf("workspace", "ubuntu/root", "ubuntu/tmp")

    /** Call it off the UI thread. */
    fun copy(context: Context, asked: String) = hand(context, asked, "Copied") { file, ask ->
        val uri = shelve(context, file, ask)
        val words = ask.optString("words").takeIf { it.isNotBlank() }
        val kinds = listOfNotNull(ask.getString("mime"), ClipDescription.MIMETYPE_TEXT_PLAIN.takeIf { words != null })
        val clip = ClipData(
            ClipDescription("Mesa", kinds.toTypedArray()),
            ClipData.Item(words, null, uri),
        )
        context.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
    }

    /** Call it off the UI thread. */
    fun save(context: Context, asked: String) = hand(context, asked, "Saved to your photos") { file, ask ->
        val photos = context.contentResolver
        val mime = ask.getString("mime")
        val isVideo = mime.startsWith("video/")
        val about = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, cleanName(ask.getString("name"), file))
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, if (isVideo) "Movies/Mesa" else "Pictures/Mesa")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val album = if (isVideo) {
            MediaStore.Video.Media.EXTERNAL_CONTENT_URI
        } else {
            MediaStore.Images.Media.EXTERNAL_CONTENT_URI
        }
        val uri = photos.insert(album, about)
            ?: throw IOException("no place in the photos")
        photos.openOutputStream(uri)?.use { out -> file.inputStream().use { it.copyTo(out) } }
            ?: throw IOException("the photo cannot be written")
        about.clear()
        about.put(MediaStore.MediaColumns.IS_PENDING, 0)
        photos.update(uri, about, null, null)
    }

    /** Let the user choose an app for a file that an answer names. Call it off the UI thread. */
    fun open(context: Context, asked: String) = hand(context, asked, "") { file, ask ->
        val uri = shelve(context, file, ask)
        val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase())
        val show = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, mime ?: "*/*")
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        context.startActivity(Intent.createChooser(show, null).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    }

    /** Other apps can read only what lies on the shelf, and only when they are asked to. */
    private fun shelve(context: Context, file: File, ask: JSONObject): Uri {
        val shelf = File(context.filesDir, SHELF)
        shelf.deleteRecursively()
        shelf.mkdirs()
        val copy = File(shelf, cleanName(ask.getString("name"), file))
        file.copyTo(copy)
        return FileProvider.getUriForFile(context, "${context.packageName}.files", copy)
    }

    private fun hand(context: Context, asked: String, done: String, work: (File, JSONObject) -> Unit) {
        val said = try {
            val ask = JSONObject(asked)
            val file = File(ask.getString("path")).canonicalFile
            // Only what was attached in a chat, or stands in a project or in Ubuntu's own folders.
            val home = context.filesDir.canonicalPath
            val inside = OPEN_FOLDERS.any { file.path.startsWith("$home/$it/") }
            require(inside || (file.path.startsWith("$home/") && "/.mesa/attachments/" in file.path))
            work(file, ask)
            done
        } catch (err: Exception) {
            Log.w(TAG, "a picture could not go out: ${err.javaClass.simpleName}")
            "That did not work"
        }
        if (said.isEmpty()) return
        Handler(Looper.getMainLooper()).post { Toast.makeText(context, said, Toast.LENGTH_SHORT).show() }
    }

    private fun cleanName(name: String, file: File): String {
        val clean = name.replace(Regex("[^\\p{L}\\p{N}._ -]"), "_").takeLast(80)
        return if ('.' in clean) clean else "$clean.${file.extension.ifEmpty { "jpg" }}"
    }
}
