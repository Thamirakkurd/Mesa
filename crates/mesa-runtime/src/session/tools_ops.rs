//! Guest developer-tools commands, serialized behind the shared guest job mutex.
//!
//! Probes and installs run in detached tasks with hard timeouts: the actor must
//! never stall while `apt` or `rustup` is busy inside PRoot. Only the resulting
//! non-secret status rows reach the UI.

use std::process::Stdio;
use std::time::Duration;

use mesa_proto::{ClientBody, DaemonBody, DevToolInfo};

use super::Session;
use crate::devtools;
use crate::shell::{build_exec_plan, ExecPlan, GuestExec, LaunchOptions, ShellLauncher};

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);

impl Session {
    /// Dispatch the developer-tools control bodies.
    pub(super) async fn on_devtools_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::RefreshDevTools => self.refresh_dev_tools().await,
            ClientBody::InstallDevTool { id } => self.install_dev_tool(&id).await,
            _ => {}
        }
    }

    /// Start a detached probe and publish its non-secret status when it lands.
    pub(super) async fn refresh_dev_tools(&mut self) {
        let Some(launcher) = self.shared.launcher() else {
            self.dev_tools = pending_tools(false);
            self.emit(DaemonBody::DevToolsUpdated(self.dev_tools.clone()))
                .await;
            return;
        };
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let tools = probe_tools(&launcher).await;
            let _ = tx.send(super::AuxEvent::DevToolsProbed(tools));
        });
    }

    /// Install one tool in a detached task, serialized behind the guest lock.
    async fn install_dev_tool(&mut self, id: &str) {
        let Some(script) = devtools::install_script(id) else {
            self.emit_notice("devtools", false, "Unknown developer tool")
                .await;
            return;
        };
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("devtools", false, "Ubuntu guest is not ready")
                .await;
            return;
        };
        if !self.has_storage(300, "devtools").await {
            return;
        }
        let id_owned = id.to_owned();
        let jobs = self.shared.guest_jobs();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let guard = jobs.lock_for_install().await;
            let ok = run_install(&launcher, &script).await;
            drop(guard);
            let _ = tx.send(super::AuxEvent::DevToolInstalled { id: id_owned, ok });
        });
    }

    /// Apply a detached probe result on the actor thread.
    pub(super) async fn on_devtool_result(&mut self, tools: Vec<DevToolInfo>) {
        self.dev_tools = tools;
        self.emit(DaemonBody::DevToolsUpdated(self.dev_tools.clone()))
            .await;
        // `whisper-cli` may have been installed by hand in the guest since
        // the last probe; the Whisper voice toggle only appears once the
        // detection says it is there.
        self.refresh_whisper_detection();
    }

    /// Apply a detached install result on the actor thread.
    pub(super) async fn on_devtool_installed(&mut self, id: &str, ok: bool) {
        if ok {
            self.emit_notice("devtools", true, format!("{id} installed or updated"))
                .await;
            self.refresh_dev_tools().await;
            self.refresh_whisper_detection();
        } else {
            self.emit_notice("devtools", false, format!("{id} install failed"))
                .await;
        }
    }
}

/// Run the quiet batched probe script and parse its in-band table.
async fn probe_tools(launcher: &ShellLauncher) -> Vec<DevToolInfo> {
    let raw = guest_output(launcher, &devtools::probe_all_script(), PROBE_TIMEOUT, None).await;
    raw.map(|raw| devtools::parse_probe_output(&String::from_utf8_lossy(&raw)))
        .unwrap_or_else(|| pending_tools(false))
}

/// Run one install script, accepting only its in-band success sentinel.
async fn run_install(launcher: &ShellLauncher, script: &str) -> bool {
    guest_output(launcher, script, INSTALL_TIMEOUT, None)
        .await
        .map(|out| String::from_utf8_lossy(&out).contains("MESA_DEVTOOLS_OK"))
        .unwrap_or(false)
}

/// Execute a quiet guest script under a hard timeout, killing it on drop.
///
/// `workspace` bind-mounts the tree at `/workspace` when the script reads
/// guest paths there (attachments); dev-tool probes need no bind.
pub(super) async fn guest_output(
    launcher: &ShellLauncher,
    script: &str,
    timeout: Duration,
    workspace: Option<std::path::PathBuf>,
) -> Option<Vec<u8>> {
    guest_output_full(launcher, script, timeout, workspace)
        .await
        .map(|(stdout, _stderr)| stdout)
}

/// Like [`guest_output`] but keeps stderr too, for installers whose failure
/// diagnostics (apt, curl) land there. Returns `(stdout, stderr)`.
pub(super) async fn guest_output_full(
    launcher: &ShellLauncher,
    script: &str,
    timeout: Duration,
    workspace: Option<std::path::PathBuf>,
) -> Option<(Vec<u8>, Vec<u8>)> {
    guest_output_in(launcher, script, timeout, workspace, "/root", Vec::new()).await
}

/// Like [`guest_output_full`], started in the folder `cwd` of the guest.
pub(super) async fn guest_output_in(
    launcher: &ShellLauncher,
    script: &str,
    timeout: Duration,
    workspace: Option<std::path::PathBuf>,
    cwd: &str,
    extra_env: Vec<(String, String)>,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let plan = build_exec_plan(
        launcher,
        &LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace,
            guest_cwd: Some(cwd.to_owned()),
            exec: Some(GuestExec {
                script: script.to_owned(),
                args: Vec::new(),
            }),
            extra_env,
        },
    )
    .ok()?;
    let mut cmd = guest_command(&plan);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .ok()?
        .ok()?;
    Some((output.stdout, output.stderr))
}

/// Build a host process from a guest exec plan with a clean environment.
fn guest_command(plan: &ExecPlan) -> tokio::process::Command {
    let mut cmd = plan.into_tokio_command(&[]);
    cmd.stdin(Stdio::null());
    cmd.kill_on_drop(true);
    cmd
}

/// Placeholder status while the guest is unavailable or a probe is pending.
fn pending_tools(busy: bool) -> Vec<DevToolInfo> {
    devtools::tool_specs()
        .into_iter()
        .map(|spec| DevToolInfo {
            id: spec.id.to_owned(),
            name: spec.name.to_owned(),
            description: spec.description.to_owned(),
            installed: false,
            version: String::new(),
            busy,
        })
        .collect()
}
