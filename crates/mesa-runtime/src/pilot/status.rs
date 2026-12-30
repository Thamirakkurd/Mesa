//! Live pilot progress published to the Android host shims.
//!
//! The daemon is the only place that knows what `mesa-pilot` is doing; the
//! Kotlin side merely renders it (Android 16 Live Update notification plus
//! the optional overlay pill). The payload therefore stays a flat,
//! tab-separated, newline-free string — the host splits on `\t` only, and
//! never parses JSON or decides anything.
//!
//! Wire layout: `<active>\t<current>\t<total>\t<step>` where `active` is
//! `1`/`0`, a missing progress component is `-1`, and the step text has any
//! tab/CR/LF flattened to a space so the framing can never break.

use serde_json::Value;

/// One live-progress update for the current pilot step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PilotStatusUpdate {
    /// Human-readable step label, e.g. `Pilot: Installing APK`.
    pub step: String,
    /// Optional `(current, total)` progress, e.g. burst frames `(2, 4)`.
    pub progress: Option<(u32, u32)>,
    /// True while a pilot tool call is executing.
    pub active: bool,
}

impl PilotStatusUpdate {
    /// An active step without a numeric progress.
    pub fn active(step: impl Into<String>) -> Self {
        Self {
            step: step.into(),
            progress: None,
            active: true,
        }
    }

    /// An active step carrying `(current, total)` progress.
    pub fn progress(step: impl Into<String>, current: u32, total: u32) -> Self {
        Self {
            step: step.into(),
            progress: Some((current, total)),
            active: true,
        }
    }

    /// The cleared state: the host cancels the notification and the pill.
    pub fn cleared() -> Self {
        Self {
            step: String::new(),
            progress: None,
            active: false,
        }
    }

    /// Tab-separated, newline-free payload for `host_request("pilot_status", ..)`.
    pub fn encode(&self) -> String {
        let (current, total) = match self.progress {
            Some((current, total)) => (current.to_string(), total.to_string()),
            None => ("-1".to_owned(), "-1".to_owned()),
        };
        let step = self
            .step
            .chars()
            .map(|ch| {
                if matches!(ch, '\t' | '\n' | '\r') {
                    ' '
                } else {
                    ch
                }
            })
            .collect::<String>();
        format!(
            "{}\t{current}\t{total}\t{step}",
            if self.active { "1" } else { "0" }
        )
    }
}

/// Short `fps` rendering for labels: `4.0 -> "4"`, `2.5 -> "2.5"`.
pub fn format_fps(fps: f32) -> String {
    if fps.fract() == 0.0 {
        format!("{}", fps as i64)
    } else {
        let text = format!("{fps:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// Package named by one tool's arguments (`package` key), trimmed.
fn package_arg(args: &Value) -> Option<&str> {
    args.get("package")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|package| !package.is_empty())
}

/// Whether running `tool` leaves Mesa for another app.
///
/// Pure so the finalize path can be tested without a device. `launch_app`
/// only counts when its package is not Mesa itself; `install_apk` counts
/// unless an explicit `package` argument names Mesa (installing a third
/// party, or an unknown package, must land the user back in Mesa);
/// `tap`/`long_press`/`swipe`/`press_key`/`draw_path`/`run_actions` act on
/// whatever app is foreground — in practice the app the agent is driving —
/// so they count except when the batch only displays text or waits. The
/// resulting auto-return is a harmless reorder-to-front when Mesa never
/// actually left.
pub fn leaves_mesa(tool: &str, args: &Value, app_id: &str) -> bool {
    match tool {
        "launch_app" => package_arg(args).is_some_and(|package| package != app_id.trim()),
        "install_apk" => package_arg(args).is_none_or(|package| package != app_id.trim()),
        "run_actions" => !super::prompt::display_only_batch(args),
        "tap" | "long_press" | "swipe" | "press_key" | "draw_path" | "type_text" => true,
        _ => false,
    }
}

/// Compact step label for the live notification/pill, from the tool name
/// and its arguments. Pure and total: unknown tools get a generic label.
pub fn step_label(tool: &str, args: &Value) -> String {
    match tool {
        "install_apk" => "Pilot: Installing APK".to_owned(),
        "launch_app" => match package_arg(args) {
            Some(package) => format!("Pilot: Launching {package}"),
            None => "Pilot: Launching app".to_owned(),
        },
        "force_stop" => match package_arg(args) {
            Some(package) => format!("Pilot: Force-stopping {package}"),
            None => "Pilot: Force-stopping app".to_owned(),
        },
        "uninstall_app" => match package_arg(args) {
            Some(package) => format!("Pilot: Uninstalling {package}"),
            None => "Pilot: Uninstalling app".to_owned(),
        },
        "list_packages" => "Pilot: Listing packages".to_owned(),
        "watch_logs" => "Pilot: Reading logcat".to_owned(),
        "measure_smoothness" => "Pilot: Measuring how smooth it is".to_owned(),
        "ui_snapshot" => "Pilot: Reading screen".to_owned(),
        "screenshot" => "Pilot: Taking screenshot".to_owned(),
        "capture_burst" => match args.get("fps").and_then(Value::as_f64) {
            Some(fps) if fps.is_finite() && fps > 0.0 => {
                format!("Pilot: {}fps burst", format_fps(fps as f32))
            }
            _ => "Pilot: Capturing burst".to_owned(),
        },
        "tap" => "Pilot: Tapping".to_owned(),
        "long_press" => "Pilot: Long-pressing".to_owned(),
        "swipe" => "Pilot: Swiping".to_owned(),
        "draw_path" => "Pilot: Drawing".to_owned(),
        "run_actions" => match args.get("actions").and_then(Value::as_array) {
            Some(actions) => format!("Pilot: Running {} actions", actions.len()),
            None => "Pilot: Running actions".to_owned(),
        },
        "wait_for_stable" => "Pilot: Waiting for the screen to settle".to_owned(),
        "show_text" => "Pilot: On-screen text".to_owned(),
        "type_text" => "Pilot: Typing text".to_owned(),
        "press_key" => match args.get("key").and_then(Value::as_str) {
            Some(key) if !key.trim().is_empty() => format!("Pilot: Pressing {key}"),
            _ => "Pilot: Pressing key".to_owned(),
        },
        "get_current_activity" => "Pilot: Checking current app".to_owned(),
        "wait_for_ui" => "Pilot: Waiting for UI".to_owned(),
        "return_to_mesa" => "Pilot: Returning to Mesa".to_owned(),
        "ci_trigger_or_watch" => "Pilot: Watching CI".to_owned(),
        "ci_create_release" => "Pilot: Creating release".to_owned(),
        "ci_download_and_install_apk" => "Pilot: Downloading APK".to_owned(),
        other => format!("Pilot: Running {other}"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{format_fps, leaves_mesa, step_label, PilotStatusUpdate};

    #[test]
    fn encode_is_tab_separated_and_newline_free() {
        let update = PilotStatusUpdate::progress("Pilot: 4fps burst (2/4)", 2, 4);
        let encoded = update.encode();
        assert_eq!(encoded, "1\t2\t4\tPilot: 4fps burst (2/4)");
        assert!(!encoded.contains('\n'));

        let plain = PilotStatusUpdate::active("Pilot: Installing APK").encode();
        assert_eq!(plain, "1\t-1\t-1\tPilot: Installing APK");

        // Tabs/newlines inside a step can never break the framing.
        let hostile = PilotStatusUpdate::active("Pilot:\tbad\nstep\rhere").encode();
        assert!(!hostile.contains('\n'));
        assert!(!hostile.contains('\r'));
        assert_eq!(hostile.matches('\t').count(), 3);
        assert!(hostile.ends_with("Pilot: bad step here"));

        let cleared = PilotStatusUpdate::cleared().encode();
        assert_eq!(cleared, "0\t-1\t-1\t");
        assert!(!cleared.contains('\n'));
    }

    #[test]
    fn step_labels_cover_every_tool() {
        assert_eq!(
            step_label("install_apk", &json!({"path": "/workspace/a.apk"})),
            "Pilot: Installing APK"
        );
        assert_eq!(
            step_label("launch_app", &json!({"package": "com.example.app"})),
            "Pilot: Launching com.example.app"
        );
        assert_eq!(step_label("launch_app", &json!({})), "Pilot: Launching app");
        assert_eq!(
            step_label("force_stop", &json!({"package": "com.example.app"})),
            "Pilot: Force-stopping com.example.app"
        );
        assert_eq!(
            step_label("uninstall_app", &json!({"package": "com.example.app"})),
            "Pilot: Uninstalling com.example.app"
        );
        assert_eq!(
            step_label("uninstall_app", &json!({})),
            "Pilot: Uninstalling app"
        );
        assert_eq!(
            step_label("list_packages", &json!({})),
            "Pilot: Listing packages"
        );
        assert_eq!(
            step_label("watch_logs", &json!({"package": "com.example.app"})),
            "Pilot: Reading logcat"
        );
        assert_eq!(
            step_label("ui_snapshot", &json!({})),
            "Pilot: Reading screen"
        );
        assert_eq!(
            step_label("screenshot", &json!({})),
            "Pilot: Taking screenshot"
        );
        assert_eq!(
            step_label("capture_burst", &json!({"fps": 4.0})),
            "Pilot: 4fps burst"
        );
        assert_eq!(
            step_label("capture_burst", &json!({"fps": 0.5})),
            "Pilot: 0.5fps burst"
        );
        assert_eq!(
            step_label("capture_burst", &json!({})),
            "Pilot: Capturing burst"
        );
        assert_eq!(
            step_label("tap", &json!({"ref_id": "e1"})),
            "Pilot: Tapping"
        );
        assert_eq!(step_label("swipe", &json!({})), "Pilot: Swiping");
        assert_eq!(step_label("draw_path", &json!({})), "Pilot: Drawing");
        assert_eq!(
            step_label(
                "run_actions",
                &json!({"actions": [{"wait": 1}, {"wait": 2}]})
            ),
            "Pilot: Running 2 actions"
        );
        assert_eq!(step_label("type_text", &json!({})), "Pilot: Typing text");
        assert_eq!(
            step_label("show_text", &json!({"text":"private"})),
            "Pilot: On-screen text"
        );
        assert_eq!(
            step_label("press_key", &json!({"key": "BACK"})),
            "Pilot: Pressing BACK"
        );
        assert_eq!(
            step_label("get_current_activity", &json!({})),
            "Pilot: Checking current app"
        );
        assert_eq!(
            step_label("wait_for_ui", &json!({})),
            "Pilot: Waiting for UI"
        );
        assert_eq!(
            step_label("return_to_mesa", &json!({})),
            "Pilot: Returning to Mesa"
        );
        assert_eq!(
            step_label("ci_trigger_or_watch", &json!({})),
            "Pilot: Watching CI"
        );
        assert_eq!(
            step_label("ci_create_release", &json!({})),
            "Pilot: Creating release"
        );
        assert_eq!(
            step_label("ci_download_and_install_apk", &json!({})),
            "Pilot: Downloading APK"
        );
        assert_eq!(step_label("mystery", &json!({})), "Pilot: Running mystery");
    }

    #[test]
    fn fps_formatting_trims_trailing_zeros() {
        assert_eq!(format_fps(4.0), "4");
        assert_eq!(format_fps(2.5), "2.5");
        assert_eq!(format_fps(0.5), "0.5");
        assert_eq!(format_fps(1.25), "1.25");
    }

    #[test]
    fn leaves_mesa_tracks_only_foreign_targets() {
        let app_id = "com.thamir.mesa";
        // Launching Mesa itself never counts.
        assert!(!leaves_mesa(
            "launch_app",
            &json!({"package": "com.thamir.mesa"}),
            app_id
        ));
        assert!(!leaves_mesa(
            "launch_app",
            &json!({"package": "com.thamir.mesa.dev"}),
            "com.thamir.mesa.dev"
        ));
        assert!(leaves_mesa(
            "launch_app",
            &json!({"package": "com.example.app"}),
            app_id
        ));
        assert!(!leaves_mesa("launch_app", &json!({}), app_id));
        // Installing Mesa itself does not count; anything else does.
        assert!(!leaves_mesa(
            "install_apk",
            &json!({"path": "/workspace/a.apk", "package": "com.thamir.mesa"}),
            app_id
        ));
        assert!(leaves_mesa(
            "install_apk",
            &json!({"path": "/workspace/a.apk", "package": "com.example.app"}),
            app_id
        ));
        assert!(leaves_mesa(
            "install_apk",
            &json!({"path": "/workspace/a.apk"}),
            app_id
        ));
        // Gestures act on the foreground app, whatever it is.
        assert!(leaves_mesa("tap", &json!({"ref_id": "e1"}), app_id));
        assert!(leaves_mesa("swipe", &json!({}), app_id));
        assert!(leaves_mesa("long_press", &json!({"x": 1, "y": 2}), app_id));
        assert!(leaves_mesa("press_key", &json!({"key": "HOME"}), app_id));
        assert!(leaves_mesa(
            "draw_path",
            &json!({"points": [[1, 2]]}),
            app_id
        ));
        assert!(leaves_mesa("run_actions", &json!({"actions": []}), app_id));
        assert!(!leaves_mesa("show_text", &json!({"text":"hi"}), app_id));
        assert!(!leaves_mesa(
            "run_actions",
            &json!({"actions": [{"show_text":"hi"}, {"wait":500}]}),
            app_id
        ));
        assert!(leaves_mesa(
            "run_actions",
            &json!({"actions": [{"show_text":"hi"}, {"tap":{"text":"Mic"}}]}),
            app_id
        ));
        // Typing goes to whatever app has focus, so it can leave Mesa too.
        assert!(leaves_mesa("type_text", &json!({"text": "hi"}), app_id));
        assert!(!leaves_mesa("wait_for_stable", &json!({}), app_id));
        // Read-only inspection never moves the user.
        for tool in [
            "screenshot",
            "capture_burst",
            "ui_snapshot",
            "watch_logs",
            "measure_smoothness",
            "list_packages",
            "get_current_activity",
            "wait_for_ui",
            "return_to_mesa",
            "force_stop",
            "uninstall_app",
        ] {
            assert!(
                !leaves_mesa(tool, &json!({"package": "com.example.app"}), app_id),
                "{tool} must not count as leaving"
            );
        }
    }
}
