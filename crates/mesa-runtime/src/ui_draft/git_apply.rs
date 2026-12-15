//! Scoped, literal-path Git commit flow for Phase 5 Draft UI Apply.
//!
//! Commits only the exact verified changes collected at the Apply execution
//! boundary, using a temporary `GIT_INDEX_FILE` built from `HEAD` so unrelated
//! staged, unstaged, and untracked work is never swept in and real index
//! entries are preserved across both success and failure.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::git::checkpoint::{
    resolve_admin_dir, resolve_git_dir, temp_admin_path, GitContext, GitRunError, TempIndex,
};
use crate::git::ref_session::{RefSession, RefSessionError};

use super::workspace::{AppliedChange, FileState};

const QUERY_CHUNK_SIZE: usize = 64;

/// Typed outcome of attempting to commit Draft Apply's confirmed changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyCommitOutcome {
    /// A verified new commit exists on `HEAD` containing only the applied work.
    Committed {
        commit_id: String,
        files_committed: usize,
        summary: String,
        /// Explains concurrent index edits that were preserved, or why the real
        /// index could not be reconciled (see `index_incomplete`).
        index_note: Option<String>,
        /// `true` when the commit exists but the real index was not fully
        /// reconciled. Rendered as a warning, never as an ordinary success.
        index_incomplete: bool,
    },
    /// Nothing to commit (empty report or zero diff against `HEAD`).
    NoOp { reason: String },
    /// Project directory is not a Git repository root (including when nested
    /// inside an unrelated enclosing repository).
    NoGitCheckout { reason: String },
    /// The change set failed literal-path or structural validation.
    InvalidChangeSet { reason: String },
    /// The guest shell launcher or `git` executable is unavailable.
    UnavailableLauncher { reason: String },
    /// Target worktree, `HEAD`, or index state is stale or overlaps user work.
    StaleOrOverlapping { reason: String },
    /// `git` or a repository hook rejected/failed, or post-commit verification failed.
    GitFailure { reason: String },
    /// The active Git installation cannot guarantee a publication that is bound to
    /// the checkout that received Apply (for example it does not take the expected
    /// reference locks). The commit is skipped; the applied files stay as they are.
    PublicationUnsupported { reason: String },
}

impl ApplyCommitOutcome {
    /// Render an operator/UI notice `(ok, text)` that clearly distinguishes a
    /// verified commit (with its commit ID) from every skip or failure state.
    pub fn to_notice(&self) -> (bool, String) {
        match self {
            Self::Committed {
                commit_id,
                files_committed,
                summary,
                index_note,
                index_incomplete,
            } => match index_note {
                Some(note) if *index_incomplete => (
                    false,
                    format!(
                        "Commit created, but the Git index is NOT fully reconciled \
                         ({files_committed} file(s), {summary}): {note}"
                    ),
                ),
                Some(note) => (
                    true,
                    format!(
                        "Committed {commit_id} ({files_committed} file(s)): {summary} ({note})"
                    ),
                ),
                None => (
                    true,
                    format!("Committed {commit_id} ({files_committed} file(s)): {summary}"),
                ),
            },
            Self::NoOp { reason } => (true, format!("No Git commit needed: {reason}")),
            Self::NoGitCheckout { reason } => (
                true,
                format!("Git commit skipped (no Git checkout): {reason}"),
            ),
            Self::InvalidChangeSet { reason } => (
                false,
                format!("Git commit skipped (invalid change set): {reason}"),
            ),
            Self::UnavailableLauncher { reason } => (
                false,
                format!("Git commit unavailable (launcher): {reason}"),
            ),
            Self::StaleOrOverlapping { reason } => (
                false,
                format!("Git commit skipped (stale or overlapping user work): {reason}"),
            ),
            Self::GitFailure { reason } => (false, format!("Git commit failed: {reason}")),
            Self::PublicationUnsupported { reason } => (
                false,
                format!(
                    "Git commit skipped (cannot be published safely with this Git): {reason}. \
                     The applied files are untouched; review and commit them manually"
                ),
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexEntry {
    mode: String,
    oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeEntry {
    mode: String,
    obj_type: String,
    oid: String,
}

enum WorktreeEntry {
    Absent,
    File {
        len: u64,
        sha256: [u8; 32],
        executable: bool,
    },
}

/// Validate that a non-empty change set is structurally unambiguous and safe
/// to pass as literal repository-relative paths.
pub fn validate_change_set(changes: &[AppliedChange], commit_message: &str) -> Result<(), String> {
    if commit_message.trim().is_empty() {
        return Err("commit message is empty".to_owned());
    }
    if commit_message.contains('\0') {
        return Err("commit message contains NUL".to_owned());
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(changes.len());
    for change in changes {
        let path = &change.path;
        if path.is_empty() || path.contains('\0') || path.starts_with('/') || path.starts_with('\\')
        {
            return Err(format!("invalid repository path '{path}'"));
        }
        for segment in path.split('/') {
            if segment.is_empty() || segment == "." || segment == ".." || segment == ".git" {
                return Err(format!("invalid path segment in '{path}'"));
            }
        }
        if !seen.insert(path.as_str()) {
            return Err(format!("duplicate path '{path}' in change set"));
        }
        if change.pre == change.post {
            return Err(format!("unchanged entry '{path}' in change set"));
        }
    }
    let mut ordered: Vec<&AppliedChange> = changes.iter().collect();
    ordered.sort_by(|a, b| a.path.cmp(&b.path));
    for (idx, parent) in ordered.iter().enumerate() {
        let prefix = format!("{}/", parent.path);
        for child in &ordered[idx + 1..] {
            if !child.path.starts_with(&prefix) {
                if child.path > prefix {
                    break;
                }
                continue;
            }
            if matches!(parent.pre, FileState::File { .. })
                && matches!(child.pre, FileState::File { .. })
            {
                return Err(format!(
                    "ambiguous pre-Apply file/directory overlap: '{}' and '{}'",
                    parent.path, child.path
                ));
            }
            if matches!(parent.post, FileState::File { .. })
                && matches!(child.post, FileState::File { .. })
            {
                return Err(format!(
                    "ambiguous post-Apply file/directory overlap: '{}' and '{}'",
                    parent.path, child.path
                ));
            }
        }
    }
    Ok(())
}

/// The checkout that received Apply: per-worktree Git directory, symbolic
/// branch (or detached state) and `HEAD`, captured *before* the first project
/// write and carried to the queued commit job. Every later step revalidates
/// against it, so a branch switch while the job waited, or during a hook, can
/// never turn the new branch into the accepted baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckoutSnapshot {
    git_dir: PathBuf,
    /// Full ref of the symbolic `HEAD` (`refs/heads/x`); `None` when detached.
    branch_ref: Option<String>,
    /// Commit `HEAD` resolves to; `None` on an unborn branch.
    head: Option<String>,
}

/// Test seams and the deterministic reconcile failure injection.
pub(crate) struct CommitSeams<B, R> {
    pub before_commit: B,
    pub before_reconcile: R,
    pub inject_reconcile_upsert_failure: bool,
}

/// Deterministic test seams inside the publication step. Production code uses
/// `PublishSeams::default()`.
#[derive(Default)]
pub(crate) struct PublishSeams<'a> {
    /// Runs after the last ordinary pre-publication check and before Git
    /// acquires any reference lock.
    pub before_locks: Option<Box<dyn FnOnce() + 'a>>,
    /// Runs while the guarded transaction is prepared (Git holds the locks),
    /// before the checkout is verified and `commit` is sent.
    pub while_prepared: Option<Box<dyn FnOnce() + 'a>>,
    /// Behave as if Git's `commit: ok` acknowledgement never arrived, so the
    /// uncertain-outcome inspection runs.
    pub lose_commit_ack: bool,
}

/// Capture the intended checkout identity. Any failure means no reliable
/// snapshot exists, and the caller must skip automatic Git publication while
/// keeping the separate file outcome.
pub(crate) fn capture_checkout_snapshot(
    ctx: &GitContext,
    project_dir: &Path,
) -> Result<CheckoutSnapshot, ApplyCommitOutcome> {
    check_repo_root(ctx, project_dir)?;
    let git_dir = query_git_dir(ctx, project_dir)?;
    let branch_ref = query_branch_ref(ctx, project_dir)?;
    let head = query_head(ctx, project_dir)?;
    // Detect a switch that happened while the snapshot was being read.
    if query_branch_ref(ctx, project_dir)? != branch_ref {
        return Err(ApplyCommitOutcome::StaleOrOverlapping {
            reason: "active Git branch changed while the checkout was being inspected".to_owned(),
        });
    }
    Ok(CheckoutSnapshot {
        git_dir,
        branch_ref,
        head,
    })
}

/// Compare the live checkout with `snapshot`; `expected_head` is the commit
/// `HEAD` must resolve to (the baseline, or the candidate after publication).
fn verify_checkout(
    ctx: &GitContext,
    project_dir: &Path,
    snapshot: &CheckoutSnapshot,
    expected_head: Option<&str>,
    stage: &str,
) -> Result<(), ApplyCommitOutcome> {
    let git_dir = query_git_dir(ctx, project_dir)?;
    if git_dir != snapshot.git_dir {
        return Err(ApplyCommitOutcome::StaleOrOverlapping {
            reason: format!("Git directory of the checkout changed {stage}"),
        });
    }
    if query_branch_ref(ctx, project_dir)? != snapshot.branch_ref {
        return Err(ApplyCommitOutcome::StaleOrOverlapping {
            reason: format!("active Git branch changed {stage}"),
        });
    }
    if query_head(ctx, project_dir)?.as_deref() != expected_head {
        return Err(ApplyCommitOutcome::StaleOrOverlapping {
            reason: format!("repository HEAD changed {stage}"),
        });
    }
    Ok(())
}

/// Everything the pre-publication revalidations need.
struct CommitRun<'a> {
    ctx: &'a GitContext,
    project_dir: &'a Path,
    snapshot: &'a CheckoutSnapshot,
    targets: &'a [String],
    pre_index: &'a BTreeMap<String, IndexEntry>,
}

impl CommitRun<'_> {
    /// Checkout identity, targeted real-index entries and operation markers.
    fn revalidate(&self, stage: &str) -> Result<(), ApplyCommitOutcome> {
        verify_checkout(
            self.ctx,
            self.project_dir,
            self.snapshot,
            self.snapshot.head.as_deref(),
            stage,
        )?;
        let now_index = query_index_entries(self.ctx, self.project_dir, None, self.targets)?;
        if now_index != *self.pre_index {
            return Err(ApplyCommitOutcome::StaleOrOverlapping {
                reason: format!("Git index changed {stage}"),
            });
        }
        check_no_active_git_operation(self.ctx, self.project_dir, &self.snapshot.git_dir)
    }
}

/// Commit only the verified changes in `changes`, bound to the checkout that
/// received Apply.
pub(crate) fn commit_applied_changes_for_checkout(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
    snapshot: &CheckoutSnapshot,
) -> ApplyCommitOutcome {
    commit_applied_changes_with_snapshot(
        ctx,
        project_dir,
        commit_message,
        changes,
        snapshot,
        CommitSeams {
            before_commit: || {},
            before_reconcile: || {},
            inject_reconcile_upsert_failure: false,
        },
        PublishSeams::default(),
    )
}

/// Test helper: capture the checkout right now, then commit.
#[cfg(test)]
pub(crate) fn commit_applied_changes(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
) -> ApplyCommitOutcome {
    commit_applied_changes_with_hook(ctx, project_dir, commit_message, changes, || {})
}

/// Test helper with a deterministic pre-commit seam.
#[cfg(test)]
pub(crate) fn commit_applied_changes_with_hook<F>(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
    before_commit: F,
) -> ApplyCommitOutcome
where
    F: FnOnce(),
{
    commit_applied_changes_with_seams(
        ctx,
        project_dir,
        commit_message,
        changes,
        CommitSeams {
            before_commit,
            before_reconcile: || {},
            inject_reconcile_upsert_failure: false,
        },
    )
}

/// Test helper: capture the checkout right now, then commit with seams.
#[cfg(test)]
pub(crate) fn commit_applied_changes_with_seams<F, R>(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
    seams: CommitSeams<F, R>,
) -> ApplyCommitOutcome
where
    F: FnOnce(),
    R: FnOnce(),
{
    if changes.is_empty() {
        return ApplyCommitOutcome::NoOp {
            reason: "no applied file changes to commit".to_owned(),
        };
    }
    if let Err(reason) = validate_change_set(changes, commit_message) {
        return ApplyCommitOutcome::InvalidChangeSet { reason };
    }
    let snapshot = match capture_checkout_snapshot(ctx, project_dir) {
        Ok(snapshot) => snapshot,
        Err(outcome) => return outcome,
    };
    commit_applied_changes_with_snapshot(
        ctx,
        project_dir,
        commit_message,
        changes,
        &snapshot,
        seams,
        PublishSeams::default(),
    )
}

/// Test helper: capture the checkout right now, then commit with seams inside
/// the publication step.
#[cfg(test)]
pub(crate) fn commit_applied_changes_with_publish_seams(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
    publish_seams: PublishSeams<'_>,
) -> ApplyCommitOutcome {
    if changes.is_empty() {
        return ApplyCommitOutcome::NoOp {
            reason: "no applied file changes to commit".to_owned(),
        };
    }
    if let Err(reason) = validate_change_set(changes, commit_message) {
        return ApplyCommitOutcome::InvalidChangeSet { reason };
    }
    let snapshot = match capture_checkout_snapshot(ctx, project_dir) {
        Ok(snapshot) => snapshot,
        Err(outcome) => return outcome,
    };
    commit_applied_changes_with_snapshot(
        ctx,
        project_dir,
        commit_message,
        changes,
        &snapshot,
        CommitSeams {
            before_commit: || {},
            before_reconcile: || {},
            inject_reconcile_upsert_failure: false,
        },
        publish_seams,
    )
}

/// Core flow: revalidates the snapshot after the queue, after hooks,
/// immediately before publication and before touching the real index.
pub(crate) fn commit_applied_changes_with_snapshot<F, R>(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
    snapshot: &CheckoutSnapshot,
    seams: CommitSeams<F, R>,
    mut publish_seams: PublishSeams<'_>,
) -> ApplyCommitOutcome
where
    F: FnOnce(),
    R: FnOnce(),
{
    let CommitSeams {
        before_commit,
        before_reconcile,
        inject_reconcile_upsert_failure,
    } = seams;
    if changes.is_empty() {
        return ApplyCommitOutcome::NoOp {
            reason: "no applied file changes to commit".to_owned(),
        };
    }
    if let Err(reason) = validate_change_set(changes, commit_message) {
        return ApplyCommitOutcome::InvalidChangeSet { reason };
    }
    if let Err(outcome) = check_repo_root(ctx, project_dir) {
        return outcome;
    }
    // Revalidate after the queue: the baseline is the snapshot, never what
    // happens to be checked out now.
    if let Err(outcome) = verify_checkout(
        ctx,
        project_dir,
        snapshot,
        snapshot.head.as_deref(),
        "while Apply waited for the job queue",
    ) {
        return outcome;
    }
    if let Err(outcome) = check_no_active_git_operation(ctx, project_dir, &snapshot.git_dir) {
        return outcome;
    }
    let core_filemode = match query_core_filemode(ctx, project_dir) {
        Ok(mode) => mode,
        Err(outcome) => return outcome,
    };
    let pre_head = snapshot.head.clone();
    let targets: Vec<String> = changes.iter().map(|c| c.path.clone()).collect();
    let pre_index = match query_index_entries(ctx, project_dir, None, &targets) {
        Ok(entries) => entries,
        Err(outcome) => return outcome,
    };
    let pre_head_tree = match &pre_head {
        Some(head_oid) => match query_tree_entries(ctx, project_dir, head_oid, &targets) {
            Ok(entries) => entries,
            Err(outcome) => return outcome,
        },
        None => BTreeMap::new(),
    };
    if let Err(outcome) = verify_pre_apply_ownership(
        ctx,
        project_dir,
        changes,
        &pre_index,
        &pre_head_tree,
        core_filemode,
    ) {
        return outcome;
    }
    if let Err(outcome) = check_ignored_additions(ctx, project_dir, changes) {
        return outcome;
    }

    let temp_index = TempIndex(temp_admin_path(&snapshot.git_dir, "mesa-index"));
    let guest_temp_index = ctx.guest_path(&temp_index.0);
    if let Err(outcome) = populate_temp_index(
        ctx,
        project_dir,
        &guest_temp_index,
        pre_head.as_deref(),
        changes,
        &pre_index,
        core_filemode,
    ) {
        return outcome;
    }

    match temp_index_has_diff(ctx, project_dir, &guest_temp_index, pre_head.as_deref()) {
        Ok(true) => {}
        Ok(false) => {
            return ApplyCommitOutcome::NoOp {
                reason: "applied files already match HEAD".to_owned(),
            };
        }
        Err(outcome) => return outcome,
    }

    let expected_tree = match write_temp_index_tree(ctx, project_dir, &guest_temp_index) {
        Ok(tree) => tree,
        Err(outcome) => return outcome,
    };

    before_commit();

    let run = CommitRun {
        ctx,
        project_dir,
        snapshot,
        targets: &targets,
        pre_index: &pre_index,
    };
    if let Err(outcome) = run.revalidate("before commit") {
        return outcome;
    }
    if let Err(outcome) = verify_worktree_post_state(project_dir, changes, core_filemode) {
        return outcome;
    }

    let post_head = match create_verified_candidate_and_publish(
        &run,
        &guest_temp_index,
        commit_message,
        &expected_tree,
        &mut publish_seams,
    ) {
        Ok(sha) => sha,
        Err(outcome) => return outcome,
    };

    let report = reconcile_real_index(
        &run,
        &post_head,
        changes,
        before_reconcile,
        inject_reconcile_upsert_failure,
    );

    // Git ignores the exit status of post-commit; run it once, after the real
    // index reflects the new commit, like `git commit` does.
    let _ = ctx.run_with_options(
        project_dir,
        None,
        &["hook", "run", "--ignore-missing", "post-commit"],
        None,
        true,
    );

    ApplyCommitOutcome::Committed {
        commit_id: post_head,
        files_committed: changes.len(),
        summary: commit_message.to_owned(),
        index_incomplete: report.as_ref().is_some_and(|r| r.incomplete),
        index_note: report.map(|r| r.note),
    }
}

fn map_git_err(err: GitRunError) -> ApplyCommitOutcome {
    match err {
        GitRunError::LauncherUnavailable(reason) => {
            ApplyCommitOutcome::UnavailableLauncher { reason }
        }
        GitRunError::CommandFailed { detail, .. } => {
            ApplyCommitOutcome::GitFailure { reason: detail }
        }
    }
}

fn check_repo_root(ctx: &GitContext, project_dir: &Path) -> Result<(), ApplyCommitOutcome> {
    if !project_dir.is_dir() {
        return Err(ApplyCommitOutcome::NoGitCheckout {
            reason: format!("project directory '{}' is missing", project_dir.display()),
        });
    }
    if let Err(err) = fs::symlink_metadata(project_dir.join(".git")) {
        let reason = if err.kind() == io::ErrorKind::NotFound {
            "no .git directory or linked-worktree file at project root".to_owned()
        } else {
            format!("cannot inspect .git metadata: {err}")
        };
        return Err(ApplyCommitOutcome::NoGitCheckout { reason });
    }
    let out = ctx
        .run_with_options(
            project_dir,
            None,
            &["rev-parse", "--is-inside-work-tree", "--show-toplevel"],
            None,
            true,
        )
        .map_err(|err| match err {
            GitRunError::LauncherUnavailable(reason) => {
                ApplyCommitOutcome::UnavailableLauncher { reason }
            }
            GitRunError::CommandFailed { detail, .. } => {
                ApplyCommitOutcome::NoGitCheckout { reason: detail }
            }
        })?;
    let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    let inside = lines.next().unwrap_or_default();
    let toplevel = lines.next().unwrap_or_default();
    if inside != "true" || toplevel.is_empty() {
        return Err(ApplyCommitOutcome::NoGitCheckout {
            reason: "project directory is not inside a Git worktree".to_owned(),
        });
    }
    let Some(resolved_top) = resolve_git_dir(ctx.workspace(), project_dir, toplevel) else {
        return Err(ApplyCommitOutcome::NoGitCheckout {
            reason: format!("repository root '{toplevel}' could not be resolved"),
        });
    };
    let (Ok(top_canon), Ok(proj_canon)) = (resolved_top.canonicalize(), project_dir.canonicalize())
    else {
        return Err(ApplyCommitOutcome::NoGitCheckout {
            reason: "cannot canonicalize repository root".to_owned(),
        });
    };
    if top_canon != proj_canon {
        return Err(ApplyCommitOutcome::NoGitCheckout {
            reason: format!(
                "project directory is not the repository root (enclosing repository at '{}')",
                resolved_top.display()
            ),
        });
    }
    Ok(())
}

fn query_core_filemode(ctx: &GitContext, project_dir: &Path) -> Result<bool, ApplyCommitOutcome> {
    match ctx.run_with_options(
        project_dir,
        None,
        &["config", "--bool", "--get", "core.filemode"],
        None,
        true,
    ) {
        Ok(val) => Ok(val.trim() == "true"),
        Err(GitRunError::CommandFailed { code: 1, .. }) => Ok(true),
        Err(err) => Err(map_git_err(err)),
    }
}

fn query_head(ctx: &GitContext, project_dir: &Path) -> Result<Option<String>, ApplyCommitOutcome> {
    match ctx.run_with_options(
        project_dir,
        None,
        &["rev-parse", "--verify", "-q", "HEAD"],
        None,
        true,
    ) {
        Ok(sha) => {
            let trimmed = sha.trim().to_owned();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed))
            }
        }
        Err(GitRunError::CommandFailed { code: 1, .. }) => Ok(None),
        Err(err) => Err(map_git_err(err)),
    }
}

/// Collect target paths and all non-empty ancestor prefixes so file/directory
/// conflicts in `HEAD` or the index are detected cleanly.
fn query_paths_with_ancestors(targets: &[String]) -> Vec<String> {
    let mut all = BTreeSet::new();
    for target in targets {
        all.insert(target.clone());
        let mut cur = target.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if parent.is_empty() {
                break;
            }
            all.insert(parent.to_owned());
            cur = parent;
        }
    }
    all.into_iter().collect()
}

fn path_conflicts_with_targets(entry_path: &str, target_set: &HashSet<&str>) -> bool {
    if target_set.contains(entry_path) {
        return false;
    }
    for target in target_set {
        if entry_path.starts_with(&format!("{target}/"))
            || target.starts_with(&format!("{entry_path}/"))
        {
            return true;
        }
    }
    false
}

fn query_index_entries(
    ctx: &GitContext,
    project_dir: &Path,
    index: Option<&str>,
    targets: &[String],
) -> Result<BTreeMap<String, IndexEntry>, ApplyCommitOutcome> {
    let target_set: HashSet<&str> = targets.iter().map(String::as_str).collect();
    let query_paths = query_paths_with_ancestors(targets);
    let mut map = BTreeMap::new();
    for chunk in query_paths.chunks(QUERY_CHUNK_SIZE) {
        let mut args = vec![
            "--literal-pathspecs",
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--stage",
            "-z",
            "--",
        ];
        args.extend(chunk.iter().map(String::as_str));
        let raw = ctx
            .run_with_options(project_dir, index, &args, None, true)
            .map_err(map_git_err)?;
        for record in raw.split('\0') {
            if record.is_empty() {
                continue;
            }
            let Some((meta, path)) = record.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split_whitespace();
            let (Some(mode), Some(oid), Some(stage)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if path_conflicts_with_targets(path, &target_set) {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!("index entry '{path}' conflicts with an applied path"),
                });
            }
            if target_set.contains(path) {
                if stage != "0" {
                    return Err(ApplyCommitOutcome::StaleOrOverlapping {
                        reason: format!("'{path}' has unmerged conflict entries in the Git index"),
                    });
                }
                map.insert(
                    path.to_owned(),
                    IndexEntry {
                        mode: mode.to_owned(),
                        oid: oid.to_owned(),
                    },
                );
            }
        }
    }
    Ok(map)
}

fn query_tree_entries(
    ctx: &GitContext,
    project_dir: &Path,
    tree_ref: &str,
    targets: &[String],
) -> Result<BTreeMap<String, TreeEntry>, ApplyCommitOutcome> {
    let target_set: HashSet<&str> = targets.iter().map(String::as_str).collect();
    let query_paths = query_paths_with_ancestors(targets);
    let mut map = BTreeMap::new();
    for chunk in query_paths.chunks(QUERY_CHUNK_SIZE) {
        let mut args = vec![
            "--literal-pathspecs",
            "-c",
            "core.quotePath=false",
            "ls-tree",
            "-r",
            "-z",
            tree_ref,
            "--",
        ];
        args.extend(chunk.iter().map(String::as_str));
        let raw = ctx
            .run_with_options(project_dir, None, &args, None, true)
            .map_err(map_git_err)?;
        for record in raw.split('\0') {
            if record.is_empty() {
                continue;
            }
            let Some((meta, path)) = record.split_once('\t') else {
                continue;
            };
            let mut parts = meta.split_whitespace();
            let (Some(mode), Some(obj_type), Some(oid)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if path_conflicts_with_targets(path, &target_set) {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!("tree entry '{path}' conflicts with an applied path"),
                });
            }
            if target_set.contains(path) {
                map.insert(
                    path.to_owned(),
                    TreeEntry {
                        mode: mode.to_owned(),
                        obj_type: obj_type.to_owned(),
                        oid: oid.to_owned(),
                    },
                );
            }
        }
    }
    Ok(map)
}

fn is_regular_git_mode(mode: &str) -> bool {
    mode == "100644" || mode == "100755"
}

fn verify_pre_apply_ownership(
    ctx: &GitContext,
    project_dir: &Path,
    changes: &[AppliedChange],
    pre_index: &BTreeMap<String, IndexEntry>,
    pre_head_tree: &BTreeMap<String, TreeEntry>,
    core_filemode: bool,
) -> Result<(), ApplyCommitOutcome> {
    for change in changes {
        let idx = pre_index.get(&change.path);
        let head = pre_head_tree.get(&change.path);
        if let Some(h) = head {
            if h.obj_type != "blob" || !is_regular_git_mode(&h.mode) {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!(
                        "'{}' is a symlink or submodule in HEAD (mode {})",
                        change.path, h.mode
                    ),
                });
            }
        }
        if let Some(i) = idx {
            if !is_regular_git_mode(&i.mode) {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!(
                        "'{}' is a symlink or submodule in the Git index (mode {})",
                        change.path, i.mode
                    ),
                });
            }
        }
        let staged_differs = match (head, idx) {
            (None, None) => false,
            (Some(h), Some(i)) => h.mode != i.mode || h.oid != i.oid,
            _ => true,
        };
        if staged_differs {
            return Err(ApplyCommitOutcome::StaleOrOverlapping {
                reason: format!(
                    "'{}' already has staged changes in the Git index",
                    change.path
                ),
            });
        }
        match (&change.pre, idx) {
            (FileState::Absent, Some(_)) => {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!(
                        "'{}' existed in the Git index before Apply (had unstaged deletion)",
                        change.path
                    ),
                });
            }
            (FileState::Absent, None) => {}
            (FileState::File { .. }, None) => {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!(
                        "'{}' was untracked before Apply; refusing to absorb pre-existing content",
                        change.path
                    ),
                });
            }
            (
                FileState::File {
                    sha256: pre_sha,
                    len: pre_len,
                    executable: pre_exec,
                },
                Some(i),
            ) => {
                if core_filemode && *pre_exec != (i.mode == "100755") {
                    return Err(ApplyCommitOutcome::StaleOrOverlapping {
                        reason: format!(
                            "'{}' had an unstaged mode change relative to the index before Apply",
                            change.path
                        ),
                    });
                }
                let (blob_len, blob_sha) = ctx
                    .read_blob_sha256(project_dir, &i.oid)
                    .map_err(map_git_err)?;
                if blob_len != *pre_len || blob_sha != *pre_sha {
                    return Err(ApplyCommitOutcome::StaleOrOverlapping {
                        reason: format!(
                            "'{}' had pre-Apply unstaged edits relative to the Git index",
                            change.path
                        ),
                    });
                }
            }
        }
    }
    Ok(())
}

fn inspect_worktree_path(project_dir: &Path, rel: &str) -> Result<WorktreeEntry, String> {
    let mut cur = project_dir.to_path_buf();
    let segments: Vec<&str> = rel.split('/').collect();
    for seg in &segments[..segments.len() - 1] {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "'{rel}' traverses a symlink at '{}'",
                        cur.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!(
                        "'{rel}' parent '{}' is not a directory",
                        cur.display()
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(WorktreeEntry::Absent),
            Err(err) => return Err(format!("cannot inspect '{}': {err}", cur.display())),
        }
    }
    cur.push(segments[segments.len() - 1]);
    match fs::symlink_metadata(&cur) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(WorktreeEntry::Absent),
        Err(err) => Err(format!("cannot inspect '{rel}': {err}")),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("'{rel}' is a symlink on disk"));
            }
            if meta.is_dir() {
                return Err(format!("'{rel}' is a directory on disk"));
            }
            if !meta.is_file() {
                return Err(format!("'{rel}' is not a regular file on disk"));
            }
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o100 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            let mut file = File::open(&cur)
                .map_err(|err| format!("cannot open '{rel}' for verification: {err}"))?;
            let mut hasher = Sha256::new();
            let mut total: u64 = 0;
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = file
                    .read(&mut buf)
                    .map_err(|err| format!("cannot read '{rel}' for verification: {err}"))?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                hasher.update(&buf[..n]);
            }
            Ok(WorktreeEntry::File {
                len: total,
                sha256: hasher.finalize().into(),
                executable,
            })
        }
    }
}

fn read_verified_worktree_file(
    project_dir: &Path,
    rel: &str,
    expected_sha: &[u8; 32],
    expected_len: u64,
    expected_exec: bool,
    core_filemode: bool,
) -> Result<Vec<u8>, ApplyCommitOutcome> {
    let mut cur = project_dir.to_path_buf();
    let segments: Vec<&str> = rel.split('/').collect();
    for seg in &segments[..segments.len() - 1] {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!("'{rel}' traverses a symlink"),
                });
            }
            Ok(meta) if meta.is_dir() => {}
            _ => {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!("'{rel}' is missing or replaced on disk"),
                });
            }
        }
    }
    cur.push(segments[segments.len() - 1]);
    let meta = fs::symlink_metadata(&cur).map_err(|_| ApplyCommitOutcome::StaleOrOverlapping {
        reason: format!("'{rel}' was removed or changed after Apply"),
    })?;
    if meta.file_type().is_symlink() || meta.is_dir() || !meta.is_file() {
        return Err(ApplyCommitOutcome::StaleOrOverlapping {
            reason: format!("'{rel}' changed file type after Apply"),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let disk_exec = meta.permissions().mode() & 0o100 != 0;
        if core_filemode && disk_exec != expected_exec {
            return Err(ApplyCommitOutcome::StaleOrOverlapping {
                reason: format!("'{rel}' changed executable mode after Apply"),
            });
        }
    }
    #[cfg(not(unix))]
    let _ = (expected_exec, core_filemode);
    let bytes = fs::read(&cur).map_err(|err| ApplyCommitOutcome::StaleOrOverlapping {
        reason: format!("cannot read '{rel}': {err}"),
    })?;
    let actual_sha: [u8; 32] = Sha256::digest(&bytes).into();
    if bytes.len() as u64 != expected_len || actual_sha != *expected_sha {
        return Err(ApplyCommitOutcome::StaleOrOverlapping {
            reason: format!("'{rel}' was edited on disk after Apply; preserving latest bytes"),
        });
    }
    Ok(bytes)
}

fn verify_worktree_post_state(
    project_dir: &Path,
    changes: &[AppliedChange],
    core_filemode: bool,
) -> Result<(), ApplyCommitOutcome> {
    for change in changes {
        let entry = inspect_worktree_path(project_dir, &change.path)
            .map_err(|reason| ApplyCommitOutcome::StaleOrOverlapping { reason })?;
        match (&change.post, entry) {
            (FileState::Absent, WorktreeEntry::Absent) => {}
            (FileState::Absent, WorktreeEntry::File { .. }) => {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!(
                        "'{}' was recreated after Apply deletion; preserving latest bytes",
                        change.path
                    ),
                });
            }
            (FileState::File { .. }, WorktreeEntry::Absent) => {
                return Err(ApplyCommitOutcome::StaleOrOverlapping {
                    reason: format!("'{}' was removed on disk after Apply", change.path),
                });
            }
            (
                FileState::File {
                    sha256,
                    len,
                    executable,
                },
                WorktreeEntry::File {
                    len: disk_len,
                    sha256: disk_sha,
                    executable: disk_exec,
                },
            ) => {
                if disk_len != *len || disk_sha != *sha256 {
                    return Err(ApplyCommitOutcome::StaleOrOverlapping {
                        reason: format!(
                            "'{}' was edited on disk after Apply; preserving latest bytes",
                            change.path
                        ),
                    });
                }
                if core_filemode && disk_exec != *executable {
                    return Err(ApplyCommitOutcome::StaleOrOverlapping {
                        reason: format!("'{}' changed file mode after Apply", change.path),
                    });
                }
            }
        }
    }
    Ok(())
}

fn populate_temp_index(
    ctx: &GitContext,
    project_dir: &Path,
    guest_temp_index: &str,
    pre_head: Option<&str>,
    changes: &[AppliedChange],
    pre_index: &BTreeMap<String, IndexEntry>,
    core_filemode: bool,
) -> Result<(), ApplyCommitOutcome> {
    match pre_head {
        Some(head_oid) => {
            ctx.run_with_options(
                project_dir,
                Some(guest_temp_index),
                &["read-tree", head_oid],
                None,
                true,
            )
            .map_err(map_git_err)?;
        }
        None => {
            ctx.run_with_options(
                project_dir,
                Some(guest_temp_index),
                &["read-tree", "--empty"],
                None,
                true,
            )
            .map_err(map_git_err)?;
        }
    }

    let mut remove_stdin = Vec::new();
    let mut index_info_stdin = Vec::new();
    for change in changes {
        match &change.post {
            FileState::Absent => {
                match inspect_worktree_path(project_dir, &change.path) {
                    Ok(WorktreeEntry::Absent) => {}
                    Ok(WorktreeEntry::File { .. }) => {
                        return Err(ApplyCommitOutcome::StaleOrOverlapping {
                            reason: format!(
                                "'{}' was recreated after Apply deletion; preserving latest bytes",
                                change.path
                            ),
                        });
                    }
                    Err(reason) => {
                        return Err(ApplyCommitOutcome::StaleOrOverlapping { reason });
                    }
                }
                remove_stdin.extend_from_slice(change.path.as_bytes());
                remove_stdin.push(0);
            }
            FileState::File {
                sha256,
                len,
                executable,
            } => {
                let verified_bytes = read_verified_worktree_file(
                    project_dir,
                    &change.path,
                    sha256,
                    *len,
                    *executable,
                    core_filemode,
                )?;
                let oid = ctx
                    .run_with_options(
                        project_dir,
                        None,
                        &[
                            "--literal-pathspecs",
                            "hash-object",
                            "-w",
                            "--stdin",
                            "--path",
                            &change.path,
                        ],
                        Some(&verified_bytes),
                        true,
                    )
                    .map_err(map_git_err)?;
                let oid = oid.trim();
                let default_mode = if *executable { "100755" } else { "100644" };
                let mode = pre_index
                    .get(&change.path)
                    .map_or(default_mode, |entry| entry.mode.as_str());
                index_info_stdin
                    .extend_from_slice(format!("{mode} {oid}\t{}\0", change.path).as_bytes());
            }
        }
    }

    if !remove_stdin.is_empty() {
        ctx.run_with_options(
            project_dir,
            Some(guest_temp_index),
            &["update-index", "-z", "--force-remove", "--stdin"],
            Some(&remove_stdin),
            true,
        )
        .map_err(map_git_err)?;
    }
    if !index_info_stdin.is_empty() {
        ctx.run_with_options(
            project_dir,
            Some(guest_temp_index),
            &["update-index", "-z", "--index-info"],
            Some(&index_info_stdin),
            true,
        )
        .map_err(map_git_err)?;
    }
    Ok(())
}

fn check_ignored_additions(
    ctx: &GitContext,
    project_dir: &Path,
    changes: &[AppliedChange],
) -> Result<(), ApplyCommitOutcome> {
    let mut stdin_bytes = Vec::new();
    for change in changes {
        if matches!(change.pre, FileState::Absent) && matches!(change.post, FileState::File { .. })
        {
            if change.path.starts_with(':') {
                stdin_bytes.extend_from_slice(b"./");
            }
            stdin_bytes.extend_from_slice(change.path.as_bytes());
            stdin_bytes.push(0);
        }
    }
    if stdin_bytes.is_empty() {
        return Ok(());
    }
    match ctx.run_with_options(
        project_dir,
        None,
        &[
            "--no-literal-pathspecs",
            "-c",
            "core.quotePath=false",
            "check-ignore",
            "--stdin",
            "-z",
            "--no-index",
        ],
        Some(&stdin_bytes),
        true,
    ) {
        Ok(stdout) => {
            let ignored: Vec<&str> = stdout.split('\0').filter(|s| !s.is_empty()).collect();
            let listed = if ignored.is_empty() {
                "an applied addition".to_owned()
            } else {
                ignored.join(", ")
            };
            Err(ApplyCommitOutcome::StaleOrOverlapping {
                reason: format!("applied addition(s) ignored by Git ignore rules: {listed}"),
            })
        }
        Err(GitRunError::CommandFailed { code: 1, .. }) => Ok(()),
        Err(err) => Err(map_git_err(err)),
    }
}

/// Per-worktree Git administrative directory as a *host* path. Guest paths
/// printed inside PRoot are translated through the workspace bind; anything
/// inaccessible fails closed so markers, locks and the index are never looked
/// up in the wrong place.
fn query_git_dir(ctx: &GitContext, project_dir: &Path) -> Result<PathBuf, ApplyCommitOutcome> {
    let raw = ctx
        .run_with_options(project_dir, None, &["rev-parse", "--git-dir"], None, true)
        .map_err(map_git_err)?;
    resolve_admin_dir(ctx.workspace(), project_dir, &raw, ctx.maps_guest_paths()).map_err(
        |reason| ApplyCommitOutcome::GitFailure {
            reason: format!("cannot access the Git administrative directory: {reason}"),
        },
    )
}

const OPERATION_MARKERS: &[(&str, &str)] = &[
    ("MERGE_HEAD", "merge"),
    ("REBASE_HEAD", "rebase"),
    ("rebase-merge", "rebase"),
    ("rebase-apply", "am/rebase"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
    ("sequencer", "sequencer"),
];

/// First active operation marker inside `git_dir`. An unreadable entry is an
/// error (fail closed), never "absent".
fn active_operation_marker(git_dir: &Path) -> Result<Option<(&'static str, &'static str)>, String> {
    for &(marker, label) in OPERATION_MARKERS {
        match fs::symlink_metadata(git_dir.join(marker)) {
            Ok(_) => return Ok(Some((marker, label))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cannot inspect '{marker}': {err}")),
        }
    }
    Ok(None)
}

fn check_no_active_git_operation(
    ctx: &GitContext,
    project_dir: &Path,
    git_dir: &Path,
) -> Result<(), ApplyCommitOutcome> {
    match active_operation_marker(git_dir) {
        Ok(None) => {}
        Ok(Some((marker, label))) => {
            return Err(ApplyCommitOutcome::StaleOrOverlapping {
                reason: format!("repository has an active Git {label} operation ({marker})"),
            });
        }
        Err(reason) => {
            return Err(ApplyCommitOutcome::GitFailure {
                reason: format!("cannot check for active Git operations: {reason}"),
            });
        }
    }
    let unmerged = ctx
        .run_with_options(
            project_dir,
            None,
            &[
                "--literal-pathspecs",
                "-c",
                "core.quotePath=false",
                "ls-files",
                "--unmerged",
                "-z",
            ],
            None,
            true,
        )
        .map_err(map_git_err)?;
    if !unmerged.is_empty() {
        return Err(ApplyCommitOutcome::StaleOrOverlapping {
            reason: "Git index has unmerged conflict entries".to_owned(),
        });
    }
    Ok(())
}

fn temp_index_has_diff(
    ctx: &GitContext,
    project_dir: &Path,
    guest_temp_index: &str,
    pre_head: Option<&str>,
) -> Result<bool, ApplyCommitOutcome> {
    match pre_head {
        Some(head_oid) => match ctx.run_with_options(
            project_dir,
            Some(guest_temp_index),
            &["diff-index", "--cached", "--quiet", head_oid],
            None,
            true,
        ) {
            Ok(_) => Ok(false),
            Err(GitRunError::CommandFailed { code: 1, .. }) => Ok(true),
            Err(err) => Err(map_git_err(err)),
        },
        None => {
            let staged = ctx
                .run_with_options(
                    project_dir,
                    Some(guest_temp_index),
                    &["ls-files", "--stage", "-z"],
                    None,
                    true,
                )
                .map_err(map_git_err)?;
            Ok(!staged.is_empty())
        }
    }
}

fn git_config_present(
    ctx: &GitContext,
    project_dir: &Path,
    key: &str,
) -> Result<bool, ApplyCommitOutcome> {
    match ctx.run_with_options(project_dir, None, &["config", "--get", key], None, true) {
        Ok(val) => Ok(!val.trim().is_empty()),
        Err(GitRunError::CommandFailed { code: 1, .. }) => Ok(false),
        Err(err) => Err(map_git_err(err)),
    }
}

fn query_branch_ref(
    ctx: &GitContext,
    project_dir: &Path,
) -> Result<Option<String>, ApplyCommitOutcome> {
    match ctx.run_with_options(
        project_dir,
        None,
        &["symbolic-ref", "-q", "HEAD"],
        None,
        true,
    ) {
        Ok(val) => {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Err(GitRunError::CommandFailed { code: 1, .. }) => Ok(None),
        Err(err) => Err(map_git_err(err)),
    }
}

fn write_temp_index_tree(
    ctx: &GitContext,
    project_dir: &Path,
    guest_temp_index: &str,
) -> Result<String, ApplyCommitOutcome> {
    let out = ctx
        .run_with_options(
            project_dir,
            Some(guest_temp_index),
            &["write-tree"],
            None,
            true,
        )
        .map_err(map_git_err)?;
    Ok(out.trim().to_owned())
}

/// Remove a scratch file in the Git directory on every exit path.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Run `git hook run --ignore-missing <name> [-- args]` against the temporary
/// index. Repository hook paths (`core.hooksPath`) are honoured by Git itself.
fn run_hook(
    run: &CommitRun<'_>,
    guest_temp_index: &str,
    name: &str,
    hook_args: &[&str],
) -> Result<(), ApplyCommitOutcome> {
    let mut args = vec!["hook", "run", "--ignore-missing", name];
    if !hook_args.is_empty() {
        args.push("--");
        args.extend_from_slice(hook_args);
    }
    run.ctx
        .run_with_options(run.project_dir, Some(guest_temp_index), &args, None, true)
        .map(|_| ())
        .map_err(|err| match err {
            GitRunError::LauncherUnavailable(reason) => {
                ApplyCommitOutcome::UnavailableLauncher { reason }
            }
            GitRunError::CommandFailed { detail, .. } => ApplyCommitOutcome::GitFailure {
                reason: format!("{name} hook rejected the commit: {detail}"),
            },
        })
}

/// Run `pre-commit`, `prepare-commit-msg` and `commit-msg` with normal Git
/// semantics against the temporary index, and return the final cleaned message
/// (including hook edits).
fn run_pre_publication_hooks(
    run: &CommitRun<'_>,
    guest_temp_index: &str,
    commit_message: &str,
) -> Result<Vec<u8>, ApplyCommitOutcome> {
    run_hook(run, guest_temp_index, "pre-commit", &[])?;

    // A scratch file with a unique name: never the user's COMMIT_EDITMSG, which
    // an interactive `git commit` in the same checkout may be editing.
    let msg_file = TempFile(temp_admin_path(&run.snapshot.git_dir, "mesa-commit-msg"));
    fs::write(&msg_file.0, format!("{}\n", commit_message.trim_end())).map_err(|err| {
        ApplyCommitOutcome::GitFailure {
            reason: format!("cannot write the commit message file: {err}"),
        }
    })?;
    let guest_msg = run.ctx.guest_path(&msg_file.0);
    // `git commit -m` passes the source `message`.
    let guest_msg = guest_msg.as_str();
    run_hook(
        run,
        guest_temp_index,
        "prepare-commit-msg",
        &[guest_msg, "message"],
    )?;
    run_hook(run, guest_temp_index, "commit-msg", &[guest_msg])?;

    let edited = fs::read(&msg_file.0).map_err(|err| ApplyCommitOutcome::GitFailure {
        reason: format!("cannot read the commit message after hooks: {err}"),
    })?;
    // Same cleanup as `git commit --cleanup=whitespace`.
    let cleaned = run
        .ctx
        .run_with_options(run.project_dir, None, &["stripspace"], Some(&edited), true)
        .map_err(map_git_err)?;
    if cleaned.trim().is_empty() {
        return Err(ApplyCommitOutcome::GitFailure {
            reason: "commit message is empty after repository hooks; refusing to publish"
                .to_owned(),
        });
    }
    let mut message = cleaned.trim_end().to_owned();
    message.push('\n');
    Ok(message.into_bytes())
}

fn create_verified_candidate_and_publish(
    run: &CommitRun<'_>,
    guest_temp_index: &str,
    commit_message: &str,
    expected_tree: &str,
    seams: &mut PublishSeams<'_>,
) -> Result<String, ApplyCommitOutcome> {
    let ctx = run.ctx;
    let project_dir = run.project_dir;
    let pre_head = run.snapshot.head.as_deref();

    // Repository hooks run against the temporary index before any commit
    // object exists or any reference moves.
    let final_message = run_pre_publication_hooks(run, guest_temp_index, commit_message)?;

    let post_hook_tree = write_temp_index_tree(ctx, project_dir, guest_temp_index)?;
    if post_hook_tree != expected_tree {
        return Err(ApplyCommitOutcome::GitFailure {
            reason: format!(
                "a repository hook modified the staged tree (expected {expected_tree}, got {post_hook_tree}); refusing to publish"
            ),
        });
    }
    run.revalidate("after repository hooks")?;

    let has_name = git_config_present(ctx, project_dir, "user.name")?;
    let has_email = git_config_present(ctx, project_dir, "user.email")?;
    let mut args: Vec<&str> = Vec::new();
    if !has_name {
        args.extend_from_slice(&["-c", "user.name=Mesa"]);
    }
    if !has_email {
        args.extend_from_slice(&["-c", "user.email=mesa@localhost"]);
    }
    args.extend_from_slice(&["commit-tree", expected_tree]);
    if let Some(parent) = pre_head {
        args.extend_from_slice(&["-p", parent]);
    }

    // The message arrives on stdin (`commit-tree` reads it when no -m/-F).
    let candidate_oid = ctx
        .run_with_options(
            project_dir,
            Some(guest_temp_index),
            &args,
            Some(&final_message),
            true,
        )
        .map_err(map_git_err)?
        .trim()
        .to_owned();

    let kind = ctx
        .run_with_options(
            project_dir,
            None,
            &["cat-file", "-t", &candidate_oid],
            None,
            true,
        )
        .map_err(map_git_err)?;
    if kind.trim() != "commit" {
        return Err(ApplyCommitOutcome::GitFailure {
            reason: format!("candidate '{candidate_oid}' is not a commit object"),
        });
    }

    let tree_spec = format!("{candidate_oid}^{{tree}}");
    let actual_tree = ctx
        .run_with_options(project_dir, None, &["rev-parse", &tree_spec], None, true)
        .map_err(map_git_err)?;
    if actual_tree.trim() != expected_tree {
        return Err(ApplyCommitOutcome::GitFailure {
            reason: format!(
                "candidate commit tree mismatch (expected {expected_tree}, got {})",
                actual_tree.trim()
            ),
        });
    }

    let parents_raw = ctx
        .run_with_options(
            project_dir,
            None,
            &["rev-list", "--parents", "-n", "1", &candidate_oid],
            None,
            true,
        )
        .map_err(map_git_err)?;
    let mut parts = parents_raw.split_whitespace();
    let _self_oid = parts.next();
    let actual_parents: Vec<&str> = parts.collect();
    let parents_match = match pre_head {
        Some(expected_parent) => actual_parents == [expected_parent],
        None => actual_parents.is_empty(),
    };
    if !parents_match {
        return Err(ApplyCommitOutcome::GitFailure {
            reason: "candidate commit parent list does not match expected baseline".to_owned(),
        });
    }

    // Last ordinary check before Git takes the reference locks.
    run.revalidate("immediately before publication")?;
    if let Some(before_locks) = seams.before_locks.take() {
        before_locks();
    }

    let subject = final_message
        .split(|b| *b == b'\n')
        .next()
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .unwrap_or_default();
    let reflog = format!("commit: {subject}");
    publish_under_reference_locks(run, &candidate_oid, &reflog, seams)?;

    // The locks were released by the commit; confirm the checkout still shows
    // the published candidate. Never reset a reference that moved: report.
    if let Err(outcome) = verify_checkout(
        ctx,
        project_dir,
        run.snapshot,
        Some(&candidate_oid),
        "during publication",
    ) {
        let (_, detail) = outcome.to_notice();
        return Err(ApplyCommitOutcome::GitFailure {
            reason: format!(
                "commit {candidate_oid} was published, but the checkout changed during publication ({detail}); nothing was reset and the real index was not touched. Inspect `git log` and `git status`"
            ),
        });
    }

    Ok(candidate_oid)
}

/// Longest wait for Git to take the reference locks and acknowledge `prepare`.
const PREPARE_ACK_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for Git's `commit: ok` acknowledgement.
const COMMIT_ACK_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest wait for Git to exit after an `abort` request.
const ABORT_EXIT_WAIT: Duration = Duration::from_secs(5);
/// Longest wait for Git to exit after `commit`.
const COMMIT_EXIT_WAIT: Duration = Duration::from_secs(10);

fn is_hex_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A lock file Git must hold while the guarded transaction is prepared.
struct RequiredLock {
    label: &'static str,
    path: PathBuf,
}

/// The lock files that prove Git pinned the checkout: the per-worktree
/// `HEAD.lock`, plus the full branch ref's lock (in the common directory) for a
/// named branch.
fn required_reference_locks(
    ctx: &GitContext,
    project_dir: &Path,
    snapshot: &CheckoutSnapshot,
) -> Result<Vec<RequiredLock>, ApplyCommitOutcome> {
    let mut locks = vec![RequiredLock {
        label: "HEAD",
        path: snapshot.git_dir.join("HEAD.lock"),
    }];
    if let Some(branch_ref) = &snapshot.branch_ref {
        let plausible = branch_ref.starts_with("refs/")
            && !branch_ref.chars().any(char::is_control)
            && branch_ref
                .split('/')
                .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
        if !plausible {
            return Err(ApplyCommitOutcome::PublicationUnsupported {
                reason: format!("unexpected branch reference name '{branch_ref}'"),
            });
        }
        let raw = ctx
            .run_with_options(
                project_dir,
                None,
                &["rev-parse", "--git-common-dir"],
                None,
                true,
            )
            .map_err(map_git_err)?;
        let common_dir = match resolve_admin_dir(
            ctx.workspace(),
            project_dir,
            &raw,
            ctx.maps_guest_paths(),
        ) {
            Ok(dir) => dir,
            Err(detail) => {
                return Err(ApplyCommitOutcome::PublicationUnsupported {
                    reason: format!("cannot locate the reference directory: {detail}"),
                });
            }
        };
        locks.push(RequiredLock {
            label: "branch",
            path: common_dir.join(format!("{branch_ref}.lock")),
        });
    }
    Ok(locks)
}

/// While the transaction is prepared every required lock file must exist. A
/// Git that does not take them (another reference backend, an unexpected
/// version) cannot pin the checkout, so publication is skipped.
fn ensure_locks_held(locks: &[RequiredLock]) -> Result<(), ApplyCommitOutcome> {
    for lock in locks {
        let label = lock.label;
        let path = lock.path.display();
        match fs::symlink_metadata(&lock.path) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(ApplyCommitOutcome::PublicationUnsupported {
                    reason: format!(
                        "Git did not take the {label} reference lock ('{path}'), so the checkout cannot be pinned during publication"
                    ),
                });
            }
            Err(err) => {
                return Err(ApplyCommitOutcome::PublicationUnsupported {
                    reason: format!("cannot inspect the {label} reference lock: {err}"),
                });
            }
        }
    }
    Ok(())
}

/// Abort the prepared transaction (Git releases the locks it created; a lock
/// that belongs to someone else is never touched) and return `outcome`.
fn abort_publication(tx: &mut RefSession, outcome: ApplyCommitOutcome) -> ApplyCommitOutcome {
    if tx.abort(ABORT_EXIT_WAIT) {
        return outcome;
    }
    let (_, detail) = outcome.to_notice();
    ApplyCommitOutcome::GitFailure {
        reason: format!(
            "{detail}; Git did not exit after the abort request, so a reference lock it created may remain (Mesa never removes locks it cannot prove it owns). Look for `*.lock` files in the repository before running Git commands"
        ),
    }
}

/// Move `HEAD` (and the branch it names) to `candidate_oid` in one guarded
/// `git update-ref --stdin` transaction.
///
/// `HEAD` is updated *through* `HEAD` (symbolic: dereferenced to the branch;
/// detached: `option no-deref`), so Git takes `HEAD.lock` (per worktree) as well
/// as the branch's lock, and holds them from `prepare` until `commit`. Nothing
/// can switch the checkout in that window, because switching needs `HEAD.lock`.
/// The checkout is verified while the locks are held and only then is `commit`
/// sent, so an equal-ID branch switch can never be mistaken for the original
/// checkout. A mismatch aborts the transaction; the user's checkout is never
/// reset or switched back.
fn publish_under_reference_locks(
    run: &CommitRun<'_>,
    candidate_oid: &str,
    reflog: &str,
    seams: &mut PublishSeams<'_>,
) -> Result<(), ApplyCommitOutcome> {
    let ctx = run.ctx;
    let project_dir = run.project_dir;
    let snapshot = run.snapshot;
    let old_oid = match snapshot.head.as_deref() {
        Some(head) => head.to_owned(),
        None => "0".repeat(candidate_oid.len()),
    };
    if !is_hex_oid(candidate_oid) || !is_hex_oid(&old_oid) {
        return Err(ApplyCommitOutcome::GitFailure {
            reason: "refusing to publish: unexpected object id format".to_owned(),
        });
    }
    let locks = required_reference_locks(ctx, project_dir, snapshot)?;

    let child = ctx
        .spawn_update_ref_stdin(project_dir, reflog)
        .map_err(map_git_err)?;
    let mut session = RefSession::new(child);

    // `start` makes Git abort if its input ends without an explicit `commit`.
    let mut request = String::from("start\n");
    if snapshot.branch_ref.is_none() {
        request.push_str("option no-deref\n");
    }
    let update = format!("update HEAD {candidate_oid} {old_oid}\n");
    request.push_str(&update);
    request.push_str("prepare\n");
    if let Err(err) = session
        .send(&request)
        .and_then(|()| session.expect("prepare: ok", PREPARE_ACK_TIMEOUT))
    {
        let reason = format!("reference update refused or changed concurrently: {err}");
        let outcome = ApplyCommitOutcome::StaleOrOverlapping { reason };
        return Err(abort_publication(&mut session, outcome));
    }

    // Git now holds the reference locks. Nothing below may move the checkout.
    if let Some(while_prepared) = seams.while_prepared.take() {
        while_prepared();
    }
    let pinned = verify_checkout(
        ctx,
        project_dir,
        snapshot,
        snapshot.head.as_deref(),
        "while the reference locks were held",
    )
    .and_then(|()| ensure_locks_held(&locks));
    if let Err(outcome) = pinned {
        return Err(abort_publication(&mut session, outcome));
    }

    let acknowledged = match session.send_commit() {
        Ok(()) if seams.lose_commit_ack => Err(RefSessionError::TimedOut),
        Ok(()) => session.expect("commit: ok", COMMIT_ACK_TIMEOUT),
        Err(err) => Err(err),
    };
    let exited = session.close(COMMIT_EXIT_WAIT);
    match acknowledged {
        Ok(()) => Ok(()),
        Err(err) => inspect_unconfirmed_publication(run, candidate_oid, &err, exited),
    }
}

/// `commit` was requested but Git's acknowledgement is missing: look at the
/// refs instead of guessing. If the checkout names the candidate, publication
/// happened; otherwise report the candidate and leave everything as it is.
fn inspect_unconfirmed_publication(
    run: &CommitRun<'_>,
    candidate_oid: &str,
    err: &RefSessionError,
    exited: bool,
) -> Result<(), ApplyCommitOutcome> {
    let (ctx, project_dir, snapshot) = (run.ctx, run.project_dir, run.snapshot);
    let stage = "after the commit request";
    let published = verify_checkout(ctx, project_dir, snapshot, Some(candidate_oid), stage);
    if published.is_ok() {
        return Ok(());
    }
    let unchanged =
        verify_checkout(ctx, project_dir, snapshot, snapshot.head.as_deref(), stage).is_ok();
    let state = if unchanged {
        "the checkout still shows its original commit"
    } else {
        "the checkout state could not be confirmed"
    };
    let pending = if exited {
        ""
    } else {
        " Git did not exit and may still complete the update."
    };
    Err(ApplyCommitOutcome::GitFailure {
        reason: format!(
            "publication of commit {candidate_oid} was not confirmed ({err}); {state}.{pending} Nothing was reset and the real index was not touched. Inspect `git log` and `git status`"
        ),
    })
}

struct IndexLockGuard {
    path: PathBuf,
    _file: File,
}

impl Drop for IndexLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Result of reconciling the real index after publication.
struct IndexReport {
    note: String,
    /// `true` when the real index was left unreconciled.
    incomplete: bool,
}

fn describe_paths(paths: &[String]) -> String {
    const SHOWN: usize = 10;
    let mut text = paths
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > SHOWN {
        text.push_str(&format!(" and {} more", paths.len() - SHOWN));
    }
    text
}

/// Non-mutating recovery text: names the commit and the affected paths and
/// points at read-only inspection. It never suggests a repository-wide reset.
fn incomplete_index(post_head: &str, paths: &[String], detail: &str) -> IndexReport {
    IndexReport {
        note: format!(
            "commit {post_head} was created, but the real Git index was not fully reconciled: {detail}. Affected paths: {}. Nothing was reset, unstaged or unlocked. Inspect `git status` and `git diff --cached` before changing the index",
            describe_paths(paths)
        ),
        incomplete: true,
    }
}

/// Fold the applied entries into the real index under `index.lock`, preserving
/// every unrelated staged entry and any path whose staging changed meanwhile.
fn reconcile_real_index<R>(
    run: &CommitRun<'_>,
    post_head: &str,
    changes: &[AppliedChange],
    before_reconcile: R,
    inject_upsert_failure: bool,
) -> Option<IndexReport>
where
    R: FnOnce(),
{
    let ctx = run.ctx;
    let project_dir = run.project_dir;
    let targets = run.targets;
    before_reconcile();

    // The same resolved administrative directory used for the checks.
    let git_dir = &run.snapshot.git_dir;
    let real_index_path = git_dir.join("index");
    let lock_path = git_dir.join("index.lock");
    let lock_file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            // Someone else's lock: leave it exactly as it is.
            return Some(incomplete_index(
                post_head,
                targets,
                "index.lock is held by another process and was left in place",
            ));
        }
        Err(err) => {
            return Some(incomplete_index(
                post_head,
                targets,
                &format!("could not acquire index.lock ({err})"),
            ));
        }
    };
    let _lock_guard = IndexLockGuard {
        path: lock_path,
        _file: lock_file,
    };

    // With the lock held no checkout can switch HEAD underneath us (Git needs
    // the index lock to do so). Confirm this is still the intended checkout
    // before reading or writing the real index.
    if let Err(outcome) = verify_checkout(
        ctx,
        project_dir,
        run.snapshot,
        Some(post_head),
        "before the real index was reconciled",
    ) {
        return Some(incomplete_index(
            post_head,
            targets,
            &format!("{}; the real index was not touched", outcome.to_notice().1),
        ));
    }

    let recon_temp = TempIndex(temp_admin_path(git_dir, "mesa-index"));
    if real_index_path.exists() {
        if let Err(err) = fs::copy(&real_index_path, &recon_temp.0) {
            return Some(incomplete_index(
                post_head,
                targets,
                &format!("could not stage an index copy ({err})"),
            ));
        }
    }
    let guest_recon_index = ctx.guest_path(&recon_temp.0);

    let committed_tree = match query_tree_entries(ctx, project_dir, post_head, targets) {
        Ok(tree) => tree,
        Err(err) => {
            return Some(incomplete_index(post_head, targets, &err.to_notice().1));
        }
    };
    let now_index = match query_index_entries(ctx, project_dir, Some(&guest_recon_index), targets) {
        Ok(idx) => idx,
        Err(err) => {
            return Some(incomplete_index(post_head, targets, &err.to_notice().1));
        }
    };

    let mut removals = Vec::new();
    let mut upserts = Vec::new();
    let mut skipped = Vec::new();
    for change in changes {
        if now_index.get(&change.path) != run.pre_index.get(&change.path) {
            skipped.push(change.path.clone());
            continue;
        }
        match committed_tree.get(&change.path) {
            Some(entry) => {
                upserts.extend_from_slice(
                    format!("{} {}\t{}\0", entry.mode, entry.oid, change.path).as_bytes(),
                );
            }
            None => {
                removals.extend_from_slice(change.path.as_bytes());
                removals.push(0);
            }
        }
    }

    if !removals.is_empty() {
        if let Err(err) = ctx.run_with_options(
            project_dir,
            Some(&guest_recon_index),
            &["update-index", "-z", "--force-remove", "--stdin"],
            Some(&removals),
            true,
        ) {
            return Some(incomplete_index(post_head, targets, &err.to_string()));
        }
    }
    if inject_upsert_failure {
        return Some(incomplete_index(
            post_head,
            targets,
            "injected upsert failure",
        ));
    }
    if !upserts.is_empty() {
        if let Err(err) = ctx.run_with_options(
            project_dir,
            Some(&guest_recon_index),
            &["update-index", "-z", "--index-info"],
            Some(&upserts),
            true,
        ) {
            return Some(incomplete_index(post_head, targets, &err.to_string()));
        }
    }
    if let Err(err) = fs::rename(&recon_temp.0, &real_index_path) {
        return Some(incomplete_index(
            post_head,
            targets,
            &format!("could not install the reconciled index ({err})"),
        ));
    }
    if skipped.is_empty() {
        None
    } else {
        Some(IndexReport {
            note: format!(
                "commit {post_head}: kept your concurrently staged entries for: {}. Inspect `git status` and `git diff --cached`",
                describe_paths(&skipped)
            ),
            incomplete: false,
        })
    }
}

#[cfg(test)]
#[path = "git_apply_tests.rs"]
mod tests;
