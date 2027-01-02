package com.thamir.mesa

import android.Manifest
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.ClipboardManager
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.provider.Settings
import android.util.Log
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.webkit.RenderProcessGoneDetail
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.webkit.WebViewRenderProcess
import android.webkit.WebViewRenderProcessClient
import androidx.activity.ComponentActivity
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.PickVisualMediaRequest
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
import java.io.ByteArrayInputStream
import java.io.IOException
import java.util.concurrent.Executors

class MainActivity : ComponentActivity() {
    private var webView: WebView? = null
    private var connectedView: WebView? = null
    private lateinit var root: LiveStage
    private lateinit var assetLoader: WebViewAssetLoader
    private lateinit var portBridge: PortBridge
    private lateinit var insets: InsetsBridge
    private lateinit var pickBackup: ActivityResultLauncher<Array<String>>
    private lateinit var pickMedia: ActivityResultLauncher<PickVisualMediaRequest>
    private lateinit var pickFile: ActivityResultLauncher<Array<String>>
    private lateinit var saveBackup: ActivityResultLauncher<String>
    private lateinit var saveMarkdown: ActivityResultLauncher<String>
    private lateinit var saveHtml: ActivityResultLauncher<String>
    private lateinit var saveFile: ActivityResultLauncher<String>
    private var pendingExportPath: String? = null
    private var pendingPickId: String? = null
    private var klingSheet: KlingSheet? = null
    private var webMcpSheet: WebMcpSheet? = null
    private lateinit var pickKlingFile: ActivityResultLauncher<Intent>
    private var pendingKlingFileCallback: ValueCallback<Array<Uri>>? = null

    /** What another app shared, until the engine can take it. */
    private var shared: SharedIn? = null

    /** The chat of a tapped notification, until the engine can open it. */
    private var chatToOpen: String? = null
    private var attached = false

    /** How often in a row the page did not answer while a live block ran in it. */
    private var silent = 0
    // Monotonic per-pick suffix: two files picked in the same request (and
    // same millisecond) must never stage onto the same name.
    private val pickSeq = java.util.concurrent.atomic.AtomicLong(0)
    private lateinit var backCallback: OnBackPressedCallback
    private lateinit var captureConsent: ActivityResultLauncher<Intent>
    private lateinit var assistantAudioPermission: ActivityResultLauncher<String>

    /** The running service, if attached. */
    private var mesaService: MesaService? = null
    // Frame 0 is Dark: the palette is applied from JS before paint, and a
    // light default flashed white on every cold start.

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // A picker result can arrive after the process was killed and the
        // activity rebuilt: without the saved request id the staged file
        // would be delivered to nobody.
        pendingPickId = savedInstanceState?.getString(KEY_PENDING_PICK_ID)
        pendingExportPath = savedInstanceState?.getString(KEY_PENDING_EXPORT_PATH)
        // A rebuilt activity still has the intent that it was first opened with.
        if (savedInstanceState == null) takeFrom(intent)
        // Pin to portrait regardless of the system auto-rotate setting
        // (manifest also locks both activities): Pilot app-switches can
        // never rotate Mesa itself.
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
        pickMedia = registerForActivityResult(
            ActivityResultContracts.PickMultipleVisualMedia(MAX_PICKS)
        ) { uris ->
            stagePickedAll(uris)
        }
        pickFile = registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
            stagePickedAll(uris)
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
                saveExport(it)
            }
        saveHtml = registerForActivityResult(ActivityResultContracts.CreateDocument("text/html")) {
            saveExport(it)
        }
        // With this type Android keeps the name as it is, whatever the file is.
        saveFile =
            registerForActivityResult(
                ActivityResultContracts.CreateDocument("application/octet-stream")
            ) { uri ->
                val source = pendingExportPath
                pendingExportPath = null
                if (source != null) IO_EXECUTOR.execute { saveProjectFile(source, uri) }
            }
        // One fresh consent Intent per capture session: Android 14+ rejects a
        // reused Intent, so it is requested here and never cached.
        assistantAudioPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                MesaNative.nativeAssistantAudioState(0L, 0L, "prepared", "")
            } else {
                MesaNative.nativeAssistantAudioState(
                    0L,
                    0L,
                    "permission_denied",
                    "Microphone permission was denied",
                )
            }
        }
        captureConsent = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            result ->
            ScreenCaptureShim.finishConsent(this, result.resultCode, result.data, mesaService)
        }
        pickKlingFile = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            result ->
            val callback = pendingKlingFileCallback
            pendingKlingFileCallback = null
            val uris = WebChromeClient.FileChooserParams.parseResult(result.resultCode, result.data)
            callback?.onReceiveValue(uris)
        }
        // Disabled until the web UI is attached, so the system (Android 16
        // predictive back) owns back whenever there is no live page to ask.
        backCallback = object : OnBackPressedCallback(false) {
            override fun handleOnBackPressed() = routeBack()
        }
        onBackPressedDispatcher.addCallback(this, backCallback)
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
        )
        window.isStatusBarContrastEnforced = false
        window.isNavigationBarContrastEnforced = false
        // The first frame already has the colours of the page, as they were last time.
        MesaLook.start(this)
        MesaLook.listen(onLook)
        root = LiveStage(this) { webView }
        root.setBackgroundColor(MesaLook.palette(this).bg)
        applyBars()
        setContentView(root)

        portBridge = PortBridge()
        portBridge.hostRequestHandler = { kind, payload ->
            when (kind) {
                "install_update" -> runOnUiThread {
                    AppInstaller.install(this, AppInstaller.What.UPDATE, payload)
                }
                "install_app" -> runOnUiThread {
                    AppInstaller.install(this, AppInstaller.What.TEST_APP, payload)
                }
                "open_app" -> runOnUiThread {
                    packageManager.getLaunchIntentForPackage(payload)?.let(::startActivity)
                }
                "app_there" -> {
                    val isThere = packageManager.getLaunchIntentForPackage(payload) != null
                    MesaNative.nativeReportHostNotice("test_app_there", isThere, payload)
                }
                "open_url" -> runOnUiThread { openExternalUrl(payload) }
                // The code of a sign-in page, for the CLI that is named in the payload.
                "read_login_code" -> runOnUiThread {
                    val clip = getSystemService(ClipboardManager::class.java).primaryClip
                    val text = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.text ?: ""
                    MesaNative.nativeSpeechEvent("login_code", "$payload\t${text.take(MAX_CODE)}")
                }
                "pick_backup" -> runOnUiThread {
                    pendingExportPath = null
                    pickBackup.launch(arrayOf("application/gzip", "*/*"))
                }
                "pick_media" -> runOnUiThread {
                    pendingPickId = payload.ifEmpty { "media" }
                    val request = PickVisualMediaRequest.Builder()
                        .setMediaType(ActivityResultContracts.PickVisualMedia.ImageAndVideo)
                        .build()
                    try {
                        pickMedia.launch(request)
                    } catch (_: ActivityNotFoundException) {
                        pickFile.launch(arrayOf("image/*", "video/*"))
                    }
                }
                "pick_file" -> runOnUiThread {
                    pendingPickId = payload.ifEmpty { "file" }
                    pickFile.launch(arrayOf("*/*"))
                }
                "export_file" -> runOnUiThread { requestBackupCopy(payload) }
                "save_file" -> runOnUiThread { requestBackupCopy(payload, fromProject = true) }
                "copy_picture" -> IO_EXECUTOR.execute { PictureOut.copy(applicationContext, payload) }
                "save_picture" -> IO_EXECUTOR.execute { PictureOut.save(applicationContext, payload) }
                "download_file" -> IO_EXECUTOR.execute { PictureOut.download(applicationContext, payload) }
                "open_file" -> IO_EXECUTOR.execute { PictureOut.open(applicationContext, payload) }
                // Long-press on the composer's +: newest photos and videos.
                "recent_media" -> runOnUiThread {
                    RecentMedia.request(this) { IO_EXECUTOR.execute(it) }
                }
                // Payload "<request id>\t<content uri>" for one pop-up item.
                "attach_uri" -> {
                    val parts = payload.split('\t', limit = 2)
                    if (parts.size == 2) {
                        IO_EXECUTOR.execute { stagePicked(parts[0], Uri.parse(parts[1])) }
                    }
                }
                // "notify" and "clear_notifications" are handled in
                // MesaService.onHostRequest so they survive a destroyed Activity.
                "install_shizuku" -> runOnUiThread { openShizukuInstall() }
                // Forwarded by MesaService when the pilot pill is enabled
                // without the draw-over permission; Rust never sees a URI.
                "open_overlay_settings" -> runOnUiThread { openOverlaySettings() }
                // The app or website in Draft UI.
                "live" -> runOnUiThread { root.follow(payload) }
                // Isolated Kling AI consumer WebView sheet (MCP menu).
                "kling" -> runOnUiThread { ensureKlingSheet().handle(payload) }
                // Isolated Reddit, X and YouTube research WebView sheets & RPCs.
                "web_mcp" -> runOnUiThread { ensureWebMcpSheet().handleCommand(payload) }
                "web_mcp_rpc" -> runOnUiThread { ensureWebMcpSheet().handleRpc(payload) }
                // The assistant overlays are driven by MesaService, not here:
                // they must keep working when no Activity is attached, and
                // applying them twice would duplicate every draw line.
                // MediaProjection needs a fresh consent Intent per session, and
                // only an Activity can show it.
                "assistant_capture_start" -> runOnUiThread {
                    try {
                        val intent = ScreenCaptureShim.requestIntent(this)
                        if (intent == null) {
                            ScreenCaptureShim.reject("Screen capture is unavailable")
                        } else {
                            captureConsent.launch(intent)
                        }
                    } catch (_: Exception) {
                        ScreenCaptureShim.launchFailed()
                    }
                }
                "assistant_audio_prepare" -> runOnUiThread {
                    val granted = ContextCompat.checkSelfPermission(
                        this,
                        Manifest.permission.RECORD_AUDIO,
                    ) == PackageManager.PERMISSION_GRANTED
                    if (granted) {
                        MesaNative.nativeAssistantAudioState(0L, 0L, "prepared", "")
                    } else {
                        assistantAudioPermission.launch(Manifest.permission.RECORD_AUDIO)
                    }
                }
                "assistant_capture_denied" -> runOnUiThread {
                    MesaNative.nativeReportHostNotice(
                        "assistant",
                        false,
                        "Screen share permission was declined",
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
        // Attach as soon as the initial KeyStore batch lands instead of
        // polling: attach() also keeps its own capped-backoff retry.
        MesaService.onKeysLoadedListener = { runOnUiThread { attach(0) } }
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
            .addPathHandler("/app-icon/") { id -> PhoneApps.icon(this, id) }
            .build()
        insets = InsetsBridge(root) { webView }
        applyHighRefreshRate()
        buildWebView()
    }

    /**
     * Ask the page to pop its own UI first. A watchdog falls back to
     * the default back behaviour if the page never answers (hung renderer,
     * missing `mesaBack`), and nothing runs once the Activity is going away.
     */
    private fun routeBack() {
        if (isFinishing || isDestroyed) return
        if (klingSheet?.handleBack() == true) return
        if (webMcpSheet?.handleBack() == true) return
        val view = webView
        if (view == null) {
            defaultBack()
            return
        }
        val settled = java.util.concurrent.atomic.AtomicBoolean(false)
        val watchdog = Runnable {
            if (settled.compareAndSet(false, true)) defaultBack()
        }
        view.postDelayed(watchdog, BACK_WATCHDOG_MS)
        try {
            view.evaluateJavascript("window.mesaBack && window.mesaBack()") { result ->
                view.removeCallbacks(watchdog)
                if (!settled.compareAndSet(false, true)) return@evaluateJavascript
                if (!isFinishing && !isDestroyed && result?.contains("true") != true) {
                    defaultBack()
                }
            }
        } catch (err: Exception) {
            view.removeCallbacks(watchdog)
            if (settled.compareAndSet(false, true)) defaultBack()
        }
    }

    /** Run the next back handler (system default / finish) past our callback. */
    private fun defaultBack() {
        if (isFinishing || isDestroyed) return
        val was = backCallback.isEnabled
        backCallback.isEnabled = false
        onBackPressedDispatcher.onBackPressed()
        backCallback.isEnabled = was
    }

    private val awake = PageAwake(this) { webView.takeIf { backCallback.isEnabled } }

    /** The page changed its look, or the phone has a new wallpaper. */
    private val onLook = {
        root.setBackgroundColor(MesaLook.palette(this).bg)
        klingSheet?.applyLook()
        webMcpSheet?.applyLook()
        applyBars()
        tellWallpaper()
    }

    private fun ensureWebMcpSheet(): WebMcpSheet =
        webMcpSheet ?: WebMcpSheet(this).also { webMcpSheet = it }

    private fun ensureKlingSheet(): KlingSheet =
        klingSheet ?: KlingSheet(this) { intent, callback ->
            pendingKlingFileCallback?.onReceiveValue(null)
            pendingKlingFileCallback = callback
            try {
                pickKlingFile.launch(intent)
                true
            } catch (_: Exception) {
                pendingKlingFileCallback = null
                false
            }
        }.also { klingSheet = it }

    private fun tellWallpaper() {
        val (hue, colourful) = MesaLook.wallpaper ?: return
        val call = "window.mesaScene && mesaScene.setWallpaper($hue, $colourful)"
        webView?.evaluateJavascript(call, null)
    }

    /**
     * Dark clock on a light page, light clock on a dark one and on the landscape of the
     * home page. The bars themselves stay clear.
     */
    private fun applyBars() {
        val light = !MesaLook.isDark(this) && !MesaLook.home
        WindowInsetsControllerCompat(window, window.decorView).apply {
            isAppearanceLightStatusBars = light
            isAppearanceLightNavigationBars = light
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        applyBars()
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
        if (requestCode == RecentMedia.REQUEST_MEDIA) {
            RecentMedia.onPermissionResult(this) { IO_EXECUTOR.execute(it) }
            return
        }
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
    private fun requestBackupCopy(payload: String, fromProject: Boolean = false) {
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
                if (fromProject) {
                    saveFile.launch(File(source).name)
                } else if (source.endsWith(".md", ignoreCase = true)) {
                    saveMarkdown.launch(safeName(File(source).name))
                } else if (source.endsWith(".html", ignoreCase = true)) {
                    saveHtml.launch(safeName(File(source).name))
                } else {
                    saveBackup.launch(safeName(File(source).name))
                }
            }
        }
    }

    /**
     * Stage a multi-select result in order. Photos and files take up to
     * [MAX_PICKS]; ZIP, GGUF, TinyASR, Shizuku and SKILL.md picks reuse the
     * file picker but only ever want one document.
     */
    private fun stagePickedAll(uris: List<Uri>) {
        val id = pendingPickId
        pendingPickId = null
        if (id == null || uris.isEmpty()) return
        val limit = if (id.startsWith("media") || id.startsWith("file")) MAX_PICKS else 1
        for (uri in uris.take(limit)) IO_EXECUTOR.execute { stagePicked(id, uri) }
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
        val scope = when {
            backupPick -> "backup"
            requestId.startsWith("skill") -> "skills"
            else -> "files"
        }
        val folder = File(filesDir, if (backupPick) "backups" else "staged")
        if (!folder.mkdirs() && !folder.isDirectory) {
            MesaNative.nativeReportHostNotice(scope, false, "Cannot stage picked file")
            return
        }
        val name = safeName(displayName(uri) ?: uri.lastPathSegment ?: "picked")
        // The Rust on_file_picked path restores immediately whenever the id
        // starts with "backup", and has no pending-restore handler for any
        // other id. Stage this archive as a local backup instead: the sheet's
        // Restore -> Confirm restore two-tap gate then still applies.
        val dest = if (backupPick) {
            File(folder, "mesa-backup-picked-${System.currentTimeMillis()}.gz")
        } else {
            File(folder, "pick-$requestId-${pickSeq.incrementAndGet()}-$name")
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
        } catch (err: Exception) {
            // The file comes from another app, which may refuse it or fail in any way.
            dest.delete()
            Log.w(TAG, "pick failed: ${err.javaClass.simpleName}")
            MesaNative.nativeReportHostNotice(scope, false, "Could not read this file")
        }
    }

    /** The provider's display name (MediaStore URIs end in a bare number). */
    private fun displayName(uri: Uri): String? = try {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { cursor -> if (cursor.moveToFirst()) cursor.getString(0) else null }
    } catch (err: Exception) {
        null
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
        scope: String = "backup",
    ) {
        val source = canonicalBackupPath(sourcePath) ?: return
        try {
            FileInputStream(File(source)).use { input ->
                val output = contentResolver.openOutputStream(uri)
                    ?: throw IOException("no output stream")
                output.use { input.copyTo(it, 64 * 1024) }
            }
            MesaNative.nativeReportHostNotice(scope, true, successMessage)
        } catch (err: IOException) {
            Log.w(TAG, "export copy failed: ${err.javaClass.simpleName}")
            MesaNative.nativeReportHostNotice(scope, false, failureMessage)
        }
    }

    /** Files of a project wait in a copy, which goes away also when the user cancels. */
    private fun saveProjectFile(source: String, uri: Uri?) {
        if (uri != null) {
            copyOutBackup(source, uri, "Saved on your phone", "It could not be saved", "files")
        }
        canonicalBackupPath(source)?.let { File(it).delete() }
    }

    /** Write the waiting export to the place that the user chose, or forget it. */
    private fun saveExport(uri: Uri?) {
        val source = pendingExportPath
        pendingExportPath = null
        if (uri == null || source == null) return
        IO_EXECUTOR.execute { copyOutBackup(source, uri, "Export saved", "Could not save export") }
    }

    private fun safeName(raw: String): String =
        raw.replace(Regex("[^A-Za-z0-9._-]"), "_").take(120).ifEmpty { "picked" }

    /** Parse an `intent:` link and strip anything that could target a component. */
    private fun safeIntent(uri: String): Intent? = try {
        Intent.parseUri(uri, Intent.URI_INTENT_SCHEME).takeIf {
            it.action == Intent.ACTION_VIEW && it.data?.scheme == "https"
        }?.apply {
            component = null
            selector = null
            `package` = null
            flags = 0
        }
    } catch (err: Exception) {
        null
    }

    private fun buildWebView() {
        val view = WebView(this)
        view.setBackgroundColor(MesaLook.palette(this).bg)
        view.overScrollMode = View.OVER_SCROLL_NEVER
        // Keep the renderer at IMPORTANT priority while backgrounded so the OS
        // does not reclaim it; a reclaimed renderer forces a full WASM reboot
        // (blank canvas for seconds) when Mesa returns to the foreground.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            view.setRendererPriorityPolicy(WebView.RENDERER_PRIORITY_IMPORTANT, false)
        }
        view.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            // A short video in an answer plays without a sound when it is seen.
            mediaPlaybackRequiresUserGesture = false
        }
        // Haptic ticks for the paper touch effect (page-side: mesaBridge.haptic).
        view.addJavascriptInterface(HapticBridge(view), "MesaHaptics")
        view.addJavascriptInterface(MesaLook.Bridge(this), "MesaLook")
        view.addJavascriptInterface(root.Bridge(), "MesaStage")
        WebView.setWebContentsDebuggingEnabled(
            (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        )
        view.webChromeClient = object : WebChromeClient() {
            private val nothing = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888)

            /** Without this a grey play sign flashes up before each video of an answer. */
            override fun getDefaultVideoPoster() = nothing
        }
        view.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(
                view: WebView?,
                request: WebResourceRequest,
            ): WebResourceResponse? {
                val url = request.url
                val own = url.host == ASSET_HOST
                if (own || (url.scheme != "http" && url.scheme != "https")) {
                    return assetLoader.shouldInterceptRequest(url)
                }
                // The page is all in the app. A live block in an answer must not load or send
                // anything; its own rules say so too.
                Log.w(TAG, "request blocked: ${url.host}")
                return WebResourceResponse(
                    "text/plain", "utf-8", 403, "Blocked", emptyMap(), ByteArrayInputStream(ByteArray(0)),
                )
            }

            /**
             * The page is never replaced. A path that an answer names, such as
             * `/root/picture.jpg`, would look like an address of the page's own host. Only
             * https, mailto and a sanitised `intent:` VIEW link open something, outside;
             * everything else (http, file, javascript, content, custom schemes) is blocked.
             */
            override fun shouldOverrideUrlLoading(
                view: WebView?,
                request: WebResourceRequest,
            ): Boolean {
                val url = request.url
                // A frame with a live block stays what it is: an address could carry words out.
                if (!request.isForMainFrame) return true
                if (url.host == ASSET_HOST) return url.toString() != APP_URL
                val launch = when (url.scheme) {
                    "https" -> Intent(Intent.ACTION_VIEW, url)
                    "mailto" -> Intent(Intent.ACTION_SENDTO, url)
                    "intent" -> safeIntent(url.toString())
                    else -> null
                }
                if (launch == null) {
                    Log.w(TAG, "link blocked: scheme=${url.scheme}")
                    return true
                }
                try {
                    startActivity(launch.addCategory(Intent.CATEGORY_BROWSABLE))
                } catch (err: Exception) {
                    Log.w(TAG, "external link ignored: ${err.javaClass.simpleName}")
                }
                return true
            }

            /** Whatever put a page that is not there in the place of Mesa: start Mesa again. */
            override fun onReceivedError(
                view: WebView,
                request: WebResourceRequest,
                error: WebResourceError,
            ) {
                if (request.isForMainFrame && request.url.toString() != APP_URL) {
                    Log.w(TAG, "the page was lost: ${error.errorCode}")
                    view.post { if (webView === view) recover(view) }
                }
            }

            override fun onPageFinished(view: WebView?, url: String?) {
                insets.repush()
                tellWallpaper()
                val ready = view ?: return
                // about:blank (initial / teardown loads) is not the app page;
                // attaching there would burn a client_epoch on a dead bridge.
                if (url == null || !url.startsWith(APP_ORIGIN)) return
                // A single renderer load can finish twice; attach only once per
                // WebView so client_epoch advances exactly once per load/recover.
                if (connectedView !== ready) {
                    // Mark first so a re-entrant finish cannot attach twice.
                    connectedView = ready
                    try {
                        portBridge.connect(ready)
                    } catch (err: Exception) {
                        Log.w(TAG, "port connect failed: ${err.javaClass.simpleName}")
                        connectedView = null
                        return
                    }
                    backCallback.isEnabled = true
                    attach()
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
        view.setWebViewRenderProcessClient(mainExecutor, object : WebViewRenderProcessClient() {
            override fun onRenderProcessResponsive(view: WebView, renderer: WebViewRenderProcess?) {
                silent = 0
            }

            /**
             * Called every few seconds while the page does not answer. A live block can hold
             * an endless loop, and it stops all of Mesa's page. The page then starts anew, and
             * mesa-live.js does not run that block again by itself.
             */
            override fun onRenderProcessUnresponsive(view: WebView, renderer: WebViewRenderProcess?) {
                silent += 1
                if (silent < SILENT_TIMES || HapticBridge.liveBlocks == 0) return
                silent = 0
                Log.w(TAG, "a live block stopped the page")
                renderer?.terminate()
            }
        })
        webView = view
        root.addView(view, ViewGroup.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        view.loadUrl(APP_URL)
    }

    /**
     * The service can be reclaimed while Mesa is backgrounded; the JS bridge
     * can also drop its port on a postMessage error. Re-establish both before
     * reporting foreground so PublishApp can reach a live WebView.
     */
    private fun ensureDaemonAndBridge() {
        val view = webView
        mesaService = MesaService.instance
        if (!MesaService.running) {
            MesaService.sink = portBridge
            ContextCompat.startForegroundService(this, Intent(this, MesaService::class.java))
            attach()
        } else if (!portBridge.isConnected() && view != null) {
            portBridge.connect(view)
            attach()
        }
    }

    private fun attach(attempt: Int = 0) {
        if (isDestroyed || isFinishing) return
        // Hold the first snapshot until the initial KeyStore batch landed.
        if (!MesaService.keysLoaded || MesaNative.nativeAttachClient() == 0L) {
            // Retry forever (capped backoff) while the Activity is alive:
            // MesaService.onKeysLoadedListener re-attaches as soon as the
            // keys land, and a slow first boot must not give up for good.
            val delay = minOf(RETRY_MAX_MS, RETRY_BASE_MS shl attempt.coerceAtMost(4))
            webView?.postDelayed({ attach(attempt + 1) }, delay)
            return
        }
        // The daemon may have started after onStart/onResume's early reports
        // were dropped; mirror current lifecycle flags now that it can accept
        // them so the first HUD frame is not stuck with stale defaults.
        // Only claim foreground when actually resumed (a late attach can
        // land while the Activity is already stopped or paused).
        reportHost(lifecycle.currentState.isAtLeast(androidx.lifecycle.Lifecycle.State.RESUMED))
        // Idempotent when the marker matches; re-sends the launcher if the
        // daemon restarted while the service kept running.
        RootfsInstaller.installAsync(applicationContext)
        attached = true
        deliver()
    }

    /** What another app shares, or the chat of a notification. */
    private fun takeFrom(intent: Intent?) {
        SharedIn.from(this, intent)?.let { shared = it }
        // Only looked at again in the recent apps.
        if (intent == null || intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        chatToOpen = intent.getStringExtra(EXTRA_OPEN_CHAT)?.takeIf { it.isNotEmpty() }
    }

    /** Hand it over, once the engine knows this page. */
    private fun deliver() {
        if (!attached) return
        chatToOpen?.let { MesaNative.nativePilotAction("open_chat\t$it") }
        chatToOpen = null
        val waiting = shared ?: return
        shared = null
        waiting.deliver { id, uri -> IO_EXECUTOR.execute { stagePicked(id, uri) } }
    }

    private fun recover(dead: WebView) {
        portBridge.disconnect()
        backCallback.isEnabled = false
        connectedView = null
        attached = false
        HapticBridge.liveBlocks = 0
        root.removeView(dead)
        dead.destroy()
        webView = null
        buildWebView()
    }

    override fun onNewIntent(intent: Intent) {
        // An incoming deep link must not reload the WebView or reset client_epoch.
        super.onNewIntent(intent)
        setIntent(intent)
        takeFrom(intent)
        deliver()
    }

    /** Open the assistant sheet as soon as the page can. A cold start takes a moment. */
    private fun openAssistant(tries: Int) {
        val retry = {
            if (tries > 0 && !isDestroyed) {
                root.postDelayed({ openAssistant(tries - 1) }, OPEN_ASSISTANT_PAUSE_MS)
            }
        }
        val view = webView
        if (view == null) {
            retry()
            return
        }
        view.evaluateJavascript("window.mesaAssistant && window.mesaAssistant()") { opened ->
            if (opened?.contains("true") != true) retry()
        }
    }

    override fun onStart() {
        super.onStart()
        ensureDaemonAndBridge()
        reportHost(true)
    }

    override fun onPause() {
        AssistantDockOverlay.get(this).setMesaInFront(false)
        awake.away()
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // Also after a look at the recent apps, where Mesa may never have stopped.
        if (hasFocus) awake.back()
    }

    override fun onResume() {
        super.onResume()
        AssistantDockOverlay.get(this).setMesaInFront(true)
        // The user may come back from the settings, with another choice.
        AssistantRole.report(this)
        if (intent?.getBooleanExtra(EXTRA_OPEN_ASSISTANT, false) == true) {
            // Once only: turning the phone must not open it again.
            intent.removeExtra(EXTRA_OPEN_ASSISTANT)
            openAssistant(OPEN_ASSISTANT_TRIES)
        }
        // Re-assert after e.g. display sleep / mode switches; cheap no-op
        // when the hint is already applied (see applyHighRefreshRate).
        applyHighRefreshRate()
        reportHost(true)
        awake.back()
    }

    /**
     * Ask the panel for its highest refresh rate at the current physical
     * resolution (API 30+ thin OS shim). MagicOS LTPO otherwise caps Mesa
     * — and its WebView — at 60 Hz even though the panel supports
     * 120 Hz.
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

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        pendingPickId?.let { outState.putString(KEY_PENDING_PICK_ID, it) }
        pendingExportPath?.let { outState.putString(KEY_PENDING_EXPORT_PATH, it) }
    }

    override fun onStop() {
        // Never keep the microphone open while backgrounded.
        SpeechShim.releaseMicrophone()
        speechEvent("left", "")
        reportHost(false)
        super.onStop()
    }

    private fun reportHost(fg: Boolean) {
        isOnScreen = fg
        MesaNative.nativeReportHostStatus(fg, HostStatusProbe.isBatteryExempt(this), MesaService.running)
    }

    override fun onDestroy() {
        MesaLook.forget(onLook)
        SpeechShim.destroy()
        mesaService = null
        MesaService.onKeysLoadedListener = null
        MesaService.sink = null
        portBridge.quit()
        pendingKlingFileCallback?.onReceiveValue(null)
        pendingKlingFileCallback = null
        klingSheet?.destroy()
        klingSheet = null
        webMcpSheet?.destroy()
        webMcpSheet = null
        root.close()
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
        private const val KEY_PENDING_PICK_ID = "mesa.pendingPickId"
        private const val KEY_PENDING_EXPORT_PATH = "mesa.pendingExportPath"
        private const val MAX_PICKS = 10
        private const val MAX_CODE = 4_100
        private const val ASSET_HOST = "appassets.androidplatform.net"
        private const val APP_ORIGIN = "https://appassets.androidplatform.net/"
        private const val BACK_WATCHDOG_MS = 1_500L
        private const val SILENT_TIMES = 2
        private const val APP_URL = "https://appassets.androidplatform.net/assets/index.html"
        private const val REQUEST_NOTIFICATIONS = 1
        /** Also for the service, which can run without this page. */
        @Volatile
        var isOnScreen = false
            private set

        /** From a notification about a chat. */
        const val EXTRA_OPEN_CHAT = "mesa.openChat"
        /** Launched from the Quick Settings tile: open straight into the assistant. */
        const val EXTRA_OPEN_ASSISTANT = "mesa.openAssistant"
        private const val OPEN_ASSISTANT_TRIES = 60
        private const val OPEN_ASSISTANT_PAUSE_MS = 250L
        // Capped exponential backoff for the daemon attach retry.
        private const val RETRY_BASE_MS = 100L
        private const val RETRY_MAX_MS = 1000L
        private const val MAX_PICK_BYTES = 100L * 1024 * 1024
        private const val MAX_GGUF_PICK_BYTES = 8L * 1024 * 1024 * 1024
        // Deliberately not "backup*": Rust restores those immediately on pick.
        private const val PICK_BACKUP_REQUEST_ID = "picked_backup"

        private val IO_EXECUTOR = Executors.newSingleThreadExecutor { runnable ->
            Thread(runnable, "mesa-saf-io").apply { isDaemon = true }
        }
    }
}
