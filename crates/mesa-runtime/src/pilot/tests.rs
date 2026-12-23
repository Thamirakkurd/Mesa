use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

use super::rish::{RishFuture, RishOutput, RishRunner, DEFAULT_APP_ID};
use super::PilotService;

struct SlowRunner;

impl RishRunner for SlowRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            cancel.cancelled().await;
            Err("stopped".to_owned())
        })
    }
}

#[tokio::test]
async fn stop_active_rotates_the_token_and_counts_calls() {
    let dir = tempdir().expect("tempdir");
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(SlowRunner),
    ));
    assert!(!service.is_active());
    let call = service.begin_call();
    assert!(service.is_active());
    assert!(!call.is_cancelled());
    assert!(service.stop_active());
    assert!(call.is_cancelled());
    drop(call);
    assert!(!service.is_active());
    assert!(!service.stop_active());

    // The rotated token is fresh, so the next call is not pre-cancelled.
    let next = service.begin_call();
    assert!(!next.is_cancelled());
    assert!(!next.token.is_cancelled());
}

/// Base64 of a tiny valid PNG, as device-side `base64` would print it
/// on stdout for a `screencap` capture command.
fn tiny_png_b64_stdout() -> Vec<u8> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use image::{codecs::png::PngEncoder, ExtendedColorType, ImageEncoder, RgbImage};
    let buffer = RgbImage::from_pixel(8, 8, image::Rgb([10, 20, 30]));
    let mut png: Vec<u8> = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(buffer.as_raw(), 8, 8, ExtendedColorType::Rgb8)
        .expect("png encodes");
    STANDARD.encode(&png).into_bytes()
}

struct OverlapRunner {
    in_flight: AtomicBool,
    overlapped: AtomicBool,
    png_b64: Vec<u8>,
}

impl RishRunner for OverlapRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            if self.in_flight.swap(true, Ordering::SeqCst) {
                self.overlapped.store(true, Ordering::SeqCst);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
            self.in_flight.store(false, Ordering::SeqCst);
            let stdout = if cmd.contains("screencap") {
                self.png_b64.clone()
            } else {
                b"ok".to_vec()
            };
            Ok(RishOutput {
                code: 0,
                stdout,
                stderr: String::new(),
            })
        })
    }
}

#[tokio::test]
async fn concurrent_rish_calls_never_overlap() {
    let dir = tempdir().expect("tempdir");
    let runner = Arc::new(OverlapRunner {
        in_flight: AtomicBool::new(false),
        overlapped: AtomicBool::new(false),
        png_b64: tiny_png_b64_stdout(),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    let first_call = service.begin_call();
    let second_call = service.begin_call();
    let third_call = service.begin_call();
    let first_service = Arc::clone(&service);
    let first = tokio::spawn(async move { first_service.run(&first_call, "first").await });
    let second_service = Arc::clone(&service);
    let second = tokio::spawn(async move { second_service.run(&second_call, "second").await });
    // A screenshot capture must serialize on the same `rish_lock`:
    // going through the raw runner would trip the overlap detector.
    let third_service = Arc::clone(&service);
    let third = tokio::spawn(async move {
        super::vision::capture_screenshot(&third_service, &third_call, None, None, None).await
    });
    let first_output = first.await.expect("first task").expect("first call");
    let second_output = second.await.expect("second task").expect("second call");
    let shot = third
        .await
        .expect("third task")
        .expect("screenshot capture");
    assert_eq!(first_output.stdout_text(), "ok");
    assert_eq!(second_output.stdout_text(), "ok");
    assert_eq!((shot.width, shot.height), (8, 8));
    assert!(
        !runner.overlapped.load(Ordering::SeqCst),
        "two rish calls ran at the same time"
    );
    assert!(!runner.in_flight.load(Ordering::SeqCst));
}

#[tokio::test]
async fn stdin_defaults_to_unsupported_for_plain_runners() {
    let dir = tempdir().expect("tempdir");
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(SlowRunner),
    ));
    let call = service.begin_call();
    let err = service
        .run_stdin(&call, "cat", b"bytes".to_vec(), Duration::from_secs(5))
        .await
        .expect_err("plain runners cannot pipe stdin");
    assert_eq!(err, "stdin unsupported");
}

#[test]
fn annotate_and_error_text_fill_host_state_once_set() {
    use super::framing::{PilotError, PilotPhase};
    let dir = tempdir().expect("tempdir");
    let service = PilotService::with_runner(dir.path(), DEFAULT_APP_ID, Arc::new(SlowRunner));
    assert_eq!(service.host_state(), (None, None));
    let err = PilotError {
        phase: PilotPhase::CommandTimeout,
        elapsed_ms: 42,
        fgs_active: None,
        ui_foreground: None,
        stderr_tail: "slow".to_owned(),
        detail: "command timed out".to_owned(),
    };
    let rendered = service.annotate(err.clone());
    assert!(
        rendered.contains("(fgs=unknown, mesa=unknown)"),
        "{rendered}"
    );

    service.set_host_state(true, false);
    assert_eq!(service.host_state(), (Some(true), Some(false)));
    let rendered = service.annotate(err);
    assert!(rendered.contains("(fgs=on, mesa=background)"), "{rendered}");
    let mapped = service.map_runner_error(
        "mesa-pilot command_timeout after 42ms (fgs=unknown, mesa=unknown): \
         command timed out\nstderr: slow"
            .to_owned(),
    );
    assert!(mapped.contains("(fgs=on, mesa=background)"), "{mapped}");

    // Option values round-trip too, and known structured values win.
    service.set_host_state(Some(false), Some(true));
    assert_eq!(service.host_state(), (Some(false), Some(true)));
    let known = PilotError {
        fgs_active: Some(true),
        ui_foreground: Some(false),
        ..PilotError {
            phase: PilotPhase::Spawn,
            elapsed_ms: 1,
            fgs_active: None,
            ui_foreground: None,
            stderr_tail: String::new(),
            detail: "spawn failed".to_owned(),
        }
    };
    assert!(service
        .annotate(known)
        .contains("(fgs=on, mesa=background)"));
}

#[test]
fn app_id_updates_and_snapshot_cache_round_trips() {
    let dir = tempdir().expect("tempdir");
    let service = PilotService::with_runner(dir.path(), DEFAULT_APP_ID, Arc::new(SlowRunner));
    assert_eq!(service.app_id(), DEFAULT_APP_ID);
    assert!(service.cached_snapshot().is_none());
    service.cache_snapshot(Vec::new());
    assert_eq!(service.cached_snapshot(), Some(Vec::new()));
    service.set_app_id("com.thamir.mesa.dev");
    assert_eq!(service.app_id(), "com.thamir.mesa.dev");
    let script = std::fs::read_to_string(super::rish::rish_path(dir.path())).expect("rish script");
    assert!(script.contains("RISH_APPLICATION_ID=com.thamir.mesa.dev"));
    service.set_app_id("bad id;rm");
    assert_eq!(service.app_id(), "com.thamir.mesa.dev");
    assert_eq!(
        service.screenshot_dir(),
        dir.path().join("pilot/screenshots")
    );
}

#[test]
fn github_token_and_default_repo_round_trip_and_clear() {
    let dir = tempdir().expect("tempdir");
    let service = PilotService::with_runner(dir.path(), DEFAULT_APP_ID, Arc::new(SlowRunner));
    assert!(!service.has_github_token());
    assert_eq!(service.default_repo(), "");
    service.set_github_token("  ghp_secret  ");
    assert!(service.has_github_token());
    assert_eq!(service.github_token(), "ghp_secret");
    service.set_default_repo("https://github.com/o/r.git");
    assert_eq!(service.default_repo(), "https://github.com/o/r.git");
    service.set_github_token("");
    assert!(!service.has_github_token());
    service.set_default_repo("");
    assert_eq!(service.default_repo(), "");
}

#[tokio::test]
async fn refresh_status_is_bounded_by_the_runner() {
    let dir = tempdir().expect("tempdir");
    struct Connected;
    impl RishRunner for Connected {
        fn run_shell<'a>(
            &'a self,
            _cmd: &'a str,
            _cancel: &'a CancellationToken,
        ) -> RishFuture<'a> {
            Box::pin(async {
                Ok(RishOutput {
                    code: 0,
                    stdout: b"uid=2000(shell)".to_vec(),
                    stderr: String::new(),
                })
            })
        }
    }
    // No DEX exists, so the probe reports MissingDex without running `id`.
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(Connected),
    ));
    let status = service.refresh_status().await;
    assert_eq!(status.state, mesa_proto::ShizukuState::MissingDex);
    assert!(!service.is_active());
}

#[derive(Default)]
struct RecordingRunner {
    calls: Mutex<Vec<String>>,
}

impl RishRunner for RecordingRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.calls.lock().expect("calls").push(cmd.to_owned());
            Ok(RishOutput {
                code: 0,
                stdout: b"ok".to_vec(),
                stderr: String::new(),
            })
        })
    }
}

fn connected_status() -> mesa_proto::ShizukuStatus {
    mesa_proto::ShizukuStatus {
        state: mesa_proto::ShizukuState::Connected,
        uid: 2000,
        message: String::new(),
        rish_path: String::new(),
        dex_path: String::new(),
    }
}

#[tokio::test]
async fn capture_wraps_in_hide_then_show_through_the_host_sink() {
    let dir = tempdir().expect("tempdir");
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(RecordingRunner::default()),
    ));
    let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    service.set_host_request_sink(Some(Arc::new(move |kind, payload| {
        captured
            .lock()
            .expect("requests")
            .push((kind.to_owned(), payload.to_owned()));
    })));
    let updates: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_updates = Arc::clone(&updates);
    service.set_status_sink(Some(Arc::new(move |update| {
        captured_updates
            .lock()
            .expect("updates")
            .push(update.encode());
    })));
    service.emit_status(super::PilotStatusUpdate::active("Pilot: Tapping"));
    service.begin_capture().await;
    service.end_capture();
    assert_eq!(
        updates.lock().expect("updates").clone(),
        vec!["1\t-1\t-1\tPilot: Tapping".to_owned()]
    );
    assert_eq!(
        requests.lock().expect("requests").clone(),
        vec![
            ("pilot_overlay_hide".to_owned(), String::new()),
            ("pilot_overlay_show".to_owned(), String::new()),
        ]
    );
    // Detaching the sinks drops further traffic silently.
    service.set_status_sink(None);
    service.set_host_request_sink(None);
    service.emit_status(super::PilotStatusUpdate::cleared());
    service.end_capture();
    assert_eq!(requests.lock().expect("requests").len(), 2);
}

/// What the end of a turn does when a tool had left Mesa.
async fn auto_return(service: &Arc<PilotService>) -> bool {
    let left = service.take_left_mesa_for(None);
    if left {
        let _ = service.return_to_mesa(Duration::from_secs(5)).await;
    }
    left
}

#[tokio::test]
async fn auto_return_runs_the_command_exactly_once_per_left_record() {
    let dir = tempdir().expect("tempdir");
    let runner = Arc::new(RecordingRunner::default());
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    service.set_status(connected_status());
    let expected = super::apps::return_to_mesa_command(DEFAULT_APP_ID);

    // Nothing left Mesa: no command, nothing consumed.
    assert!(!auto_return(&service).await);
    assert!(runner.calls.lock().expect("calls").is_empty());

    service.mark_left_mesa_for(None);
    assert!(service.pilot_left_mesa());
    assert!(auto_return(&service).await);
    assert!(!service.pilot_left_mesa());
    // A second finalize (complete + cancelled races) must not re-run it.
    assert!(!auto_return(&service).await);
    let calls = runner.calls.lock().expect("calls").clone();
    assert_eq!(calls, vec![expected]);

    // An explicit return (or Stop) clears the record beforehand.
    service.mark_left_mesa_for(None);
    service.clear_left_mesa_for(None);
    assert!(!auto_return(&service).await);
    assert_eq!(runner.calls.lock().expect("calls").len(), 1);
}

#[tokio::test]
async fn tagged_left_records_are_consumed_only_by_their_own_turn() {
    let dir = tempdir().expect("tempdir");
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(RecordingRunner::default()),
    ));
    service.mark_left_mesa_for(Some("gen-a"));
    service.mark_left_mesa_for(Some("gen-a"));
    service.mark_left_mesa_for(Some("gen-b"));
    assert!(service.pilot_left_mesa_for(Some("gen-a")));
    assert!(service.pilot_left_mesa_for(Some("gen-b")));
    assert!(!service.pilot_left_mesa_for(None));
    // gen-b finishing first must not consume gen-a's return.
    assert!(service.take_left_mesa_for(Some("gen-b")));
    assert!(service.pilot_left_mesa_for(Some("gen-a")));
    assert!(!service.take_left_mesa_for(Some("gen-b")));
    service.clear_left_mesa_for(Some("gen-a"));
    assert!(!service.pilot_left_mesa());
}

#[tokio::test]
async fn auto_return_without_a_connection_consumes_without_running() {
    let dir = tempdir().expect("tempdir");
    let runner = Arc::new(RecordingRunner::default());
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    // Fresh tempdir: the probe state is MissingDex, i.e. not connected.
    assert!(!service.status().state.connected());
    service.mark_left_mesa_for(None);
    assert!(auto_return(&service).await);
    assert!(!service.pilot_left_mesa());
    assert!(runner.calls.lock().expect("calls").is_empty());
}

/// The panel once folded up under the user's finger, on its way to "Pause".
#[tokio::test]
async fn the_open_panel_stays_while_the_user_is_at_it() {
    let dir = tempdir().expect("tempdir");
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(RecordingRunner::default()),
    ));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let app = (service.clone(), asked.clone());
    service.set_host_request_sink(Some(Arc::new(move |kind: &str, place: &str| {
        app.1.lock().expect("asked").push(format!("{kind} {place}"));
        app.0.dock_moved("870\t1972\t1049\t2151");
    })));
    service.dock_moved("0\t1200\t1080\t2340");
    service.dock_opened(true);
    let touch = service.uncover(540, 1690);
    tokio::pin!(touch);
    let soon = Duration::from_millis(80);
    assert!(tokio::time::timeout(soon, &mut touch).await.is_err());
    assert!(asked.lock().expect("asked").is_empty(), "it is in use");
    service.dock_opened(false);
    let done = tokio::time::timeout(Duration::from_secs(2), &mut touch).await;
    assert!(done.is_ok());
    assert_eq!(
        *asked.lock().expect("asked"),
        ["assistant_dock_aside 540\t1690"]
    );
    // Nothing lies over this point any more.
    service.uncover(540, 1690).await;
    assert_eq!(asked.lock().expect("asked").len(), 1);
    service.set_host_request_sink(None);
}

struct SleepyRunner {
    entered: AtomicBool,
}

impl RishRunner for SleepyRunner {
    fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            if cmd.contains("sleep") {
                self.entered.store(true, Ordering::SeqCst);
                cancel.cancelled().await;
                return Err("stopped".to_owned());
            }
            Ok(RishOutput {
                code: 0,
                stdout: b"returned\n".to_vec(),
                stderr: String::new(),
            })
        })
    }
}

#[tokio::test]
async fn return_to_mesa_cancels_a_stuck_holder_and_still_runs() {
    let dir = tempdir().expect("tempdir");
    let runner = Arc::new(SleepyRunner {
        entered: AtomicBool::new(false),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    service.set_status(connected_status());
    let holder_call = service.begin_call();
    let holder_service = Arc::clone(&service);
    let holder = tokio::spawn(async move { holder_service.run(&holder_call, "sleep 30").await });
    for _ in 0..200 {
        if runner.entered.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(runner.entered.load(Ordering::SeqCst), "holder never ran");
    let started = Instant::now();
    let text = service
        .return_to_mesa(Duration::from_secs(10))
        .await
        .expect("priority return succeeds");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "priority return took {:?}",
        started.elapsed()
    );
    assert_eq!(text, "returned");
    let holder_err = holder
        .await
        .expect("holder task")
        .expect_err("stuck holder cancelled");
    assert_eq!(holder_err, "stopped");
}

#[test]
fn return_budgets_scale_to_the_caller_timeout() {
    let five = super::return_budgets(Duration::from_secs(5));
    assert_eq!(five.lock_wait, Duration::from_millis(625));
    assert_eq!(five.lock_wait_after_stop, Duration::from_millis(1250));
    assert_eq!(five.fallback_reserve, Duration::from_millis(1250));
    let twenty = super::return_budgets(Duration::from_secs(20));
    assert_eq!(twenty.lock_wait, Duration::from_millis(1500));
    assert_eq!(twenty.lock_wait_after_stop, Duration::from_secs(3));
    assert_eq!(twenty.fallback_reserve, Duration::from_secs(4));
    // Even with both lock waits exhausted, every budget leaves the
    // primary attempt (and the reserved fallback) a real share.
    for secs in [1_u64, 2, 5, 10, 20] {
        let budgets = super::return_budgets(Duration::from_secs(secs));
        let spent = budgets.lock_wait + budgets.lock_wait_after_stop + budgets.fallback_reserve;
        assert!(
            spent < Duration::from_secs(secs),
            "{secs}s budget spent {spent:?} before the primary attempt"
        );
    }
}

struct WarmFailRunner {
    warm_calls: AtomicU32,
}

impl RishRunner for WarmFailRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            Ok(RishOutput {
                code: 0,
                stdout: b"ok\n".to_vec(),
                stderr: String::new(),
            })
        })
    }

    fn warm_up<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move {
            self.warm_calls.fetch_add(1, Ordering::SeqCst);
            Err("mesa-pilot binder_handshake after 8000ms \
                 (fgs=unknown, mesa=unknown): handshake stalled"
                .to_owned())
        })
    }
}

#[tokio::test]
async fn failed_warm_up_backs_off_for_tool_calls_but_explicit_warm_retries() {
    let dir = tempdir().expect("tempdir");
    let runner = Arc::new(WarmFailRunner {
        warm_calls: AtomicU32::new(0),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    let call = service.begin_call();
    service.run(&call, "echo a").await.expect("first run");
    service
        .run(&call, "echo b")
        .await
        .expect("second run backs off");
    assert_eq!(runner.warm_calls.load(Ordering::SeqCst), 1);
    assert!(service.warm_up().await.is_err(), "explicit warm retries");
    assert_eq!(runner.warm_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn capture_guard_shows_the_overlay_again_when_dropped() {
    let dir = tempdir().expect("tempdir");
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        Arc::new(RecordingRunner::default()),
    ));
    let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&requests);
    service.set_host_request_sink(Some(Arc::new(move |kind, payload| {
        captured
            .lock()
            .expect("requests")
            .push((kind.to_owned(), payload.to_owned()));
    })));
    let dropped = tokio::time::timeout(Duration::from_millis(500), async move {
        service.begin_capture().await;
        let _guard = service.capture_guard();
        tokio::time::sleep(Duration::from_secs(30)).await;
    })
    .await;
    assert!(dropped.is_err(), "outer deadline drops the capture future");
    assert_eq!(
        requests.lock().expect("requests").clone(),
        vec![
            ("pilot_overlay_hide".to_owned(), String::new()),
            ("pilot_overlay_show".to_owned(), String::new()),
        ]
    );
}

struct WarmOkRunner {
    warm_calls: AtomicU32,
    resets: AtomicU32,
}

impl RishRunner for WarmOkRunner {
    fn run_shell<'a>(&'a self, _cmd: &'a str, _cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            Ok(RishOutput {
                code: 0,
                stdout: b"returned\n".to_vec(),
                stderr: String::new(),
            })
        })
    }

    fn warm_up<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move {
            self.warm_calls.fetch_add(1, Ordering::SeqCst);
            Ok(2000)
        })
    }

    fn reset(&self) {
        self.resets.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn set_app_id_change_clears_warm_state() {
    let dir = tempdir().expect("tempdir");
    let runner = Arc::new(WarmOkRunner {
        warm_calls: AtomicU32::new(0),
        resets: AtomicU32::new(0),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    assert_eq!(service.warm_up().await.expect("warm-up"), 2000);
    assert!(service.warmed.load(Ordering::SeqCst));
    assert_eq!(service.warmed_uid.load(Ordering::SeqCst), 2000);

    // Re-reporting the same id keeps the proved warm-up and the live
    // bridge status untouched (the host re-sends it after `nativeStart`).
    service.set_app_id(DEFAULT_APP_ID);
    assert!(service.warmed.load(Ordering::SeqCst));
    assert!(service.status().state.connected());
    assert_eq!(runner.resets.load(Ordering::SeqCst), 0);

    // A changed id clears the warm-up and the probed status, and
    // recycles the runner shell that was spawned under the old script.
    service.set_app_id("com.thamir.mesa.dev");
    assert!(!service.warmed.load(Ordering::SeqCst));
    assert!(!service.status().state.connected());
    assert_eq!(service.warmed_uid.load(Ordering::SeqCst), 0);
    assert_eq!(runner.resets.load(Ordering::SeqCst), 1);

    // The next warm-up proves the new id from scratch.
    assert_eq!(service.warm_up().await.expect("re-warm"), 2000);
    assert!(service.warmed.load(Ordering::SeqCst));
    assert_eq!(runner.warm_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn warm_up_marks_status_connected() {
    let dir = tempdir().expect("tempdir");
    let runner = Arc::new(WarmOkRunner {
        warm_calls: AtomicU32::new(0),
        resets: AtomicU32::new(0),
    });
    let service = Arc::new(PilotService::with_runner(
        dir.path(),
        DEFAULT_APP_ID,
        runner.clone(),
    ));
    assert!(!service.status().state.connected());
    assert_eq!(service.warm_up().await.expect("warm-up"), 2000);
    let status = service.status();
    assert_eq!(status.state, mesa_proto::ShizukuState::Connected);
    assert!(status.state.connected());
    assert_eq!(status.uid, 2000);
    // With the cached status connected, the auto-return path runs its
    // command instead of skipping itself on a stale `Unknown`.
    service.mark_left_mesa_for(None);
    assert!(auto_return(&service).await);
    assert!(!service.pilot_left_mesa());
}
