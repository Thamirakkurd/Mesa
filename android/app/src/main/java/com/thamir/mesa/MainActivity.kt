package com.thamir.mesa

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.WindowManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.WindowInsetsControllerCompat
import android.net.Uri
import androidx.browser.customtabs.CustomTabsIntent
import androidx.webkit.WebViewAssetLoader
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.util.concurrent.Executors

class MainActivity : ComponentActivity() {
    private var webView: WebView? = null
    private var connectedView: WebView? = null
    private lateinit var root: FrameLayout
    private lateinit var assetLoader: WebViewAssetLoader
    private lateinit var portBridge: PortBridge
    private lateinit var insets: InsetsBridge
    private lateinit var monitor: FrameMonitor
    private lateinit var pickBackup: ActivityResultLauncher<Array<String>>
    private lateinit var pickMedia: ActivityResultLauncher<Array<String>>
    private lateinit var pickFile: ActivityResultLauncher<Array<String>>
    private lateinit var saveBackup: ActivityResultLauncher<String>
    private lateinit var saveMarkdown: ActivityResultLauncher<String>
    private var pendingExportPath: String? = null
    private var pendingPickId: String? = null

    /** Last appearance mode passed to [applyAppearance]; re-applied on
     *  night-mode configuration changes so System follows the OS. */
    private var currentAppearanceMode: String = THEME_DARK

    // High frame rate while touching (API 35+): the WebView requests the
    // high category on DOWN/MOVE and resets 400ms after UP/CANCEL. One
    // reused Runnable is rescheduled on every touch so fast successive
    // gestures never schedule duplicates. No business logic lives here.
    private val frameRateResetHandler = Handler(Looper.getMainLooper())
    private val frameRateResetRunnable = Runnable {
        if (Build.VERSION.SDK_INT >= 35) {
            webView?.setRequestedFrameRate(View.REQUESTED_FRAME_RATE_CATEGORY_DEFAULT)
        }
    }

    override fun dispatchTouchEvent(ev: MotionEvent?): Boolean {
        when (ev?.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_MOVE -> {
                if (Build.VERSION.SDK_INT >= 35) {
                    frameRateResetHandler.removeCallbacks(frameRateResetRunnable)
                    webView?.setRequestedFrameRate(View.REQUESTED_FRAME_RATE_CATEGORY_HIGH)
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (Build.VERSION.SDK_INT >= 35) {
                    frameRateResetHandler.removeCallbacks(frameRateResetRunnable)
                    frameRateResetHandler.postDelayed(frameRateResetRunnable, 400L)
                }
            }
        }
        return super.dispatchTouchEvent(ev)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        // Night-mode flips arrive here because the manifest lists uiMode in
        // configChanges; re-apply the last pushed appearance mode so a
        // System-mode user follows the OS without relaunching. The mode
        // itself stays in the Rust sqlite APPEARANCE_KEY store
        // (push_host_theme) — this only re-drives the icon contrast.
        applyAppearance(currentAppearanceMode)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Pin to portrait regardless of the system auto-rotate setting
        // (manifest also locks both activities): Pilot app-switches can
        // never rotate Mesa itself.
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        pickMedia = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            val id = pendingPickId
            pendingPickId = null
            if (uri != null && id != null) IO_EXECUTOR.execute { stagePicked(id, uri) }
        }
        pickFile = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            val id = pendingPickId
            pendingPickId = null
            if (uri != null && id != null) IO_EXECUTOR.execute { stagePicked(id, uri) }
        }
        pickBackup = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
            if (uri != null) IO_EXECUTOR.execute { stagePicked(PICK_BACKUP_REQUEST_ID, uri) }
        }
        saveBackup =
            registerForActivityResult(ActivityResultContracts.CreateDocument("application/gzip")) {
                uri ->
                val source = pendingExportPath
                pendingExportPath = null
                if (uri != null && source != null) {
                    IO_EXECUTOR.execute {
                        copyOutBackup(source, uri, "Backup copy saved", "Could not save backup copy")
                    }
                }
            }
        saveMarkdown =
            registerForActivityResult(ActivityResultContracts.CreateDocument("text/markdown")) {
                uri ->
                val source = pendingExportPath
                pendingExportPath = null
                if (uri != null && source != null) {
                    IO_EXECUTOR.execute {
                        copyOutBackup(source, uri, "Export saved", "Could not save export")
                    }
                }
            }
        onBackPressedDispatcher.addCallback(
            this,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    webView?.evaluateJavascript("window.mesaBack && window.mesaBack()") { result ->
                        if (result?.contains("true") != true) {
                            isEnabled = false
                            onBackPressedDispatcher.onBackPressed()
                            isEnabled = true
                        }
                    } ?: finish()
                }
            },
        )
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
        )
        window.isStatusBarContrastEnforced = false
        window.isNavigationBarContrastEnforced = false
        // Frame 0 is always dark; the palette is applied from JS before paint.
        applyAppearance(THEME_DARK)
        root = FrameLayout(this)
        root.setBackgroundColor(CANVAS)
        setContentView(root)

        portBridge = PortBridge()
        portBridge.crashHandler = { runOnUiThread { webView?.loadUrl("chrome://crash") } }
        portBridge.hostEventHandler = { kind, _ ->
            when (kind) {
                MesaService.HOST_EVENT_REQUEST_BATTERY_EXEMPTION ->
                    runOnUiThread { HostStatusProbe.requestBatteryExemption(this) }
            }
        }
        portBridge.hostRequestHandler = { kind, payload ->
            when (kind) {
                "install_update" -> runOnUiThread { UpdateInstaller.install(this, payload) }
                "open_url" -> runOnUiThread { openExternalUrl(payload) }
                "set_theme" -> runOnUiThread { applyAppearance(payload) }
                "pick_backup" -> runOnUiThread {
                    pendingExportPath = null
                    pickBackup.launch(arrayOf("application/gzip", "*/*"))
                }
                "pick_media", "pick_file" -> runOnUiThread {
                    pendingPickId = payload.ifEmpty { "media" }
                    val types = if (kind == "pick_media") {
                        arrayOf("image/*", "video/*")
                    } else {
                        arrayOf("*/*")
                    }
                    if (kind == "pick_media") pickMedia.launch(types) else pickFile.launch(types)
                }
                "export_file" -> runOnUiThread { requestBackupCopy(payload) }
                // "notify" and "clear_notifications" are handled in
                // MesaService.onHostRequest so they survive a destroyed Activity.
                "install_shizuku" -> runOnUiThread { openShizukuInstall() }
                // Forwarded by MesaService when the pilot pill is enabled
                // without the draw-over permission; Rust never sees a URI.
                "open_overlay_settings" -> runOnUiThread { openOverlaySettings() }
                // Payload "<url>\t<desktop:0|1>" from Rust's preview sheet;
                // the loopback validation itself lives in Rust.
                "open_preview" -> runOnUiThread { openPreview(payload) }
                // Full Device Self-Test frame pacing: reset/snapshot the
                // Choreographer counters on the UI thread (they are
                // main-thread confined); counts relay to Rust as strings.
                "selftest_frames_reset" -> runOnUiThread { monitor.resetCounters() }
                "selftest_frames" -> runOnUiThread {
                    MesaNative.nativeDeviceSelfTestResult(
                        "frames",
                        true,
                        monitor.snapshotDetail(
                            (getSystemService(Context.WINDOW_SERVICE) as WindowManager)
                                .defaultDisplay
                        ),
                    )
                }
                // Voice-to-prompt: the SpeechRecognizer shim runs on the
                // main thread; Rust supplies only the language or the
                // app-private WAV path, and callbacks relay as strings.
                "start_voice" -> runOnUiThread {
                    SpeechShim.startSpeech(this, payload) { kind, text -> speechEvent(kind, text) }
                }
                "stop_voice" -> runOnUiThread { SpeechShim.stopSpeech() }
                "record_audio" -> runOnUiThread {
                    SpeechShim.startRecording(this, payload) { kind, text -> speechEvent(kind, text) }
                }
                "stop_record_audio" -> runOnUiThread { SpeechShim.stopRecording() }
                else -> Log.i(TAG, "unhandled host request: $kind")
            }
        }
        MesaService.sink = portBridge
        ContextCompat.startForegroundService(this, Intent(this, MesaService::class.java))

        if (Build.VERSION.SDK_INT >= 33 &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            ActivityCompat.requestPermissions(
                this,
                arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                REQUEST_NOTIFICATIONS,
            )
        }

        assetLoader = WebViewAssetLoader.Builder()
            .addPathHandler("/assets/", WebViewAssetLoader.AssetsPathHandler(this))
            .build()
        insets = InsetsBridge(root) { webView }
        applyHighRefreshRate()
        monitor = FrameMonitor()
        monitor.start((getSystemService(Context.WINDOW_SERVICE) as WindowManager).defaultDisplay)
        monitor.attach(window)
        buildWebView()
    }

    /**
     * Flip the system bar icons without touching the transparent edge-to-edge
     * bars: no dim, no scrim and no opaque bar background is ever added.
     */
    private fun applyAppearance(mode: String) {
        currentAppearanceMode = mode
        val light = when (mode) {
            THEME_LIGHT -> true
            THEME_SYSTEM -> (resources.configuration.uiMode and
                Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_NO
            else -> false
        }
        WindowInsetsControllerCompat(window, window.decorView).apply {
            isAppearanceLightStatusBars = light
            isAppearanceLightNavigationBars = light
        }
    }

    /** Relay one speech shim callback to Rust; never lets a dead daemon crash us. */
    private fun speechEvent(kind: String, text: String) {
        try {
            MesaNative.nativeSpeechEvent(kind, text)
        } catch (err: Exception) {
            Log.w(TAG, "speech event relay failed: ${err.javaClass.simpleName}")
        }
    }

    /** Resume a deferred voice start once RECORD_AUDIO is decided. */
    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        val granted = grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED
        SpeechShim.onPermissionResult(requestCode, granted)
    }

    /** Open the system draw-over-apps screen for Mesa's own package. */
    private fun openOverlaySettings() {
        val intent = Intent(
            Settings.ACTION_MANAGE_OVERLAY_PERMISSION,
            Uri.parse("package:$packageName"),
        )
        try {
            startActivity(intent)
        } catch (err: Exception) {
            Log.w(TAG, "overlay settings could not be opened: ${err.javaClass.simpleName}")
        }
    }

    /**
     * Open the local-preview WebView for a Rust-validated loopback URL.
     * Host/scheme/port are re-checked here as a thin guard; all parsing of
     * user input already happened in Rust.
     */
    private fun openPreview(payload: String) {
        val parts = payload.split("\t")
        val url = parts.firstOrNull().orEmpty()
        val desktop = parts.getOrNull(1) == "1"
        val uri = try {
            Uri.parse(url)
        } catch (err: Exception) {
            Log.w(TAG, "open_preview invalid: ${err.javaClass.simpleName}")
            return
        }
        val host = uri.host ?: ""
        if (uri.scheme != "http" || (host != "localhost" && host != "127.0.0.1") || uri.port == -1) {
            Log.w(TAG, "open_preview blocked: $host")
            return
        }
        try {
            startActivity(
                Intent(this, PreviewActivity::class.java)
                    .putExtra(PreviewActivity.EXTRA_URL, url)
                    .putExtra(PreviewActivity.EXTRA_DESKTOP, desktop),
            )
        } catch (err: Exception) {
            Log.w(TAG, "open_preview could not start: ${err.javaClass.simpleName}")
        }
    }

    /** Open the store listing for Shizuku; the daemon never downloads code. */
    private fun openShizukuInstall() {
        val uri = Uri.parse("market://details?id=moe.shizuku.privileged.api")
        val intent = Intent(Intent.ACTION_VIEW, uri).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        try {
            startActivity(intent)
        } catch (err: ActivityNotFoundException) {
            val web = Intent(
                Intent.ACTION_VIEW,
                Uri.parse("https://play.google.com/store/apps/details?id=moe.shizuku.privileged.api"),
            ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            try {
                if (web.resolveActivity(packageManager) != null) {
                    startActivity(web)
                } else {
                    Log.w(TAG, "no store or browser can open the Shizuku link")
                }
            } catch (err: ActivityNotFoundException) {
                Log.w(TAG, "Shizuku install link could not be opened")
            }
        }
    }

    /** Open an allow-listed sign-in URL in a Custom Tab; no token is proxied. */
    private fun openExternalUrl(payload: String) {
        val uri = try {
            Uri.parse(payload)
        } catch (err: Exception) {
            Log.w(TAG, "open_url invalid: ${err.javaClass.simpleName}")
            return
        }
        val host = uri.host ?: ""
        val allowed = host == "accounts.google.com" ||
            host == "claude.ai" || host == "console.anthropic.com" ||
            host == "github.com"
        if (uri.scheme != "https" || !allowed) {
            Log.w(TAG, "open_url blocked: $host")
            return
        }
        try {
            CustomTabsIntent.Builder()
                .setColorScheme(CustomTabsIntent.COLOR_SCHEME_DARK)
                .build()
                .launchUrl(this, uri)
        } catch (err: Exception) {
            Log.w(TAG, "open_url failed: ${err.javaClass.simpleName}")
        }
    }

    /** Resolve a SAF path only inside app-private backups or Markdown exports. */
    private fun canonicalBackupPath(path: String): String? {
        if (path.isBlank()) return null
        val canonical = try {
            File(path).canonicalPath
        } catch (err: IOException) {
            return null
        }
        // Backups live in files/backups; Rust writes session Markdown exports
        // to files/cache/exports. Both are Mesa-owned export allow-lists.
        val allowedRoots = listOf(
            try {
                File(filesDir, "backups").canonicalPath + File.separator
            } catch (err: IOException) {
                null
            },
            try {
                File(File(filesDir, "cache"), "exports").canonicalPath + File.separator
            } catch (err: IOException) {
                null
            }
        )
        return if (allowedRoots.any { root -> root != null && canonical.startsWith(root) }) {
            canonical
        } else {
            null
        }
    }

    /** Only backups inside app-private storage may be exported through SAF. */
    private fun requestBackupCopy(payload: String) {
        // canonicalPath does realpath I/O; keep it off the UI thread.
        IO_EXECUTOR.execute {
            val source = canonicalBackupPath(payload)
            if (source == null) {
                Log.w(TAG, "export_file blocked outside backups folder")
                return@execute
            }
            runOnUiThread {
                pendingExportPath = source
                // Route by extension: session Markdown exports get the
                // text/markdown document type; `.tar.gz` backups keep gzip.
                if (source.endsWith(".md", ignoreCase = true)) {
                    saveMarkdown.launch(safeName(File(source).name))
                } else {
                    saveBackup.launch(safeName(File(source).name))
                }
            }
        }
    }

    /**
     * Copy a SAF document into app-private storage. Called on IO_EXECUTOR,
     * never on the UI thread; both native bridges are thread-safe.
     */
    private fun stagePicked(requestId: String, uri: Uri) {
        val backupPick = requestId == PICK_BACKUP_REQUEST_ID
        // Rust tags GGUF model imports with the "gguf" purpose prefix; those
        // files are gigabytes, so they get the model-sized staging limit.
        // The id flows through unchanged to nativeOnFilePicked.
        val ggufPick = requestId.startsWith("gguf")
        val pickLimit = if (ggufPick) MAX_GGUF_PICK_BYTES else MAX_PICK_BYTES
        val scope = if (backupPick) "backup" else "files"
        val folder = File(filesDir, if (backupPick) "backups" else "staged")
        if (!folder.mkdirs() && !folder.isDirectory) {
            MesaNative.nativeReportHostNotice(scope, false, "Cannot stage picked file")
            return
        }
        val name = safeName(uri.lastPathSegment ?: "picked")
        // The Rust on_file_picked path restores immediately whenever the id
        // starts with "backup", and has no pending-restore handler for any
        // other id. Stage this archive as a local backup instead: the sheet's
        // Restore -> Confirm restore two-tap gate then still applies.
        val dest = if (backupPick) {
            File(folder, "mesa-backup-picked-${System.currentTimeMillis()}.gz")
        } else {
            File(folder, "pick-$requestId-$name")
        }
        try {
            val copied = copyStream(uri, dest, pickLimit)
            if (copied > pickLimit) {
                dest.delete()
                MesaNative.nativeReportHostNotice(scope, false, "Picked file is too large")
                return
            }
            if (backupPick) {
                // No FilePicked JNI here: it cannot surface a pending restore
                // and would consume an unrelated pending media/file pick.
                MesaNative.nativeReportHostNotice(
                    "backup",
                    true,
                    "Backup imported - tap Refresh, then Restore to confirm",
                )
            } else {
                val mime = contentResolver.getType(uri) ?: "application/octet-stream"
                MesaNative.nativeOnFilePicked(requestId, dest.absolutePath, name, mime)
            }
        } catch (err: IOException) {
            dest.delete()
            Log.w(TAG, "pick failed: ${err.javaClass.simpleName}")
            MesaNative.nativeReportHostNotice(scope, false, "Could not read picked file")
        }
    }

    /** Stream a SAF document into `dest`, returning its size; no parsing here. */
    private fun copyStream(uri: Uri, dest: File, limit: Long): Long {
        val input = contentResolver.openInputStream(uri)
            ?: throw IOException("no input stream")
        var total = 0L
        input.use { source ->
            FileOutputStream(dest).use { out ->
                val buffer = ByteArray(64 * 1024)
                while (true) {
                    val read = source.read(buffer)
                    if (read < 0) break
                    total += read.toLong()
                    if (total > limit) return total
                    out.write(buffer, 0, read)
                }
            }
        }
        return total
    }

    /**
     * Copy an allow-listed local export to the SAF destination URI. The
     * caller picks the success/failure wording: backup archives and
     * Markdown session exports report different messages.
     */
    private fun copyOutBackup(
        sourcePath: String,
        uri: Uri,
        successMessage: String,
        failureMessage: String,
    ) {
        val source = canonicalBackupPath(sourcePath) ?: return
        try {
            FileInputStream(File(source)).use { input ->
                val output = contentResolver.openOutputStream(uri)
                    ?: throw IOException("no output stream")
                output.use { input.copyTo(it, 64 * 1024) }
            }
            MesaNative.nativeReportHostNotice("backup", true, successMessage)
        } catch (err: IOException) {
            Log.w(TAG, "export copy failed: ${err.javaClass.simpleName}")
            MesaNative.nativeReportHostNotice("backup", false, failureMessage)
        }
    }

    private fun safeName(raw: String): String =
        raw.replace(Regex("[^A-Za-z0-9._-]"), "_").take(120).ifEmpty { "picked" }

    private fun buildWebView() {
        val view = WebView(this)
        view.setBackgroundColor(CANVAS)
        view.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
        }
        WebView.setWebContentsDebuggingEnabled(
            (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        )
        view.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(
                view: WebView?,
                request: WebResourceRequest,
            ): WebResourceResponse? = assetLoader.shouldInterceptRequest(request.url)

            /** Markdown links open in the browser; asset links stay in this WebView. */
            override fun shouldOverrideUrlLoading(
                view: WebView?,
                request: WebResourceRequest,
            ): Boolean {
                if (request.url.host == ASSET_HOST) return false
                try {
                    startActivity(Intent(Intent.ACTION_VIEW, request.url))
                } catch (err: Exception) {
                    Log.w(TAG, "external link ignored: ${err.javaClass.simpleName}")
                }
                return true
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                insets.repush()
                val ready = view ?: return
                // A single renderer load can finish twice; attach only once per
                // WebView so client_epoch advances exactly once per load/recover.
                if (connectedView !== ready) {
                    portBridge.connect(ready)
                    attach()
                    connectedView = ready
                }
            }

            override fun onRenderProcessGone(
                view: WebView?,
                detail: RenderProcessGoneDetail,
            ): Boolean {
                Log.w(TAG, "renderer gone didCrash=${detail.didCrash()}")
                recover(view ?: return true)
                return true
            }
        }
        webView = view
        root.addView(view, ViewGroup.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        view.loadUrl(APP_URL)
    }

    private fun attach(attempt: Int = 0) {
        if (MesaNative.nativeAttachClient() == 0L) {
            if (attempt >= MAX_ATTACH_RETRIES) {
                Log.e(TAG, "daemon attach never became ready")
                return
            }
            webView?.postDelayed({ attach(attempt + 1) }, RETRY_DELAY_MS)
            return
        }
        // The daemon may have started after onStart/onResume's early reports
        // were dropped; mirror current lifecycle flags now that it can accept
        // them so the first HUD frame is not stuck with stale defaults.
        reportHost(true)
        // Idempotent when the marker matches; re-sends the launcher if the
        // daemon restarted while the service kept running.
        RootfsInstaller.installAsync(applicationContext)
    }

    private fun recover(dead: WebView) {
        portBridge.disconnect()
        connectedView = null
        root.removeView(dead)
        dead.destroy()
        webView = null
        buildWebView()
    }

    override fun onNewIntent(intent: Intent) {
        // An incoming deep link must not reload the WebView or reset client_epoch.
        super.onNewIntent(intent)
    }

    override fun onStart() {
        super.onStart()
        reportHost(true)
    }

    override fun onResume() {
        super.onResume()
        // Re-assert after e.g. display sleep / mode switches; cheap no-op
        // when the hint is already applied (see applyHighRefreshRate).
        applyHighRefreshRate()
        reportHost(true)
    }

    /**
     * Ask the panel for its highest refresh rate at the current physical
     * resolution (API 30+ thin OS shim). MagicOS LTPO otherwise caps Mesa
     * — and its WebView — at 60 Hz even though the panel supports
     * 120 Hz, which the self-test's `display_hz` telemetry reflects.
     * Only the mode matching `physicalWidth` x `physicalHeight` is
     * considered, so resolution/DPI is never downgraded. The chosen mode
     * is logged so on-device reports show whether the hint landed.
     */
    private fun applyHighRefreshRate() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        val display = windowManager.defaultDisplay ?: return
        val current = display.mode ?: return
        val best = display.supportedModes
            .filter { it.physicalWidth == current.physicalWidth && it.physicalHeight == current.physicalHeight }
            .maxByOrNull { it.refreshRate }
            ?: return
        if (best.refreshRate <= current.refreshRate) return
        val attrs = window.attributes
        attrs.preferredDisplayModeId = best.modeId
        attrs.preferredRefreshRate = best.refreshRate
        window.attributes = attrs
        Log.i(
            TAG,
            "high-refresh hint: mode=${best.modeId} ${best.physicalWidth}x${best.physicalHeight}" +
                "@${best.refreshRate}Hz (was ${current.refreshRate}Hz)",
        )
    }

    override fun onStop() {
        reportHost(false)
        super.onStop()
    }

    private fun reportHost(fg: Boolean) = MesaNative.nativeReportHostStatus(
        fg,
        HostStatusProbe.isBatteryExempt(this),
        MesaService.running,
    )

    override fun onDestroy() {
        SpeechShim.destroy()
        MesaService.sink = null
        portBridge.quit()
        monitor.stop()
        webView?.destroy()
        webView = null
        // Never tear the service (and its in-flight generations) down from
        // a back/up exit while a run is live: onTaskRemoved's pending-stop
        // logic stops the service later, once the last run ends.
        if (isFinishing && MesaService.activeSessions == 0 && !MesaService.liveRunActive) {
            stopService(Intent(this, MesaService::class.java))
        }
        super.onDestroy()
    }

    companion object {
        private const val TAG = "MesaSpike"
        private const val CANVAS = 0xFF0D0F10.toInt()
        private const val ASSET_HOST = "appassets.androidplatform.net"
        private const val APP_URL = "https://appassets.androidplatform.net/assets/index.html"
        private const val REQUEST_NOTIFICATIONS = 1
        private const val THEME_DARK = "dark"
        private const val THEME_LIGHT = "light"
        private const val THEME_SYSTEM = "system"
        private const val MAX_ATTACH_RETRIES = 50
        private const val RETRY_DELAY_MS = 100L
        private const val MAX_PICK_BYTES = 100L * 1024 * 1024
        private const val MAX_GGUF_PICK_BYTES = 8L * 1024 * 1024 * 1024
        // Deliberately not "backup*": Rust restores those immediately on pick.
        private const val PICK_BACKUP_REQUEST_ID = "picked_backup"

        private val IO_EXECUTOR = Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "mesa-saf-io").apply { isDaemon = true }
        }
    }
}
