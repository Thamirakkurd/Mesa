package com.thamir.mesa

import android.app.Application
import android.app.KeyguardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.ApplicationInfo
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.content.pm.ResolveInfo
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import java.util.concurrent.Executor
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

/** The fake JNI boundary: every assistant event the shims send, in order. */
class AssistantTestApp : Application(), AssistantHost {
    val events = mutableListOf<Triple<String, String, String>>()
    override val native = AssistantNative { kind, invocation, payload ->
        events.add(Triple(kind, invocation, payload))
    }
    override val executor = Executor { it.run() }
}

/**
 * The production command surface and launcher shims against a fixture launcher,
 * with the JNI boundary replaced by [AssistantTestApp]. Rust is not involved:
 * each test plays Rust's side by sending the host request it would send.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34], application = AssistantTestApp::class)
class AssistantPathTest {
    private lateinit var app: AssistantTestApp
    private lateinit var scenario: ActivityScenario<AssistantCommandActivity>
    private var invocation = ""

    @Before
    fun setUp() {
        app = ApplicationProvider.getApplicationContext()
        install("com.twitter.android", "X", "com.twitter.android.StartActivity")
        install("com.android.calculator2", "Calculator", "com.android.calculator2.Calculator")
        install("com.old.app", "Old", "com.old.app.Main", appEnabled = false)
        install("com.private.app", "Private", "com.private.app.Main", exported = false)
    }

    @After
    fun tearDown() {
        if (::scenario.isInitialized) scenario.close()
    }

    private fun install(
        pkg: String,
        label: String,
        cls: String,
        exported: Boolean = true,
        appEnabled: Boolean = true,
    ) {
        val applicationInfo = ApplicationInfo().apply {
            packageName = pkg
            enabled = appEnabled
            nonLocalizedLabel = label
        }
        val activity = ActivityInfo().apply {
            name = cls
            packageName = pkg
            this.applicationInfo = applicationInfo
            this.exported = exported
            enabled = true
            nonLocalizedLabel = label
        }
        val info = PackageInfo().apply {
            packageName = pkg
            this.applicationInfo = applicationInfo
            activities = arrayOf(activity)
        }
        val manager = shadowOf(app.packageManager)
        manager.installPackage(info)
        manager.addResolveInfoForIntent(
            Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER),
            ResolveInfo().apply { activityInfo = activity },
        )
    }

    private fun open(): AssistantCommandActivity {
        scenario = ActivityScenario.launch(AssistantCommandActivity.intent(app, false))
        var surface: AssistantCommandActivity? = null
        scenario.onActivity { surface = it }
        invocation = surface!!.invocation
        return surface!!
    }

    private fun idle() = shadowOf(Looper.getMainLooper()).idle()

    private fun eventsOf(kind: String) = app.events.filter { it.first == kind }

    private fun drainStartedActivities() {
        while (shadowOf(app).nextStartedActivity != null) {
            // Only what the test itself causes is counted below.
        }
    }

    private fun views(root: View): List<View> =
        if (root is ViewGroup) listOf(root) + (0 until root.childCount).flatMap { views(root.getChildAt(it)) }
        else listOf(root)

    private fun visibleButtons(label: String): List<Button> {
        var found = emptyList<Button>()
        scenario.onActivity { activity ->
            found = views(activity.findViewById<ViewGroup>(android.R.id.content))
                .filterIsInstance<Button>()
                .filter { it.text.toString() == label && it.visibility == View.VISIBLE }
        }
        return found
    }

    private fun launchRequest(id: String, request: String, pkg: String, cls: String) {
        AssistantHostRequests.handle(app, "assistant_launch", "$id\t$request\t$pkg\t$cls")
        idle()
    }

    @Test
    fun the_surface_opens_its_own_invocation_and_asks_nothing_of_the_webview() {
        open()
        assertTrue(invocation.startsWith("assist-"))
        assertEquals(1, eventsOf("open").size)
        assertEquals(invocation, eventsOf("open")[0].second)
        assertEquals(0, eventsOf("submit").size)
    }

    @Test
    fun a_typed_command_goes_to_rust_once_as_plain_text() {
        open()
        scenario.onActivity { activity ->
            views(activity.findViewById<ViewGroup>(android.R.id.content))
                .filterIsInstance<EditText>().single().setText("Open Twitter")
        }
        visibleButtons("Open").single().performClick()
        assertEquals(listOf(Triple("submit", invocation, "Open Twitter")), eventsOf("submit"))
    }

    @Test
    fun the_launcher_query_groups_by_package_and_keeps_the_component_and_state() {
        open()
        AssistantHostRequests.handle(app, "assistant_inventory", "$invocation\t7")
        val reply = eventsOf("inventory").single()
        assertEquals(invocation, reply.second)
        val json = JSONObject(reply.third)
        assertEquals(7L, json.getLong("query"))
        val apps = json.getJSONArray("apps")
        val byPackage = (0 until apps.length()).associate {
            apps.getJSONObject(it).getString("package") to apps.getJSONObject(it)
        }
        assertEquals(apps.length(), byPackage.size)
        val x = byPackage.getValue("com.twitter.android")
        assertEquals("X", x.getString("label"))
        assertTrue(x.getBoolean("enabled"))
        val launcher = x.getJSONArray("launchers").getJSONObject(0)
        assertEquals("com.twitter.android.StartActivity", launcher.getString("class"))
        assertTrue(launcher.getBoolean("exported"))
        assertFalse(byPackage.getValue("com.old.app").getBoolean("enabled"))
        val hidden = byPackage.getValue("com.private.app").getJSONArray("launchers").getJSONObject(0)
        assertFalse(hidden.getBoolean("exported"))
    }

    @Test
    fun a_launch_request_sends_exactly_one_main_launcher_intent_and_never_a_second() {
        open()
        drainStartedActivities()
        launchRequest(invocation, "1", "com.twitter.android", "com.twitter.android.StartActivity")

        val sent = shadowOf(app).nextStartedActivity
        assertNotNull(sent)
        assertEquals(Intent.ACTION_MAIN, sent.action)
        assertTrue(sent.categories.contains(Intent.CATEGORY_LAUNCHER))
        assertEquals(
            ComponentName("com.twitter.android", "com.twitter.android.StartActivity"),
            sent.component,
        )
        assertTrue(sent.flags and Intent.FLAG_ACTIVITY_NEW_TASK != 0)
        assertEquals(listOf(Triple("launch_result", invocation, "1\tsent")), eventsOf("launch_result"))

        // The same request again, and a request for another invocation, start nothing.
        launchRequest(invocation, "1", "com.twitter.android", "com.twitter.android.StartActivity")
        launchRequest("assist-other", "2", "com.twitter.android", "com.twitter.android.StartActivity")
        assertNull("a second start", shadowOf(app).nextStartedActivity)
        assertEquals(1, eventsOf("launch_result").size)
    }

    @Test
    fun a_locked_phone_or_a_surface_that_is_not_resumed_sends_nothing() {
        open()
        drainStartedActivities()
        val keyguard = app.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager
        shadowOf(keyguard).setKeyguardLocked(true)
        launchRequest(invocation, "1", "com.twitter.android", "com.twitter.android.StartActivity")
        assertNull(shadowOf(app).nextStartedActivity)
        assertEquals("1\tlocked", eventsOf("launch_result").last().third)

        shadowOf(keyguard).setKeyguardLocked(false)
        scenario.moveToState(Lifecycle.State.STARTED)
        launchRequest(invocation, "2", "com.twitter.android", "com.twitter.android.StartActivity")
        assertNull(shadowOf(app).nextStartedActivity)
        assertEquals("2\tblocked", eventsOf("launch_result").last().third)
    }

    @Test
    fun a_choice_comes_back_as_its_position_and_a_dispatch_dismisses_the_surface() {
        open()
        val choose = JSONObject()
            .put("invocation", invocation)
            .put("phase", "choose")
            .put("text", "Which one do you mean: Notes or Notes?")
            .put("choices", org.json.JSONArray(listOf("Notes", "Notes")))
        AssistantHostRequests.handle(app, "assistant_ui", choose.toString())
        idle()
        visibleButtons("Notes")[1].performClick()
        assertEquals(listOf(Triple("choose", invocation, "1")), eventsOf("choose"))

        val done = JSONObject()
            .put("invocation", invocation)
            .put("phase", "dispatched")
            .put("text", "Sent the open request to X, but I can't confirm it is in front.")
            .put("dismiss", true)
        AssistantHostRequests.handle(app, "assistant_ui", done.toString())
        idle()
        var finishing = false
        scenario.onActivity { finishing = it.isFinishing }
        assertTrue(finishing)
    }

    @Test
    fun an_ui_state_for_another_invocation_changes_nothing() {
        open()
        val stray = JSONObject()
            .put("invocation", "assist-other")
            .put("phase", "choose")
            .put("choices", org.json.JSONArray(listOf("A", "B")))
        AssistantHostRequests.handle(app, "assistant_ui", stray.toString())
        idle()
        assertTrue(visibleButtons("A").isEmpty())
    }

    @Test
    fun the_floating_mic_choice_is_saved_and_needs_the_overlay_permission_to_show() {
        FloatingMic.setEnabled(app, true)
        idle()
        assertTrue(FloatingMic.wanted(app))
        // Without the draw-over permission nothing is drawn and nothing fails.
        FloatingMic.evaluate(app)
        FloatingMic.setEnabled(app, false)
        idle()
        assertFalse(FloatingMic.wanted(app))
    }

    private fun agentLaunch(id: String, request: String, pkg: String, cls: String) {
        AssistantHostRequests.handle(app, "assistant_agent_launch", "$id\t$request\t$pkg\t$cls")
        idle()
    }

    @Test
    fun the_models_open_is_sent_once_even_when_no_surface_is_open() {
        drainStartedActivities()
        agentLaunch("assist-gone", "40", "com.twitter.android", "com.twitter.android.StartActivity")
        val sent = shadowOf(app).nextStartedActivity
        assertNotNull(sent)
        assertEquals(Intent.ACTION_MAIN, sent.action)
        assertEquals(
            ComponentName("com.twitter.android", "com.twitter.android.StartActivity"),
            sent.component,
        )
        assertEquals(
            listOf(Triple("launch_result", "assist-gone", "40\tsent")),
            eventsOf("launch_result"),
        )
        // The same request id again starts nothing and answers nothing.
        agentLaunch("assist-gone", "40", "com.twitter.android", "com.twitter.android.StartActivity")
        assertNull("a second start", shadowOf(app).nextStartedActivity)
        assertEquals(1, eventsOf("launch_result").size)
    }

    @Test
    fun the_models_open_never_starts_anything_on_a_locked_phone() {
        drainStartedActivities()
        val keyguard = app.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager
        shadowOf(keyguard).setKeyguardLocked(true)
        agentLaunch("assist-gone", "41", "com.twitter.android", "com.twitter.android.StartActivity")
        assertNull(shadowOf(app).nextStartedActivity)
        assertEquals("41\tlocked", eventsOf("launch_result").last().third)
    }

    @Test
    fun the_app_list_is_answered_without_a_surface() {
        AssistantHostRequests.handle(app, "assistant_inventory", "assist-gone\t9")
        val reply = eventsOf("inventory").single()
        assertEquals("assist-gone", reply.second)
        assertEquals(9L, JSONObject(reply.third).getLong("query"))
    }

    @Test
    fun closing_the_surface_only_reports_closed_and_the_next_one_is_a_new_invocation() {
        open()
        val first = invocation
        scenario.close()
        idle()
        assertTrue(eventsOf("closed").any { it.second == first })
        assertEquals("closing the surface is not Stop", 0, eventsOf("stop").size)
        assertEquals(0, eventsOf("stop_agent").size)
        open()
        assertTrue(invocation != first)
        assertEquals(listOf(first, invocation), eventsOf("open").map { it.second })
    }

    @Test
    fun what_can_you_do_and_revoke_are_one_press_each_and_go_to_rust_as_text() {
        open()
        visibleButtons("What can you do?").single().performClick()
        assertEquals(
            listOf(Triple("submit", invocation, "What can you do here?")),
            eventsOf("submit"),
        )
        visibleButtons("Revoke").single().performClick()
        assertEquals(listOf(Triple("revoke", invocation, "")), eventsOf("revoke"))
    }

    @Test
    fun the_surface_is_undimmed_and_asks_for_no_keyboard_until_the_person_does() {
        open()
        scenario.onActivity { activity ->
            val attributes = activity.window.attributes
            assertEquals(0, attributes.flags and android.view.WindowManager.LayoutParams.FLAG_DIM_BEHIND)
            val state = attributes.softInputMode and
                android.view.WindowManager.LayoutParams.SOFT_INPUT_MASK_STATE
            assertEquals(android.view.WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN, state)
            val field = views(activity.findViewById<ViewGroup>(android.R.id.content))
                .filterIsInstance<EditText>().single()
            assertFalse("the field does not take the first focus", field.hasFocus())
        }
    }

    @Test
    fun the_active_indicator_follows_the_session_and_needs_the_overlay_permission() {
        AssistantHostRequests.handle(app, "assistant_active", "1")
        idle()
        // The test has no draw-over permission: nothing is drawn and nothing fails.
        AssistantHostRequests.handle(app, "assistant_active", "0")
        idle()
        assertFalse(FloatingMic.wanted(app))
    }

    @Test
    fun no_assistant_shim_makes_a_new_handler_on_every_access() {
        for (name in listOf("FloatingMic.kt", "AssistantHostRequests.kt")) {
            val file = java.io.File("src/main/java/com/thamir/mesa/$name")
            org.junit.Assume.assumeTrue(file.exists())
            assertFalse(name, file.readText().contains("get() = Handler("))
        }
    }

    @Test
    fun the_packaged_manifest_keeps_the_assistant_inside_its_limits() {
        val manager = app.packageManager
        val info = manager.getPackageInfo(
            app.packageName,
            PackageManager.GET_ACTIVITIES or PackageManager.GET_SERVICES or
                PackageManager.GET_PERMISSIONS,
        )
        assertFalse(
            "QUERY_ALL_PACKAGES",
            (info.requestedPermissions ?: emptyArray()).contains("android.permission.QUERY_ALL_PACKAGES"),
        )
        val command = info.activities!!.single { it.name == AssistantCommandActivity::class.java.name }
        assertFalse(command.exported)
        assertEquals("com.thamir.mesa.assistant", command.taskAffinity)
        assertTrue(command.flags and ActivityInfo.FLAG_EXCLUDE_FROM_RECENTS != 0)
        val exported = info.activities!!.filter { it.exported }.map { it.name }
        assertEquals(listOf(MainActivity::class.java.name), exported)
        for (name in listOf(
            MesaVoiceInteractionService::class.java.name,
            MesaVoiceInteractionSessionService::class.java.name,
        )) {
            val service = info.services!!.single { it.name == name }
            assertEquals("android.permission.BIND_VOICE_INTERACTION", service.permission)
        }
    }
}
