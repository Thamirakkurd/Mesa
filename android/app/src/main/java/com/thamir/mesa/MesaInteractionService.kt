package com.thamir.mesa

import android.app.role.RoleManager
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Rect
import android.graphics.drawable.ColorDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.service.voice.VoiceInteractionService
import android.service.voice.VoiceInteractionSession
import android.service.voice.VoiceInteractionSessionService
import android.speech.RecognitionService
import android.speech.SpeechRecognizer
import android.util.Log
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.Window
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.Toast
import androidx.core.content.ContextCompat

/**
 * Mesa as the phone's digital assistant, once the user has chosen it. Android keeps this
 * service running, and opens a [MesaSession] when the power button is held.
 */
class MesaInteractionService : VoiceInteractionService() {
    override fun onReady() {
        super.onReady()
        ready = this
        // Mesa reads the screen itself, when it is asked to. Android need not send a picture.
        setDisabledShowContext(
            VoiceInteractionSession.SHOW_WITH_ASSIST or VoiceInteractionSession.SHOW_WITH_SCREENSHOT,
        )
        AssistantRole.report(this)
    }

    override fun onShutdown() {
        ready = null
        super.onShutdown()
        AssistantRole.report(this)
    }

    companion object {
        /** Set while Mesa is the phone's assistant. */
        @Volatile
        internal var ready: MesaInteractionService? = null
            private set
    }
}

/** Android makes its sessions with this. */
class MesaSessionService : VoiceInteractionSessionService() {
    override fun onNewSession(args: Bundle?): VoiceInteractionSession = MesaSession(this)
}

/**
 * Opened by the power button, and by Mesa itself for its window: an assistant may lay words
 * over an app and still let every touch through, which Android refuses to other apps.
 */
internal class MesaSession(ctx: Context) : VoiceInteractionSession(ctx) {
    private var holder: FrameLayout? = null

    override fun onPrepareShow(args: Bundle?, showFlags: Int) {
        // The assistant's own glass is another window. This one is only for a translation.
        setUiEnabled(ClearPane.view != null)
    }

    override fun onCreateContentView(): View {
        window.window?.let(::clear)
        val room = FrameLayout(context)
        holder = room
        hold()
        return room
    }

    override fun onShow(args: Bundle?, showFlags: Int) {
        super.onShow(args, showFlags)
        ClearPane.session = this
        // Without a page of its own there is no window either, and asking for it is an error.
        if (holder != null) window.window?.let(::matchBars)
        hold()
        if (args?.getBoolean(PANE) == true) return
        AssistantStart.open(context)
        // It has done its work. The engine is on its way by then.
        if (ClearPane.view == null) main.postDelayed({ if (ClearPane.view == null) hide() }, STAY_MS)
    }

    /** Android asks the assistant for the colour of the clock, although an app is below it. */
    private fun matchBars(pane: Window) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        val both = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or
            WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
        pane.insetsController?.setSystemBarsAppearance(if (context.isNight()) 0 else both, both)
    }

    /** A window over the whole screen with nothing of its own to see. */
    private fun clear(pane: Window) {
        val manager = context.getSystemService(WindowManager::class.java)
        val screen = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            manager.maximumWindowMetrics.bounds
        } else {
            Rect(0, 0, MATCH, MATCH)
        }
        pane.addFlags(
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
                WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
                WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS,
        )
        pane.setGravity(Gravity.TOP or Gravity.LEFT)
        pane.setLayout(screen.width(), screen.height())
        // Without any background, Android takes the window for a solid one and paints it black.
        pane.setFormat(PixelFormat.TRANSLUCENT)
        pane.setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
        pane.setWindowAnimations(0)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            pane.setDecorFitsSystemWindows(false)
            pane.attributes = pane.attributes.apply {
                fitInsetsTypes = 0
                layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
            }
        }
        pane.isNavigationBarContrastEnforced = false
        @Suppress("DEPRECATION")
        pane.navigationBarColor = Color.TRANSPARENT
        @Suppress("DEPRECATION")
        pane.statusBarColor = Color.TRANSPARENT
    }

    /** Take the view that is to be shown. */
    private fun hold() {
        val room = holder ?: return
        val view = ClearPane.view ?: return
        if (view.parent === room) return
        (view.parent as? ViewGroup)?.removeView(view)
        room.addView(view, FrameLayout.LayoutParams(MATCH, MATCH))
    }

    override fun onComputeInsets(insets: Insets) {
        super.onComputeInsets(insets)
        insets.touchableInsets = Insets.TOUCHABLE_INSETS_REGION
        insets.touchableRegion.setEmpty()
    }

    /** Going home, or to another app, is no reason to stop translating. */
    override fun onCloseSystemDialogs() {
        if (ClearPane.view == null) super.onCloseSystemDialogs()
    }

    override fun onHide() {
        super.onHide()
        holder?.removeAllViews()
        if (ClearPane.session === this) ClearPane.session = null
    }

    override fun onDestroy() {
        if (ClearPane.session === this) ClearPane.session = null
        super.onDestroy()
    }

    companion object {
        /** Mesa itself wants the window. */
        const val PANE = "mesa.pane"
        private const val MATCH = ViewGroup.LayoutParams.MATCH_PARENT
        private const val STAY_MS = 1500L
        private val main = Handler(Looper.getMainLooper())
    }
}

/** Android asks for a recognizer beside an assistant. Since Android 12 it never calls it. */
class MesaRecognitionService : RecognitionService() {
    override fun onStartListening(intent: Intent?, listener: Callback?) {
        listener?.error(SpeechRecognizer.ERROR_CLIENT)
    }

    override fun onCancel(listener: Callback?) = Unit

    override fun onStopListening(listener: Callback?) = Unit
}

/** Opens the assistant from outside Mesa, whether Mesa is running or not. */
internal object AssistantStart {
    private const val TAG = "AssistantStart"

    /** The engine is still starting, and has to open the assistant then. */
    @Volatile
    private var wanted = false

    fun open(ctx: Context) {
        if (!Settings.canDrawOverlays(ctx)) return page(ctx, "Allow Mesa to appear on top of other apps")
        AssistantDockOverlay.get(ctx).welcome()
        if (MesaService.running && MesaService.keysLoaded) {
            MesaNative.nativePilotAction(OPEN)
            return
        }
        wanted = true
        try {
            ContextCompat.startForegroundService(ctx, Intent(ctx, MesaService::class.java))
        } catch (err: RuntimeException) {
            Log.w(TAG, "engine refused: ${err.javaClass.simpleName}")
            wanted = false
            page(ctx, "")
        }
    }

    /** The engine runs now and has its keys. Whether somebody was waiting for that. */
    fun engineReady(): Boolean {
        if (!wanted) return false
        wanted = false
        MesaNative.nativePilotAction(OPEN)
        return true
    }

    /** Only Mesa's own page can put right what is missing. */
    fun page(ctx: Context, reason: String) {
        AssistantDockOverlay.get(ctx).hide()
        if (reason.isNotBlank()) Toast.makeText(ctx, reason, Toast.LENGTH_LONG).show()
        val intent = Intent(ctx, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            .putExtra(MainActivity.EXTRA_OPEN_ASSISTANT, true)
        try {
            ctx.startActivity(intent)
        } catch (err: RuntimeException) {
            Log.w(TAG, "Mesa could not open: ${err.javaClass.simpleName}")
        }
    }

    private const val OPEN = "assistant_open"
}

/** Whether Mesa is the phone's digital assistant, and how the user makes it so. */
internal object AssistantRole {
    fun report(ctx: Context) {
        if (MesaService.running) MesaNative.nativePilotAction("assistant_role\t${state(ctx)}")
    }

    /** `none`: this Android version cannot. */
    private fun state(ctx: Context): String {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return "none"
        val roles = ctx.getSystemService(RoleManager::class.java) ?: return "none"
        return when {
            !roles.isRoleAvailable(RoleManager.ROLE_ASSISTANT) -> "none"
            roles.isRoleHeld(RoleManager.ROLE_ASSISTANT) -> "held"
            else -> "free"
        }
    }

    /** Android has no question for this role, only its page in the settings. */
    fun choose(ctx: Context) {
        val pages = listOf(
            Settings.ACTION_VOICE_INPUT_SETTINGS,
            Settings.ACTION_MANAGE_DEFAULT_APPS_SETTINGS,
            Settings.ACTION_SETTINGS,
        )
        for (page in pages) {
            try {
                ctx.startActivity(Intent(page).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
                return
            } catch (_: RuntimeException) {
                // This phone has no such page. The next one is more general.
            }
        }
    }
}
