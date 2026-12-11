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

/// (b) PRoot probes: environment (page size / DNS / GIT_ASKPASS), the
/// killpg teardown, and the 20-process parallel burst under the PPK
/// `/proc` scanner. No launcher → one skip row for the whole group.
async fn proot_steps(ctx: &SelfTestContext) {
    let Some(launcher) = ctx.launcher.clone() else {
        run_step(
            &ctx.reporter,
            "proot_env",
            Duration::from_secs(1),
            std::future::ready(StepOutcome::Skip(
                "Ubuntu guest not ready (no PRoot launcher)".to_owned(),
            )),
        )
        .await;
        return;
    };
    let workspace = ctx.shared.workspace_root();
    run_step(
        &ctx.reporter,
        "proot_env",
        Duration::from_secs(20),
        proot_env_probe(&launcher, &workspace),
    )
    .await;
    run_step(
        &ctx.reporter,
        "proot_killpg",
        Duration::from_secs(15),
        proot_killpg_probe(&launcher, &workspace),
    )
    .await;
    run_step(
        &ctx.reporter,
        "proot_parallel",
        Duration::from_secs(30),
        proot_parallel_probe(&launcher, &workspace),
    )
    .await;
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

/// Parse the `PAGESIZE=` line out of the environment probe output.
fn parse_pagesize(output: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("PAGESIZE=")
            .and_then(|value| value.trim().parse().ok())
    })
}

/// Guest page size must equal the host kernel's and be 4 KiB or 16 KiB
/// (PRoot reports the host value; 16 KB ELF alignment is a CI gate).
fn page_size_verdict(guest: Option<u32>, host: u32) -> (bool, String) {
    let supported = matches!(host, 4096 | 16384);
    match (guest, supported) {
        (Some(value), true) if value == host => {
            (true, format!("PAGESIZE={value} (matches host {host})"))
        }
        (Some(value), true) => (false, format!("PAGESIZE={value} (host {host} mismatch)")),
        (Some(value), false) => (
            false,
            format!("PAGESIZE={value} (unsupported; expect 4096 or 16384)"),
        ),
        (None, _) => (false, format!("PAGESIZE=unknown (host {host})")),
    }
}

/// Whether the environment probe resolved `github.com` by any route.
fn dns_ok(output: &str) -> bool {
    output.contains("DNS_OK")
}

/// Whether a usable GIT_ASKPASS helper (or env pointer) exists. Only the
/// boolean crosses here — the helper reads tokens from the environment.
fn askpass_ready(output: &str) -> bool {
    output.contains("ASKPass_OK")
}

/// (b1) Guest page size must match the host kernel's (4 KiB or 16 KiB),
/// DNS must resolve, and GIT_ASKPASS must be ready; the detail names each
/// measured result.
async fn proot_env_probe(launcher: &ShellLauncher, workspace: &Path) -> StepOutcome {
    let outcome = guest_exec(
        launcher,
        workspace,
        PROOT_ENV_SCRIPT,
        Duration::from_secs(15),
    )
    .await;
    let output = match outcome {
        Ok((_, stdout, _)) => stdout,
        Err(reason) => return StepOutcome::Fail(format!("guest exec failed: {reason}")),
    };
    let (page_ok, page_text) = page_size_verdict(parse_pagesize(&output), host_page_size());
    let dns = dns_ok(&output);
    let askpass = askpass_ready(&output);
    let detail = format!(
        "{page_text}, DNS {}, GIT_ASKPASS {}",
        if dns { "ok" } else { "failed" },
        if askpass { "ready" } else { "missing" }
    );
    if page_ok && dns && askpass {
        StepOutcome::Pass(detail)
    } else {
        StepOutcome::Fail(detail)
    }
}

/// Build the shared guest exec plan (workspace bind, `/root` cwd).
fn guest_plan(launcher: &ShellLauncher, workspace: &Path) -> Result<ExecPlan, String> {
    build_exec_plan(
        launcher,
        &LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace: Some(workspace.to_path_buf()),
            guest_cwd: Some("/root".to_owned()),
            exec: None,
            extra_env: Vec::new(),
        },
    )
    .map_err(|err| err.to_string())
}

/// Run one guest script to completion under a bound, returning
/// `(exit_code, stdout, stderr)` (children die on drop).
async fn guest_exec(
    launcher: &ShellLauncher,
    workspace: &Path,
    script: &str,
    timeout: Duration,
) -> Result<(Option<i32>, String, String), String> {
    let plan = guest_plan(launcher, workspace)?;
    let mut cmd = plan.into_tokio_command(&["-c", script]);
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| format!("guest script timed out after {}s", timeout.as_secs()))?
        .map_err(|err| err.to_string())?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Spawn one long-lived guest script in its own process group (stdout
/// piped, stderr null) so the caller can `killpg` the whole tree.
async fn spawn_guest(
    launcher: &ShellLauncher,
    workspace: &Path,
    script: &str,
) -> Result<tokio::process::Child, String> {
    let plan = guest_plan(launcher, workspace)?;
    let mut cmd = plan.into_tokio_command(&["-c", script]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // SAFETY: `setpgid(0, 0)` in the forked child is async-signal-safe,
    // scalar-only and allocation-free (same pattern as `run_command`).
    unsafe {
        cmd.pre_exec(|| {
            libc::setpgid(0, 0);
            Ok(())
        });
    }
    cmd.spawn().map_err(|err| err.to_string())
}

/// Whether `pid` exists and is not a zombie (host `/proc` view).
fn pid_alive_non_zombie(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(rest) = stat.rsplit(')').next() else {
        return false;
    };
    let state = rest.split_whitespace().next().unwrap_or("");
    state != "Z" && !state.is_empty()
}

/// Kill one spawned guest child's whole process group and wait it out.
async fn kill_group(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        // SAFETY: scalar pid/direction arguments only; best effort.
        unsafe {
            libc::killpg(pid as i32, libc::SIGKILL);
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
}

/// (b2) Spawn a guest `sleep` group, `killpg` it, and verify the host
/// `/proc` shows zero survivors (no live pid, no zombie).
async fn proot_killpg_probe(launcher: &ShellLauncher, workspace: &Path) -> StepOutcome {
    let mut child = match spawn_guest(launcher, workspace, "sleep 60").await {
        Ok(child) => child,
        Err(reason) => return StepOutcome::Fail(format!("cannot spawn guest sleep: {reason}")),
    };
    let Some(pid) = child.id() else {
        return StepOutcome::Fail("guest sleep spawned without a pid".to_owned());
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    if child.try_wait().ok().flatten().is_some() {
        return StepOutcome::Fail("guest sleep exited before killpg".to_owned());
    }
    kill_group(&mut child).await;
    let mut survivors = 1u32;
    for _ in 0..20 {
        if !pid_alive_non_zombie(pid as i32) {
            survivors = 0;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if survivors == 0 {
        StepOutcome::Pass("killpg(SIGKILL) left 0 survivors / 0 zombies".to_owned())
    } else {
        StepOutcome::Fail(format!("pid {pid} still present after killpg"))
    }
}

/// (b3) Twenty parallel guest `true` processes, sampled by the PPK
/// `/proc` scanner while they run (peak descendant count is reported;
/// the verdict rides the 20/20 exit codes).
async fn proot_parallel_probe(launcher: &ShellLauncher, workspace: &Path) -> StepOutcome {
    let mut set = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let launcher = launcher.clone();
        let workspace = workspace.to_path_buf();
        set.spawn(async move {
            guest_exec(&launcher, &workspace, "true", Duration::from_secs(20)).await
        });
    }
    let mut scanner = ProcScanner::system();
    let mut peak = 0u32;
    let mut done = 0u32;
    while !set.is_empty() {
        tokio::select! {
            joined = set.join_next() => {
                if let Some(Ok(Ok((Some(0), _, _)))) = joined {
                    done += 1;
                }
            }
            () = tokio::time::sleep(Duration::from_millis(15)) => {
                let summary = summarize(scanner.scan(), daemon_pid());
                peak = peak.max(summary.descendants);
            }
        }
    }
    let detail = format!("{done}/20 parallel true exited 0; PPK peak descendants {peak}");
    if done == 20 {
        StepOutcome::Pass(detail)
    } else {
        StepOutcome::Fail(detail)
    }
}

/// Stamp and send one daemon body straight through the transport (the
/// flood path bypasses the actor outbound queue on purpose).
fn send_direct(ctx: &SelfTestContext, body: DaemonBody) -> bool {
    match ctx.shared.stamp(body) {
        Ok(bytes) => ctx.shared.transport.send(&bytes).is_ok(),
        Err(_) => false,
    }
}

/// The 5 s binary flood: coalesced chat batches at the Spike 1 rate,
/// send latencies timed per batch.
async fn run_flood(ctx: &SelfTestContext) -> frame_stats::FloodMetric {
    let mut flood = ChatFlood::new(now_ms(), FLOOD_TOKENS_PER_SEC, FLOOD_MAX_TOKENS);
    let started = Instant::now();
    let mut last = Instant::now();
    let (mut batches, mut tokens, mut send_errors) = (0u64, 0u64, 0u64);
    let mut durations: Vec<f64> = Vec::new();
    while started.elapsed() < FLOOD_DURATION {
        tokio::time::sleep(Duration::from_millis(33)).await;
        let elapsed = last.elapsed();
        last = Instant::now();
        let Some(batch) = flood.next_batch(elapsed) else {
            continue;
        };
        tokens += u64::from(batch.token_count);
        batches += 1;
        let sent_at_ms = now_ms();
        let body = DaemonBody::ChatDeltaBatch(ChatDeltaBatch {
            run_id: flood.run_id,
            first_token: batch.first_token,
            token_count: batch.token_count,
            text: batch.text,
            sent_at_ms,
        });
        let at = Instant::now();
        if send_direct(ctx, body) {
            durations.push(at.elapsed().as_secs_f64() * 1000.0);
        } else {
            send_errors += 1;
        }
    }
    durations.sort_by(f64::total_cmp);
    frame_stats::FloodMetric {
        tokens,
        batches,
        send_p50_ms: frame_stats::percentile_f64(&durations, 50.0),
        send_p99_ms: frame_stats::percentile_f64(&durations, 99.0),
        send_errors,
    }
}

/// (c) Five-second binary frame flood over the Spike 1 path, bracketed by
/// `FramePacingProbe::Begin`/`Report` so the WebView arms its perf capture
/// for exactly the flood window. Host frame telemetry (Choreographer radii
/// + FrameMetrics) and the JS commit timings are judged together by
///   [`frame_stats::evaluate`]. A missing Kotlin reply (host build) skips,
///   never passes.
async fn frame_pacing_probe(ctx: &SelfTestContext) -> StepOutcome {
    let (frames_tx, frames_rx) = oneshot::channel();
    let (js_tx, js_rx) = oneshot::channel();
    ctx.shared.register_selftest_waiter("frames", frames_tx);
    ctx.shared.register_selftest_waiter("js_frames", js_tx);
    let _ = ctx
        .shared
        .transport
        .host_request("selftest_frames_reset", "");
    send_direct(ctx, DaemonBody::FramePacingProbe(FramePacingPhase::Begin));
    let flood = run_flood(ctx).await;
    send_direct(ctx, DaemonBody::FramePacingProbe(FramePacingPhase::Report));
    let _ = ctx.shared.transport.host_request("selftest_frames", "");
    let (host_reply, js_reply) = tokio::join!(
        tokio::time::timeout(FRAMES_TIMEOUT, frames_rx),
        tokio::time::timeout(FRAMES_TIMEOUT, js_rx),
    );
    let js = match js_reply {
        Ok(Ok((_, detail))) => Some(frame_stats::parse_js_samples(&detail)),
        _ => None,
    };
    match host_reply {
        Ok(Ok((true, detail))) => match frame_stats::HostFrames::parse(&detail) {
            Some(host) => {
                let (pass, detail) = frame_stats::evaluate(&flood, &host, js.as_ref());
                if pass {
                    StepOutcome::Pass(detail)
                } else {
                    StepOutcome::Fail(detail)
                }
            }
            None => StepOutcome::Fail(format!("{}; unparsed frame telemetry", flood.summary())),
        },
        Ok(Ok((false, detail))) => {
            StepOutcome::Fail(format!("{}; frame probe failed: {detail}", flood.summary()))
        }
        _ => StepOutcome::Skip(format!(
            "{}; Choreographer probe unavailable (no Android host reply)",
            flood.summary()
        )),
    }
}

/// (d) Background `mesa-pilot` suite. Without Shizuku it records one skip
/// (`Shizuku not connected`) instead of failing; with it, the sequence
/// mirrors the background self-test plus ui_snapshot, a 2 s burst,
/// watch_logs and the protected-package refusal. `return_to_mesa`
/// always runs last so the user is never stranded in Settings.
async fn pilot_steps(ctx: &SelfTestContext) {
    if !ctx.pilot.status().state.connected() {
        run_step(
            &ctx.reporter,
            "pilot",
            Duration::from_secs(1),
            std::future::ready(StepOutcome::Skip("Shizuku not connected".to_owned())),
        )
        .await;
        return;
    }
    let reporter = &ctx.reporter;
    let call = ctx.pilot.begin_call();
    run_step(
        reporter,
        "pilot_fgs",
        Duration::from_secs(1),
        std::future::ready(if ctx.fgs_active {
            StepOutcome::Pass("foreground service on".to_owned())
        } else {
            StepOutcome::Fail("foreground service off".to_owned())
        }),
    )
    .await;
    run_step(reporter, "pilot_warmup", Duration::from_secs(15), async {
        match ctx.pilot.warm_up().await {
            Ok(2000) => StepOutcome::Pass("uid=2000".to_owned()),
            Ok(uid) => StepOutcome::Fail(format!("expected uid=2000, got uid={uid}")),
            Err(err) => StepOutcome::Fail(err),
        }
    })
    .await;
    run_step(
        reporter,
        "pilot_launch_settings",
        Duration::from_secs(8),
        pilot_command_text(
            &ctx.pilot,
            &call,
            crate::pilot::selftest::LAUNCH_SETTINGS_COMMAND,
        ),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    run_step(
        reporter,
        "pilot_screenshot",
        Duration::from_secs(20),
        pilot_screenshot(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_ui_snapshot",
        Duration::from_secs(15),
        pilot_ui_snapshot(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_burst",
        Duration::from_secs(30),
        pilot_burst(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_watch_logs",
        Duration::from_secs(20),
        pilot_watch_logs(&ctx.pilot, &call),
    )
    .await;
    run_step(
        reporter,
        "pilot_protected_uninstall",
        Duration::from_secs(1),
        std::future::ready(protected_uninstall_probe()),
    )
    .await;
    run_step(reporter, "pilot_return", Duration::from_secs(10), async {
        match ctx
            .pilot
            .return_to_mesa(crate::pilot::AUTO_RETURN_TIMEOUT)
            .await
        {
            Ok(detail) => StepOutcome::Pass(first_line(&detail)),
            Err(err) => StepOutcome::Fail(err),
        }
    })
    .await;
}

/// Run one host command through the pilot lane and map its exit to a
/// step verdict (real stderr tail kept on failure).
async fn pilot_command_text(
    service: &PilotService,
    call: &crate::pilot::PilotCall,
    command: &str,
) -> StepOutcome {
    match service
        .run_with_timeout(call, command, Duration::from_secs(5))
        .await
    {
        Ok(output) if output.ok() => {
            let text = output.combined();
            let text = text.trim();
            StepOutcome::Pass(if text.is_empty() {
                "exit 0".to_owned()
            } else {
                first_line(text)
            })
        }
        Ok(output) => StepOutcome::Fail(format!(
            "exit {}: {}",
            output.code,
            first_line(output.combined().trim())
        )),
        Err(err) => StepOutcome::Fail(err),
    }
}

/// Background screenshot: non-empty staged JPEG (size + dimensions).
async fn pilot_screenshot(service: &PilotService, call: &crate::pilot::PilotCall) -> StepOutcome {
    service.begin_capture().await;
    let guard = service.capture_guard();
    let shot = vision::capture_screenshot(service, call, None, None, None).await;
    drop(guard);
    match shot {
        Ok(shot) => {
            let bytes = std::fs::metadata(&shot.staged_path)
                .map(|meta| meta.len())
                .unwrap_or(0);
            if bytes == 0 {
                StepOutcome::Fail("screencap produced an empty JPEG".to_owned())
            } else {
                StepOutcome::Pass(format!(
                    "{bytes} JPEG bytes ({}x{})",
                    shot.width, shot.height
                ))
            }
        }
        Err(err) => StepOutcome::Fail(err),
    }
}

/// Bounded `uiautomator dump`: pass when a hierarchy (or parsed elements)
/// comes back; the cached snapshot is refreshed for later pilot calls.
async fn pilot_ui_snapshot(service: &PilotService, call: &crate::pilot::PilotCall) -> StepOutcome {
    match service
        .run_with_timeout(call, ui_tree::UI_DUMP_COMMAND, Duration::from_secs(10))
        .await
    {
        Ok(output) => {
            let xml = output.stdout_text();
            let elements = ui_tree::parse_ui_xml(&xml);
            if !elements.is_empty() {
                service.cache_snapshot(elements.clone());
                StepOutcome::Pass(format!("{} interactive elements", elements.len()))
            } else if xml.contains("<hierarchy") {
                StepOutcome::Pass("hierarchy dumped (0 interactive elements)".to_owned())
            } else {
                StepOutcome::Fail(format!(
                    "ui dump returned no hierarchy (exit {}): {}",
                    output.code,
                    first_line(output.combined().trim())
                ))
            }
        }
        Err(err) => StepOutcome::Fail(err),
    }
}

/// Two-second burst at 2 fps through the screencap fallback/video path.
async fn pilot_burst(service: &PilotService, call: &crate::pilot::PilotCall) -> StepOutcome {
    let params = burst::BurstParams {
        duration_sec: 2.0,
        fps: 2.0,
        max_width: vision::DEFAULT_MAX_WIDTH,
        grid: true,
    };
    match burst::capture_burst(service, call, None, &params, &[]).await {
        Ok(result) if !result.images.is_empty() => StepOutcome::Pass(format!(
            "{} image(s); {}",
            result.images.len(),
            first_line(&result.text)
        )),
        Ok(_) => StepOutcome::Fail("burst produced no images".to_owned()),
        Err(err) => StepOutcome::Fail(err),
    }
}

/// `watch_logs` for Mesa's own package: resolve PIDs in Rust, then read
/// each PID's logcat (the 0-PID crash-buffer path is covered by unit
/// tests in `pilot::apps`).
async fn pilot_watch_logs(service: &PilotService, call: &crate::pilot::PilotCall) -> StepOutcome {
    let package = service.app_id();
    let pidof = match apps::pidof_command(&package) {
        Ok(command) => command,
        Err(err) => return StepOutcome::Fail(err),
    };
    let output = match service.run(call, &pidof).await {
        Ok(output) => output,
        Err(err) => return StepOutcome::Fail(err),
    };
    let pids = apps::parse_pids(&output.stdout_text());
    let command = apps::watch_logs_command(&package, &pids, 50);
    match service.run(call, &command).await {
        Ok(output) if output.ok() => StepOutcome::Pass(format!(
            "{} log bytes across {} pid(s)",
            apps::log_output(&output).len(),
            pids.len()
        )),
        Ok(output) => StepOutcome::Fail(format!(
            "logcat exit {}: {}",
            output.code,
            first_line(apps::log_output(&output).trim())
        )),
        Err(err) => StepOutcome::Fail(err),
    }
}

/// The protected-package refusal must trigger locally, before any host
/// command is built or sent (builder + `pilot_safety` belt and braces).
fn protected_uninstall_probe() -> StepOutcome {
    let reason = mesa_core::pilot_safety::protected_reason(PROTECTED_PACKAGE);
    let refused = apps::uninstall_command(PROTECTED_PACKAGE);
    match (reason, refused) {
        (Some(reason), Err(err)) if err.contains("refused") => StepOutcome::Pass(format!(
            "uninstall of {PROTECTED_PACKAGE} refused ({reason}); no host call made"
        )),
        (reason, refused) => StepOutcome::Fail(format!(
            "expected refusal, got reason={reason:?} result={refused:?}"
        )),
    }
}

/// (e) Files/preview probes: scratch write via the Quick-Edit path, a
/// stale-mtime rejection, then the loopback-port detection against a
/// guest (or fallback host) listener. The scratch file is always
/// removed again, whatever the verdicts.
async fn files_steps(ctx: &SelfTestContext) {
    run_step(
        &ctx.reporter,
        "files_scratch",
        Duration::from_secs(15),
        files_scratch_probe(ctx),
    )
    .await;
    run_step(
        &ctx.reporter,
        "files_preview_port",
        Duration::from_secs(20),
        preview_port_probe(ctx),
    )
    .await;
    cleanup_scratch(&ctx.project_id, &ctx.project_root);
}

/// (e1) Create → read → Quick-Edit save → external edit → stale save must
/// be refused, all through `files::tree` on a blocking thread.
async fn files_scratch_probe(ctx: &SelfTestContext) -> StepOutcome {
    let project_id = ctx.project_id.clone();
    let root = ctx.project_root.clone();
    let joined = tokio::task::spawn_blocking(move || scratch_round_trip(&project_id, &root)).await;
    match joined {
        Ok(Ok(detail)) => StepOutcome::Pass(detail),
        Ok(Err(err)) => StepOutcome::Fail(err),
        Err(_) => StepOutcome::Fail("scratch probe task failed".to_owned()),
    }
}

/// Synchronous scratch round trip (see [`files_scratch_probe`]).
///
/// Deterministic via the Quick-Edit read path: create, open (capturing the
/// initial `mtime_ns` + `content_sha256` + size), save once through the
/// guarded path, then overwrite externally with distinct content/length —
/// all possibly inside one coarse filesystem timestamp tick — and assert
/// the stale expectation is *always* refused by fingerprint, while a save
/// after reloading the external content succeeds.
fn scratch_round_trip(project_id: &str, root: &Path) -> Result<String, String> {
    let _created =
        tree::write_file(project_id, root, SCRATCH_REL, "mesa self-test\n", 0, "", 0)?;
    // Open through the real Quick-Edit read path so the fingerprint below is
    // exactly what the UI would capture (mtime + hash + size).
    let opened = tree::read_file(project_id, root, SCRATCH_REL)?;
    if opened.content_sha256.is_empty() {
        return Err("read path returned no content_sha256 fingerprint".to_owned());
    }
    let edited = tree::write_file(
        project_id,
        root,
        SCRATCH_REL,
        "mesa self-test (edited)\n",
        opened.mtime_ns,
        &opened.content_sha256,
        opened.size_bytes,
    )?;
    if edited.content_sha256.is_empty() || edited.content_sha256 == opened.content_sha256 {
        return Err("save did not rotate the content fingerprint".to_owned());
    }
    // External edit with distinct content and length. This may land in the
    // same coarse mtime tick as the saves above (the 4 ms on-device
    // failure), so detection must come from the fingerprint, not `mtime_ns`.
    let target = tree::safe_join(root, SCRATCH_REL)?;
    std::fs::write(&target, "external edit — longer than the stale draft\n")
        .map_err(|err| format!("cannot stage external edit: {err}"))?;
    match tree::write_file(
        project_id,
        root,
        SCRATCH_REL,
        "stale write\n",
        edited.mtime_ns,
        &edited.content_sha256,
        edited.size_bytes,
    ) {
        Ok(_) => Err("stale write was accepted".to_owned()),
        Err(err) if err.contains("changed on disk") => {
            // Reloading the external bytes captures the new fingerprint;
            // saving against it must succeed.
            let reloaded = tree::read_file(project_id, root, SCRATCH_REL)?;
            tree::write_file(
                project_id,
                root,
                SCRATCH_REL,
                "reloaded then saved\n",
                reloaded.mtime_ns,
                &reloaded.content_sha256,
                reloaded.size_bytes,
            )?;
            Ok(format!(
                "scratch saved via Quick-Edit path; stale fingerprint refused ({})",
                first_line(&err)
            ))
        }
        Err(err) => Err(format!("stale write refused for the wrong reason: {err}")),
    }
}

/// Remove the scratch file (best effort; already gone is fine).
fn cleanup_scratch(project_id: &str, root: &Path) {
    let _ = project_id;
    if let Ok(target) = tree::safe_join(root, SCRATCH_REL) {
        let _ = std::fs::remove_file(target);
    }
}

/// (e2) Start a loopback listener — in the guest via `python3` when
/// present, otherwise a host `std` listener (PRoot shares the host
/// network namespace, so discovery is the same path) — and confirm
/// [`crate::files::discover_local_ports`] finds its port (direct table,
/// Shizuku own-uid table, or a hinted connect probe).
async fn preview_port_probe(ctx: &SelfTestContext) -> StepOutcome {
    if let Some(launcher) = ctx.launcher.clone() {
        let workspace = ctx.shared.workspace_root();
        if let Some(detail) = guest_listener_probe(&launcher, &workspace, &ctx.pilot).await {
            return detail;
        }
    }
    host_listener_probe(&ctx.pilot).await
}

/// Verdict for one listener probe against a discovery result.
fn port_outcome(port: u16, found: &crate::files::PortDiscovery, what: &str) -> StepOutcome {
    let text = format!("{what} on 127.0.0.1:{port}");
    if found.ports.contains(&port) {
        let hinted = if found.tier == crate::files::PortTier::ConnectProbe {
            " (hinted port)"
        } else {
            ""
        };
        StepOutcome::Pass(format!("{text}; found via {}{hinted}", found.describe()))
    } else {
        StepOutcome::Fail(format!(
            "{text}; NOT found (tier {}, ports {:?})",
            found.describe(),
            found.ports
        ))
    }
}

/// Guest `python3` listener on an ephemeral loopback port: read the
/// printed port, verify detection, then kill the group. `None` falls
/// back to the host listener (python3 absent or unparseable).
async fn guest_listener_probe(
    launcher: &ShellLauncher,
    workspace: &Path,
    pilot: &Arc<PilotService>,
) -> Option<StepOutcome> {
    let script = concat!(
        "python3 -c 'import socket,time; s=socket.socket(); ",
        "s.bind((\"127.0.0.1\",0)); s.listen(1); ",
        "print(s.getsockname()[1], flush=True); time.sleep(30)'"
    );
    let mut child = spawn_guest(launcher, workspace, script).await.ok()?;
    let stdout = child.stdout.take()?;
    let mut lines = BufReader::new(stdout).lines();
    let port = match tokio::time::timeout(Duration::from_secs(6), lines.next_line()).await {
        Ok(Ok(Some(line))) => line.trim().parse::<u16>().ok(),
        _ => None,
    };
    let detail = match port {
        Some(port) => {
            let found = crate::files::discover_local_ports(Some(pilot), &[port]).await;
            Some(port_outcome(port, &found, "guest python3 listener"))
        }
        None => None,
    };
    kill_group(&mut child).await;
    detail
}

/// Host listener fallback: bind `127.0.0.1:0`, verify discovery finds it
/// (the listener stays bound until discovery finishes), then drop it.
async fn host_listener_probe(pilot: &Arc<PilotService>) -> StepOutcome {
    match std::net::TcpListener::bind(("127.0.0.1", 0)) {
        Ok(listener) => {
            let port = listener
                .local_addr()
                .map(|addr| addr.port())
                .unwrap_or_default();
            let found = crate::files::discover_local_ports(Some(pilot), &[port]).await;
            port_outcome(
                port,
                &found,
                "loopback listener (host; same netns as guest)",
            )
        }
        Err(err) => StepOutcome::Fail(format!("cannot bind loopback listener: {err}")),
    }
}

/// (f) Backup dry run: export into a temp data dir on a blocking thread,
/// verify the gzip/tar entries plus the extracted database integrity,
/// then delete the temp dir (cleanup happens on every path).
async fn backup_probe(ctx: &SelfTestContext) -> StepOutcome {
    let data_dir = ctx.shared.data_dir().to_path_buf();
    let tx = ctx.writer_tx.clone();
    let joined = tokio::task::spawn_blocking(move || backup_dry_run(&data_dir, &tx)).await;
    match joined {
        Ok(Ok(detail)) => StepOutcome::Pass(detail),
        Ok(Err(err)) => StepOutcome::Fail(err),
        Err(_) => StepOutcome::Fail("backup probe task failed".to_owned()),
    }
}

/// Synchronous dry-run export + verification under a temp directory
/// (the temp dir is removed on every path, success or failure).
fn backup_dry_run(data_dir: &Path, tx: &StdSender<WriterCmd>) -> Result<String, String> {
    let temp = std::env::temp_dir().join(format!("mesa-selftest-backup-{}", now_ms()));
    std::fs::create_dir_all(&temp).map_err(|err| format!("cannot create temp dir: {err}"))?;
    let result = backup_dry_run_in_temp(&temp, &data_dir.join("skills"), tx);
    let _ = std::fs::remove_dir_all(&temp);
    result
}

/// Export into the temp dir (never the live `backups/` folder — the
/// export's data-dir slot is the temp root), then verify the entries
/// and the extracted database's integrity.
fn backup_dry_run_in_temp(
    temp: &Path,
    skills_root: &Path,
    tx: &StdSender<WriterCmd>,
) -> Result<String, String> {
    let prefs = BackupPrefs {
        appearance: "dark".to_owned(),
        auto_commit_global: false,
    };
    let file = backup::export_backup(temp, skills_root, &[], &prefs, tx)?;
    let archive = std::fs::File::open(&file.path)
        .map_err(|err| format!("cannot open dry-run archive: {err}"))?;
    let decoder = GzDecoder::new(archive);
    let mut entries = 0u32;
    let mut saw_manifest = false;
    let mut db_bytes = Vec::new();
    let mut tar = Archive::new(decoder);
    for entry in tar.entries().map_err(|err| err.to_string())? {
        let mut entry = entry.map_err(|err| err.to_string())?;
        entries += 1;
        let path = entry.path().map_err(|err| err.to_string())?.to_path_buf();
        if path == Path::new("manifest.json") {
            saw_manifest = true;
        }
        if path == Path::new("mesa.db") {
            entry
                .read_to_end(&mut db_bytes)
                .map_err(|err| format!("cannot read mesa.db entry: {err}"))?;
        }
    }
    if !saw_manifest || db_bytes.is_empty() {
        return Err(format!(
            "archive missing manifest/mesa.db ({entries} entries)"
        ));
    }
    let db_path = temp.join("verify.db");
    std::fs::write(&db_path, &db_bytes).map_err(|err| format!("cannot stage db: {err}"))?;
    let schema = mesa_core::verify_sqlite_file(&db_path)
        .map_err(|err| format!("integrity check failed: {err}"))?;
    Ok(format!(
        "{entries} tar entries verified; SQLite integrity ok (schema v{schema})"
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        askpass_ready, dns_ok, elapsed_ms, format_report, page_size_verdict, parse_pagesize,
        protected_uninstall_probe, DeviceSelfTestState, StepOutcome,
    };
    use mesa_proto::{DeviceSelfTestStatus, DeviceSelfTestStep};
    use std::time::Instant;

    fn step(name: &str, status: DeviceSelfTestStatus, ms: u64, detail: &str) -> DeviceSelfTestStep {
        DeviceSelfTestStep {
            step: name.to_owned(),
            status,
            ms,
            detail: detail.to_owned(),
        }
    }

    #[test]
    fn state_machine_single_flight_and_upsert() {
        let mut state = DeviceSelfTestState::default();
        assert!(!state.is_running());
        assert!(state.begin(vec!["app: com.thamir.mesa".to_owned()]));
        // Second start while running is rejected (single-flight slot kept).
        assert!(!state.begin(vec!["app: other".to_owned()]));
        assert!(state.is_running());
        // Running then verdict upserts into one row, order preserved.
        state.record(step("keystore", DeviceSelfTestStatus::Running, 0, ""));
        state.record(step("pilot", DeviceSelfTestStatus::Running, 0, ""));
        state.record(step(
            "keystore",
            DeviceSelfTestStatus::Pass,
            12,
            "sentinel ok",
        ));
        let (info, steps) = state.finish().expect("run was live");
        assert_eq!(info, vec!["app: com.thamir.mesa".to_owned()]);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].step, "keystore");
        assert_eq!(steps[0].status, DeviceSelfTestStatus::Pass);
        // A step left Running at finish becomes a failure.
        assert_eq!(steps[1].status, DeviceSelfTestStatus::Fail);
        assert!(!state.is_running());
        // Duplicate completion is a no-op (returns None).
        assert!(state.finish().is_none());
        // The slot is free for the next run.
        assert!(state.begin(Vec::new()));
        state.reset();
        assert!(!state.is_running());
    }

    #[test]
    fn report_formatter_counts_and_includes_device_info() {
        let steps = vec![
            step("keystore", DeviceSelfTestStatus::Pass, 42, "sentinel ok"),
            step("proot_env", DeviceSelfTestStatus::Fail, 7, "PAGESIZE=4096"),
            step(
                "pilot",
                DeviceSelfTestStatus::Skip,
                0,
                "Shizuku not connected",
            ),
        ];
        let markdown = format_report(&["app: com.thamir.mesa".to_owned()], &steps);
        assert!(
            markdown.contains("# Mesa Full Device Self-Test"),
            "{markdown}"
        );
        assert!(markdown.contains("- app: com.thamir.mesa"), "{markdown}");
        assert!(
            markdown.contains("- pass `keystore` (42 ms) — sentinel ok"),
            "{markdown}"
        );
        assert!(markdown.contains("- fail `proot_env` (7 ms)"), "{markdown}");
        assert!(markdown.contains("- skip `pilot` (0 ms)"), "{markdown}");
        assert!(
            markdown.contains("pass 1 · fail 1 · skip 1 · total 49 ms"),
            "{markdown}"
        );
        assert!(markdown.contains("No LLM calls were made"), "{markdown}");
    }

    #[test]
    fn step_outcomes_map_to_statuses() {
        assert_eq!(
            StepOutcome::Pass("a".to_owned()).parts(),
            (DeviceSelfTestStatus::Pass, "a".to_owned())
        );
        assert_eq!(
            StepOutcome::Fail("b".to_owned()).parts().0,
            DeviceSelfTestStatus::Fail
        );
        assert_eq!(
            StepOutcome::Skip("c".to_owned()).parts().0,
            DeviceSelfTestStatus::Skip
        );
    }

    #[test]
    fn env_probe_parsers_read_marker_lines() {
        let output = "PAGESIZE=16384\nDNS_OK getent\nASKPass_OK helper\n";
        assert_eq!(parse_pagesize(output), Some(16384));
        assert!(dns_ok(output));
        assert!(askpass_ready(output));
        let bare = "PAGESIZE=none\nDNS_FAIL\nASKPass_FAIL\npassword=hunter2\n";
        assert_eq!(parse_pagesize(bare), None);
        assert!(!dns_ok(bare));
        assert!(!askpass_ready(bare));
        assert_eq!(parse_pagesize(""), None);
    }

    #[test]
    fn page_size_matches_host_kernel() {
        assert!(page_size_verdict(Some(4096), 4096).0);
        assert!(page_size_verdict(Some(16384), 16384).0);
        assert!(!page_size_verdict(Some(4096), 16384).0);
        assert!(!page_size_verdict(Some(16384), 4096).0);
        assert!(!page_size_verdict(None, 4096).0);
        assert!(!page_size_verdict(Some(8192), 8192).0);
        let (ok, text) = page_size_verdict(Some(4096), 4096);
        assert!(ok);
        assert!(text.contains("matches host 4096"), "{text}");
    }

    #[test]
    fn protected_uninstall_is_refused_locally() {
        match protected_uninstall_probe() {
            StepOutcome::Pass(detail) => {
                assert!(detail.contains("refused"), "{detail}");
            }
            _ => panic!("protected uninstall must be refused before any host call"),
        }
    }

    #[test]
    fn elapsed_ms_is_monotonic_and_small() {
        let started = Instant::now();
        assert!(elapsed_ms(started) < 1000);
    }
}
