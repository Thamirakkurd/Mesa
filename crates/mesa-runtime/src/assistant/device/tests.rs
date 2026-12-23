use std::sync::{Arc, Mutex};

use tempfile::TempDir;

use super::look::{dialog_text_of, size_of};
use super::open::launch_output_failed;
use super::*;
use crate::pilot::apps;
use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use crate::pilot::ui_tree::UiElement;

/// Records every shell command the device adapter issues and simulates the
/// launched package becoming foreground so post-launch verification passes.
#[derive(Default)]
struct RecordingRunner {
    calls: Mutex<Vec<String>>,
    foreground: Mutex<String>,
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
            let stdout: Vec<u8> = if cmd == apps::LIST_APPS_COMMAND {
                b"6 activities found:\n\
                  priority=0 preferredOrder=0 match=0x108000 isDefault=true\n\
                  com.google.android.youtube/.app.honeycomb.Shell$HomeActivity\n\
                  com.spotify.music/.MainActivity\n\
                  com.facebook.katana/.LoginActivity\n\
                  com.facebook.orca/.auth.StartScreenActivity\n\
                  com.twitter.android/.StartActivity\n\
                  com.zhiliaoapp.musically/com.ss.android.ugc.aweme.splash.SplashActivity\n"
                    .to_vec()
            } else if cmd.contains("am start") {
                for pkg in [
                    "com.google.android.youtube",
                    "com.spotify.music",
                    "com.facebook.katana",
                    "com.facebook.orca",
                    "com.twitter.android",
                    "com.zhiliaoapp.musically",
                ] {
                    if cmd.contains(pkg) {
                        *self.foreground.lock().expect("fg") = pkg.to_owned();
                        break;
                    }
                }
                Vec::new()
            } else if cmd == apps::CURRENT_ACTIVITY_COMMAND {
                let pkg = self.foreground.lock().expect("fg").clone();
                if pkg.is_empty() {
                    Vec::new()
                } else {
                    format!("mResumedActivity: ActivityRecord{{0 u0 {pkg}/.Main t1}}").into_bytes()
                }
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

/// The floating button caught a tap on "AM", and the alarm rang in the evening.
#[tokio::test]
async fn mesas_own_button_moves_away_before_a_touch() {
    let (device, runner, _dir) = rig();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (seen, pilot) = (asked.clone(), Arc::downgrade(&device.pilot));
    let sink = move |kind: &str, _: &str| {
        if kind == "assistant_dock_aside" {
            seen.lock().expect("seen").push(runner.calls().len());
            if let Some(pilot) = pilot.upgrade() {
                pilot.dock_moved("0\t200\t100\t300");
            }
        }
    };
    device.pilot.set_host_request_sink(Some(Arc::new(sink)));
    device.pilot.dock_moved("600\t200\t700\t300");
    let tap = |x| AssistantCmd::Tap { x, y: 250 };
    device.execute(tap(500)).await;
    assert!(
        asked.lock().expect("asked").is_empty(),
        "nothing in the way"
    );
    device.execute(tap(650)).await;
    assert_eq!(asked.lock().expect("asked").len(), 1);
    device.execute(tap(650)).await;
    assert_eq!(asked.lock().expect("asked").len(), 1, "it is gone");
}

/// The floating assistant stands above an open keyboard, and hears of it only once.
#[tokio::test]
async fn the_dock_hears_when_the_keyboard_opens_and_closes() {
    let (device, _runner, _dir) = rig();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink_heard = heard.clone();
    let sink = move |kind: &str, top: &str| {
        if kind == "assistant_dock_keyboard" {
            sink_heard.lock().expect("heard").push(top.to_owned());
        }
    };
    device.pilot.set_host_request_sink(Some(Arc::new(sink)));
    for top in [0, 1500, 1500, 0] {
        device.pilot.keyboard_at(top);
    }
    assert_eq!(*heard.lock().expect("heard"), ["1500", "0"]);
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
    // Installed: matched by its package.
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
    assert!(runner
        .calls()
        .iter()
        .any(|call| call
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
        checkable: false,
        checked: false,
        selected: false,
        focused: false,
        password: false,
        shows_hint: false,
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

#[test]
fn hot_launch_warning_with_status_ok_is_not_a_failure() {
    let stdout = "Starting: Intent { cmp=com.facebook.katana/.LoginActivity }\n\
         Warning: Activity not started, its current task has been brought to the front\n\
         Status: ok\nLaunchState: HOT\n\
         Activity: com.facebook.katana/.activity.FbMainTabActivity\n\
         TotalTime: 127\nWaitTime: 129\nComplete";
    assert!(!launch_output_failed(stdout));
}

#[test]
fn delivered_intent_warning_with_status_ok_is_not_a_failure() {
    let stdout = "Warning: Activity not started, intent has been delivered to currently \
         running top-most instance.\nStatus: ok";
    assert!(!launch_output_failed(stdout));
}

#[test]
fn real_am_start_errors_still_fail() {
    assert!(launch_output_failed(
        "Error: Activity not started, unable to resolve Intent"
    ));
    assert!(launch_output_failed(
        "Error type 3: Activity class does not exist."
    ));
    assert!(launch_output_failed("No activities found to run"));
    assert!(launch_output_failed("java.lang.SecurityException: denied"));
    assert!(launch_output_failed("Activity not started"));
}

#[tokio::test]
async fn open_shortcut_and_explicit_intent_run_am_start() {
    let (device, runner, _dir) = rig();
    let outcome = device
        .execute(AssistantCmd::Open {
            target: "settings:wifi".to_owned(),
        })
        .await;
    assert_eq!(outcome, ExecOutcome::Executed);
    let outcome = device
        .execute(AssistantCmd::Intent {
            action: "VIEW".to_owned(),
            data: Some("https://mesa.app".to_owned()),
        })
        .await;
    assert_eq!(outcome, ExecOutcome::Executed);
    let calls = runner.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.contains("am start --activity-clear-task -a android.settings.WIFI_SETTINGS")),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|c| {
            c.contains("am start -a android.intent.action.VIEW -d 'https://mesa.app'")
        }),
        "{calls:?}"
    );
}

#[test]
fn the_screen_is_as_big_as_what_is_on_it() {
    let mut button = element("android.widget.Button", "Send");
    button.bounds = (900, 2100, 1080, 2400);
    assert_eq!(size_of(&nodes(&[button])), (1080, 2400));
    assert_eq!(size_of(&[]), (0, 0));
}
