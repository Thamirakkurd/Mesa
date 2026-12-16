//! Per-turn Git checkpoints: pre/post refs, deterministic auto-commit and revert.
//!
//! Every git invocation runs inside the Ubuntu PRoot guest on a blocking
//! thread. Only non-secret counts and ref names reach the UI; no full file
//! content is ever persisted in SQLite.

use mesa_proto::{ClientBody, DaemonBody, DiffFile, TurnCheckpointSummary, TurnDiff};
use tokio::sync::oneshot;

use super::{PendingCheckpoint, Session};
use crate::conv_writer::ConvCmd;
use crate::git::checkpoint::{self, GitContext};

impl Session {
    /// Guest git context; absent until the Ubuntu rootfs is available.
    fn git_context(&self) -> Option<GitContext> {
        let launcher = self.shared.launcher()?;
        Some(GitContext::new(launcher, self.shared.workspace_root()))
    }

    /// Capture the exact working tree before a turn starts editing files.
    pub(super) async fn begin_checkpoint(&self, message_id: &str) -> Option<PendingCheckpoint> {
        let ctx = self.git_context()?;
        let project_id = self.active_project_id().await?;
        let dir = self.active_project_dir().await?;
        let project_dir = ctx.workspace().join(dir);
        if !project_dir.join(".git").exists() {
            return None;
        }
        let ref_name = format!("pre-{}", safe_ref_part(message_id));
        let closure_dir = project_dir.clone();
        let pre_ref = tokio::task::spawn_blocking(move || {
            checkpoint::capture_tree_snapshot(&ctx, &closure_dir, &ref_name)
        })
        .await
        .ok()?
        .ok()?;
        Some(PendingCheckpoint {
            project_id,
            project_dir,
            pre_ref,
        })
    }

    /// Record the post-turn tree, diff stats and optional deterministic commit.
    pub(super) async fn finish_checkpoint(
        &mut self,
        pending: PendingCheckpoint,
        message_id: &str,
        session_id: &str,
        prompt_hint: &str,
    ) {
        let Some(ctx) = self.git_context() else {
            return;
        };
        let post_ref = match capture_post(&ctx, &pending.project_dir, message_id).await {
            Some(sha) => sha,
            None => return,
        };
        let stats = diff_stats(&ctx, &pending.project_dir, &pending.pre_ref, &post_ref).await;
        let stats = match stats {
            Some(value) => value,
            None => return,
        };
        let should_commit =
            stats.files_changed > 0 && self.auto_commit_enabled(&pending.project_id).await;
        let commit_sha = if should_commit {
            let message =
                commit_message_for(&stats, prompt_hint, self.quota_settings.llm_commit_messages);
            commit_changes(&ctx, &pending.project_dir, &message, &stats.file_paths)
                .await
                .unwrap_or_default()
        } else {
            String::new()
        };
        let summary = TurnCheckpointSummary {
            message_id: message_id.to_owned(),
            session_id: session_id.to_owned(),
            files_changed: stats.files_changed,
            insertions: stats.insertions,
            deletions: stats.deletions,
            auto_commit_sha: commit_sha,
            reverted: false,
        };
        self.conv(ConvCmd::UpsertCheckpoint {
            checkpoint: summary.clone(),
            session_id: session_id.to_owned(),
            project_id: pending.project_id,
            pre_ref: pending.pre_ref,
            post_ref,
        });
        self.checkpoints.retain(|row| row.message_id != message_id);
        self.checkpoints.push(summary.clone());
        self.emit(DaemonBody::TurnCheckpointUpdated(summary)).await;
    }

    /// Hydrate the persisted global default; otherwise it resets to off on boot.
    pub(super) async fn load_auto_commit(&mut self) {
        if let Some(data) = self.load_app_data().await {
            self.auto_commit_global = data.auto_commit_global;
        }
    }

    /// Resolve the effective auto-commit setting for one project.
    async fn auto_commit_enabled(&self, project_id: &str) -> bool {
        let data = self.load_app_data().await;
        data.and_then(|value| {
            value
                .projects
                .into_iter()
                .find(|project| project.id == project_id)
                .and_then(|project| project.auto_commit)
        })
        .unwrap_or(self.auto_commit_global)
    }

    /// Dispatch checkpoint control bodies.
    pub(super) async fn on_checkpoint_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::SetAutoCommitGlobal { enabled } => {
                self.auto_commit_global = enabled;
                self.conv(ConvCmd::SetAutoCommitGlobal { enabled });
                self.emit_setting_patch("auto_commit_global", enabled.to_string())
                    .await;
            }
            ClientBody::SetProjectAutoCommit { project_id, mode } => {
                let patch_id = project_id.clone();
                self.conv(ConvCmd::SetProjectAutoCommit { project_id, mode });
                self.emit_project_updated_patch(&patch_id).await;
            }
            ClientBody::LoadTurnDiff { message_id } => self.load_diff(&message_id).await,
            ClientBody::RevertTurnCheckpoint { message_id } => self.revert_turn(&message_id).await,
            _ => {}
        }
    }

    /// Read the pre/post refs and owning project of one completed turn.
    async fn checkpoint_refs(&self, message_id: &str) -> Option<(String, String, String)> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::LoadCheckpointRefs {
            message_id: message_id.to_owned(),
            reply,
        });
        receiver.await.ok()?.ok()?
    }

    /// Resolve a checkpoint's project id to its on-disk folder. The folder is
    /// `root_path`, never the `proj-…` id stored on the checkpoint row.
    async fn repo_dir_for_checkpoint(
        &self,
        ctx: &GitContext,
        project_id: &str,
    ) -> Option<std::path::PathBuf> {
        let data = self.load_app_data().await?;
        let root_path = data
            .projects
            .into_iter()
            .find(|project| project.id == project_id)
            .map(|project| project.root_path)?;
        Some(ctx.workspace().join(root_path))
    }

    /// Emit a bounded unified diff for the mobile diff sheet.
    async fn load_diff(&self, message_id: &str) {
        let Some((pre, post, project_id)) = self.checkpoint_refs(message_id).await else {
            self.emit_notice("git", false, "No checkpoint for this turn")
                .await;
            return;
        };
        let Some(ctx) = self.git_context() else {
            return;
        };
        let Some(repo) = self.repo_dir_for_checkpoint(&ctx, &project_id).await else {
            self.emit_notice("git", false, "No checkpoint for this turn")
                .await;
            return;
        };
        let result = tokio::task::spawn_blocking(move || {
            checkpoint::load_unified_diff(&ctx, &repo, &pre, &post)
        })
        .await;
        let files: Vec<DiffFile> = match result {
            Ok(Ok(files)) => files
                .into_iter()
                .map(|file| DiffFile {
                    path: file.path,
                    status: file.status,
                    insertions: file.insertions,
                    deletions: file.deletions,
                    hunks: file.hunks,
                    truncated: file.truncated,
                })
                .collect(),
            _ => {
                self.emit_notice("git", false, "Could not load the turn diff")
                    .await;
                return;
            }
        };
        self.emit(DaemonBody::TurnDiff(TurnDiff {
            message_id: message_id.to_owned(),
            files,
        }))
        .await;
    }

    /// Restore the exact pre-turn working tree after an inline confirmation.
    async fn revert_turn(&mut self, message_id: &str) {
        let Some((pre, post, project_id)) = self.checkpoint_refs(message_id).await else {
            self.emit_notice("git", false, "No checkpoint for this turn")
                .await;
            return;
        };
        let Some(ctx) = self.git_context() else {
            return;
        };
        let Some(repo) = self.repo_dir_for_checkpoint(&ctx, &project_id).await else {
            self.emit_notice("git", false, "Could not revert this turn")
                .await;
            return;
        };
        let result = tokio::task::spawn_blocking(move || {
            checkpoint::revert_to_checkpoint(&ctx, &repo, &pre, &post)
        })
        .await;
        let failure = match result {
            Ok(Ok(())) => None,
            Ok(Err(reason)) => Some(reason),
            Err(err) => Some(format!("revert task failed: {err}")),
        };
        if let Some(reason) = failure {
            // Never claim success: the checkpoint stays un-reverted and the
            // reason (conflict, unsafe path, I/O failure) is shown verbatim.
            self.emit_notice(
                "git",
                false,
                &format!("Could not revert this turn: {reason}"),
            )
            .await;
            return;
        }
        self.conv(ConvCmd::MarkCheckpointReverted {
            message_id: message_id.to_owned(),
        });
        if let Some(row) = self
            .checkpoints
            .iter_mut()
            .find(|row| row.message_id == message_id)
        {
            row.reverted = true;
        }
        self.emit_notice("git", true, "Turn reverted").await;
        self.send_app_snapshot().await;
    }
}

/// Keep checkpoint ref names inside a safe, git-compatible character set.
fn safe_ref_part(value: &str) -> String {
    let filtered: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if filtered.is_empty() {
        "unknown".to_owned()
    } else {
        filtered
    }
}

async fn capture_post(
    ctx: &GitContext,
    repo: &std::path::Path,
    message_id: &str,
) -> Option<String> {
    let ref_name = format!("post-{}", safe_ref_part(message_id));
    let ctx = ctx.clone();
    let path = repo.to_path_buf();
    tokio::task::spawn_blocking(move || checkpoint::capture_tree_snapshot(&ctx, &path, &ref_name))
        .await
        .ok()?
        .ok()
}

async fn diff_stats(
    ctx: &GitContext,
    repo: &std::path::Path,
    pre: &str,
    post: &str,
) -> Option<checkpoint::DiffStats> {
    let ctx = ctx.clone();
    let path = repo.to_path_buf();
    let (pre, post) = (pre.to_owned(), post.to_owned());
    tokio::task::spawn_blocking(move || checkpoint::diff_stats(&ctx, &path, &pre, &post))
        .await
        .ok()?
        .ok()
}

/// Auto-commit message for one finished turn. The Quota Saver default is
/// the deterministic stat-only message (zero model tokens); with
/// `llm_commit_messages` on, the existing prompt-derived deterministic
/// message is kept instead, so a checkpoint never blocks on a provider
/// round-trip after the turn has already finished.
fn commit_message_for(
    stats: &checkpoint::DiffStats,
    prompt_hint: &str,
    prompt_derived: bool,
) -> String {
    if prompt_derived {
        checkpoint::deterministic_commit_message(
            prompt_hint,
            &stats.file_paths,
            stats.insertions,
            stats.deletions,
        )
    } else {
        crate::provider::quota::commit_message_from_stat(&stat_text(stats))
    }
}

/// Rebuild the `git diff --stat` text the counts came from, for
/// [`crate::provider::quota::commit_message_from_stat`].
fn stat_text(stats: &checkpoint::DiffStats) -> String {
    let mut lines: Vec<String> = stats
        .file_paths
        .iter()
        .map(|path| format!(" {path} | 1 +"))
        .collect();
    let noun = if stats.files_changed == 1 {
        "file"
    } else {
        "files"
    };
    lines.push(format!(
        " {} {noun} changed, {} insertions(+), {} deletions(-)",
        stats.files_changed, stats.insertions, stats.deletions
    ));
    lines.join("\n")
}

async fn commit_changes(
    ctx: &GitContext,
    repo: &std::path::Path,
    message: &str,
    paths: &[String],
) -> Option<String> {
    let ctx = ctx.clone();
    let path = repo.to_path_buf();
    let (message, paths) = (message.to_owned(), paths.to_vec());
    tokio::task::spawn_blocking(move || {
        checkpoint::auto_commit_changes(&ctx, &path, &message, &paths)
    })
    .await
    .ok()?
    .ok()?
}
