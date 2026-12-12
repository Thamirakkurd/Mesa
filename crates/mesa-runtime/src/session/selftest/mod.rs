//! One-tap Full Device Self-Test (Checkpoint 5): zero LLM tokens, streamed
//! live step frames, and a copyable Markdown report.
//!
//! The actor owns only the single-flight flag, the step rows behind the
//! Diagnostics timeline and the device-info lines. Every probe runs in one
//! detached task that reports `Running` then a final verdict per step over
//! [`AuxEvent::DeviceSelfTestStep`]; the actor formats the report when the
//! task signals completion (a drop guard guarantees that signal even if
//! the task is lost mid-step). Host-side probes (AndroidKeyStore sentinel,
//! Choreographer frame counts) ride the `selftest_*` host requests answered
//! by thin Kotlin shims through `nativeDeviceSelfTestResult`; detail
//! strings carry verdicts, counts and failure classes only — never a key
//! or token value.

use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::Sender as StdSender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use mesa_core::now_ms;
use mesa_proto::{
    ChatDeltaBatch, DaemonBody, DeviceSelfTestReport, DeviceSelfTestStatus, DeviceSelfTestStep,
    FramePacingPhase,
};
use tar::Archive;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{frame_stats, AuxEvent, Session};
use crate::backup::{self, BackupPrefs};
use crate::chat::ChatFlood;
use crate::config::DAEMON_SHA;
use crate::files::tree;
use crate::pilot::{apps, burst, ui_tree, vision, PilotService};
use crate::procmon::{daemon_pid, host_page_size, summarize, ProcScanner};
use crate::shared::Shared;
use crate::shell::{build_exec_plan, ExecPlan, LaunchOptions, ShellLauncher};
use crate::writer::WriterCmd;

mod archive;
mod files;
mod guest;
mod perf;
mod pilot;

#[cfg(test)]
mod tests;

use archive::*;
use files::*;
use guest::*;
use perf::*;
use pilot::*;

/// Keystore sentinel probe bound (Kotlin answers in well under a second
/// on device; the timeout only fires on host builds with no Android shim).
const KEYSTORE_TIMEOUT: Duration = Duration::from_secs(10);
/// Choreographer snapshot bound after the 5 s frame flood.
const FRAMES_TIMEOUT: Duration = Duration::from_secs(5);
/// Frame-flood duration and rate (the Spike 1 stress path, daemon side).
const FLOOD_DURATION: Duration = Duration::from_secs(5);
const FLOOD_TOKENS_PER_SEC: u32 = 1000;
const FLOOD_MAX_TOKENS: u32 = 5000;
/// Scratch file the Files probe creates, edits and removes again.
const SCRATCH_REL: &str = ".mesa-selftest-scratch.txt";
/// Protected package whose uninstall must be refused during the pilot step.
const PROTECTED_PACKAGE: &str = "com.thamir.mesa";

/// Actor-side Full Device Self-Test state: single-flight flag, live step
/// rows (upserted by step name) and the device-info header lines.
#[derive(Debug, Default)]
pub(super) struct DeviceSelfTestState {
    running: bool,
    steps: Vec<DeviceSelfTestStep>,
    device_info: Vec<String>,
}

impl DeviceSelfTestState {
    /// Clear transient run state at shutdown; retained rows are useless
    /// once the actor stops, so everything resets.
    pub(super) fn reset(&mut self) {
        self.running = false;
        self.steps.clear();
        self.device_info.clear();
    }

    /// Claim the single run slot; `false` (reject) while a run is live.
    fn begin(&mut self, device_info: Vec<String>) -> bool {
        if self.running {
            return false;
        }
        self.running = true;
        self.steps.clear();
        self.device_info = device_info;
        true
    }

    /// Whether a run currently holds the slot (asserted by state-machine tests).
    #[cfg(test)]
    fn is_running(&self) -> bool {
        self.running
    }

    /// Upsert one step row: the `Running` frame and its final verdict
    /// share a row, keeping first-report order for the timeline.
    fn record(&mut self, step: DeviceSelfTestStep) {
        match self.steps.iter_mut().find(|row| row.step == step.step) {
            Some(existing) => *existing = step,
            None => self.steps.push(step),
        }
    }

    /// Release the slot and hand back `(device_info, steps)` for the
    /// report. Steps still marked `Running` (the task died mid-step)
    /// become failures so the report never claims a verdict it lacks.
    /// `None` when no run was live (a duplicate completion signal).
    fn finish(&mut self) -> Option<(Vec<String>, Vec<DeviceSelfTestStep>)> {
        if !self.running {
            return None;
        }
        self.running = false;
        for step in &mut self.steps {
            if step.status == DeviceSelfTestStatus::Running {
                step.status = DeviceSelfTestStatus::Fail;
                step.detail = "step did not finish (runner stopped)".to_owned();
            }
        }
        Some((
            std::mem::take(&mut self.device_info),
            std::mem::take(&mut self.steps),
        ))
    }
}

/// One probe's verdict before timing is attached by [`run_step`].
enum StepOutcome {
    Pass(String),
    Fail(String),
    Skip(String),
}

impl StepOutcome {
    fn parts(self) -> (DeviceSelfTestStatus, String) {
        match self {
            Self::Pass(detail) => (DeviceSelfTestStatus::Pass, detail),
            Self::Fail(detail) => (DeviceSelfTestStatus::Fail, detail),
            Self::Skip(detail) => (DeviceSelfTestStatus::Skip, detail),
        }
    }
}

/// Milliseconds since `started`, saturated for the wire field.
fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Live-step channel from the probe task to the actor. Dropping it without
/// an explicit [`StepReporter::complete`] (task lost or panicked) still
/// reports a failure step plus completion, so the run slot and the host
/// keep-alive are always released.
struct StepReporter {
    tx: UnboundedSender<AuxEvent>,
    completed: bool,
}

impl StepReporter {
    fn new(tx: UnboundedSender<AuxEvent>) -> Self {
        Self {
            tx,
            completed: false,
        }
    }

    fn step(&self, name: &str, status: DeviceSelfTestStatus, ms: u64, detail: String) {
        let _ = self
            .tx
            .send(AuxEvent::DeviceSelfTestStep(DeviceSelfTestStep {
                step: name.to_owned(),
                status,
                ms,
                detail,
            }));
    }

    fn complete(&mut self) {
        self.completed = true;
        let _ = self.tx.send(AuxEvent::DeviceSelfTestComplete);
    }
}

impl Drop for StepReporter {
    fn drop(&mut self) {
        if !self.completed {
            self.step(
                "runner",
                DeviceSelfTestStatus::Fail,
                0,
                "self-test task ended before reporting".to_owned(),
            );
            let _ = self.tx.send(AuxEvent::DeviceSelfTestComplete);
        }
    }
}

/// Everything the detached probe task needs (clones only; the actor keeps
/// sole ownership of the step rows and the report).
struct SelfTestContext {
    shared: Arc<Shared>,
    pilot: Arc<PilotService>,
    launcher: Option<ShellLauncher>,
    writer_tx: StdSender<WriterCmd>,
    project_id: String,
    project_root: PathBuf,
    fgs_active: bool,
    reporter: StepReporter,
}

impl Session {
    /// Start the one-flight run (a second start while one is live is
    /// rejected with a notice), hold the host keep-alive for its whole
    /// duration, and spawn the probe task off the actor thread.
    pub(super) async fn start_device_self_test(&mut self) {
        let info = self.device_info_lines();
        if !self.device_selftest.begin(info) {
            self.emit_notice(
                "selftest",
                false,
                "Full Device Self-Test is already running",
            )
            .await;
            return;
        }
        self.keepalive_begin();
        let resolved = self.project_root("").await;
        let (project_id, _root_path, host_root) = resolved.unwrap_or_else(|| {
            (
                "selftest".to_owned(),
                String::new(),
                self.shared.workspace_root(),
            )
        });
        let ctx = SelfTestContext {
            shared: Arc::clone(&self.shared),
            pilot: self.shared.pilot(),
            launcher: self.shared.launcher(),
            writer_tx: self.writer_tx.clone(),
            project_id,
            project_root: host_root,
            fgs_active: self.shared.host_status().fgs_active,
            reporter: StepReporter::new(self.aux_tx.clone()),
        };
        tokio::spawn(async move {
            run_self_test(ctx).await;
        });
    }

    /// Non-secret device header for the Markdown report and the run.
    fn device_info_lines(&self) -> Vec<String> {
        let host = self.shared.host_status();
        let health = self.build_health();
        let launcher = match self.shared.launcher() {
            Some(ShellLauncher::Proot { .. }) => "proot (Ubuntu guest)",
            Some(ShellLauncher::Direct { .. }) => "direct (host tests)",
            None => "none (guest not ready)",
        };
        vec![
            format!("app: {}", self.shared.app_id()),
            format!(
                "flavor: {}",
                if self.shared.is_dev_flavor() {
                    "dev"
                } else {
                    "release"
                }
            ),
            format!("daemon_sha: {DAEMON_SHA}"),
            format!("host_page_size: {}", health.host_page_size),
            format!("fgs_active: {}", host.fgs_active),
            format!("ui_foreground: {}", host.ui_foreground),
            format!("battery_exempt: {}", host.battery_exempt),
            format!("shizuku: {}", self.shared.pilot().status().badge()),
            format!("launcher: {launcher}"),
        ]
    }

    /// Apply one live step: record the row and forward it to the UI.
    pub(super) async fn on_device_selftest_step(&mut self, step: DeviceSelfTestStep) {
        self.device_selftest.record(step.clone());
        self.emit(DaemonBody::DeviceSelfTestStep(step)).await;
    }

    /// Finish the run: format the Markdown report from the recorded rows,
    /// publish it, and release the slot plus the host keep-alive.
    pub(super) async fn on_device_selftest_complete(&mut self) {
        let Some((info, steps)) = self.device_selftest.finish() else {
            return;
        };
        let markdown = format_report(&info, &steps);
        self.emit(DaemonBody::DeviceSelfTestReport(DeviceSelfTestReport {
            markdown,
        }))
        .await;
        self.keepalive_end();
    }
}

/// Render the copyable Markdown report from the device header and the
/// final step rows (non-secret: timings, verdicts and measured counts).
pub(super) fn format_report(device_info: &[String], steps: &[DeviceSelfTestStep]) -> String {
    let mut out = String::from("# Mesa Full Device Self-Test\n\n");
    out.push_str(
        "Zero-token device probe (Keystore / PRoot / frames / pilot / files / backup). \
         No LLM calls were made.\n\n",
    );
    out.push_str("## Device\n\n");
    for line in device_info {
        out.push_str(&format!("- {line}\n"));
    }
    out.push_str("\n## Steps\n\n");
    let (mut pass, mut fail, mut skip) = (0u32, 0u32, 0u32);
    let mut total_ms = 0u64;
    for step in steps {
        match step.status {
            DeviceSelfTestStatus::Pass => pass += 1,
            DeviceSelfTestStatus::Fail => fail += 1,
            DeviceSelfTestStatus::Skip => skip += 1,
            DeviceSelfTestStatus::Running => {}
        }
        total_ms += step.ms;
        let detail = first_line(&step.detail);
        out.push_str(&format!(
            "- {} `{}` ({} ms) — {}\n",
            step.status.label(),
            step.step,
            step.ms,
            detail
        ));
    }
    out.push_str(&format!(
        "\n## Summary\n\npass {pass} · fail {fail} · skip {skip} · total {total_ms} ms\n"
    ));
    out
}

/// First line of `text`, capped at 480 chars on a char boundary (the
/// frame-pacing detail carries host + JS telemetry on one line).
fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() <= 480 {
        return line.to_owned();
    }
    let cut: String = line.chars().take(480).collect();
    format!("{cut}…")
}

/// Run one probe under its timeout: emit `Running`, then the verdict with
/// the measured duration. A timeout discards the future (children ride
/// `kill_on_drop`) and records the honest bound that was exceeded.
async fn run_step<F>(reporter: &StepReporter, name: &'static str, timeout: Duration, fut: F)
where
    F: Future<Output = StepOutcome>,
{
    reporter.step(name, DeviceSelfTestStatus::Running, 0, String::new());
    let started = Instant::now();
    let outcome = match tokio::time::timeout(timeout, fut).await {
        Ok(outcome) => outcome,
        Err(_) => StepOutcome::Fail(format!("timed out after {}s", timeout.as_secs())),
    };
    let (status, detail) = outcome.parts();
    reporter.step(name, status, elapsed_ms(started), detail);
}

/// The probe sequence: (a) Keystore, (b) PRoot, (c) frame pacing,
/// (d) background pilot, (e) files/preview, (f) backup dry run. Steps
/// keep running after a failure — the report records every verdict.
async fn run_self_test(mut ctx: SelfTestContext) {
    run_step(
        &ctx.reporter,
        "keystore",
        KEYSTORE_TIMEOUT,
        keystore_probe(&ctx),
    )
    .await;
    proot_steps(&ctx).await;
    run_step(
        &ctx.reporter,
        "frame_pacing",
        FLOOD_DURATION + FRAMES_TIMEOUT + Duration::from_secs(5),
        frame_pacing_probe(&ctx),
    )
    .await;
    pilot_steps(&ctx).await;
    files_steps(&ctx).await;
    run_step(
        &ctx.reporter,
        "backup_dry_run",
        Duration::from_secs(60),
        backup_probe(&ctx),
    )
    .await;
    ctx.reporter.complete();
}

/// Register a host-probe waiter, fire the host request, then await the
/// Kotlin shim's `nativeDeviceSelfTestResult` reply within the bound.
async fn wait_host_probe(
    ctx: &SelfTestContext,
    kind: &'static str,
    request: &str,
    timeout: Duration,
) -> Result<(bool, String), String> {
    let (tx, rx) = oneshot::channel();
    ctx.shared.register_selftest_waiter(kind, tx);
    ctx.shared
        .transport
        .host_request(request, "")
        .map_err(|err| err.to_string())?;
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(reply)) => Ok(reply),
        Ok(Err(_)) => Err("host probe channel closed".to_owned()),
        Err(_) => Err("host probe did not answer".to_owned()),
    }
}

/// (a) AndroidKeyStore sentinel: Kotlin encrypts, reads and deletes the
/// temporary `__mesa_selftest__` key and reports pass/fail only. No
/// Android host (host tests) → skip, never a fabricated pass.
async fn keystore_probe(ctx: &SelfTestContext) -> StepOutcome {
    match wait_host_probe(ctx, "keystore", "selftest_keystore", KEYSTORE_TIMEOUT).await {
        Ok((true, detail)) => StepOutcome::Pass(detail),
        Ok((false, detail)) => StepOutcome::Fail(format!("keystore probe failed: {detail}")),
        Err(reason) => StepOutcome::Skip(format!(
            "AndroidKeyStore probe unavailable ({reason}); needs the Android host shim"
        )),
    }
}

/// Guest script for the environment probe: page size, DNS resolution and
/// GIT_ASKPASS readiness as marker lines parsed in Rust (token-free).
const PROOT_ENV_SCRIPT: &str = concat!(
    "printf 'PAGESIZE=%s\\n' \"$(getconf PAGESIZE 2>/dev/null || echo none)\"\n",
    "if getent hosts github.com >/dev/null 2>&1; then echo DNS_OK getent;\n",
    "elif timeout 5 nslookup github.com >/dev/null 2>&1; then echo DNS_OK nslookup;\n",
    "elif grep -q 'github.com' /etc/hosts 2>/dev/null; then echo DNS_OK hosts;\n",
    "else echo DNS_FAIL; fi\n",
    "if [ -x /usr/local/bin/mesa-git-askpass ]; then echo ASKPass_OK helper;\n",
    "elif [ -n \"${GIT_ASKPASS:-}\" ] && [ -x \"$GIT_ASKPASS\" ]; then echo ASKPass_OK env;\n",
    "else echo ASKPass_FAIL; fi\n",
);
