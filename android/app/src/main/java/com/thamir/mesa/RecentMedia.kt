package com.thamir.mesa

import android.Manifest
import android.app.Activity
import android.content.ContentUris
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.os.Build
import android.provider.MediaStore
import android.util.Base64
import android.util.Log
import android.util.Size
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream

/**
 * Newest photos and videos for the long-press pop-up on the composer's +.
 * Only URIs and small JPEG thumbnails leave this file; the picked item is
 * staged through the same path as a SAF pick.
 */
object RecentMedia {
    const val REQUEST_MEDIA = 41
    private const val TAG = "MesaMedia"
    private const val LIMIT = 12
    private const val THUMB_PX = 240

    private fun permissions(): Array<String> = when {
        Build.VERSION.SDK_INT >= 34 -> arrayOf(
            Manifest.permission.READ_MEDIA_IMAGES,
            Manifest.permission.READ_MEDIA_VIDEO,
            Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED,
        )
        Build.VERSION.SDK_INT >= 33 -> arrayOf(
            Manifest.permission.READ_MEDIA_IMAGES,
            Manifest.permission.READ_MEDIA_VIDEO,
        )
        else -> arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
    }

    /** Full or "selected photos" access counts as allowed. */
    private fun allowed(activity: Activity): Boolean = permissions().any {
        ContextCompat.checkSelfPermission(activity, it) == PackageManager.PERMISSION_GRANTED
    }

    /** Main thread: query now, or ask for access first. */
    fun request(activity: Activity, io: (Runnable) -> Unit) {
        if (allowed(activity)) {
            io(Runnable { send(query(activity), false) })
        } else {
            ActivityCompat.requestPermissions(activity, permissions(), REQUEST_MEDIA)
        }
    }

    /** Answer to the permission prompt: query, or tell Rust it was refused. */
    fun onPermissionResult(activity: Activity, io: (Runnable) -> Unit) {
        if (allowed(activity)) {
            io(Runnable { send(query(activity), false) })
        } else {
            send(JSONArray(), true)
        }
    }

    private fun send(items: JSONArray, denied: Boolean) {
        val reply = JSONObject().put("denied", denied).put("items", items)
        MesaNative.nativeSpeechEvent("recent_media", reply.toString())
    }

    private fun query(activity: Activity): JSONArray {
        val out = JSONArray()
        val resolver = activity.contentResolver
        val collection = MediaStore.Files.getContentUri("external")
        val projection = arrayOf(
            MediaStore.Files.FileColumns._ID,
            MediaStore.Files.FileColumns.MEDIA_TYPE,
            MediaStore.Video.VideoColumns.DURATION,
        )
        val selection = "${MediaStore.Files.FileColumns.MEDIA_TYPE} IN (?, ?)"
        val args = arrayOf(
            MediaStore.Files.FileColumns.MEDIA_TYPE_IMAGE.toString(),
            MediaStore.Files.FileColumns.MEDIA_TYPE_VIDEO.toString(),
        )
        val order = "${MediaStore.Files.FileColumns.DATE_ADDED} DESC"
        try {
            resolver.query(collection, projection, selection, args, order)?.use { cursor ->
                val idCol = cursor.getColumnIndexOrThrow(MediaStore.Files.FileColumns._ID)
                val typeCol = cursor.getColumnIndexOrThrow(MediaStore.Files.FileColumns.MEDIA_TYPE)
                val durCol = cursor.getColumnIndex(MediaStore.Video.VideoColumns.DURATION)
                while (cursor.moveToNext() && out.length() < LIMIT) {
                    val id = cursor.getLong(idCol)
                    val video = cursor.getInt(typeCol) == MediaStore.Files.FileColumns.MEDIA_TYPE_VIDEO
                    val base = if (video) {
                        MediaStore.Video.Media.EXTERNAL_CONTENT_URI
                    } else {
                        MediaStore.Images.Media.EXTERNAL_CONTENT_URI
                    }
                    val uri = ContentUris.withAppendedId(base, id)
                    val thumb = try {
                        val bitmap = resolver.loadThumbnail(uri, Size(THUMB_PX, THUMB_PX), null)
                        val bytes = ByteArrayOutputStream()
                        bitmap.compress(Bitmap.CompressFormat.JPEG, 72, bytes)
                        Base64.encodeToString(bytes.toByteArray(), Base64.NO_WRAP)
                    } catch (err: Exception) {
                        ""
                    }
                    val duration = if (video && durCol >= 0) cursor.getLong(durCol) else 0L
                    out.put(
                        JSONObject()
                            .put("uri", uri.toString())
                            .put("video", video)
                            .put("duration_ms", duration)
                            .put("thumbnail", thumb),
                    )
                }
            }
        } catch (err: Exception) {
            Log.w(TAG, "recent media query failed: ${err.javaClass.simpleName}")
        }
        return out
    }
}
