//! Background runners for Draft UI: toolchain setup, Dioxus live (`dx serve`),
//! and Kotlin real render (Gradle + `mesa-pilot` install/launch/capture).

use std::ffi::CString;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mesa_proto::{UiDraftStage, UiFramework};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::pilot::apps::{install_apk_stdin_command, launch_app_command};
use crate::pilot::vision::capture_screenshot;
use crate::pilot::{PilotService, AUTO_RETURN_TIMEOUT, INSTALL_TIMEOUT};
use crate::session::AuxEvent;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::{cstrings_to_args, run_guest_script, GuestJobs};

use super::dioxus::{
    build_serve_args, build_setup_script as build_dioxus_setup, ensure_web_feature, parse_dx_stage,
    DIOXUS_SETUP_DONE,
};
use super::gradle::{
    build_gradle_args, build_setup_script as build_gradle_setup, write_init_script,
    GRADLE_SETUP_DONE,
};

/// Spawn an Ubuntu PRoot toolchain installation task for `framework`.
pub(crate) fn spawn_toolchain_setup(
    project_id: String,
    framework: UiFramework,
    accept_sdk_licenses: bool,
    launcher: ShellLauncher,
    workspace_root: PathBuf,
    jobs: GuestJobs,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (script, sentinel) = match framework {
            UiFramework::Dioxus => (build_dioxus_setup(None), DIOXUS_SETUP_DONE),
            UiFramework::KotlinCompose | UiFramework::KotlinViews => {
                match build_gradle_setup(35, accept_sdk_licenses) {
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
            cols: 80,
            rows: 24,
            workspace: Some(workspace_root),
            guest_cwd: Some("/workspace".to_owned()),
            exec: None,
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
        let program = PathBuf::from(plan.program.to_string_lossy().into_owned());
        let args: Vec<String> = cstrings_to_args(&plan.argv).into_iter().skip(1).collect();
        let envp = plan.envp;
        let _guard = jobs.lock().await;
        let res =
            tokio::task::spawn_blocking(move || run_guest_script(&program, &args, &envp, &script))
                .await;
        match res {
            Ok(Ok((code, out))) if code == 0 && out.contains(sentinel) => {
                send_progress(
                    &aux_tx,
                    &project_id,
                    UiDraftStage::Ready,
                    100,
                    "Toolchain ready",
                );
                send_notice(&aux_tx, true, "Draft UI toolchain installed.".into());
            }
            Ok(Ok((code, out))) => {
                let tail = tail_line(&out);
                let msg = format!("Toolchain setup exited {code}: {tail}");
                send_progress(&aux_tx, &project_id, UiDraftStage::Error, 0, &msg);
                send_notice(&aux_tx, false, msg);
            }
            Ok(Err(err)) => {
                send_progress(&aux_tx, &project_id, UiDraftStage::Error, 0, &err);
                send_notice(&aux_tx, false, format!("Toolchain setup failed: {err}"));
            }
            Err(err) => {
                send_notice(&aux_tx, false, format!("Toolchain task failed: {err}"));
            }
        }
    })
}

/// Spawn `dx serve` inside Ubuntu PRoot for a Dioxus draft workspace.
///
/// The child uses `kill_on_drop(true)` so aborting the returned handle stops
/// `dx serve` immediately.
pub(crate) fn spawn_dioxus_serve(
    project_id: String,
    draft_dir: PathBuf,
    guest_cwd: String,
    launcher: ShellLauncher,
    workspace_root: PathBuf,
    aux_tx: mpsc::UnboundedSender<AuxEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _ = ensure_web_feature(&draft_dir);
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
            guest_cwd: Some(guest_cwd),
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
        let mut cmd = command_from_plan(&plan);
        cmd.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                let msg = format!("Failed to start dx serve: {err}");
                send_progress(&aux_tx, &project_id, UiDraftStage::Error, 0, &msg);
                return;
            }
        };
        send_progress(
            &aux_tx,
            &project_id,
            UiDraftStage::Building,
            35,
            "Starting dx serve",
        );
        if let Some(stdout) = child.stdout.take() {
            let mut lines = BufReader::new(stdout).lines();
            let mut ready_sent = false;
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(stage) = parse_dx_stage(&line) {
                    let pct = if stage == UiDraftStage::Ready {
                        100
                    } else {
                        60
                    };
                    send_progress(&aux_tx, &project_id, stage, pct, &line);
                    if stage == UiDraftStage::Ready && !ready_sent {
                        ready_sent = true;
                        let _ = aux_tx.send(AuxEvent::UiDraftDioxusReady {
                            project_id: project_id.clone(),
                            port,
                        });
                    }
                }
            }
        }
        let _ = child.wait().await;
    })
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
        if let ShellLauncher::Proot { ref rootfs, .. } = launcher {
            let init_host = rootfs.join("root/.mesa/draft-init.gradle.kts");
            let _ = write_init_script(&init_host);
        }
        send_progress(
            &aux_tx,
            &project_id,
            UiDraftStage::Building,
            25,
            "Building Kotlin draft APK with Gradle",
        );
        let gradle_res = run_gradle_build(&launcher, &workspace_root, &guest_cwd, &jobs).await;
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
                send_build_done(&aux_tx, &project_id, false, started, format!("{err}"), None);
                return;
            }
        };
        send_progress(
            &aux_tx,
            &project_id,
            UiDraftStage::Capturing,
            75,
            "Installing draft APK and capturing screenshot via mesa-pilot",
        );
        let pkg = detect_draft_package(&draft_dir);
        match install_and_capture(&pilot, apk_bytes, pkg.as_deref()).await {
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
) -> Result<(), String> {
    let args = build_gradle_args(Some("/usr/bin/aapt2"), false);
    let options = LaunchOptions {
        no_seccomp: false,
        cols: 120,
        rows: 30,
        workspace: Some(workspace_root.to_path_buf()),
        guest_cwd: Some(guest_cwd.to_owned()),
        exec: Some(GuestExec {
            script: concat!(
                "export ANDROID_HOME=/root/android-sdk; ",
                "export PATH=\"$ANDROID_HOME/cmdline-tools/latest/bin:$PATH\"; ",
                "chmod +x ./gradlew 2>/dev/null || true; ",
                "exec ./gradlew \"$@\""
            )
            .to_owned(),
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
    let output = cmd
        .output()
        .await
        .map_err(|e| format!("Gradle spawn failed: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let msg = if !stderr.trim().is_empty() {
            tail_line(&stderr)
        } else {
            tail_line(&stdout)
        };
        Err(format!("Gradle failed: {msg}"))
    }
}

async fn install_and_capture(
    pilot: &Arc<PilotService>,
    apk_bytes: Vec<u8>,
    package: Option<&str>,
) -> Result<Vec<u8>, String> {
    let call = pilot.begin_call();
    let out = pilot
        .run_stdin(
            &call,
            install_apk_stdin_command(),
            apk_bytes,
            INSTALL_TIMEOUT,
        )
        .await?;
    if !out.ok() {
        return Err(format!("pm install failed: {}", out.combined()));
    }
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

fn detect_draft_package(draft_dir: &Path) -> Option<String> {
    for rel in ["app/build.gradle.kts", "app/build.gradle"] {
        let Ok(text) = fs::read_to_string(draft_dir.join(rel)) else {
            continue;
        };
        for line in text.lines() {
            if line.contains("applicationId") {
                if let Some(id) = extract_quoted(line) {
                    return Some(format!("{id}.mesadraft"));
                }
            }
        }
    }
    None
}

fn extract_quoted(line: &str) -> Option<String> {
    let start = line.find('"')? + 1;
    let rest = &line[start..];
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

fn tail_line(text: &str) -> String {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("unknown error")
        .trim()
        .chars()
        .take(240)
        .collect()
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
