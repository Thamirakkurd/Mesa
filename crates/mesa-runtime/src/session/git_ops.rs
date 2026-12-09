//! Session-side git commands and PAT lifecycle.
//!
//! Only the boolean `has_git_pat` is published; the token itself stays in the
//! daemon's in-memory vault and the AndroidKeyStore-backed host storage.

use mesa_proto::GitOp;

use super::{AuxEvent, Session};
use crate::git::run_git;

impl Session {
    /// Store or clear the GitHub PAT through the host key vault.
    pub(super) async fn set_git_pat(&self, pat: String) {
        let token = pat.trim().to_owned();
        self.shared.set_provider_key("git_pat", &token);
        if let Err(err) = self
            .shared
            .transport
            .persist_provider_key("git_pat", &token)
        {
            log::error!("git PAT persistence failed: {err}");
        }
        let message = if token.is_empty() {
            "GitHub token cleared"
        } else {
            "GitHub token saved in AndroidKeyStore"
        };
        self.emit_notice("git", true, message).await;
        self.send_app_snapshot().await;
    }

    /// Run one git operation in the active project's guest workspace.
    pub(super) async fn git_command(&self, project_id: String, op: GitOp) {
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("git", false, "Shell launcher is not configured")
                .await;
            return;
        };
        let data = self.load_app_data().await.unwrap_or_default();
        let root = data
            .projects
            .into_iter()
            .find(|project| project.id == project_id)
            .map(|project| project.root_path);
        let token = self
            .shared
            .provider_key("git_pat")
            .filter(|value| !value.is_empty());
        let workspace = self.shared.workspace_root();
        let op_name = op.name().to_owned();
        let tx = self.aux_tx.clone();
        tokio::task::spawn_blocking(move || {
            match run_git(&launcher, &workspace, root.as_deref(), op, token.as_deref()) {
                Ok(result) => {
                    let _ = tx.send(AuxEvent::GitResult(result));
                }
                Err(err) => {
                    let _ = tx.send(AuxEvent::Notice {
                        scope: "git".to_owned(),
                        ok: false,
                        text: format!("{op_name}: {err}"),
                    });
                }
            }
        });
    }
}
