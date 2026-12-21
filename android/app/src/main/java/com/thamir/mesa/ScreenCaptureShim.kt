package com.thamir.mesa

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.Image
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.SystemClock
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
    private const val MIN_FRAME_MS = 250L // <= 4 FPS
    private const val THREAD_NAME = "mesa-proj"

    // A result can outlive the Assistant run that launched the dialog.
    private var awaitingConsent = false
    private var cancelledConsent = false
    private val running = AtomicBoolean(false)
    @Volatile private var projection: MediaProjection? = null
    @Volatile private var display: VirtualDisplay? = null
    @Volatile private var reader: ImageReader? = null
    @Volatile private var thread: HandlerThread? = null
    @Volatile private var handler: Handler? = null
    @Volatile private var lastFrameAt = 0L

    // Only touched on the capture thread.
    private var newest: Image? = null
    private var sendPending = false

    fun isRunning(): Boolean = running.get()

    /** The consent Intent to launch (always a fresh one). */
    @Synchronized
    fun requestIntent(ctx: Context): Intent? {
        if (awaitingConsent || running.get()) return null
        val manager = ctx.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
        val intent = manager?.createScreenCaptureIntent() ?: return null
        awaitingConsent = true
        cancelledConsent = false
        return intent
    }

    fun reject(message: String) {
        MesaNative.nativeReportHostNotice("assistant", false, message)
        MesaNative.nativePilotAction("assistant_capture_stopped")
    }

    @Synchronized
    fun launchFailed() {
        awaitingConsent = false
        reject("Could not request screen sharing")
    }

    @Synchronized
    fun finishConsent(ctx: Context, code: Int, data: Intent?, service: MesaService?) {
        if (!awaitingConsent) return
        awaitingConsent = false
        if (cancelledConsent) return
        if (code != Activity.RESULT_OK || data == null || service == null) {
            reject("Screen share permission was declined")
            return
        }
        if (!service.setProjectionActive(true)) {
            reject("Screen sharing could not start the foreground service")
            return
        }
        running.set(true)
        lastFrameAt = 0L
        newest = null
        sendPending = false
        try {
            start(ctx, code, data, service)
        } catch (err: Exception) {
            Log.w(TAG, "projection failed: " + err.javaClass.simpleName)
            stop(service)
        }
    }

    /** The service has already promoted itself with the projection type. */
    private fun start(ctx: Context, resultCode: Int, data: Intent, service: MesaService) {
        val manager = ctx.getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
        if (manager == null) {
            stop(service)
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
        val imageReader = ImageReader.newInstance(width, height, android.graphics.PixelFormat.RGBA_8888, 3)
        reader = imageReader

        // Step 3: the callback must exist before the display.
        proj.registerCallback(
            object : MediaProjection.Callback() {
                override fun onStop() {
                    synchronized(ScreenCaptureShim) {
                        if (projection !== proj) return
                        Log.i(TAG, "projection stopped by the system or the user")
                        stop(service)
                    }
                }
            },
            bg,
        )

        // Android sends a picture only when the screen changes. The last one of a burst
        // shows the final screen, so it is kept and sent a little later, never dropped.
        imageReader.setOnImageAvailableListener({ source ->
            try {
                if (source !== reader || !running.get()) return@setOnImageAvailableListener
                val image = source.acquireLatestImage() ?: return@setOnImageAvailableListener
                newest?.close()
                newest = image
                if (!sendPending) {
                    sendPending = true
                    val since = SystemClock.elapsedRealtime() - lastFrameAt
                    bg.postDelayed({ sendNewest(source) }, maxOf(0L, MIN_FRAME_MS - since))
                }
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
        if (display == null) stop(service)
    }

    private fun sendNewest(source: ImageReader) {
        sendPending = false
        val image = newest ?: return
        newest = null
        lastFrameAt = SystemClock.elapsedRealtime()
        try {
            forward(source, image)
        } catch (err: Exception) {
            // The reader was closed meanwhile, and its images with it.
            Log.w(TAG, "frame failed: ${err.javaClass.simpleName}")
        }
    }

    /** Copy an image into a JPEG and hand it to Rust. */
    private fun forward(source: ImageReader, image: Image) {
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
            if (running.get() && source === reader) {
                MesaNative.nativeAssistantFrame(out.toByteArray(), image.width, image.height)
            }
            if (cropped !== bitmap) cropped.recycle()
            bitmap.recycle()
        } finally {
            // Always release, on every path.
            image.close()
        }
    }

    /** Tear everything down in reverse order. */
    @Synchronized
    fun stop(service: MesaService?, notify: Boolean = true) {
        if (awaitingConsent) cancelledConsent = true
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
