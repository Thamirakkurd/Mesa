//! Background runners for Draft UI: toolchain probe, streaming toolchain setup,
//! Dioxus live (`dx serve`), Kotlin real render (Gradle + `mesa-pilot`),
//! draft APK uninstall, and guest git commit after Apply.

use std::ffi::CString;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesa_core::pilot_safety::is_protected_package;
use mesa_proto::{UiDraftStage, UiFramework};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::git::checkpoint::GitContext;
use crate::pilot::apps::{install_apk_stdin_command, launch_app_command, uninstall_command};
use crate::pilot::vision::capture_screenshot;
use crate::pilot::{PilotService, AUTO_RETURN_TIMEOUT, INSTALL_TIMEOUT};
use crate::session::AuxEvent;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::{cstrings_to_args, GuestJobs};

use super::dioxus::{
    build_probe_script as build_dioxus_probe, build_serve_args,
    build_setup_script as build_dioxus_setup, ensure_web_feature, find_dioxus_crate_dir,
    parse_dx_stage, DIOXUS_SETUP_DONE,
};
use super::git_apply::{commit_applied_changes_for_checkout, ApplyCommitOutcome, CheckoutSnapshot};
use super::gradle::{
    build_gradle_args, build_gradle_exec_script, build_probe_script as build_gradle_probe,
    build_setup_script as build_gradle_setup, write_init_script, GRADLE_SETUP_DONE,
};
use super::workspace::AppliedChange;

/// Fast probe checking whether the framework's toolchain is installed in PRoot.
pub(crate) fn spawn_toolchain_probe(
    project_id: String,
    framework: UiFramework,
    version_hint: Option<String>,
    launcher: ShellLauncher,
    workspace_root: PathBuf,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let script = match framework {
            UiFramework::Dioxus => build_dioxus_probe().to_owned(),
            UiFramework::KotlinCompose | UiFramework::KotlinViews => {
                build_gradle_probe(parse_compile_sdk(version_hint.as_deref()))
            }
            UiFramework::Unsupported => return,
        };
        let options = LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace: Some(workspace_root),
            guest_cwd: Some("/workspace".to_owned()),
            exec: Some(GuestExec {
                script,
                args: Vec::new(),
            }),
            extra_env: Vec::new(),
        };
        let Ok(plan) = build_exec_plan(&launcher, &options) else {
            return;
        };
        let mut cmd = command_from_plan(&plan);
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(out) = cmd.output().await else {
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let (installed, detail) = parse_probe_output(&text);
        let _ = aux_tx.send(AuxEvent::UiDraftToolchainProbed {
            project_id,
            installed,
            detail,
        });
    })
}

/// Spawn a streaming Ubuntu PRoot toolchain installation task for `framework`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_toolchain_setup(
    project_id: String,
    framework: UiFramework,
    version_hint: Option<String>,
    accept_sdk_licenses: bool,
    launcher: ShellLauncher,
    workspace_root: PathBuf,
    jobs: GuestJobs,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (script, sentinel) = match framework {
            UiFramework::Dioxus => (
                build_dioxus_setup(version_hint.as_deref()),
                DIOXUS_SETUP_DONE,
            ),
            UiFramework::KotlinCompose | UiFramework::KotlinViews => {
                let sdk = parse_compile_sdk(version_hint.as_deref());
                match build_gradle_setup(sdk, accept_sdk_licenses) {
                    Ok(s) => (s, GRADLE_SETUP_DONE),
                    Err(err) => {
                        send_notice(&aux_tx, false, err);
                        return;
                    }
                }
            }
            UiFramework::Unsupported => {
                send_notice(&aux_tx, false, "Unsupported framework for Draft UI.".into());
                return;
            }
        };
        let options = LaunchOptions {
            no_seccomp: false,
            cols: 120,
            rows: 30,
            workspace: Some(workspace_root.clone()),
            guest_cwd: Some("/workspace".to_owned()),
            exec: Some(GuestExec {
                script,
                args: Vec::new(),
            }),
            extra_env: Vec::new(),
        };
        let plan = match build_exec_plan(&launcher, &options) {
            Ok(p) => p,
            Err(err) => {
                let msg = err.to_string();
                send_progress(&aux_tx, &project_id, UiDraftStage::Error, 0, &msg);
                send_notice(&aux_tx, false, format!("Toolchain setup failed: {msg}"));
                return;
            }
        };
        let _guard = jobs.lock().await;
        let res = run_streaming_setup(&plan, &project_id, sentinel, &aux_tx).await;
        match res {
            Ok(()) => {
                send_progress(
                    &aux_tx,
                    &project_id,
                    UiDraftStage::Ready,
                    100,
                    "Toolchain installed",
                );
                send_notice(&aux_tx, true, "Draft UI toolchain installed.".into());
                let _ = spawn_toolchain_probe(
                    project_id,
                    framework,
                    version_hint,
                    launcher,
                    workspace_root,
                    aux_tx,
                )
                .await;
            }
            Err(msg) => {
                send_progress(&aux_tx, &project_id, UiDraftStage::Error, 0, &msg);
                send_notice(&aux_tx, false, msg);
            }
        }
    })
}

async fn run_streaming_setup(
    plan: &crate::shell::ExecPlan,
    project_id: &str,
    sentinel: &str,
    aux_tx: &mpsc::UnboundedSender<AuxEvent>,
) -> Result<(), String> {
    let mut cmd = command_from_plan(plan);
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Toolchain spawn failed: {e}"))?;
    // Same group teardown as `dx serve`: an aborted install must not leave
    // curl/unzip children behind.
    let mut group = ProcessGroupGuard::new(&child);
    let (line_tx, mut line_rx) = mpsc::channel::<String>(64);
    if let Some(out) = child.stdout.take() {
        spawn_pipe_reader(out, line_tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_pipe_reader(err, line_tx.clone());
    }
    drop(line_tx);

    let mut pct: u8 = 12;
    let mut saw_sentinel = false;
    let mut last_non_empty = String::new();
    while let Some(line) = line_rx.recv().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains(sentinel) {
            saw_sentinel = true;
            continue;
        }
        last_non_empty = trimmed.chars().take(220).collect();
        if let Some((step_pct, label)) = parse_step_marker(trimmed) {
            pct = step_pct;
            send_progress(
                aux_tx,
                project_id,
                UiDraftStage::InstallingToolchain,
                pct,
                label,
            );
        } else {
            send_progress(
                aux_tx,
                project_id,
                UiDraftStage::InstallingToolchain,
                pct,
                &last_non_empty,
            );
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("Toolchain wait failed: {e}"))?;
    group.disarm();
    if status.success() && saw_sentinel {
        Ok(())
    } else {
        let code = status.code().unwrap_or(-1);
        Err(format!("Toolchain setup exited {code}: {last_non_empty}"))
    }
}

/// Spawn `dx serve` inside Ubuntu PRoot for a Dioxus draft workspace.
///
/// Drains both `stdout` and `stderr` concurrently so `dx` can never deadlock,
/// and uses `kill_on_drop(true)` so aborting the handle stops `dx serve`.
pub(crate) fn spawn_dioxus_serve(
    project_id: String,
    draft_dir: PathBuf,
    guest_cwd: String,
    launcher: ShellLauncher,
    workspace_root: PathBuf,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let crate_dir = find_dioxus_crate_dir(&draft_dir);
        let _ = ensure_web_feature(&draft_dir, &crate_dir);
        let effective_cwd = crate_dir
            .strip_prefix(&draft_dir)
            .ok()
            .filter(|r| !r.as_os_str().is_empty())
            .map(|r| format!("{guest_cwd}/{}", r.to_string_lossy().replace('\\', "/")))
            .unwrap_or(guest_cwd);
        let Some(port) = pick_free_port() else {
            send_progress(
                &aux_tx,
                &project_id,
                UiDraftStage::Error,
                0,
                "No free loopback port",
            );
            return;
        };
        let options = LaunchOptions {
            no_seccomp: false,
            cols: 120,
            rows: 30,
            workspace: Some(workspace_root),
            guest_cwd: Some(effective_cwd),
            exec: Some(GuestExec {
                script: "export PATH=\"$HOME/.cargo/bin:$PATH\"; exec dx \"$@\"".to_owned(),
                args: build_serve_args(port),
            }),
            extra_env: Vec::new(),
        };
        let plan = match build_exec_plan(&launcher, &options) {
            Ok(p) => p,
            Err(err) => {
                let msg = err.to_string();
                send_progress(&aux_tx, &project_id, UiDraftStage::Error, 0, &msg);
                return;
            }
        };
        run_dioxus_process(&plan, &project_id, port, &aux_tx).await;
    })
}

async fn run_dioxus_process(
    plan: &crate::shell::ExecPlan,
    project_id: &str,
    port: u16,
    aux_tx: &mpsc::UnboundedSender<AuxEvent>,
) {
    let mut cmd = command_from_plan(plan);
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("Failed to start dx serve: {err}");
            send_progress(aux_tx, project_id, UiDraftStage::Error, 0, &msg);
            return;
        }
    };
    // `dx` spawns rustc/wasm-bindgen children: killing only the direct child
    // would leave them running. The guard kills the whole process group.
    let mut group = ProcessGroupGuard::new(&child);
    send_progress(
        aux_tx,
        project_id,
        UiDraftStage::Building,
        35,
        "Starting dx serve",
    );
    let (line_tx, mut line_rx) = mpsc::channel::<String>(64);
    if let Some(out) = child.stdout.take() {
        spawn_pipe_reader(out, line_tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_pipe_reader(err, line_tx.clone());
    }
    drop(line_tx);

    let mut ready_sent = false;
    let mut last_line = String::new();
    while let Some(line) = line_rx.recv().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        last_line = trimmed.chars().take(220).collect();
        if let Some(stage) = parse_dx_stage(trimmed) {
            let pct = match stage {
                UiDraftStage::Ready => 100,
                UiDraftStage::Error => 0,
                _ => 65,
            };
            send_progress(aux_tx, project_id, stage, pct, &last_line);
            if stage == UiDraftStage::Ready && !ready_sent {
                ready_sent = true;
                let _ = aux_tx.send(AuxEvent::UiDraftDioxusReady {
                    project_id: project_id.to_owned(),
                    port,
                });
            }
        } else if !ready_sent {
            send_progress(aux_tx, project_id, UiDraftStage::Building, 50, &last_line);
        }
    }
    if let Ok(status) = child.wait().await {
        group.disarm();
        if !status.success() {
            let msg = if last_line.is_empty() {
                format!("dx serve exited ({})", status.code().unwrap_or(-1))
            } else {
                format!("dx serve failed: {last_line}")
            };
            send_progress(aux_tx, project_id, UiDraftStage::Error, 0, &msg);
            send_build_done(aux_tx, project_id, false, Instant::now(), msg, None);
        }
    }
}

/// Spawn a Kotlin Real Render build + `mesa-pilot` install/launch/screenshot pass.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_kotlin_real_render(
    project_id: String,
    draft_dir: PathBuf,
    guest_cwd: String,
    launcher: ShellLauncher,
    workspace_root: PathBuf,
    jobs: GuestJobs,
    pilot: Arc<PilotService>,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let started = Instant::now();
        let aapt2_override = match &launcher {
            ShellLauncher::Proot { rootfs, .. } => {
                let init_host = rootfs.join("root/.mesa/draft-init.gradle.kts");
                let _ = write_init_script(&init_host);
                rootfs
                    .join("usr/bin/aapt2")
                    .is_file()
                    .then_some("/usr/bin/aapt2")
            }
            ShellLauncher::Direct { .. } => None,
        };
        send_progress(
            &aux_tx,
            &project_id,
            UiDraftStage::Building,
            20,
            "Building Kotlin draft APK with Gradle",
        );
        let gradle_res = run_gradle_build(
            &launcher,
            &workspace_root,
            &guest_cwd,
            &jobs,
            aapt2_override,
            &project_id,
            &aux_tx,
        )
        .await;
        if let Err(err) = gradle_res {
            send_build_done(&aux_tx, &project_id, false, started, err, None);
            return;
        }
        let Some(apk_path) = find_debug_apk(&draft_dir) else {
            send_build_done(
                &aux_tx,
                &project_id,
                false,
                started,
                "Gradle succeeded but no debug APK was found.".to_owned(),
                None,
            );
            return;
        };
        let apk_bytes = match fs::read(&apk_path) {
            Ok(b) => b,
            Err(err) => {
                send_build_done(&aux_tx, &project_id, false, started, err.to_string(), None);
                return;
            }
        };
        send_progress(
            &aux_tx,
            &project_id,
            UiDraftStage::InstallingApk,
            72,
            "Installing draft APK via mesa-pilot",
        );
        let pkg = detect_draft_package(&draft_dir);
        match install_and_capture(&pilot, apk_bytes, pkg.as_deref(), &project_id, &aux_tx).await {
            Ok(jpg) => send_build_done(
                &aux_tx,
                &project_id,
                true,
                started,
                String::new(),
                Some(jpg),
            ),
            Err(err) => send_build_done(&aux_tx, &project_id, false, started, err, None),
        }
    })
}

async fn run_gradle_build(
    launcher: &ShellLauncher,
    workspace_root: &Path,
    guest_cwd: &str,
    jobs: &GuestJobs,
    aapt2_override: Option<&str>,
    project_id: &str,
    aux_tx: &mpsc::UnboundedSender<AuxEvent>,
) -> Result<(), String> {
    let args = build_gradle_args(aapt2_override, false);
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 120,
        rows: 30,
        workspace: Some(workspace_root.to_path_buf()),
        guest_cwd: Some(guest_cwd.to_owned()),
        exec: Some(GuestExec {
            script: build_gradle_exec_script(),
            args,
        }),
        extra_env: Vec::new(),
    };
    let plan = build_exec_plan(launcher, &options).map_err(|e| e.to_string())?;
    let _guard = jobs.lock().await;
    let mut cmd = command_from_plan(&plan);
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Gradle spawn failed: {e}"))?;
    // The Gradle daemon and JVM children live in this group: a cancelled
    // build must take them all down.
    let mut group = ProcessGroupGuard::new(&child);
    let (line_tx, mut line_rx) = mpsc::channel::<String>(64);
    if let Some(out) = child.stdout.take() {
        spawn_pipe_reader(out, line_tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        spawn_pipe_reader(err, line_tx.clone());
    }
    drop(line_tx);

    let mut pct: u8 = 25;
    let mut last_line = String::new();
    while let Some(line) = line_rx.recv().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        last_line = trimmed.chars().take(220).collect();
        if trimmed.starts_with("> Task :") {
            pct = (pct + 4).min(68);
        }
        send_progress(aux_tx, project_id, UiDraftStage::Building, pct, &last_line);
    }
    let status = child
        .wait()
        .await
        .map_err(|e| format!("Gradle wait failed: {e}"))?;
    group.disarm();
    if status.success() {
        Ok(())
    } else {
        Err(format!("Gradle failed: {last_line}"))
    }
}

async fn install_and_capture(
    pilot: &Arc<PilotService>,
    apk_bytes: Vec<u8>,
    package: Option<&str>,
    project_id: &str,
    aux_tx: &mpsc::UnboundedSender<AuxEvent>,
) -> Result<Vec<u8>, String> {
    let call = pilot.begin_call();
    let out = pilot
        .run_stdin(
            &call,
            &install_apk_stdin_command(),
            apk_bytes,
            INSTALL_TIMEOUT,
        )
        .await?;
    if !out.ok() {
        return Err(format!("pm install failed: {}", out.combined()));
    }
    send_progress(
        aux_tx,
        project_id,
        UiDraftStage::Capturing,
        85,
        "Launching draft APK and capturing screenshot",
    );
    if let Some(pkg) = package {
        let launch_cmd = launch_app_command(pkg, None, None)?;
        let _ = pilot.run(&call, &launch_cmd).await?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    let shot = capture_screenshot(pilot, &call, None, Some(720), Some(72)).await;
    let _ = pilot.return_to_mesa(AUTO_RETURN_TIMEOUT).await;
    let shot = shot?;
    fs::read(&shot.staged_path).map_err(|e| format!("Failed reading screenshot: {e}"))
}

/// Uninstall `<appId>.mesadraft` via `mesa-pilot` on Discard, reporting clearly
/// whether the draft APK was uninstalled or was not installed.
pub(crate) fn spawn_uninstall_draft_apk(
    package: String,
    pilot: Arc<PilotService>,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) {
    tokio::spawn(async move {
        if is_protected_package(&package) {
            return;
        }
        let Ok(cmd) = uninstall_command(&package) else {
            return;
        };
        let call = pilot.begin_call();
        match pilot.run(&call, &cmd).await {
            Ok(out) if out.ok() => {
                send_notice(
                    &aux_tx,
                    true,
                    format!("Draft discarded · uninstalled {package}."),
                );
            }
            Ok(out) if out.combined().contains("DELETE_FAILED_INTERNAL_ERROR") => {
                send_notice(
                    &aux_tx,
                    true,
                    format!("Draft discarded ({package} was not installed)."),
                );
            }
            Ok(out) => {
                send_notice(
                    &aux_tx,
                    false,
                    format!(
                        "Draft discarded, but uninstall of {package} failed: {}",
                        out.combined().trim()
                    ),
                );
            }
            Err(_) => {
                send_notice(
                    &aux_tx,
                    true,
                    format!("Draft discarded (Shizuku offline — {package} not uninstalled)."),
                );
            }
        }
    });
}

/// Best-effort scoped git commit inside Ubuntu PRoot after Apply succeeds.
///
/// `snapshot` is the checkout identity captured *before* Apply's first write
/// (or the reason none could be captured, in which case Git publication is
/// skipped and the separate file outcome stands). The job then waits for
/// [`GuestJobs`] and revalidates against that snapshot, never against whatever
/// is checked out after the wait.
pub(crate) fn spawn_apply_git_commit(
    project_dir: PathBuf,
    commit_message: String,
    changes: Vec<AppliedChange>,
    snapshot: Result<CheckoutSnapshot, ApplyCommitOutcome>,
    ctx: GitContext,
    jobs: GuestJobs,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) -> tokio::task::JoinHandle<ApplyCommitOutcome> {
    tokio::spawn(async move {
        if changes.is_empty() {
            let outcome = ApplyCommitOutcome::NoOp {
                reason: "no applied file changes to commit".to_owned(),
            };
            let (ok, text) = outcome.to_notice();
            send_notice(&aux_tx, ok, text);
            return outcome;
        }
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(outcome) => {
                let (ok, text) = outcome.to_notice();
                send_notice(&aux_tx, ok, text);
                return outcome;
            }
        };
        let _guard = jobs.lock().await;
        let outcome = tokio::task::spawn_blocking(move || {
            commit_applied_changes_for_checkout(
                &ctx,
                &project_dir,
                &commit_message,
                &changes,
                &snapshot,
            )
        })
        .await
        .unwrap_or_else(|err| ApplyCommitOutcome::GitFailure {
            reason: format!("commit task failed: {err}"),
        });
        let (ok, text) = outcome.to_notice();
        send_notice(&aux_tx, ok, text);
        outcome
    })
}

fn spawn_pipe_reader<R: AsyncRead + Unpin + Send + 'static>(reader: R, tx: mpsc::Sender<String>) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).await.is_err() {
                break;
            }
        }
    });
}

/// Kills a child's whole process group on drop unless disarmed.
///
/// `kill_on_drop` only signals the direct child; the toolchain scripts, the
/// Gradle daemon and `dx` all fork grandchildren that would otherwise keep
/// running after a cancelled draft build.
struct ProcessGroupGuard {
    pgid: i32,
}

impl ProcessGroupGuard {
    fn new(child: &tokio::process::Child) -> Self {
        // `process_group(0)` makes the child the leader, so its pid is the id.
        Self {
            pgid: i32::try_from(child.id().unwrap_or(0)).unwrap_or(0),
        }
    }

    /// Called once the child exited normally: nothing is left to kill.
    fn disarm(&mut self) {
        self.pgid = 0;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.pgid > 0 {
            // SAFETY: plain syscall on a group we created ourselves.
            unsafe {
                libc::killpg(self.pgid, libc::SIGKILL);
            }
        }
        #[cfg(not(unix))]
        let _ = self.pgid;
    }
}

fn command_from_plan(plan: &crate::shell::ExecPlan) -> Command {
    let program = PathBuf::from(plan.program.to_string_lossy().into_owned());
    let args: Vec<String> = cstrings_to_args(&plan.argv).into_iter().skip(1).collect();
    let mut cmd = Command::new(program);
    cmd.args(args).env_clear();
    apply_envp(&mut cmd, &plan.envp);
    cmd
}

fn apply_envp(cmd: &mut Command, envp: &[CString]) {
    for entry in envp {
        let text = entry.to_string_lossy();
        if let Some((k, v)) = text.split_once('=') {
            cmd.env(k, v);
        }
    }
}

fn pick_free_port() -> Option<u16> {
    TcpListener::bind("127.0.0.1:0")
        .ok()
        .and_then(|l| l.local_addr().ok())
        .map(|a| a.port())
}

fn find_debug_apk(draft_dir: &Path) -> Option<PathBuf> {
    for rel in ["app/build/outputs/apk/debug", "build/outputs/apk/debug"] {
        let dir = draft_dir.join(rel);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("apk") {
                return Some(path);
            }
        }
    }
    None
}

/// Detect the `.mesadraft` package name from `app/build.gradle(.kts)`.
pub(crate) fn detect_draft_package(draft_dir: &Path) -> Option<String> {
    let mut namespace_fallback = None;
    for rel in ["app/build.gradle.kts", "app/build.gradle"] {
        let Ok(text) = fs::read_to_string(draft_dir.join(rel)) else {
            continue;
        };
        for line in text.lines() {
            // Comments (`// applicationId = "old"`), suffixes
            // (`applicationIdSuffix = ".debug"`) and concatenations
            // (`applicationId = base + ".x"`) are not the package id; a wrong
            // guess made uninstall target another app.
            let code = line.split("//").next().unwrap_or_default().trim();
            let code = code.strip_prefix("* ").unwrap_or(code);
            if code.starts_with('/') || code.starts_with('*') {
                continue;
            }
            if let Some((key, value)) = code.split_once('=') {
                let key = key.trim();
                // Only a whole quoted literal counts: `base + ".suffix"`
                // has a quoted tail that is not the package id.
                let literal = whole_quoted_literal(value);
                if key == "applicationId" {
                    if let Some(id) = literal {
                        return Some(format!("{id}.mesadraft"));
                    }
                }
                if namespace_fallback.is_none() && key == "namespace" {
                    if let Some(id) = literal {
                        namespace_fallback = Some(format!("{id}.mesadraft"));
                    }
                }
            }
        }
    }
    namespace_fallback
}

/// The value of a Groovy/Kotlin assignment when it is exactly one quoted
/// string literal (`"com.example"` / `'com.example'`). Concatenations,
/// function calls and variables return `None`.
fn whole_quoted_literal(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    let quote = trimmed.chars().next()?;
    if !matches!(quote, '"' | '\'') || trimmed.len() < 2 || !trimmed.ends_with(quote) {
        return None;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    if inner.contains(quote) || inner.contains('+') || inner.contains('$') {
        return None;
    }
    Some(inner.trim()).filter(|id| !id.is_empty())
}

fn parse_compile_sdk(hint: Option<&str>) -> u32 {
    hint.and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(35)
        .clamp(29, 36)
}

fn parse_probe_output(text: &str) -> (bool, String) {
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("INSTALLED|") {
            return (true, rest.trim().to_owned());
        }
        if let Some(rest) = trimmed.strip_prefix("MISSING|") {
            return (false, rest.trim().to_owned());
        }
    }
    (false, "Toolchain status unknown".to_owned())
}

fn parse_step_marker(line: &str) -> Option<(u8, &str)> {
    let rest = line.strip_prefix("[mesa-step ")?;
    let (num, label) = rest.split_once(']')?;
    let pct = num.trim().parse::<u8>().ok()?.min(99);
    Some((pct, label.trim()))
}

fn send_progress(
    tx: &mpsc::UnboundedSender<AuxEvent>,
    project_id: &str,
    stage: UiDraftStage,
    pct: u8,
    line: &str,
) {
    let _ = tx.send(AuxEvent::UiDraftProgress {
        project_id: project_id.to_owned(),
        stage,
        pct,
        line: line.to_owned(),
    });
}

fn send_build_done(
    tx: &mpsc::UnboundedSender<AuxEvent>,
    project_id: &str,
    ok: bool,
    started: Instant,
    error: String,
    screenshot_jpg: Option<Vec<u8>>,
) {
    let _ = tx.send(AuxEvent::UiDraftBuildDone {
        project_id: project_id.to_owned(),
        ok,
        elapsed_ms: started.elapsed().as_millis() as u64,
        error,
        screenshot_jpg,
    });
}

fn send_notice(tx: &mpsc::UnboundedSender<AuxEvent>, ok: bool, text: String) {
    let _ = tx.send(AuxEvent::Notice {
        scope: "ui_draft".to_owned(),
        ok,
        text,
    });
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tokio::sync::mpsc;

    use crate::git::checkpoint::GitContext;
    use crate::session::AuxEvent;
    use crate::shell::ShellLauncher;
    use crate::ubuntu::GuestJobs;
    use crate::ui_draft::workspace::{apply_draft_to_project, prepare_draft};

    use super::{detect_draft_package, spawn_apply_git_commit, ApplyCommitOutcome};
    use crate::ui_draft::git_apply::capture_checkout_snapshot;

    fn direct_git_ctx(workspace: &Path) -> GitContext {
        GitContext::new(
            ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: Vec::new(),
            },
            workspace.to_path_buf(),
        )
    }

    fn git_out(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn draft_package_ignores_comments_suffixes_and_concatenation() {
        let dir = std::env::temp_dir().join(format!("mesa-pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::write(
            dir.join("app/build.gradle.kts"),
            r#"
android {
    // applicationId = "com.commented.out"
    /* applicationId = "com.block.out" */
    applicationIdSuffix = ".debug"
    applicationId = base + ".suffix"
    namespace = "com.example.real"
}
"#,
        )
        .unwrap();
        assert_eq!(
            detect_draft_package(&dir).as_deref(),
            Some("com.example.real.mesadraft")
        );
        std::fs::write(
            dir.join("app/build.gradle.kts"),
            "android {\n    applicationId = \"com.example.app\"\n}\n",
        )
        .unwrap();
        assert_eq!(
            detect_draft_package(&dir).as_deref(),
            Some("com.example.app.mesadraft")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn spawn_apply_git_commit_rechecks_after_guest_jobs_wait() {
        if !Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let repo = ws.join("proj");
        let draft = ws.join(".mesa-drafts").join("proj");
        fs::create_dir_all(&repo).unwrap();
        for args in [
            ["init", "-q", "-b", "main"].as_slice(),
            ["config", "user.name", "Local Author"].as_slice(),
            ["config", "user.email", "local@example.test"].as_slice(),
        ] {
            assert!(Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        fs::write(repo.join("a.txt"), "v1\n").unwrap();
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(["add", "-A"])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(["commit", "-q", "-m", "init"])
            .status()
            .unwrap()
            .success());
        let base_head = String::from_utf8(
            Command::new("git")
                .current_dir(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();

        assert!(!prepare_draft(&repo, &draft).unwrap());
        fs::write(draft.join("a.txt"), "v2\n").unwrap();
        let ctx = direct_git_ctx(ws);
        // The checkout identity is captured before Apply's first write.
        let snapshot = capture_checkout_snapshot(&ctx, &repo);
        assert!(snapshot.is_ok());
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        let jobs = GuestJobs::default();
        let guard = jobs.lock().await;
        let (aux_tx, mut aux_rx) = mpsc::unbounded_channel();
        let handle = spawn_apply_git_commit(
            repo.clone(),
            "UI draft: update".to_owned(),
            report.applied_changes,
            snapshot,
            ctx,
            jobs.clone(),
            aux_tx,
        );

        // Yield so the spawned task blocks on `jobs.lock()`, then edit the file.
        tokio::task::yield_now().await;
        fs::write(repo.join("a.txt"), "user-edit-during-wait\n").unwrap();
        drop(guard);

        let outcome = handle.await.unwrap();
        assert!(matches!(
            outcome,
            ApplyCommitOutcome::StaleOrOverlapping { .. }
        ));
        let now_head = String::from_utf8(
            Command::new("git")
                .current_dir(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(now_head, base_head);
        assert_eq!(
            fs::read_to_string(repo.join("a.txt")).unwrap(),
            "user-edit-during-wait\n"
        );
        match aux_rx.recv().await {
            Some(AuxEvent::Notice { scope, ok, text }) => {
                assert_eq!(scope, "ui_draft");
                assert!(!ok);
                assert!(!text.starts_with("Committed "));
            }
            _ => panic!("expected AuxEvent::Notice"),
        }
    }

    #[tokio::test]
    async fn spawn_apply_git_commit_refuses_equal_sha_branch_switch_during_queue_wait() {
        if !Command::new("git")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let repo = ws.join("proj");
        let draft = ws.join(".mesa-drafts").join("proj");
        fs::create_dir_all(&repo).unwrap();
        git_out(&repo, &["init", "-q", "-b", "main"]);
        git_out(&repo, &["config", "user.name", "Local Author"]);
        git_out(&repo, &["config", "user.email", "local@example.test"]);
        fs::write(repo.join("a.txt"), "v1\n").unwrap();
        git_out(&repo, &["add", "-A"]);
        git_out(&repo, &["commit", "-q", "-m", "init"]);
        git_out(&repo, &["branch", "other"]);
        let base_head = git_out(&repo, &["rev-parse", "HEAD"]);

        assert!(!prepare_draft(&repo, &draft).unwrap());
        fs::write(draft.join("a.txt"), "v2\n").unwrap();
        let ctx = direct_git_ctx(ws);
        let snapshot = capture_checkout_snapshot(&ctx, &repo);
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        // Hold the job lock, start Apply's commit job, then switch to an
        // equal-SHA branch without touching the target bytes.
        let jobs = GuestJobs::default();
        let guard = jobs.lock().await;
        let (aux_tx, mut aux_rx) = mpsc::unbounded_channel();
        let handle = spawn_apply_git_commit(
            repo.clone(),
            "UI draft: update".to_owned(),
            report.applied_changes,
            snapshot,
            ctx,
            jobs.clone(),
            aux_tx,
        );
        tokio::task::yield_now().await;
        git_out(&repo, &["checkout", "-q", "other"]);
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "v2\n");
        drop(guard);

        let outcome = handle.await.unwrap();
        assert!(
            matches!(outcome, ApplyCommitOutcome::StaleOrOverlapping { .. }),
            "unexpected outcome {outcome:?}"
        );
        assert_eq!(git_out(&repo, &["rev-parse", "main"]), base_head);
        assert_eq!(git_out(&repo, &["rev-parse", "other"]), base_head);
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "v2\n");
        match aux_rx.recv().await {
            Some(AuxEvent::Notice { ok, text, .. }) => {
                assert!(!ok);
                assert!(!text.starts_with("Committed "));
            }
            _ => panic!("expected AuxEvent::Notice"),
        }
    }

    #[tokio::test]
    async fn spawn_apply_git_commit_skips_publication_without_a_checkout_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path();
        let repo = ws.join("plain");
        fs::create_dir_all(&repo).unwrap();
        let ctx = direct_git_ctx(ws);
        let snapshot = capture_checkout_snapshot(&ctx, &repo);
        assert!(matches!(
            snapshot,
            Err(ApplyCommitOutcome::NoGitCheckout { .. })
        ));
        let (aux_tx, mut aux_rx) = mpsc::unbounded_channel();
        let change = crate::ui_draft::workspace::AppliedChange {
            path: "x.txt".to_owned(),
            pre: crate::ui_draft::workspace::FileState::Absent,
            post: crate::ui_draft::workspace::FileState::from_bytes(b"x\n", false),
        };
        let outcome = spawn_apply_git_commit(
            repo,
            "UI draft: x".to_owned(),
            vec![change],
            snapshot,
            ctx,
            GuestJobs::default(),
            aux_tx,
        )
        .await
        .unwrap();
        assert!(matches!(outcome, ApplyCommitOutcome::NoGitCheckout { .. }));
        assert!(matches!(aux_rx.recv().await, Some(AuxEvent::Notice { .. })));
    }
}
