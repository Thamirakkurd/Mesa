//! Zero-token "Test Background Pilot" self-test.
//!
//! Exercises the full background flow without spending any LLM tokens:
//! warm the persistent `rish` shell while Mesa is still foregrounded,
//! launch Android Settings so Mesa genuinely backgrounds, wait, capture a
//! real background screenshot over the already-connected shell, read the
//! resumed activity, and always return to Mesa through the priority
//! path. Every step is timed and recorded in a
//! [`PilotSelfTestReport`]; a failure keeps its real diagnostics (the
//! rendered [`PilotError`] phase and stderr tail) in the step detail and
//! never stops the remaining steps — `return_to_mesa` runs last, always.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesa_proto::{PilotSelfTestReport, PilotSelfTestStep};

use super::apps;
use super::framing::{PilotError, PilotPhase};
use super::vision;
use super::{PilotCall, PilotService, AUTO_RETURN_TIMEOUT};

/// Host command that foregrounds Android Settings (backgrounding Mesa).
pub const LAUNCH_SETTINGS_COMMAND: &str = "am start -a android.settings.SETTINGS";
/// Settle time after launching Settings before the background capture.
const BACKGROUND_DELAY: Duration = Duration::from_millis(1500);
/// Whole self-test budget, about twenty seconds end to end.
const TOTAL_BUDGET: Duration = Duration::from_secs(20);
/// Per-command bound for the launch and resumed-activity steps.
const STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// Milliseconds elapsed since `started`, saturated for the wire field.
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Build one step row from its outcome and start instant.
fn step(name: &'static str, ok: bool, started: Instant, detail: String) -> PilotSelfTestStep {
    PilotSelfTestStep {
        name: name.to_owned(),
        ok,
        ms: elapsed_ms(started),
        detail,
    }
}

/// Rendered budget-exceeded failure for a step that ran out of budget.
fn budget_error(name: &str, started: Instant) -> String {
    PilotError {
        phase: PilotPhase::CommandTimeout,
        elapsed_ms: elapsed_ms(started),
        fgs_active: None,
        ui_foreground: None,
        stderr_tail: String::new(),
        detail: format!(
            "self-test step `{name}` exceeded the {}s budget",
            TOTAL_BUDGET.as_secs()
        ),
    }
    .render()
}

/// Run one step future under the remaining whole-test budget, timed.
async fn timed<F>(name: &'static str, started: Instant, fut: F) -> PilotSelfTestStep
where
    F: Future<Output = Result<String, String>>,
{
    let at = Instant::now();
    let remaining = TOTAL_BUDGET.saturating_sub(started.elapsed());
    let outcome = if remaining.is_zero() {
        Err(budget_error(name, at))
    } else {
        match tokio::time::timeout(remaining, fut).await {
            Ok(result) => result,
            Err(_) => Err(budget_error(name, at)),
        }
    };
    match outcome {
        Ok(detail) => step(name, true, at, detail),
        Err(detail) => step(name, false, at, detail),
    }
}

/// Step 1: warm the persistent shell now and require `uid=2000`.
async fn warm_up_step(service: &Arc<PilotService>) -> Result<String, String> {
    match service.warm_up().await {
        Ok(2000) => Ok("uid=2000".to_owned()),
        Ok(uid) => Err(format!("expected uid=2000, got uid={uid}")),
        Err(err) => Err(err),
    }
}

/// Step 2: the foreground service (and its WakeLock hold) is active.
fn fgs_step(fgs_active: bool) -> PilotSelfTestStep {
    PilotSelfTestStep {
        name: "fgs".to_owned(),
        ok: fgs_active,
        ms: 0,
        detail: if fgs_active {
            "foreground service on".to_owned()
        } else {
            "foreground service off".to_owned()
        },
    }
}

/// Step 3: launch Settings so Mesa moves to the background.
async fn launch_settings_step(service: &PilotService, call: &PilotCall) -> Result<String, String> {
    let output = service
        .run_with_timeout(call, LAUNCH_SETTINGS_COMMAND, STEP_TIMEOUT)
        .await?;
    if output.ok() {
        let text = output.combined();
        let text = text.trim();
        Ok(if text.is_empty() {
            "exit 0".to_owned()
        } else {
            text.to_owned()
        })
    } else {
        Err(format!(
            "exit {}: {}",
            output.code,
            output.combined().trim()
        ))
    }
}

/// Step 5: capture a screenshot while Mesa is backgrounded, through the
/// same serialized capture path as the `screenshot` tool.
///
/// The [`CaptureGuard`](super::CaptureGuard) shows the pill again when
/// dropped, so a budget timeout discarding this future mid-capture
/// cannot strand the overlay hidden.
async fn bg_screenshot_step(service: &PilotService, call: &PilotCall) -> Result<String, String> {
    service.begin_capture().await;
    let guard = service.capture_guard();
    let shot = vision::capture_screenshot(service, call, None, None, None).await;
    drop(guard);
    let shot = shot?;
    let bytes = std::fs::metadata(&shot.staged_path)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if bytes == 0 {
        return Err("screencap produced an empty JPEG".to_owned());
    }
    Ok(format!(
        "{bytes} JPEG bytes ({}x{})",
        shot.width, shot.height
    ))
}

/// Step 6: read back which activity is resumed in the background.
async fn resumed_activity_step(service: &PilotService, call: &PilotCall) -> Result<String, String> {
    let output = service
        .run_with_timeout(call, apps::CURRENT_ACTIVITY_COMMAND, STEP_TIMEOUT)
        .await?;
    match apps::parse_resumed_activity(&output.stdout_text()) {
        Some(activity) => Ok(activity),
        None => Err(format!(
            "no resumed activity parsed (exit {}): {}",
            output.code,
            output.combined().trim()
        )),
    }
}

/// Step 7: bring Mesa back through the priority return path.
async fn return_step(service: &Arc<PilotService>) -> Result<String, String> {
    service.return_to_mesa(AUTO_RETURN_TIMEOUT).await
}

/// Run the whole background self-test and collect its timeline.
///
/// Steps keep running after a failure (each failure is recorded with its
/// real diagnostics); `return_to_mesa` always runs last so the test can
/// never strand the user in Settings. No LLM is touched.
pub async fn run(service: &Arc<PilotService>, fgs_active: bool) -> PilotSelfTestReport {
    let started = Instant::now();
    let call = service.begin_call();
    let mut steps = Vec::with_capacity(6);
    steps.push(timed("warm_up", started, warm_up_step(service)).await);
    steps.push(fgs_step(fgs_active));
    steps.push(
        timed(
            "launch_settings",
            started,
            launch_settings_step(service, &call),
        )
        .await,
    );
    tokio::time::sleep(BACKGROUND_DELAY).await;
    steps.push(timed("bg_screenshot", started, bg_screenshot_step(service, &call)).await);
    steps.push(
        timed(
            "resumed_activity",
            started,
            resumed_activity_step(service, &call),
        )
        .await,
    );
    // Not budget-wrapped: the return always gets its own bounded slot,
    // even when an earlier step burned the whole budget.
    let at = Instant::now();
    let returned = return_step(service).await;
    steps.push(match returned {
        Ok(detail) => step("return_to_mesa", true, at, detail),
        Err(detail) => step("return_to_mesa", false, at, detail),
    });
    PilotSelfTestReport {
        passed: steps.iter().all(|row| row.ok),
        fgs_active,
        steps,
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use tempfile::tempdir;
    use tokio_util::sync::CancellationToken;

    use super::run;
    use crate::pilot::apps::return_to_mesa_command;
    use crate::pilot::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
    use crate::pilot::PilotService;

    /// Base64 of a tiny valid PNG, as device-side `base64` would print it
    /// on stdout for the capture command.
    fn tiny_png_b64() -> Vec<u8> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, RgbImage};
        let buffer = RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]));
        let mut png: Vec<u8> = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(buffer.as_raw(), 8, 8, ExtendedColorType::Rgb8)
            .expect("png encodes");
        STANDARD.encode(&png).into_bytes()
    }

    struct SelfTestRunner {
        calls: Mutex<Vec<String>>,
        fail_screenshot: bool,
    }

    impl RishRunner for SelfTestRunner {
        fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(cmd.to_owned());
                if self.fail_screenshot && cmd.contains("screencap") {
                    return Err("mesa-pilot command_timeout after 42ms \
                         (fgs=on, mesa=background): screencap timed out\nstderr: boom"
                        .to_owned());
                }
                let stdout = if cmd.contains("screencap") {
                    tiny_png_b64()
                } else if cmd.contains("dumpsys activity activities") {
                    b"topResumedActivity=ActivityRecord{9f2c u0 \
                      com.android.settings/.Settings t42}\n"
                        .to_vec()
                } else {
                    b"ok\n".to_vec()
                };
                Ok(RishOutput {
                    code: 0,
                    stdout,
                    stderr: String::new(),
                })
            })
        }

        fn warm_up<'a>(
            &'a self,
            _cancel: &'a CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
            Box::pin(async move { Ok(2000) })
        }
    }

    fn connected_service(dir: &std::path::Path, runner: Arc<SelfTestRunner>) -> Arc<PilotService> {
        let service = Arc::new(PilotService::with_runner(dir, DEFAULT_APP_ID, runner));
        service.set_status(mesa_proto::ShizukuStatus {
            state: mesa_proto::ShizukuState::Connected,
            uid: 2000,
            message: "uid=2000".to_owned(),
            rish_path: String::new(),
            dex_path: String::new(),
        });
        service
    }

    #[tokio::test]
    async fn all_steps_pass_and_return_runs_last() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(SelfTestRunner {
            calls: Mutex::new(Vec::new()),
            fail_screenshot: false,
        });
        let service = connected_service(dir.path(), runner.clone());
        let report = run(&service, true).await;
        assert!(report.passed, "{report:?}");
        assert!(report.fgs_active);
        assert_eq!(report.steps.len(), 6);
        let names: Vec<&str> = report.steps.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "warm_up",
                "fgs",
                "launch_settings",
                "bg_screenshot",
                "resumed_activity",
                "return_to_mesa",
            ]
        );
        assert!(
            report.steps[1].detail.contains("on"),
            "{}",
            report.steps[1].detail
        );
        assert!(
            report.steps[3].detail.contains("JPEG bytes"),
            "{}",
            report.steps[3].detail
        );
        assert!(
            report.steps[4]
                .detail
                .contains("com.android.settings/.Settings"),
            "{}",
            report.steps[4].detail
        );
        let calls = runner.calls.lock().expect("calls").clone();
        assert!(
            calls
                .iter()
                .any(|cmd| cmd.contains("android.settings.SETTINGS")),
            "{calls:?}"
        );
        assert_eq!(
            calls.last().map(String::as_str),
            Some(return_to_mesa_command(DEFAULT_APP_ID).as_str())
        );
    }

    #[tokio::test]
    async fn failing_screenshot_still_returns_to_mesa() {
        let dir = tempdir().expect("tempdir");
        let runner = Arc::new(SelfTestRunner {
            calls: Mutex::new(Vec::new()),
            fail_screenshot: true,
        });
        let service = connected_service(dir.path(), runner.clone());
        let report = run(&service, true).await;
        assert!(!report.passed, "{report:?}");
        assert_eq!(report.steps.len(), 6);
        let shot = &report.steps[3];
        assert!(!shot.ok, "{shot:?}");
        assert!(shot.detail.contains("command_timeout"), "{}", shot.detail);
        assert!(shot.detail.contains("boom"), "{}", shot.detail);
        assert!(report.steps[5].ok, "{:?}", report.steps[5]);
        let calls = runner.calls.lock().expect("calls").clone();
        assert_eq!(
            calls.last().map(String::as_str),
            Some(return_to_mesa_command(DEFAULT_APP_ID).as_str())
        );
    }
}
