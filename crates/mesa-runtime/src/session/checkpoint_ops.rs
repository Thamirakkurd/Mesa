//! Per-turn Git checkpoints: pre/post refs, deterministic auto-commit and revert.
//!
//! Every git invocation runs inside the Ubuntu PRoot guest on a blocking
//! thread. Only non-secret counts and ref names reach the UI; no full file
//! content is ever persisted in SQLite.

use mesa_proto::{
    ClientBody, DaemonBody, DiffFile, MessageStatus, TurnCheckpointSummary, TurnDiff,
};
use tokio::sync::oneshot;

use super::turn_target::TurnTarget;
use super::{PendingCheckpoint, Session};
use crate::conv_writer::ConvCmd;
use crate::git::checkpoint::{self, GitContext};

/// How one turn ended, captured by `finalize_gen` before the live state is
/// consumed. Auto-commit is allowed only for a turn that finished cleanly: an
/// interrupted turn keeps its checkpoint (Diff and Revert) but its changes are
/// never staged or committed on the user's behalf.
#[derive(Clone, Copy, Debug)]
pub(super) struct TurnEnding {
    pub(super) status: MessageStatus,
    /// The turn reported an error, whatever the final status says.
    pub(super) errored: bool,
    /// The generation's cancellation token was tripped (Stop, replacement,
    /// session teardown or actor shutdown).
    pub(super) cancelled: bool,
    /// The user stopped the pilot-owned request.
    pub(super) stopped: bool,
    /// The agentic tool loop hit its iteration cap.
    pub(super) capped: bool,
}

impl TurnEnding {
    /// `true` only for a `Complete` turn with no error, Stop, cancellation or
    /// tool-limit stop.
    pub(super) fn allows_auto_commit(&self) -> bool {
        self.status == MessageStatus::Complete
            && !self.errored
            && !self.cancelled
            && !self.stopped
            && !self.capped
    }
}

/// Result of one auto-commit attempt. A clean no-op and a failure are
/// different things: only the latter is reported to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CommitOutcome {
    Committed(String),
    /// The turn's paths were already clean; nothing to commit.
    NoChanges,
    Failed(String),
}

impl Session {
    /// Guest git context; absent until the Ubuntu rootfs is available.
    fn git_context(&self) -> Option<GitContext> {
        let launcher = self.shared.launcher()?;
        Some(GitContext::new(launcher, self.shared.workspace_root()))
    }

    /// Capture the exact working tree before a turn starts editing files.
    ///
    /// Only a turn bound to a real project checkpoints it: General turns have
    /// no project and Draft UI turns edit an isolated copy with its own
    /// private history, so neither may snapshot or auto-commit the real one.
    pub(super) async fn begin_checkpoint(
        &self,
        message_id: &str,
        target: &TurnTarget,
    ) -> Option<PendingCheckpoint> {
        if !target.may_checkpoint() {
            return None;
        }
        let ctx = self.git_context()?;
        let project_id = target.project_id.clone()?;
        let dir = target.root_path.clone()?;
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
        ending: TurnEnding,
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
        // The checkpoint below is always recorded. Only a cleanly finished
        // turn may also commit, and the settings lookup is skipped for any
        // turn that cannot.
        let should_commit = ending.allows_auto_commit()
            && stats.files_changed > 0
            && self.auto_commit_enabled(&pending.project_id).await;
        let mut commit_sha = String::new();
        let mut commit_failure = None;
        if should_commit {
            let message =
                commit_message_for(&stats, prompt_hint, self.quota_settings.llm_commit_messages);
            match commit_changes(&ctx, &pending.project_dir, &message, &stats.file_paths).await {
                CommitOutcome::Committed(sha) => commit_sha = sha,
                CommitOutcome::NoChanges => {}
                CommitOutcome::Failed(reason) => commit_failure = Some(reason),
            }
        }
        // A turn the assistant handed over reports these exact files.
        self.assistant_note_files(message_id, &stats.file_paths);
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
        // After the checkpoint is safely recorded: a failed commit is never
        // silent and never mistaken for "nothing to commit".
        if let Some(reason) = commit_failure {
            let text = format!(
                "Auto-commit failed: {}. Changes stay uncommitted; Diff and Revert work.",
                one_line(&reason, 240)
            );
            self.emit_notice("git", false, text).await;
        }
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
) -> CommitOutcome {
    let ctx = ctx.clone();
    let path = repo.to_path_buf();
    let (message, paths) = (message.to_owned(), paths.to_vec());
    let joined = tokio::task::spawn_blocking(move || {
        checkpoint::auto_commit_changes(&ctx, &path, &message, &paths)
    })
    .await;
    match joined {
        Ok(Ok(Some(sha))) => CommitOutcome::Committed(sha),
        Ok(Ok(None)) => CommitOutcome::NoChanges,
        Ok(Err(reason)) => CommitOutcome::Failed(reason),
        Err(err) => CommitOutcome::Failed(format!("commit task failed: {err}")),
    }
}

/// Collapse whitespace and cap a git diagnostic for a one-line notice.
fn one_line(text: &str, limit: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= limit {
        collapsed
    } else {
        let cut: String = collapsed.chars().take(limit).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{mpsc as std_mpsc, Arc};
    use std::time::Duration;

    use mesa_core::AppData;
    use mesa_proto::{DaemonBody, MessageStatus, TurnCheckpointSummary};
    use tempfile::TempDir;
    use tokio::sync::mpsc;

    use super::{one_line, TurnEnding};
    use crate::conv_writer::ConvCmd;
    use crate::git::checkpoint::{self, GitContext};
    use crate::session::{PendingCheckpoint, Session};
    use crate::shared::Shared;
    use crate::shell::ShellLauncher;
    use crate::transport::RecordingTransport;
    use crate::writer::WriterCmd;

    /// A checkpoint row as the writer thread received it.
    struct Upserted {
        summary: TurnCheckpointSummary,
        pre: String,
        post: String,
    }

    /// What the fake writer thread observed, in arrival order.
    enum Seen {
        AppLoad,
        Upsert(Box<Upserted>),
    }

    /// What one `finish_checkpoint` call produced.
    struct Turn {
        /// Settings lookups made before the checkpoint was written.
        app_loads: usize,
        upserted: Upserted,
        bodies: Vec<DaemonBody>,
    }

    struct Fixture {
        session: Session,
        seen: std_mpsc::Receiver<Seen>,
        outbound: mpsc::Receiver<Vec<u8>>,
        ctx: GitContext,
        repo: PathBuf,
        _data: TempDir,
    }

    fn clean() -> TurnEnding {
        TurnEnding {
            status: MessageStatus::Complete,
            errored: false,
            cancelled: false,
            stopped: false,
            capped: false,
        }
    }

    /// A session wired to a real temp repository (one committed `a.txt`) and a
    /// writer thread that answers settings lookups with the default app data
    /// and reports every checkpoint upsert. `None` when git is unavailable.
    fn fixture(auto_commit: bool) -> Option<Fixture> {
        let data = tempfile::tempdir().expect("tempdir");
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::new(transport, data.path().to_path_buf()));
        shared.set_launcher(ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        });
        let repo = shared.workspace_root().join("proj");
        fs::create_dir_all(&repo).expect("repo dir");
        let ctx = GitContext::new(shared.launcher()?, shared.workspace_root());
        if ctx.run(&repo, None, &["--version"]).is_err() {
            return None;
        }
        ctx.run(&repo, None, &["init", "-q"]).expect("git init");
        ctx.run(&repo, None, &["config", "user.email", "t@example.com"])
            .expect("email");
        ctx.run(&repo, None, &["config", "user.name", "Test"])
            .expect("name");
        fs::write(repo.join("a.txt"), "one\n").expect("a.txt");
        ctx.run(&repo, None, &["add", "-A"]).expect("add");
        ctx.run(&repo, None, &["commit", "-q", "-m", "initial"])
            .expect("commit");

        let (writer_tx, writer_rx) = std_mpsc::channel::<WriterCmd>();
        let (seen_tx, seen) = std_mpsc::channel::<Seen>();
        std::thread::spawn(move || {
            while let Ok(cmd) = writer_rx.recv() {
                let WriterCmd::Conv(cmd) = cmd else {
                    continue;
                };
                match *cmd {
                    ConvCmd::LoadApp { reply } => {
                        let _ = seen_tx.send(Seen::AppLoad);
                        let _ = reply.send(Ok(AppData::default()));
                    }
                    ConvCmd::UpsertCheckpoint {
                        checkpoint,
                        pre_ref,
                        post_ref,
                        ..
                    } => {
                        let _ = seen_tx.send(Seen::Upsert(Box::new(Upserted {
                            summary: checkpoint,
                            pre: pre_ref,
                            post: post_ref,
                        })));
                    }
                    _ => {}
                }
            }
        });
        let (outbound_tx, outbound) = mpsc::channel(64);
        let mut session = Session::new(shared, writer_tx, outbound_tx);
        session.auto_commit_global = auto_commit;
        Some(Fixture {
            session,
            seen,
            outbound,
            ctx,
            repo,
            _data: data,
        })
    }

    impl Fixture {
        fn git(&self, args: &[&str]) -> String {
            self.ctx.run(&self.repo, None, args).expect("git")
        }

        fn head(&self) -> String {
            self.git(&["rev-parse", "HEAD"]).trim().to_owned()
        }

        fn staged(&self) -> String {
            let out = self.git(&["diff", "--cached", "--name-only"]);
            out.trim().to_owned()
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.repo.join(name)).expect("read")
        }

        /// Snapshot, let `edit` change the tree, then finish the checkpoint.
        async fn run_turn(&mut self, edit: impl FnOnce(&Path), ending: TurnEnding) -> Turn {
            let pre = checkpoint::capture_tree_snapshot(&self.ctx, &self.repo, "pre-m1")
                .expect("pre snapshot");
            edit(&self.repo);
            let pending = PendingCheckpoint {
                project_id: "proj-1".to_owned(),
                project_dir: self.repo.clone(),
                pre_ref: pre,
            };
            self.session
                .finish_checkpoint(pending, "m1", "s1", "fix the thing", ending)
                .await;
            let mut app_loads = 0;
            let upserted = loop {
                match self.seen.recv_timeout(Duration::from_secs(10)) {
                    Ok(Seen::AppLoad) => app_loads += 1,
                    Ok(Seen::Upsert(row)) => break *row,
                    Err(err) => panic!("the checkpoint was never persisted: {err}"),
                }
            };
            let mut bodies = Vec::new();
            while let Ok(bytes) = self.outbound.try_recv() {
                if let Ok(frame) = mesa_proto::decode_daemon_frame(&bytes) {
                    bodies.push(frame.body);
                }
            }
            Turn {
                app_loads,
                upserted,
                bodies,
            }
        }
    }

    fn edit_a(repo: &Path) {
        fs::write(repo.join("a.txt"), "two\n").expect("edit a.txt");
    }

    fn commit_failure_notices(turn: &Turn) -> Vec<String> {
        turn.bodies
            .iter()
            .filter_map(|body| match body {
                DaemonBody::Notice(notice) if notice.scope == "git" && !notice.ok => {
                    Some(notice.text.clone())
                }
                _ => None,
            })
            .collect()
    }

    fn broadcast_checkpoint(turn: &Turn) -> Option<TurnCheckpointSummary> {
        turn.bodies.iter().find_map(|body| match body {
            DaemonBody::TurnCheckpointUpdated(summary) => Some(summary.clone()),
            _ => None,
        })
    }

    #[test]
    fn only_a_clean_complete_turn_may_auto_commit() {
        assert!(clean().allows_auto_commit());
        let blocked = [
            TurnEnding {
                status: MessageStatus::Error,
                ..clean()
            },
            TurnEnding {
                status: MessageStatus::Cancelled,
                ..clean()
            },
            TurnEnding {
                status: MessageStatus::Streaming,
                ..clean()
            },
            TurnEnding {
                errored: true,
                ..clean()
            },
            TurnEnding {
                cancelled: true,
                ..clean()
            },
            TurnEnding {
                stopped: true,
                ..clean()
            },
            TurnEnding {
                capped: true,
                ..clean()
            },
        ];
        for ending in blocked {
            assert!(!ending.allows_auto_commit(), "{ending:?}");
        }
    }

    #[test]
    fn notice_text_is_one_bounded_line() {
        assert_eq!(one_line("a\n  b\tc", 40), "a b c");
        let long = "x".repeat(500);
        let text = one_line(&long, 10);
        assert_eq!(text.chars().count(), 11);
        assert!(text.ends_with('…'));
    }

    #[tokio::test]
    async fn clean_turn_with_changes_commits_and_records_the_sha() {
        let Some(mut fx) = fixture(true) else {
            return;
        };
        let before = fx.head();
        let turn = fx.run_turn(edit_a, clean()).await;

        let after = fx.head();
        assert_ne!(before, after, "a commit was created");
        let summary = &turn.upserted.summary;
        assert_eq!(summary.auto_commit_sha, after);
        assert_eq!(summary.files_changed, 1);
        assert!(!summary.reverted);
        assert_eq!(turn.app_loads, 1, "the setting was consulted once");
        assert_eq!(broadcast_checkpoint(&turn).as_ref(), Some(summary));
        assert!(commit_failure_notices(&turn).is_empty());
        assert_eq!(fx.session.checkpoints.len(), 1);
        assert_eq!(fx.staged(), "");
    }

    #[tokio::test]
    async fn disabled_auto_commit_keeps_the_checkpoint_and_commits_nothing() {
        let Some(mut fx) = fixture(false) else {
            return;
        };
        let before = fx.head();
        let turn = fx.run_turn(edit_a, clean()).await;

        assert_eq!(fx.head(), before);
        assert_eq!(fx.staged(), "", "nothing was staged");
        assert_eq!(fx.read("a.txt"), "two\n", "the edit is still in the tree");
        assert_eq!(turn.upserted.summary.auto_commit_sha, "");
        assert_eq!(turn.upserted.summary.files_changed, 1);
        assert!(commit_failure_notices(&turn).is_empty());
    }

    #[tokio::test]
    async fn unchanged_files_are_a_silent_no_op() {
        let Some(mut fx) = fixture(true) else {
            return;
        };
        let before = fx.head();
        let turn = fx.run_turn(|_| {}, clean()).await;

        assert_eq!(fx.head(), before);
        assert_eq!(turn.upserted.summary.files_changed, 0);
        assert_eq!(turn.upserted.summary.auto_commit_sha, "");
        assert_eq!(turn.app_loads, 0, "no files, no decision");
        assert!(
            commit_failure_notices(&turn).is_empty(),
            "a clean no-op is not a failure"
        );
        assert!(broadcast_checkpoint(&turn).is_some());
    }

    #[tokio::test]
    async fn interrupted_turns_keep_their_checkpoint_and_never_attempt_a_commit() {
        let endings = [
            (
                "provider error status",
                TurnEnding {
                    status: MessageStatus::Error,
                    ..clean()
                },
            ),
            (
                "error text on a complete turn",
                TurnEnding {
                    errored: true,
                    ..clean()
                },
            ),
            (
                "cancelled status",
                TurnEnding {
                    status: MessageStatus::Cancelled,
                    ..clean()
                },
            ),
            (
                "stop racing a complete turn",
                TurnEnding {
                    cancelled: true,
                    ..clean()
                },
            ),
            (
                "user stop",
                TurnEnding {
                    stopped: true,
                    ..clean()
                },
            ),
            (
                "tool limit reached",
                TurnEnding {
                    capped: true,
                    ..clean()
                },
            ),
        ];
        for (name, ending) in endings {
            // Auto-commit is ON: the ending alone must block the commit.
            let Some(mut fx) = fixture(true) else {
                return;
            };
            let before = fx.head();
            let turn = fx.run_turn(edit_a, ending).await;

            assert_eq!(fx.head(), before, "{name}: HEAD moved");
            assert_eq!(fx.staged(), "", "{name}: changes were staged");
            assert_eq!(fx.read("a.txt"), "two\n", "{name}: edit lost");
            assert_eq!(turn.app_loads, 0, "{name}: commit path entered");
            let summary = &turn.upserted.summary;
            assert_eq!(summary.auto_commit_sha, "", "{name}");
            assert_eq!(summary.files_changed, 1, "{name}: checkpoint stats lost");
            assert!(commit_failure_notices(&turn).is_empty(), "{name}");
            assert_eq!(fx.session.checkpoints.len(), 1, "{name}");
            assert!(broadcast_checkpoint(&turn).is_some(), "{name}");

            // Diff and Revert keep working from the stored refs.
            let (pre, post) = (&turn.upserted.pre, &turn.upserted.post);
            let files = checkpoint::load_unified_diff(&fx.ctx, &fx.repo, pre, post)
                .unwrap_or_else(|err| panic!("{name}: diff failed: {err}"));
            assert_eq!(files.len(), 1, "{name}");
            checkpoint::revert_to_checkpoint(&fx.ctx, &fx.repo, pre, post)
                .unwrap_or_else(|err| panic!("{name}: revert failed: {err}"));
            assert_eq!(fx.read("a.txt"), "one\n", "{name}: not restored");
        }
    }

    #[tokio::test]
    async fn commit_failure_is_reported_and_preserves_the_checkpoint() {
        let Some(mut fx) = fixture(true) else {
            return;
        };
        // A signing program that cannot run makes `git commit` fail.
        fx.git(&["config", "commit.gpgsign", "true"]);
        fx.git(&["config", "gpg.program", "/nonexistent/mesa-gpg"]);
        let before = fx.head();
        let turn = fx.run_turn(edit_a, clean()).await;

        assert_eq!(fx.head(), before, "no commit was created");
        let summary = &turn.upserted.summary;
        assert_eq!(summary.auto_commit_sha, "", "no sha for a failed commit");
        assert_eq!(summary.files_changed, 1, "the checkpoint survives");
        assert!(!summary.reverted);
        assert_eq!(fx.session.checkpoints.len(), 1);
        assert_eq!(broadcast_checkpoint(&turn).as_ref(), Some(summary));
        let notices = commit_failure_notices(&turn);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].starts_with("Auto-commit failed"), "{notices:?}");
        assert!(!notices[0].contains('\n'), "{notices:?}");

        // The failed commit never costs the user their Diff or Revert.
        let (pre, post) = (&turn.upserted.pre, &turn.upserted.post);
        let diff = checkpoint::load_unified_diff(&fx.ctx, &fx.repo, pre, post);
        assert_eq!(diff.expect("diff").len(), 1);
        let reverted = checkpoint::revert_to_checkpoint(&fx.ctx, &fx.repo, pre, post);
        reverted.expect("revert");
        assert_eq!(fx.read("a.txt"), "one\n");
    }
}
