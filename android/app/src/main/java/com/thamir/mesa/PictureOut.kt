package com.thamir.mesa

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Environment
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
    private val OUTPUT = Regex("""(?:workspace|chat-files/[a-zA-Z0-9_-]+/(?:workspace|mnt/data)|ubuntu(?:-[0-9.]+)?/(?:root|tmp|workspace|mnt/data))/.+""")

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
        val mime = ask.getString("mime")
        val video = mime.startsWith("video/")
        val album = if (video) MediaStore.Video.Media.EXTERNAL_CONTENT_URI else MediaStore.Images.Media.EXTERNAL_CONTENT_URI
        publish(context, file, cleanName(ask.getString("name"), file), mime, album, if (video) "Movies/Mesa" else "Pictures/Mesa")
    }

    /** Stream directly into Downloads, including files too large for the WebView. */
    fun download(context: Context, asked: String) = hand(context, asked, "Saved to Downloads") { file, ask ->
        val name = cleanName(ask.getString("name"), file)
        val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(file.extension.lowercase())
            ?: "application/octet-stream"
        publish(context, file, name, mime, MediaStore.Downloads.EXTERNAL_CONTENT_URI, Environment.DIRECTORY_DOWNLOADS)
    }

    private fun publish(context: Context, file: File, name: String, mime: String, collection: Uri, folder: String) {
        val resolver = context.contentResolver
        val about = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, name)
            put(MediaStore.MediaColumns.MIME_TYPE, mime)
            put(MediaStore.MediaColumns.RELATIVE_PATH, folder)
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val uri = resolver.insert(collection, about) ?: throw IOException("Cannot create file")
        try {
            val size = file.length()
            val written = resolver.openOutputStream(uri)?.use { out ->
                file.inputStream().use { it.copyTo(out) }
            }
            if (written != size) throw IOException("Incomplete copy")
            about.clear()
            about.put(MediaStore.MediaColumns.IS_PENDING, 0)
            if (resolver.update(uri, about, null, null) != 1) throw IOException("Cannot publish file")
        } catch (err: Exception) {
            runCatching { resolver.delete(uri, null, null) }
            throw err
        }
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
            // The daemon has checked the owner. Recheck its path on the IO
            // thread so a symlink cannot redirect a queued copy.
            val home = context.filesDir
            val path = File(ask.getString("path"))
            val rel = path.relativeTo(home).path
            require(OUTPUT.matches(rel) && rel.split('/').none { it == ".." })
            val file = path.canonicalFile
            require(file == File(home.canonicalFile, rel) && file.isFile)
            work(file, ask)
            done
        } catch (err: Exception) {
            Log.w(TAG, "file action failed: ${err.javaClass.simpleName}")
            "That did not work"
        }
        if (said.isEmpty()) return
        Handler(Looper.getMainLooper()).post { Toast.makeText(context, said, Toast.LENGTH_SHORT).show() }
    }

    private fun cleanName(name: String, file: File): String {
        val clean = name.replace(Regex("[^\\p{L}\\p{N}._ -]"), "_").takeLast(80)
        val safe = clean.trim(' ', '.').ifEmpty { "download" }
        return if ('.' in safe || file.extension.isEmpty()) safe else "$safe.${file.extension}"
    }
}
