//! Session-side git commands and PAT lifecycle.
//!
//! Only the boolean `has_git_pat` is published; the token itself stays in the
//! daemon's in-memory vault and the AndroidKeyStore-backed host storage.

use mesa_proto::GitOp;

use super::{AuxEvent, Session};
use crate::git::{repo_name_from_url, run_git};

impl Session {
    /// Store or clear the GitHub PAT through the host key vault.
    pub(super) async fn set_git_pat(&mut self, pat: String) {
        let token = pat.trim().to_owned();
        self.shared.set_provider_key("git_pat", &token);
        // Mirror into the pilot CI tools (set and clear both land here; the
        // startup vault load mirrors through `Shared::set_provider_key`).
        self.shared.pilot().set_github_token(&token);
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
        if token.is_empty() {
            self.github_username.clear();
            self.conv(crate::conv_writer::ConvCmd::SetMeta {
                key: "github_username".to_owned(),
                value: None,
            });
        }
        self.emit_setting_patch("has_git_pat", (!token.is_empty()).to_string())
            .await;
        if token.is_empty() {
            self.emit_setting_patch("github_username", "\"\"".to_owned())
                .await;
        }
        if !token.is_empty() {
            // The same vault token feeds vroot git, the CI watcher and the
            // updater; resolve the login + repo list right away.
            self.spawn_github_repos_fetch();
        }
    }

    /// Run one git operation in a project's guest workspace.
    ///
    /// `Clone` is allowed from General: when no project is selected (or the id
    /// is stale) it creates and selects a project named after the repository.
    /// Every other operation requires a real project so a tap never no-ops.
    pub(super) async fn git_command(&mut self, project_id: String, op: GitOp) {
        let op_name = op.name().to_owned();
        if let GitOp::Tag { name, .. } = &op {
            if !crate::git::valid_tag_name(name) {
                self.emit_notice("git", false, "That tag name is not valid")
                    .await;
                return;
            }
        }
        let data = self.load_app_data().await.unwrap_or_default();
        let mut root = data
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .map(|project| project.root_path.clone());
        if root.is_none() {
            let GitOp::Clone { url } = &op else {
                self.emit_notice("git", false, "Select a project first")
                    .await;
                return;
            };
            let name = repo_name_from_url(url);
            let Some(summary) = self.create_project_inner(name).await else {
                return;
            };
            root = Some(summary.root_path.clone());
            self.select_project(summary.id).await;
            self.send_app_snapshot().await;
            self.sync_mcp_configs().await;
        }
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("git", false, "Shell launcher is not configured")
                .await;
            return;
        };
        let token = self
            .shared
            .provider_key("git_pat")
            .filter(|value| !value.is_empty());
        let workspace = self.shared.workspace_root();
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
