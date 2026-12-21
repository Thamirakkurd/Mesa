package com.thamir.mesa

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import java.io.ByteArrayOutputStream
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Continuous screen capture through MediaProjection (Android 14+ lifecycle).
 *
 * The order below is load-bearing and must not be reordered:
 *  1. a FRESH consent Intent per session (never a cached one),
 *  2. the service is promoted with the MEDIA_PROJECTION type BEFORE
 *     `getMediaProjection`,
 *  3. `registerCallback` BEFORE `createVirtualDisplay`,
 *  4. images are throttled, scaled and JPEG-encoded off the UI thread.
 *
 * This is a thin shim: it captures and forwards, and makes no decisions.
 */
object ScreenCaptureShim {
    private const val TAG = "ScreenCapture"
    private const val MAX_EDGE = 1280
    private const val JPEG_QUALITY = 75
    private const val MIN_FRAME_MS = 500L // <= 2 FPS
    private const val THREAD_NAME = "mesa-proj"

    private val running = AtomicBoolean(false)
    @Volatile private var projection: MediaProjection? = null
    @Volatile private var display: VirtualDisplay? = null
    @Volatile private var reader: ImageReader? = null
    @Volatile private var thread: HandlerThread? = null
    @Volatile private var handler: Handler? = null
    @Volatile private var lastFrameAt = 0L

    fun isRunning(): Boolean = running.get()

    /** The consent Intent to launch (always a fresh one). */
    fun requestIntent(ctx: Context): Intent? {
        val manager = ctx.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
        return manager?.createScreenCaptureIntent()
    }

    /**
     * Start capturing with the result of the consent dialog.
     *
     * The caller has already promoted the service with the MEDIA_PROJECTION
     * foreground type (step 2), which Android requires before this call.
     */
    fun start(ctx: Context, resultCode: Int, data: Intent, service: MesaService) {
        if (running.getAndSet(true)) {
            // Second consent while capturing: the first session keeps the mic.
            return
        }
        if (resultCode != Activity.RESULT_OK) {
            running.set(false)
            onDeclined(service)
            return
        }
        val manager = ctx.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
        if (manager == null) {
            running.set(false)
            return
        }
        val metrics = ctx.resources.displayMetrics
        val scale = minOf(
            1f,
            MAX_EDGE.toFloat() / maxOf(metrics.widthPixels, metrics.heightPixels).toFloat(),
        )
        val width = maxOf(1, (metrics.widthPixels * scale).toInt())
        val height = maxOf(1, (metrics.heightPixels * scale).toInt())

        val thread = HandlerThread(THREAD_NAME).also { it.start() }
        this.thread = thread
        val bg = Handler(thread.looper)
        handler = bg

        val proj = manager.getMediaProjection(resultCode, data)
        if (proj == null) {
            Log.w(TAG, "getMediaProjection returned null")
            stop(service)
            return
        }
        projection = proj
        val imageReader = ImageReader.newInstance(width, height, android.graphics.PixelFormat.RGBA_8888, 2)
        reader = imageReader

        // Step 3: the callback must exist before the display.
        proj.registerCallback(
            object : MediaProjection.Callback() {
                override fun onStop() {
                    if (projection !== proj) return
                    Log.i(TAG, "projection stopped by the system or the user")
                    stop(service)
                }
            },
            bg,
        )

        imageReader.setOnImageAvailableListener({ source ->
            val now = System.currentTimeMillis()
            if (now - lastFrameAt < MIN_FRAME_MS) {
                source.acquireLatestImage()?.close()
                return@setOnImageAvailableListener
            }
            lastFrameAt = now
            try {
                forward(source)
            } catch (err: Exception) {
                Log.w(TAG, "frame failed: ${err.javaClass.simpleName}")
            }
        }, bg)

        // Step 4: the display itself.
        display = proj.createVirtualDisplay(
            "mesa-projection",
            width,
            height,
            metrics.densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
            imageReader.surface,
            null,
            bg,
        )
    }

    /** Copy the newest image into a JPEG and hand it to Rust. */
    private fun forward(source: ImageReader) {
        val image = source.acquireLatestImage() ?: return
        try {
            val plane = image.planes[0]
            val buffer = plane.buffer
            val pixelStride = plane.pixelStride
            val rowStride = plane.rowStride
            val rowPadding = rowStride - pixelStride * image.width
            val widthWithPadding = image.width + rowPadding / pixelStride
            val bitmap = android.graphics.Bitmap.createBitmap(
                widthWithPadding,
                image.height,
                android.graphics.Bitmap.Config.ARGB_8888,
            )
            bitmap.copyPixelsFromBuffer(buffer)
            val cropped = android.graphics.Bitmap.createBitmap(bitmap, 0, 0, image.width, image.height)
            val out = ByteArrayOutputStream()
            cropped.compress(android.graphics.Bitmap.CompressFormat.JPEG, JPEG_QUALITY, out)
            MesaNative.nativeAssistantFrame(out.toByteArray(), image.width, image.height)
            bitmap.recycle()
            cropped.recycle()
        } finally {
            // Always release, on every path.
            image.close()
        }
    }

    /** The user declined the consent dialog: tell Rust and fall back. */
    private fun onDeclined(service: MesaService) {
        MesaNative.nativeReportHostNotice(
            "assistant",
            false,
            "Screen sharing declined",
        )
        service.setProjectionActive(false)
    }

    /** Tear everything down in reverse order. */
    fun stop(service: MesaService?, notify: Boolean = true) {
        if (!running.getAndSet(false)) return
        try {
            display?.release()
        } catch (_: Exception) {
        }
        display = null
        try {
            reader?.close()
        } catch (_: Exception) {
        }
        reader = null
        try {
            projection?.stop()
        } catch (_: Exception) {
        }
        projection = null
        thread?.quitSafely()
        thread = null
        handler = null
        service?.setProjectionActive(false)
        if (notify) MesaNative.nativePilotAction("assistant_capture_stopped")
    }

    /** Android version this path needs. */
    fun supported(): Boolean = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
}
