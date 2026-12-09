//! Managed harness installation inside the Ubuntu PRoot guest.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

use mesa_proto::{HarnessId, HarnessLog};
use tokio::sync::mpsc::UnboundedSender;

use super::ansi::clean_line;
use super::spec::{install_script, version_script, SENTINEL};
use crate::session::AuxEvent;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};
use crate::ubuntu::cstrings_to_args;

/// Install or upgrade one harness. Returns true only on the in-band sentinel.
pub(crate) async fn install(
    id: HarnessId,
    launcher: &ShellLauncher,
    tx: UnboundedSender<AuxEvent>,
) -> bool {
    let launcher = launcher.clone();
    tokio::task::spawn_blocking(move || blocking_install(id, &launcher, tx))
        .await
        .unwrap_or(false)
}

/// Run a version probe wrapped in the success sentinel.
pub async fn probe_version(launcher: &ShellLauncher, binary: &str) -> Option<String> {
    let launcher = launcher.clone();
    let script = version_script(binary);
    tokio::task::spawn_blocking(move || {
        let plan = build_exec_plan(
            &launcher,
            &LaunchOptions {
                no_seccomp: false,
                cols: 80,
                rows: 24,
                workspace: None,
                guest_cwd: Some("/root".to_owned()),
                exec: Some(GuestExec {
                    script,
                    args: Vec::new(),
                }),
            },
        )
        .ok()?;
        let output = command(&plan).output().ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        if !text.contains(SENTINEL) {
            return None;
        }
        clean_line(text.lines().next().unwrap_or_default(), 120)
    })
    .await
    .unwrap_or(None)
}

fn command(plan: &crate::shell::ExecPlan) -> Command {
    let mut cmd = Command::new(plan.program.to_string_lossy().as_ref());
    cmd.args(cstrings_to_args(&plan.argv).iter().skip(1));
    cmd.env_clear();
    for pair in cstrings_to_args(&plan.envp) {
        if let Some((key, value)) = pair.split_once('=') {
            cmd.env(key, value);
        }
    }
    cmd
}

fn blocking_install(
    id: HarnessId,
    launcher: &ShellLauncher,
    tx: UnboundedSender<AuxEvent>,
) -> bool {
    let plan = match build_exec_plan(
        launcher,
        &LaunchOptions {
            no_seccomp: false,
            cols: 100,
            rows: 30,
            workspace: None,
            guest_cwd: Some("/root".to_owned()),
            exec: Some(GuestExec {
                script: install_script(id),
                args: Vec::new(),
            }),
        },
    ) {
        Ok(plan) => plan,
        Err(err) => {
            send_line(&tx, id, format!("install setup failed: {err}"));
            finish(&tx, id, false);
            return false;
        }
    };
    let mut child = match command(&plan)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            send_line(&tx, id, format!("install failed: {err}"));
            finish(&tx, id, false);
            return false;
        }
    };
    let mut ok = false;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.contains(SENTINEL) {
                ok = true;
                break;
            }
            send_line(&tx, id, line);
        }
    }
    // The Android reaper may steal this child's exit code; the sentinel is the
    // only success signal. Best-effort wait avoids host test zombies.
    let _ = child.wait();
    finish(&tx, id, ok);
    ok
}

/// Report completion on every path so the UI never stays stuck in `Installing`.
fn finish(tx: &UnboundedSender<AuxEvent>, id: HarnessId, ok: bool) {
    let _ = tx.send(AuxEvent::HarnessInstallFinished { id, ok });
}

fn send_line(tx: &UnboundedSender<AuxEvent>, id: HarnessId, raw: String) {
    if let Some(line) = clean_line(&raw, 300) {
        let _ = tx.send(AuxEvent::HarnessLog(HarnessLog { id, line }));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::command;
    use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

    #[test]
    fn commands_never_inherit_host_environment() {
        let launcher = ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        };
        let plan = build_exec_plan(
            &launcher,
            &LaunchOptions {
                no_seccomp: false,
                cols: 80,
                rows: 24,
                workspace: None,
                guest_cwd: None,
                exec: Some(GuestExec {
                    script: "echo hi".to_owned(),
                    args: Vec::new(),
                }),
            },
        )
        .unwrap();
        let cmd = command(&plan);
        // The plan supplies a fixed, controlled PATH; no host variables leak.
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs
            .iter()
            .any(|(key, value)| key == &"PATH"
                && *value == Some(std::ffi::OsStr::new("/usr/bin:/bin"))));
        assert!(envs
            .iter()
            .all(|(key, _)| matches!(key.to_str(), Some("PATH" | "HOME" | "TERM" | "COLORTERM"))));
        assert_eq!(cmd.get_program(), "/bin/sh");
    }
}
