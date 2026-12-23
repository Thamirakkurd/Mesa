//! Session-side Ubuntu bootstrap and guest toolchain installation.
//!
//! Network and subprocess work lives in spawned tasks; the actor only applies
//! small, non-secret results through [`AuxEvent`].

use std::path::PathBuf;

use mesa_proto::{DaemonBody, RootfsProgress, RootfsStage};

use super::{AuxEvent, Session};
use crate::shell::{build_exec_plan, LaunchOptions};
use crate::ubuntu::{cstrings_to_args, failed_progress, run_guest_script, TOOLCHAIN_SCRIPT};

impl Session {
    /// Start (or resume) the Ubuntu download without blocking the actor.
    ///
    /// The host asks for this several times while the app starts. Two setups at once
    /// would unpack into the same folder and break each other, so one is enough.
    pub(super) fn ensure_ubuntu(&self, force: bool) {
        static SETUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let tx = self.aux_tx.clone();
        let data_dir = self.shared.data_dir().to_path_buf();
        tokio::spawn(async move {
            let _setup = if force {
                SETUP.lock().await
            } else {
                match SETUP.try_lock() {
                    Ok(setup) => setup,
                    Err(_) => return,
                }
            };
            let result = crate::ubuntu::ensure_ubuntu(&data_dir, force, |progress| {
                let _ = tx.send(AuxEvent::RootfsProgress(progress));
            })
            .await;
            if let Err(err) = result {
                log::error!("Ubuntu bootstrap failed: {err}");
                let _ = tx.send(AuxEvent::RootfsProgress(failed_progress(&err)));
                let _ = tx.send(AuxEvent::Notice {
                    scope: "ubuntu".to_owned(),
                    ok: false,
                    text: err,
                });
            }
        });
    }

    /// Publish one progress frame; switch the guest to Ubuntu once it is ready.
    pub(super) async fn on_rootfs_progress(&mut self, progress: RootfsProgress) {
        let stage_changed = self.rootfs.stage != progress.stage;
        self.rootfs = progress.clone();
        self.emit(DaemonBody::RootfsProgress(progress.clone()))
            .await;
        if progress.stage == RootfsStage::Ready {
            self.shared.activate_ubuntu_rootfs();
            if stage_changed {
                // A fresh Ubuntu tree receives the registry immediately.
                self.sync_mcp_configs().await;
                self.try_fast_ubuntu(false).await;
            }
        }
        if stage_changed {
            self.send_app_snapshot().await;
        }
    }

    /// Install git/curl/ripgrep/node in the live Ubuntu guest.
    pub(super) async fn install_toolchain(&self) {
        self.emit_notice("ubuntu", true, "Installing guest toolchain…")
            .await;
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("ubuntu", false, "Shell launcher is not configured")
                .await;
            return;
        };
        let options = LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace: Some(self.shared.workspace_root()),
            guest_cwd: Some("/workspace".to_owned()),
            exec: None,
            extra_env: Vec::new(),
        };
        let plan = match build_exec_plan(&launcher, &options) {
            Ok(plan) => plan,
            Err(err) => {
                self.emit_notice("ubuntu", false, format!("Guest setup failed: {err}"))
                    .await;
                return;
            }
        };
        let program = PathBuf::from(plan.program.to_string_lossy().into_owned());
        // argv[0] is the PRoot binary already passed to Command::new.
        let args: Vec<String> = cstrings_to_args(&plan.argv).into_iter().skip(1).collect();
        let envp = plan.envp;
        let tx = self.aux_tx.clone();
        let jobs = self.shared.guest_jobs();
        tokio::spawn(async move {
            let _guard = jobs.lock_for_install().await;
            let _ = tokio::task::spawn_blocking(move || {
                let result = run_guest_script(&program, &args, &envp, TOOLCHAIN_SCRIPT);
                let (ok, text) = match result {
                    Ok((code, output)) => (
                        code == 0 && output.contains("MESA_TOOLCHAIN_OK"),
                        format!("exit {code}: {output}"),
                    ),
                    Err(err) => (false, err),
                };
                let _ = tx.send(AuxEvent::ToolchainDone { ok, text });
            })
            .await;
        });
    }
}
