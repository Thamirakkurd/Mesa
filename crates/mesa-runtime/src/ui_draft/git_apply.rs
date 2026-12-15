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

use sha2::{Digest, Sha256};

use crate::git::checkpoint::{
    resolve_git_dir, temp_index_path, GitContext, GitRunError, TempIndex,
};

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
        index_note: Option<String>,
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
            } => {
                let mut text =
                    format!("Committed {commit_id} ({files_committed} file(s)): {summary}");
                if let Some(note) = index_note {
                    text.push_str(&format!(" ({note})"));
                }
                (true, text)
            }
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

/// Commit only the verified changes in `changes` inside `project_dir`.
pub(crate) fn commit_applied_changes(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
) -> ApplyCommitOutcome {
    commit_applied_changes_with_hook(ctx, project_dir, commit_message, changes, || {})
}

/// Internal entry point with a deterministic pre-commit seam for regression tests.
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
        before_commit,
        || {},
        false,
    )
}

/// Internal entry point with deterministic pre-commit and pre-reconcile seams for regression tests.
pub(crate) fn commit_applied_changes_with_seams<F, R>(
    ctx: &GitContext,
    project_dir: &Path,
    commit_message: &str,
    changes: &[AppliedChange],
    before_commit: F,
    before_reconcile: R,
    inject_reconcile_upsert_failure: bool,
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
    if let Err(outcome) = check_repo_root(ctx, project_dir) {
        return outcome;
    }
    if let Err(outcome) = check_no_active_git_operation(ctx, project_dir) {
        return outcome;
    }
    let core_filemode = match query_core_filemode(ctx, project_dir) {
        Ok(mode) => mode,
        Err(outcome) => return outcome,
    };
    let pre_head = match query_head(ctx, project_dir) {
        Ok(head) => head,
        Err(outcome) => return outcome,
    };
    let pre_branch_ref = match query_branch_ref(ctx, project_dir) {
        Ok(branch) => branch,
        Err(outcome) => return outcome,
    };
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

    let temp_index = TempIndex(temp_index_path(ctx, project_dir));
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

    // Re-check HEAD, branch identity, real index, and worktree right before hooks and publication.
    match query_head(ctx, project_dir) {
        Ok(now_head) if now_head == pre_head => {}
        Ok(_) => {
            return ApplyCommitOutcome::StaleOrOverlapping {
                reason: "repository HEAD changed before commit".to_owned(),
            };
        }
        Err(outcome) => return outcome,
    }
    match query_branch_ref(ctx, project_dir) {
        Ok(now_branch) if now_branch == pre_branch_ref => {}
        Ok(_) => {
            return ApplyCommitOutcome::StaleOrOverlapping {
                reason: "active Git branch changed before commit".to_owned(),
            };
        }
        Err(outcome) => return outcome,
    }
    match query_index_entries(ctx, project_dir, None, &targets) {
        Ok(now_index) if now_index == pre_index => {}
        Ok(_) => {
            return ApplyCommitOutcome::StaleOrOverlapping {
                reason: "Git index changed before commit".to_owned(),
            };
        }
        Err(outcome) => return outcome,
    }
    if let Err(outcome) = verify_worktree_post_state(project_dir, changes, core_filemode) {
        return outcome;
    }
    if let Err(outcome) = check_no_active_git_operation(ctx, project_dir) {
        return outcome;
    }

    let post_head = match create_verified_candidate_and_publish(
        ctx,
        project_dir,
        &guest_temp_index,
        commit_message,
        &expected_tree,
        pre_head.as_deref(),
        pre_branch_ref.as_deref(),
    ) {
        Ok(sha) => sha,
        Err(outcome) => return outcome,
    };

    let index_note = reconcile_real_index(
        ctx,
        project_dir,
        &post_head,
        changes,
        &targets,
        &pre_index,
        before_reconcile,
        inject_reconcile_upsert_failure,
    );

    ApplyCommitOutcome::Committed {
        commit_id: post_head,
        files_committed: changes.len(),
        summary: commit_message.to_owned(),
        index_note,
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

fn query_git_dir(ctx: &GitContext, project_dir: &Path) -> Result<PathBuf, ApplyCommitOutcome> {
    let raw = ctx
        .run_with_options(project_dir, None, &["rev-parse", "--git-dir"], None, true)
        .map_err(map_git_err)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApplyCommitOutcome::NoGitCheckout {
            reason: "could not resolve repository .git directory".to_owned(),
        });
    }
    let path = Path::new(trimmed);
    Ok(if path.is_absolute() {
        path.to_path_buf()
    } else {
        project_dir.join(path)
    })
}

fn check_no_active_git_operation(
    ctx: &GitContext,
    project_dir: &Path,
) -> Result<(), ApplyCommitOutcome> {
    let git_dir = query_git_dir(ctx, project_dir)?;
    const OPERATION_MARKERS: &[(&str, &str)] = &[
        ("MERGE_HEAD", "merge"),
        ("REBASE_HEAD", "rebase"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "am/rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("sequencer", "sequencer"),
    ];
    for (marker, label) in OPERATION_MARKERS {
        if git_dir.join(marker).exists() {
            return Err(ApplyCommitOutcome::StaleOrOverlapping {
                reason: format!("repository has an active Git {label} operation ({marker})"),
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

fn create_verified_candidate_and_publish(
    ctx: &GitContext,
    project_dir: &Path,
    guest_temp_index: &str,
    commit_message: &str,
    expected_tree: &str,
    pre_head: Option<&str>,
    pre_branch_ref: Option<&str>,
) -> Result<String, ApplyCommitOutcome> {
    // Run the repository's normal pre-commit hook against the temporary index
    // before creating any commit object or touching any branch reference.
    ctx.run_with_options(
        project_dir,
        Some(guest_temp_index),
        &["hook", "run", "--ignore-missing", "pre-commit"],
        None,
        true,
    )
    .map_err(map_git_err)?;

    let post_hook_tree = write_temp_index_tree(ctx, project_dir, guest_temp_index)?;
    if post_hook_tree != expected_tree {
        return Err(ApplyCommitOutcome::GitFailure {
            reason: format!(
                "pre-commit hook modified staged tree (expected {expected_tree}, got {post_hook_tree}); refusing to publish"
            ),
        });
    }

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
    args.extend_from_slice(&["-m", commit_message]);

    let candidate_oid = ctx
        .run_with_options(project_dir, Some(guest_temp_index), &args, None, true)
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

    let old_oid = pre_head.unwrap_or("0000000000000000000000000000000000000000");
    let update_args: Vec<&str> = match pre_branch_ref {
        Some(branch_ref) => vec!["update-ref", branch_ref, &candidate_oid, old_oid],
        None => vec!["update-ref", "--no-deref", "HEAD", &candidate_oid, old_oid],
    };
    ctx.run_with_options(project_dir, None, &update_args, None, true)
        .map_err(|err| ApplyCommitOutcome::StaleOrOverlapping {
            reason: format!("branch reference changed concurrently before publication: {err}"),
        })?;

    Ok(candidate_oid)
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

#[allow(clippy::too_many_arguments)]
fn reconcile_real_index<R>(
    ctx: &GitContext,
    project_dir: &Path,
    post_head: &str,
    changes: &[AppliedChange],
    targets: &[String],
    pre_index: &BTreeMap<String, IndexEntry>,
    before_reconcile: R,
    inject_upsert_failure: bool,
) -> Option<String>
where
    R: FnOnce(),
{
    before_reconcile();

    let git_dir = match query_git_dir(ctx, project_dir) {
        Ok(dir) => dir,
        Err(err) => {
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation failed ({}); run `git reset --mixed HEAD` to resync",
                err.to_notice().1
            ));
        }
    };
    let real_index_path = git_dir.join("index");
    let lock_path = git_dir.join("index.lock");
    let lock_file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation was skipped because index.lock is held by another process; run `git reset --mixed HEAD` to resync"
            ));
        }
        Err(err) => {
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation could not acquire index.lock ({err}); run `git reset --mixed HEAD` to resync"
            ));
        }
    };
    let _lock_guard = IndexLockGuard {
        path: lock_path,
        _file: lock_file,
    };

    let recon_temp = TempIndex(temp_index_path(ctx, project_dir));
    if real_index_path.exists() {
        if let Err(err) = fs::copy(&real_index_path, &recon_temp.0) {
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation failed to stage index copy ({err}); run `git reset --mixed HEAD` to resync"
            ));
        }
    }
    let guest_recon_index = ctx.guest_path(&recon_temp.0);

    let committed_tree = match query_tree_entries(ctx, project_dir, post_head, targets) {
        Ok(tree) => tree,
        Err(err) => {
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation failed ({}); run `git reset --mixed HEAD` to resync",
                err.to_notice().1
            ));
        }
    };
    let now_index = match query_index_entries(ctx, project_dir, Some(&guest_recon_index), targets) {
        Ok(idx) => idx,
        Err(err) => {
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation failed ({}); run `git reset --mixed HEAD` to resync",
                err.to_notice().1
            ));
        }
    };

    let mut removals = Vec::new();
    let mut upserts = Vec::new();
    let mut skipped = Vec::new();
    for change in changes {
        if now_index.get(&change.path) != pre_index.get(&change.path) {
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
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation failed ({err}); run `git reset --mixed HEAD` to resync"
            ));
        }
    }
    if inject_upsert_failure {
        return Some(format!(
            "commit {post_head} succeeded, but real index reconciliation failed (injected upsert failure); run `git reset --mixed HEAD` to resync"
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
            return Some(format!(
                "commit {post_head} succeeded, but real index reconciliation failed ({err}); run `git reset --mixed HEAD` to resync"
            ));
        }
    }
    if let Err(err) = fs::rename(&recon_temp.0, &real_index_path) {
        return Some(format!(
            "commit {post_head} succeeded, but real index reconciliation failed to install index ({err}); run `git reset --mixed HEAD` to resync"
        ));
    }
    if skipped.is_empty() {
        None
    } else {
        Some(format!(
            "preserved concurrent index edits for: {}",
            skipped.join(", ")
        ))
    }
}

#[cfg(test)]
#[path = "git_apply_tests.rs"]
mod tests;
