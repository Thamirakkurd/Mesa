//! The real device adapter: binds [`PlannerDevice`] to Mesa's [`PilotService`].
//!
//! Everything goes through the pilot's normal admission path (a [`PilotCall`]),
//! so Stop cancels it, the shell lock is respected and the foreground rules are
//! the same as for any other tool call. No shell string is built here by hand:
//! commands come from `pilot::input`, `pilot::apps` and `pilot::ui_tree`.

use std::sync::Arc;
use std::time::Duration;

use mesa_core::assistant::commands::AssistantCmd;
use mesa_core::assistant::ElementNode;

use crate::assistant::grounder::ui_element_to_node;
use crate::assistant::planner::{BoxFuture, ExecOutcome, PlannerDevice};
use crate::pilot::input;
use crate::pilot::ui_tree::{self, UiElement};
use crate::pilot::{apps, PilotService};

/// Host-side bound for a UI dump (the device side is `timeout 6`).
pub const UI_DUMP_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a launcher command's output reports a failure despite exit code 0.
///
/// `am start` and `monkey` print `Error: Activity not started` /
/// `No activities found` and still exit successfully, so the text decides.
pub fn launch_output_failed(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    [
        "error:",
        "no activities found",
        "activity not started",
        "exception",
        "unable to resolve intent",
        "does not exist",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

/// [`PlannerDevice`] backed by the live pilot service.
pub struct PilotPlannerDevice {
    pilot: Arc<PilotService>,
}

impl PilotPlannerDevice {
    pub fn new(pilot: Arc<PilotService>) -> Self {
        Self { pilot }
    }

    /// Admit one call, run `command`, and always close the call afterwards.
    async fn run(&self, command: &str) -> Result<String, String> {
        let call = self.pilot.begin_call();
        let result = self.pilot.run(&call, command).await;
        result
            .map(|output| output.stdout_text())
            .map_err(|err| err.to_string())
    }

    /// Public element read for callers that only need the screen size.
    pub async fn read_screen_elements(&self) -> Vec<ElementNode> {
        PlannerDevice::elements(self).await
    }

    /// Foreground activity, or an empty string when it cannot be read.
    async fn read_activity(&self) -> String {
        match self.run(apps::CURRENT_ACTIVITY_COMMAND).await {
            Ok(stdout) => apps::parse_resumed_activity(&stdout).unwrap_or_default(),
            Err(err) => {
                log::debug!("assistant: cannot read activity: {err}");
                String::new()
            }
        }
    }

    /// Current elements, falling back to the pilot's cached snapshot.
    async fn read_elements(&self) -> Vec<UiElement> {
        let call = self.pilot.begin_call();
        match self
            .pilot
            .run_with_timeout(&call, ui_tree::UI_DUMP_COMMAND, UI_DUMP_TIMEOUT)
            .await
        {
            Ok(output) => {
                let elements = ui_tree::parse_ui_xml(&output.stdout_text());
                if elements.is_empty() {
                    self.pilot.cached_snapshot().unwrap_or_default()
                } else {
                    self.pilot.cache_snapshot(elements.clone());
                    elements
                }
            }
            Err(err) => {
                log::debug!("assistant: UI dump failed: {err}");
                self.pilot.cached_snapshot().unwrap_or_default()
            }
        }
    }

    /// Run one input command, mapping success to [`ExecOutcome`].
    ///
    /// A zero exit code is not enough: `am` and `monkey` report failures like
    /// `Error: Activity not started` on stdout while still exiting 0, so the
    /// output is checked for the known error markers too.
    async fn run_action(&self, command: String) -> ExecOutcome {
        match self.run(&command).await {
            Ok(output) if launch_output_failed(&output) => {
                ExecOutcome::Failed(output.trim().to_owned())
            }
            Ok(_) => ExecOutcome::Executed,
            Err(err) => ExecOutcome::Failed(err),
        }
    }

    /// Resolve `open <target>` to real shell commands.
    ///
    /// URLs go to the VIEW intent, package ids straight to the launcher, and
    /// friendly names through the curated alias map first (a label search over
    /// `pm list packages` matched `com.facebook.orca` for "Facebook"), then the
    /// installed-launcher listing. An unresolvable name is a clear failure,
    /// never a silent no-op.
    async fn open_commands(&self, target: &str) -> Result<Vec<String>, String> {
        let target = target.trim();
        if target.is_empty() {
            return Err("open: empty target".to_owned());
        }
        if apps::looks_like_url(target) {
            return apps::view_url_command(target).map(|command| vec![command]);
        }
        let listing = self
            .run(apps::LIST_PACKAGES_COMMAND)
            .await
            .unwrap_or_default();
        let packages = apps::parse_packages(&listing, None);
        // The host's PackageManager knows the real launcher labels, so its
        // answer wins when it finds one, but only if it is really installed.
        let host_hit = self.resolve_app_on_host(target).await;
        let package = match host_hit {
            Some(package) if packages.iter().any(|installed| installed == &package) => package,
            _ => apps::resolve_open_target(target, &packages)?,
        };
        apps::launch_app_command(&package, None, None).map(|command| vec![command])
    }

    /// Ask the host `PackageManager` for the launcher package of `target`.
    ///
    /// The request is fire-and-forget (the host answers asynchronously), so the
    /// answer comes back through [`apps::complete_label_lookup`]; a slow or
    /// absent host simply times out and the caller falls back to the curated
    /// map. Nothing is launched from a guess.
    async fn resolve_app_on_host(&self, target: &str) -> Option<String> {
        let receiver = apps::register_label_lookup(target);
        let request = format!("{} {target}", apps::RESOLVE_APP_HOST_REQUEST);
        if self.run(&request).await.is_err() {
            apps::forget_label_lookup(target);
            return None;
        }
        match tokio::time::timeout(apps::LABEL_LOOKUP_TIMEOUT, receiver).await {
            Ok(Ok(package)) if apps::looks_like_package(&package) => Some(package),
            Ok(_) => None,
            Err(_) => {
                apps::forget_label_lookup(target);
                None
            }
        }
    }
}

impl PlannerDevice for PilotPlannerDevice {
    fn activity(&self) -> BoxFuture<'_, String> {
        Box::pin(self.read_activity())
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        Box::pin(async move {
            let elements = self.read_elements().await;
            let dialog_text = dialog_text_of(&elements);
            elements
                .iter()
                .enumerate()
                .map(|(index, element)| ui_element_to_node(element, index as u32 + 1, &dialog_text))
                .collect()
        })
    }

    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        Box::pin(async move {
            let commands: Vec<String> = match &cmd {
                AssistantCmd::Tap { x, y } | AssistantCmd::DoubleTap { x, y } => {
                    vec![input::tap_command(*x, *y, None)]
                }
                AssistantCmd::LongPress { x, y, duration_ms } => {
                    vec![input::swipe_command(
                        *x,
                        *y,
                        *x,
                        *y,
                        Some(*duration_ms),
                        None,
                    )]
                }
                AssistantCmd::Swipe {
                    x1,
                    y1,
                    x2,
                    y2,
                    duration_ms,
                } => {
                    vec![input::swipe_command(
                        *x1,
                        *y1,
                        *x2,
                        *y2,
                        Some(*duration_ms),
                        None,
                    )]
                }
                AssistantCmd::Scroll { x, y, dx, dy } => {
                    vec![input::swipe_command(
                        *x,
                        *y,
                        x - dx,
                        y - dy,
                        Some(300),
                        None,
                    )]
                }
                AssistantCmd::TypeText { text } => {
                    input::type_text_commands(text, None, None, None, &[]).unwrap_or_default()
                }
                AssistantCmd::PressKey { key } => input::press_key_repeat_command(key, 1, None)
                    .map(|c| vec![c])
                    .unwrap_or_default(),
                AssistantCmd::Open { target } => match self.open_commands(target).await {
                    Ok(commands) => commands,
                    Err(err) => return ExecOutcome::Failed(err),
                },
                // Element/target forms are resolved by the planner before they
                // reach here; anything else has no device action.
                _ => Vec::new(),
            };
            if commands.is_empty() {
                return ExecOutcome::Planned;
            }
            let mut last = ExecOutcome::Executed;
            for command in commands {
                last = self.run_action(command).await;
                if matches!(last, ExecOutcome::Failed(_)) {
                    return last;
                }
            }
            last
        })
    }

    fn confirm(&self, confirm_id: String, summary: String, reason: String) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            // The card is rendered by the dock; this adapter only asks.
            match crate::assistant::request_confirm(&self.pilot, confirm_id, summary, reason).await
            {
                Ok(answer) => answer,
                Err(err) => {
                    log::warn!("assistant confirmation failed: {err}");
                    // Fail closed.
                    false
                }
            }
        })
    }

    fn frame_seq(&self) -> u64 {
        crate::assistant::projection_ring().newest_seq()
    }

    fn wait_screen_change(&self, after_seq: u64) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            let ring = crate::assistant::projection_ring();
            ring.wait_after(after_seq, true, crate::assistant::planner::SETTLE_TIMEOUT)
                .await
                .is_some()
        })
    }
}

/// Screen size from the UI dump root bounds (`(left, top, right, bottom)`).
///
/// The root node spans the display, so its right/bottom edges are the size.
pub fn screen_size_from(elements: &[ElementNode]) -> (i32, i32) {
    elements
        .iter()
        .map(|element| {
            (
                element.cx * 2 + element.width,
                element.cy * 2 + element.height,
            )
        })
        .fold((0, 0), |(w, h), (ew, eh)| (w.max(ew), h.max(eh)))
}

/// Text of a dialog/sheet/alert surrounding the elements, if the screen has one.
///
/// A dialog is a node whose class name ends in `Dialog`, `AlertDialog`,
/// `BottomSheet` or `PopupWindow`; its text labels are joined for context.
fn dialog_text_of(elements: &[UiElement]) -> String {
    const DIALOG_HINTS: [&str; 4] = ["Dialog", "AlertDialog", "BottomSheet", "PopupWindow"];
    let mut texts: Vec<&str> = Vec::new();
    for element in elements {
        let role = element.class_name.rsplit('.').next().unwrap_or("");
        if DIALOG_HINTS.iter().any(|hint| role.contains(hint)) {
            for label in [&element.text, &element.content_desc] {
                if !label.is_empty() {
                    texts.push(label);
                }
            }
        }
    }
    texts.join(" ")
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};

    /// Records every shell command the device adapter issues.
    #[derive(Default)]
    struct RecordingRunner {
        calls: Mutex<Vec<String>>,
    }

    impl RecordingRunner {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl RishRunner for RecordingRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(cmd.to_owned());
                let stdout: Vec<u8> = if cmd == "pm list packages" {
                    b"package:com.google.android.youtube\n\
                      package:com.spotify.music\n\
                      package:com.facebook.katana\n\
                      package:com.facebook.orca\n\
                      package:com.twitter.android\n\
                      package:com.zhiliaoapp.musically\n"
                        .to_vec()
                } else {
                    Vec::new()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            })
        }
    }

    fn rig() -> (PilotPlannerDevice, Arc<RecordingRunner>, TempDir) {
        let dir = TempDir::new().expect("temp dir");
        let runner = Arc::new(RecordingRunner::default());
        let pilot = Arc::new(PilotService::with_runner(
            dir.path(),
            DEFAULT_APP_ID,
            runner.clone(),
        ));
        (PilotPlannerDevice::new(pilot), runner, dir)
    }

    #[tokio::test]
    async fn act_mode_resolves_youtube_and_launches_it() {
        let (device, runner, _dir) = rig();
        let outcome = device
            .execute(AssistantCmd::Open {
                target: "YouTube".to_owned(),
            })
            .await;
        assert!(
            !matches!(outcome, ExecOutcome::Failed(_)),
            "open YouTube must not fail: {outcome:?}"
        );
        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|call| call.contains("com.google.android.youtube")),
            "YouTube must resolve to its real package: {calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("monkey -p YouTube")),
            "the friendly name must never reach monkey: {calls:?}"
        );
    }

    #[tokio::test]
    async fn unknown_app_lists_packages_and_reports_when_missing() {
        let (device, runner, _dir) = rig();
        // Installed: matched through `pm list packages`.
        device
            .execute(AssistantCmd::Open {
                target: "Spotify".to_owned(),
            })
            .await;
        assert!(runner
            .calls()
            .iter()
            .any(|call| call.contains("com.spotify.music")));
        // Not installed: a clear message, never a silent no-op.
        let outcome = device
            .execute(AssistantCmd::Open {
                target: "Zzznothing".to_owned(),
            })
            .await;
        match outcome {
            ExecOutcome::Failed(message) => {
                assert!(message.contains("App 'Zzznothing' is not installed."))
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn facebook_opens_katana_not_messenger() {
        let (device, runner, _dir) = rig();
        let outcome = device
            .execute(AssistantCmd::Open {
                target: "Facebook".to_owned(),
            })
            .await;
        assert!(
            !matches!(outcome, ExecOutcome::Failed(_)),
            "open Facebook must not fail: {outcome:?}"
        );
        let calls = runner.calls();
        let launch = calls
            .iter()
            .find(|call| call.contains("am start"))
            .unwrap_or_else(|| panic!("Facebook must launch something: {calls:?}"));
        assert!(
            launch.contains("com.facebook.katana"),
            "Facebook must launch com.facebook.katana: {calls:?}"
        );
        assert!(
            !launch.contains("com.facebook.orca"),
            "Facebook must never launch Messenger: {calls:?}"
        );
    }

    #[tokio::test]
    async fn x_and_tiktok_launch_their_real_packages() {
        let (device, runner, _dir) = rig();
        for (target, package) in [
            ("X", "com.twitter.android"),
            ("TikTok", "com.zhiliaoapp.musically"),
        ] {
            let outcome = device
                .execute(AssistantCmd::Open {
                    target: target.to_owned(),
                })
                .await;
            assert!(
                !matches!(outcome, ExecOutcome::Failed(_)),
                "open {target} must not fail: {outcome:?}"
            );
            assert!(
                runner
                    .calls()
                    .iter()
                    .any(|call| call.contains(package) && call.contains("am start")),
                "open {target} must launch {package}: {:?}",
                runner.calls()
            );
        }
    }

    #[tokio::test]
    async fn urls_open_through_the_view_intent() {
        let (device, runner, _dir) = rig();
        device
            .execute(AssistantCmd::Open {
                target: "https://example.com/watch?v=1".to_owned(),
            })
            .await;
        assert!(runner.calls().iter().any(|call| call
            == "am start -a android.intent.action.VIEW -d 'https://example.com/watch?v=1'"));
    }

    fn element(class_name: &str, text: &str) -> UiElement {
        UiElement {
            ref_id: "e1".to_owned(),
            text: text.to_owned(),
            content_desc: String::new(),
            resource_id: String::new(),
            class_name: class_name.to_owned(),
            clickable: true,
            long_clickable: false,
            scrollable: false,
            focusable: true,
            enabled: true,
            checked: false,
            focused: false,
            password: false,
            bounds: (0, 0, 100, 100),
        }
    }

    #[test]
    fn dialog_text_is_collected_from_dialog_nodes() {
        let elements = vec![
            element("android.widget.FrameLayout", "body"),
            element("android.app.AlertDialog", "Delete this chat?"),
            element("android.widget.Button", "Delete"),
        ];
        assert_eq!(dialog_text_of(&elements), "Delete this chat?");
    }

    #[test]
    fn no_dialog_means_no_dialog_text() {
        let elements = vec![element("android.widget.Button", "Send")];
        assert!(dialog_text_of(&elements).is_empty());
    }

    #[test]
    fn bottom_sheets_are_dialogs_too() {
        let elements = vec![element(
            "com.google.android.material.bottomsheet.BottomSheetDialog",
            "Share to",
        )];
        assert_eq!(dialog_text_of(&elements), "Share to");
    }
}
