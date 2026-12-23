package com.thamir.mesa

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.util.Log
import android.widget.Toast
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import org.json.JSONObject

/** A picture of a chat goes out of Mesa: to the clipboard, or to the phone's photos. */
object PictureOut {
    private const val TAG = "mesa-picture"

    /** What is on the clipboard is a copy in this folder. Other apps can read nothing else. */
    private const val SHELF = "clipboard"

    /** Call it off the UI thread. */
    fun copy(context: Context, asked: String) = hand(context, asked, "Copied") { file, ask ->
        val shelf = File(context.filesDir, SHELF)
        shelf.deleteRecursively()
        shelf.mkdirs()
        val copy = File(shelf, cleanName(ask.getString("name"), file))
        file.copyTo(copy)
        val uri = FileProvider.getUriForFile(context, "${context.packageName}.files", copy)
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
        val about = ContentValues().apply {
            put(MediaStore.Images.Media.DISPLAY_NAME, cleanName(ask.getString("name"), file))
            put(MediaStore.Images.Media.MIME_TYPE, ask.getString("mime"))
            put(MediaStore.Images.Media.RELATIVE_PATH, "Pictures/Mesa")
            put(MediaStore.Images.Media.IS_PENDING, 1)
        }
        val uri = photos.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, about)
            ?: throw IOException("no place in the photos")
        photos.openOutputStream(uri)?.use { out -> file.inputStream().use { it.copyTo(out) } }
            ?: throw IOException("the photo cannot be written")
        about.clear()
        about.put(MediaStore.Images.Media.IS_PENDING, 0)
        photos.update(uri, about, null, null)
    }

    private fun hand(context: Context, asked: String, done: String, work: (File, JSONObject) -> Unit) {
        val said = try {
            val ask = JSONObject(asked)
            val file = File(ask.getString("path")).canonicalFile
            // Only files that were attached in a chat.
            require(file.path.startsWith(context.filesDir.canonicalPath) && "/.mesa/attachments/" in file.path)
            work(file, ask)
            done
        } catch (err: Exception) {
            Log.w(TAG, "a picture could not go out: ${err.javaClass.simpleName}")
            "That did not work"
        }
        Handler(Looper.getMainLooper()).post { Toast.makeText(context, said, Toast.LENGTH_SHORT).show() }
    }

    private fun cleanName(name: String, file: File): String {
        val clean = name.replace(Regex("[^\\p{L}\\p{N}._ -]"), "_").takeLast(80)
        return if ('.' in clean) clean else "$clean.${file.extension.ifEmpty { "jpg" }}"
    }
}
