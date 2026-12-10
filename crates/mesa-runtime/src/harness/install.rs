//! Managed harness installation inside the Ubuntu PRoot guest.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use mesa_proto::{HarnessId, HarnessLog};
use tokio::sync::mpsc::UnboundedSender;

use super::ansi::clean_line;
use super::auth::{parse_status, status_script};
use super::spec::{
    install_script, npm_latest_script, npm_package, update_script, version_script, InstallKind,
    SENTINEL,
};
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
    let script = install_script(id);
    tokio::task::spawn_blocking(move || blocking_run(id, &launcher, tx, script, "install"))
        .await
        .unwrap_or(false)
}

/// Update one installed harness in place, streaming its log lines exactly
/// like an install. Returns true only on the in-band sentinel.
pub(crate) async fn update(
    id: HarnessId,
    launcher: &ShellLauncher,
    tx: UnboundedSender<AuxEvent>,
    kind: InstallKind,
) -> bool {
    let launcher = launcher.clone();
    let script = update_script(id, kind);
    tokio::task::spawn_blocking(move || blocking_run(id, &launcher, tx, script, "update"))
        .await
        .unwrap_or(false)
}

/// Host-side install-kind detection for Claude's update command: the native
/// installer links `~/.local/bin/claude` into `~/.local/share/claude/…`,
/// while an npm global shim resolves into `node_modules`. Everything else
/// (and any unreadable link) is `Unknown`, where the script re-detects.
pub fn detect_install_kind(rootfs: &Path, id: HarnessId) -> InstallKind {
    if id != HarnessId::Claude {
        return InstallKind::Unknown;
    }
    let Ok(target) = fs::read_link(rootfs.join("root/.local/bin/claude")) else {
        return InstallKind::Unknown;
    };
    let text = target.to_string_lossy();
    if text.contains(".local/share/claude") || text.contains("claude/versions") {
        InstallKind::Native
    } else if text.contains("node_modules") {
        InstallKind::Npm
    } else {
        InstallKind::Unknown
    }
}

/// Non-blocking "update available" probe for npm-managed harnesses.
///
/// Asks the registry for the package's latest version and compares it with
/// the installed `--version` line. `None` (no package, no version, registry
/// unreachable) simply leaves the Refresh row unchanged.
pub async fn probe_update_available(
    launcher: &ShellLauncher,
    id: HarnessId,
    current_version: &str,
) -> Option<bool> {
    let package = npm_package(id)?;
    let current = current_version.trim().to_owned();
    if current.is_empty() {
        return None;
    }
    let launcher = launcher.clone();
    let script = npm_latest_script(package);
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
                extra_env: Vec::new(),
            },
        )
        .ok()?;
        let output = command(&plan).output().ok()?;
        let latest = parse_npm_latest_version(&output.stdout)?;
        Some(version_is_newer(&current, &latest))
    })
    .await
    .ok()
    .flatten()
}

/// Latest registry version from a probe reply; the sentinel proves it ran.
pub fn parse_npm_latest_version(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    if !text.contains(SENTINEL) {
        return None;
    }
    for line in text.lines() {
        for token in line.split_whitespace() {
            if let Some(tuple) = version_tuple(token) {
                if tuple.len() >= 2 {
                    return Some(
                        tuple
                            .iter()
                            .map(u64::to_string)
                            .collect::<Vec<_>>()
                            .join("."),
                    );
                }
            }
        }
    }
    None
}

/// True when `latest` is a strictly newer version than `current`.
pub fn version_is_newer(current: &str, latest: &str) -> bool {
    let (Some(current), Some(latest)) = (version_tuple(current), version_tuple(latest)) else {
        return false;
    };
    let len = current.len().max(latest.len());
    for index in 0..len {
        let left = current.get(index).copied().unwrap_or(0);
        let right = latest.get(index).copied().unwrap_or(0);
        match right.cmp(&left) {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }
    false
}

/// Numeric dotted tuple of the first version-looking token (`v1.2.3-beta`
/// becomes `[1, 2, 3]`); `None` when the text carries no digits at all.
fn version_tuple(text: &str) -> Option<Vec<u64>> {
    let start = text.find(|ch: char| ch.is_ascii_digit())?;
    let token: String = text[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    let tuple: Vec<u64> = token
        .split('.')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    (!tuple.is_empty()).then_some(tuple)
}

/// Run a version probe wrapped in the success sentinel. Probe output is
/// internal only: it is never forwarded to the UI as a `HarnessLog`.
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
                extra_env: Vec::new(),
            },
        )
        .ok()?;
        let output = command(&plan).output().ok()?;
        probe_version_line(&output.stdout)
    })
    .await
    .unwrap_or(None)
}

/// Run the bounded CLI status probe. Unlike `probe_version`, the result is a
/// tri-state: `None` means inconclusive (never read as authenticated). Output
/// is internal only and is never forwarded to the UI as a `HarnessLog`.
pub async fn probe_auth_status(launcher: &ShellLauncher, id: HarnessId) -> Option<bool> {
    let launcher = launcher.clone();
    let script = status_script(id);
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
                extra_env: Vec::new(),
            },
        )
        .ok()?;
        let output = command(&plan).output().ok()?;
        parse_status(&output.stdout)
    })
    .await
    .unwrap_or(None)
}

/// Accept only a real version line. Shell errors and the guard's own notice
/// are discarded so a quiet probe can never pollute the Setup log or version.
fn probe_version_line(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    if !text.contains(SENTINEL) {
        return None;
    }
    let first = text.lines().next().unwrap_or_default().trim();
    if first.is_empty()
        || first == SENTINEL
        || first.contains("not found")
        || first.contains("No such file")
        || first.contains("not installed")
    {
        return None;
    }
    clean_line(first, 120)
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

fn blocking_run(
    id: HarnessId,
    launcher: &ShellLauncher,
    tx: UnboundedSender<AuxEvent>,
    script: String,
    verb: &str,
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
                script,
                args: Vec::new(),
            }),
            extra_env: Vec::new(),
        },
    ) {
        Ok(plan) => plan,
        Err(err) => {
            send_line(&tx, id, format!("{verb} setup failed: {err}"));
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
            send_line(&tx, id, format!("{verb} failed: {err}"));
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
        let _ = tx.send(AuxEvent::HarnessLog(HarnessLog {
            id,
            line,
            screen: false,
        }));
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        command, detect_install_kind, parse_npm_latest_version, probe_version_line,
        version_is_newer, SENTINEL,
    };
    use crate::harness::spec::InstallKind;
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
                extra_env: Vec::new(),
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

    #[test]
    fn npm_latest_parsing_requires_the_sentinel_and_a_version() {
        let ok = format!("1.4.2\n{SENTINEL}\n");
        assert_eq!(
            parse_npm_latest_version(ok.as_bytes()).as_deref(),
            Some("1.4.2")
        );
        let noisy = format!("npm warn old lockfile\nv2.0.0-beta.1\n{SENTINEL}\n");
        assert_eq!(
            parse_npm_latest_version(noisy.as_bytes()).as_deref(),
            Some("2.0.0")
        );
        assert_eq!(parse_npm_latest_version(b"1.4.2\n"), None);
        assert_eq!(parse_npm_latest_version(b"no version here\n"), None);
        assert!(version_is_newer("1.2.3", "1.2.4"));
        assert!(version_is_newer("claude 1.9.9 (abc)", "2.0.0"));
        assert!(version_is_newer("v1.2", "1.2.1"));
        assert!(!version_is_newer("1.2.4", "1.2.4"));
        assert!(!version_is_newer("2.0.0", "1.9.9"));
        assert!(!version_is_newer("", "1.0.0"));
    }

    #[test]
    fn claude_install_kind_follows_the_local_bin_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(
            detect_install_kind(root, mesa_proto::HarnessId::Claude),
            InstallKind::Unknown
        );
        let bin = root.join("root/.local/bin/claude");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/root/.local/share/claude/versions/2.0.0", &bin).unwrap();
        assert_eq!(
            detect_install_kind(root, mesa_proto::HarnessId::Claude),
            InstallKind::Native
        );
        std::fs::remove_file(&bin).unwrap();
        std::os::unix::fs::symlink(
            "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            &bin,
        )
        .unwrap();
        assert_eq!(
            detect_install_kind(root, mesa_proto::HarnessId::Claude),
            InstallKind::Npm
        );
        assert_eq!(
            detect_install_kind(root, mesa_proto::HarnessId::Deepseek),
            InstallKind::Unknown
        );
    }

    #[test]
    fn probe_lines_reject_shell_errors_and_keep_versions() {
        let ok = format!("agy 1.2.3\n{SENTINEL}\n");
        assert_eq!(
            probe_version_line(ok.as_bytes()).as_deref(),
            Some("agy 1.2.3")
        );
        for bad in [
            format!("{SENTINEL}\n"),
            format!("\n{SENTINEL}\n"),
            format!("sh: 1: agy: not found\n{SENTINEL}\n"),
            format!("/bin/sh: /root/.local/bin/agy: No such file or directory\n{SENTINEL}\n"),
            format!("agy is not installed\n{SENTINEL}\n"),
            "agy 1.2.3\n".to_owned(),
        ] {
            assert_eq!(probe_version_line(bad.as_bytes()), None, "{bad}");
        }
    }
}
