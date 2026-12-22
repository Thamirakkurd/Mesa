//! Isolated `.mesa-drafts/<project_root>/` workspace lifecycle:
//! pure-Rust copy, snapshot revisions (`.mesa-revs/rev-0..N`), revert,
//! 3-way merge Apply (excluding harness files), Discard, and status JSON.
//!
//! Never spawns host `git` (Android has no `/system/bin/git`).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::files::safe_join;

use super::{DraftStatusSnapshot, DRAFT_META_FILES, DRAFT_SKIP_DIRS};

/// Hidden directory under `<workspace_root>` holding all UI drafts.
pub const DRAFTS_DIR_NAME: &str = ".mesa-drafts";

/// Hidden directory inside a draft holding pure-Rust revision snapshots.
pub const REVS_DIR_NAME: &str = ".mesa-revs";

/// Manifest listing files Mesa added to make the preview build; Apply never
/// copies these into the user's real repository.
pub const HARNESS_MANIFEST: &str = ".mesa-harness.json";

/// Status snapshot file read by the `draft_status` builtin tool.
pub const DRAFT_STATUS_FILE: &str = ".mesa-draft-status.json";

/// Directories always skipped when copying/snapshotting a project.
const SKIP_DIRS: &[&str] = DRAFT_SKIP_DIRS;

/// Internal Mesa metadata files excluded from snapshots and Apply.
const META_FILES: &[&str] = DRAFT_META_FILES;

/// Manifest of Mesa-owned preview harness files inside a draft.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HarnessManifest {
    pub files: Vec<String>,
    /// FNV-1a fingerprint (hex) of each listed file's content when Mesa
    /// last injected into it. A listed file that also exists in the user's
    /// project (for example a patched `Cargo.toml`) is excluded from Apply
    /// only while it still matches this fingerprint; once someone edits it
    /// further it is a user change again instead of staying blacklisted.
    #[serde(default)]
    pub fingerprints: BTreeMap<String, String>,
}

/// One file Apply could not process because of an I/O error.
#[derive(Debug, Clone)]
pub struct ApplyFailure {
    pub path: String,
    pub error: String,
}

/// File state observed at the Apply execution boundary, distinguishing an
/// absent path from an empty regular file without duplicating project bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    Absent,
    File {
        sha256: [u8; 32],
        len: u64,
        executable: bool,
    },
}

impl FileState {
    /// Build a [`FileState::File`] digest from raw bytes and its POSIX exec bit.
    pub(crate) fn from_bytes(bytes: &[u8], executable: bool) -> Self {
        Self::File {
            sha256: Sha256::digest(bytes).into(),
            len: bytes.len() as u64,
            executable,
        }
    }
}

/// One confirmed file write, creation, or deletion collected at the Apply
/// execution boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedChange {
    pub path: String,
    pub pre: FileState,
    pub post: FileState,
}

/// Result of applying a draft back to the user's real project.
#[derive(Debug, Clone, Default)]
pub struct ApplyReport {
    /// Files actually written to / removed from the project.
    pub applied_files: Vec<String>,
    /// Confirmed changes (`pre -> post`) collected at the execution boundary.
    pub applied_changes: Vec<AppliedChange>,
    /// Edits that collided with independent project changes (conflict markers
    /// or a `.ui-draft` sidecar were written instead of overwriting).
    pub conflict_files: Vec<String>,
    /// Draft deletions whose project file was modified or replaced after the
    /// baseline; the project file was kept untouched.
    pub delete_conflicts: Vec<String>,
    /// Paths that already matched the draft (or were already absent): no-ops.
    pub unchanged_files: Vec<String>,
    /// Operations that failed. Never also listed in `applied_files`.
    pub failed_files: Vec<ApplyFailure>,
}

impl ApplyReport {
    /// `true` only when every planned change landed with no conflict or error.
    pub fn is_clean(&self) -> bool {
        self.conflict_files.is_empty()
            && self.delete_conflicts.is_empty()
            && self.failed_files.is_empty()
    }

    /// Human-readable description of conflicts/failures, or `None` when clean.
    pub fn problem_summary(&self) -> Option<String> {
        if self.is_clean() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        if let Some(first) = self.failed_files.first() {
            parts.push(format!(
                "{} file(s) failed (first: {}: {}); run Apply again to retry",
                self.failed_files.len(),
                first.path,
                first.error
            ));
        }
        if !self.conflict_files.is_empty() {
            parts.push(format!(
                "merge conflicts in: {}",
                self.conflict_files.join(", ")
            ));
        }
        if !self.delete_conflicts.is_empty() {
            parts.push(format!(
                "kept project files you changed that the draft deleted: {}",
                self.delete_conflicts.join(", ")
            ));
        }
        Some(parts.join("; "))
    }
}

/// Resolve `<workspace_root>/.mesa-drafts/<project_root>`.
pub fn draft_root(workspace_root: &Path, project_root: &str) -> io::Result<PathBuf> {
    let base = workspace_root.join(DRAFTS_DIR_NAME);
    fs::create_dir_all(&base)?;
    safe_join(&base, project_root).map_err(io::Error::other)
}

/// Make `draft_dir` ready for a (re)started draft of `project_dir`.
///
/// A draft folder that already holds its `rev-0` baseline is **reused as
/// is**: resuming a stopped draft keeps every edit and the full revision
/// history. Only when no baseline exists is a fresh copy made and snapshotted
/// as `rev-0`. Returns `true` when an existing draft was reused.
pub fn prepare_draft(project_dir: &Path, draft_dir: &Path) -> io::Result<bool> {
    if rev_dir(draft_dir, 0).is_dir() {
        return Ok(true);
    }
    copy_to_draft(project_dir, draft_dir)?;
    init_draft_git(draft_dir)?;
    Ok(false)
}

/// Highest `rev-N` snapshot present in `draft_dir` (0 when none).
pub fn latest_snapshot_rev(draft_dir: &Path) -> u32 {
    let Ok(entries) = fs::read_dir(draft_dir.join(REVS_DIR_NAME)) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_prefix("rev-")
                .and_then(|n| n.parse::<u32>().ok())
        })
        .max()
        .unwrap_or(0)
}

/// Copy `src_dir` into `dst_dir`, skipping build artifacts and `.git`.
///
/// Always a **fresh** copy (any existing `dst_dir` is replaced); resume
/// paths must go through [`prepare_draft`] instead.
pub fn copy_to_draft(src_dir: &Path, dst_dir: &Path) -> io::Result<usize> {
    if dst_dir.exists() {
        fs::remove_dir_all(dst_dir)?;
    }
    fs::create_dir_all(dst_dir)?;
    let mut copied = 0usize;
    copy_dir_recursive(src_dir, src_dir, dst_dir, &mut copied)?;
    Ok(copied)
}

fn copy_dir_recursive(
    root: &Path,
    current: &Path,
    dst_root: &Path,
    copied: &mut usize,
) -> io::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if SKIP_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let target = safe_join(dst_root, &rel.to_string_lossy()).map_err(io::Error::other)?;
            fs::create_dir_all(&target)?;
            copy_dir_recursive(root, &path, dst_root, copied)?;
        } else if meta.is_file() {
            if META_FILES.contains(&name_str.as_ref()) {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let target = safe_join(dst_root, &rel.to_string_lossy()).map_err(io::Error::other)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&path, &target)?;
            *copied += 1;
        }
    }
    Ok(())
}

/// Load `.mesa-harness.json` from a draft directory (empty when absent).
pub fn load_harness_manifest(draft_dir: &Path) -> HarnessManifest {
    let path = draft_dir.join(HARNESS_MANIFEST);
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Record a Mesa-owned preview file in `.mesa-harness.json`.
pub fn record_harness_file(draft_dir: &Path, rel_path: &str) -> io::Result<()> {
    let mut manifest = load_harness_manifest(draft_dir);
    let norm = rel_path.replace('\\', "/");
    if let Ok(bytes) = fs::read(draft_dir.join(&norm)) {
        manifest
            .fingerprints
            .insert(norm.clone(), fingerprint(&bytes));
    }
    if !manifest.files.iter().any(|f| f == &norm) {
        manifest.files.push(norm);
    }
    let body = serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?;
    fs::write(draft_dir.join(HARNESS_MANIFEST), body)
}

/// Write `.mesa-draft-status.json` so the `draft_status` tool reads fresh state.
pub fn write_draft_status(draft_dir: &Path, snapshot: &DraftStatusSnapshot) -> io::Result<()> {
    let body = serde_json::to_string_pretty(snapshot).map_err(io::Error::other)?;
    fs::write(draft_dir.join(DRAFT_STATUS_FILE), body)
}

/// Snapshot initial baseline (`rev-0`) inside `<draft_dir>/.mesa-revs/rev-0`.
pub fn init_draft_git(draft_dir: &Path) -> io::Result<()> {
    snapshot_revision(draft_dir, 0)
}

/// Snapshot revision `rev` and return `(files_changed, insertions, deletions)`
/// compared to the previous revision, or `None` (and no snapshot) when the
/// draft's user files are unchanged.
pub fn commit_draft_revision(
    draft_dir: &Path,
    rev: u32,
    _summary: &str,
) -> io::Result<Option<(u32, u32, u32)>> {
    // Mesa's own preview-harness writes (and re-injection after a revert)
    // are not user changes and must never mint a revision.
    let manifest = load_harness_manifest(draft_dir);
    let mut prev_map = collect_file_bytes(&rev_dir(draft_dir, rev.saturating_sub(1)));
    let mut curr_map = collect_file_bytes(draft_dir);
    for file in &manifest.files {
        prev_map.remove(file);
        curr_map.remove(file);
    }
    let stats = diff_stats(&prev_map, &curr_map);
    if stats.0 == 0 {
        return Ok(None);
    }
    snapshot_revision(draft_dir, rev)?;
    Ok(Some(stats))
}

/// Restore the draft working tree to saved snapshot `rev`.
pub fn revert_draft_revision(draft_dir: &Path, rev: u32) -> io::Result<()> {
    let snap = rev_dir(draft_dir, rev);
    if !snap.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Draft revision rev-{rev} not found"),
        ));
    }
    let current = collect_rel_paths(draft_dir);
    let target = collect_rel_paths(&snap);
    for rel in current.difference(&target) {
        if let Ok(p) = safe_join(draft_dir, rel) {
            let _ = fs::remove_file(p);
        }
    }
    let mut restored = 0usize;
    copy_dir_recursive(&snap, &snap, draft_dir, &mut restored)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathKind {
    Missing,
    File { executable: bool },
    Dir,
    Symlink,
}

/// Filesystem operations Apply performs on the user's real project and on the
/// draft/baseline scans. A seam so tests can inject deterministic I/O errors.
trait ApplyFs {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn path_kind(&self, path: &Path) -> io::Result<PathKind>;
}

struct RealFs;

impl ApplyFs for RealFs {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        fs::write(path, bytes)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)
    }

    fn path_kind(&self, path: &Path) -> io::Result<PathKind> {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    Ok(PathKind::Symlink)
                } else if meta.is_dir() {
                    Ok(PathKind::Dir)
                } else if meta.is_file() {
                    #[cfg(unix)]
                    let executable = {
                        use std::os::unix::fs::PermissionsExt;
                        meta.permissions().mode() & 0o100 != 0
                    };
                    #[cfg(not(unix))]
                    let executable = false;
                    Ok(PathKind::File { executable })
                } else {
                    Ok(PathKind::Symlink)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(PathKind::Missing),
            Err(err) => Err(scan_error(path, &err)),
        }
    }
}

/// Apply draft changes since `rev-0` into `project_dir`, excluding harness files.
///
/// Fails (writing nothing) when the baseline or draft cannot be scanned
/// completely, or a project file needed for a decision cannot be read.
pub fn apply_draft_to_project(draft_dir: &Path, project_dir: &Path) -> io::Result<ApplyReport> {
    apply_draft_with(&RealFs, draft_dir, project_dir)
}

/// What Apply intends to do to one project file.
enum StepKind<'a> {
    /// Replace/create with the draft's bytes (project unchanged since baseline).
    Write(&'a [u8]),
    /// Remove a project file that still equals its baseline.
    Delete,
    /// Text conflict: write conflict markers around both versions.
    Merge(&'a [u8]),
    /// Binary conflict: keep the project file, drop the draft beside it.
    Sidecar(&'a [u8]),
}

struct Step<'a> {
    rel: &'a str,
    real_file: PathBuf,
    /// Project bytes the decision was based on (`None` = file must be absent).
    expect: Option<Vec<u8>>,
    /// POSIX executable bit observed during planning when `expect` is `Some`.
    expect_exec: bool,
    kind: StepKind<'a>,
}

enum TargetCheck {
    Ready { path: PathBuf, executable: bool },
    Conflict,
}

fn inspect_project_target(
    fs_ops: &dyn ApplyFs,
    project_dir: &Path,
    rel: &str,
) -> io::Result<TargetCheck> {
    if rel.is_empty() || rel.contains('\0') || rel.starts_with('/') || rel.starts_with('\\') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsafe relative path '{rel}'"),
        ));
    }
    let segments: Vec<&str> = rel.split('/').collect();
    if segments
        .iter()
        .any(|seg| seg.is_empty() || *seg == "." || *seg == ".." || *seg == ".git")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsafe relative path '{rel}'"),
        ));
    }
    let mut cur = project_dir.to_path_buf();
    for seg in &segments[..segments.len() - 1] {
        cur.push(seg);
        match fs_ops.path_kind(&cur)? {
            PathKind::Missing => break,
            PathKind::Dir => {}
            PathKind::Symlink | PathKind::File { .. } => return Ok(TargetCheck::Conflict),
        }
    }
    let candidate = project_dir.join(rel);
    match fs_ops.path_kind(&candidate)? {
        PathKind::Dir | PathKind::Symlink => Ok(TargetCheck::Conflict),
        PathKind::Missing => {
            let confined = safe_join(project_dir, rel).map_err(io::Error::other)?;
            Ok(TargetCheck::Ready {
                path: confined,
                executable: false,
            })
        }
        PathKind::File { executable } => {
            let confined = safe_join(project_dir, rel).map_err(io::Error::other)?;
            Ok(TargetCheck::Ready {
                path: confined,
                executable,
            })
        }
    }
}

fn scan_error(path: &Path, err: &io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

/// Complete, fallible scan of `root`: any unreadable directory, entry or file
/// aborts, so an incomplete view can never pass for a deletion.
fn scan_files(fs_ops: &dyn ApplyFs, root: &Path) -> io::Result<BTreeMap<String, Vec<u8>>> {
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is missing", root.display()),
        ));
    }
    let mut out = BTreeMap::new();
    scan_dir(fs_ops, root, root, &mut out)?;
    Ok(out)
}

fn scan_dir(
    fs_ops: &dyn ApplyFs,
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir).map_err(|err| scan_error(dir, &err))? {
        let entry = entry.map_err(|err| scan_error(dir, &err))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|err| scan_error(&path, &err))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !SKIP_DIRS.contains(&name_str.as_ref()) {
                scan_dir(fs_ops, root, &path, out)?;
            }
        } else if meta.is_file() && !META_FILES.contains(&name_str.as_ref()) {
            let bytes = fs_ops.read(&path).map_err(|err| scan_error(&path, &err))?;
            if let Ok(rel) = path.strip_prefix(root) {
                out.insert(rel.to_string_lossy().replace('\\', "/"), bytes);
            }
        }
    }
    Ok(())
}

/// Read a project file: `Ok(None)` only when it does not exist.
fn read_real(fs_ops: &dyn ApplyFs, path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs_ops.read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(scan_error(path, &err)),
    }
}

fn apply_draft_with(
    fs_ops: &dyn ApplyFs,
    draft_dir: &Path,
    project_dir: &Path,
) -> io::Result<ApplyReport> {
    let manifest = load_harness_manifest(draft_dir);
    let base_map = scan_files(fs_ops, &rev_dir(draft_dir, 0))?;
    let draft_map = scan_files(fs_ops, draft_dir)?;
    // Only genuinely Mesa-injected files are excluded: files Mesa created,
    // or user files (e.g. `Cargo.toml`) still byte-identical to Mesa's
    // injection. A listed user file edited since is applied normally.
    let excluded: HashSet<&str> = manifest
        .files
        .iter()
        .map(String::as_str)
        .filter(|rel| {
            if !base_map.contains_key(*rel) {
                return true;
            }
            match (manifest.fingerprints.get(*rel), draft_map.get(*rel)) {
                (Some(stored), Some(bytes)) => *stored == fingerprint(bytes),
                _ => true,
            }
        })
        .collect();

    let mut all_paths: HashSet<&String> = HashSet::new();
    all_paths.extend(base_map.keys());
    all_paths.extend(draft_map.keys());
    let mut sorted: Vec<&String> = all_paths.into_iter().collect();
    sorted.sort();

    // Phase 1: plan. Reads only; any error aborts before the first write.
    let mut report = ApplyReport::default();
    let mut steps: Vec<Step<'_>> = Vec::new();
    for rel in sorted {
        if META_FILES.contains(&rel.as_str()) || excluded.contains(rel.as_str()) {
            continue;
        }
        let base = base_map.get(rel);
        let curr = draft_map.get(rel);
        if base == curr {
            continue;
        }
        plan_one_file(
            fs_ops,
            project_dir,
            rel,
            base,
            curr,
            &mut report,
            &mut steps,
        )?;
    }

    // Phase 2: execute, re-verifying each project file right before touching it.
    for step in steps {
        execute_step(fs_ops, project_dir, step, &mut report);
    }
    Ok(report)
}

fn plan_one_file<'a>(
    fs_ops: &dyn ApplyFs,
    project_dir: &Path,
    rel: &'a str,
    base: Option<&Vec<u8>>,
    curr: Option<&'a Vec<u8>>,
    report: &mut ApplyReport,
    steps: &mut Vec<Step<'a>>,
) -> io::Result<()> {
    let (real_file, expect_exec) = match inspect_project_target(fs_ops, project_dir, rel)? {
        TargetCheck::Ready { path, executable } => (path, executable),
        TargetCheck::Conflict => {
            // The project replaced this path (or an ancestor) with a directory or symlink.
            if curr.is_some() {
                report.conflict_files.push(rel.to_owned());
            } else {
                report.delete_conflicts.push(rel.to_owned());
            }
            return Ok(());
        }
    };
    let real_bytes = read_real(fs_ops, &real_file)?;
    let Some(curr_bytes) = curr else {
        // Draft deleted a file that existed at the baseline: remove it only
        // while the project copy is still byte-identical to that baseline.
        let still_baseline = matches!((&real_bytes, base), (Some(r), Some(b)) if r == b);
        if real_bytes.is_none() {
            report.unchanged_files.push(rel.to_owned());
        } else if still_baseline {
            steps.push(Step {
                rel,
                real_file,
                expect: real_bytes,
                expect_exec,
                kind: StepKind::Delete,
            });
        } else {
            report.delete_conflicts.push(rel.to_owned());
        }
        return Ok(());
    };
    if real_bytes.as_deref() == Some(curr_bytes.as_slice()) {
        report.unchanged_files.push(rel.to_owned());
        return Ok(());
    }
    let unchanged_in_real = match (base, &real_bytes) {
        (Some(b), Some(r)) => b == r,
        (None, None) => true,
        _ => false,
    };
    let kind = if unchanged_in_real {
        StepKind::Write(curr_bytes)
    } else if is_binary(curr_bytes) || real_bytes.as_deref().is_some_and(is_binary) {
        StepKind::Sidecar(curr_bytes)
    } else if real_bytes
        .as_deref()
        .is_some_and(|real| is_pending_merge(real, curr_bytes))
    {
        // A previous Apply already left this exact conflict in the project.
        report.conflict_files.push(rel.to_owned());
        return Ok(());
    } else {
        StepKind::Merge(curr_bytes)
    };
    steps.push(Step {
        rel,
        real_file,
        expect: real_bytes,
        expect_exec,
        kind,
    });
    Ok(())
}

/// Conflict-marker text Apply writes for a text conflict.
fn merge_markers(real: &[u8], draft: &[u8]) -> Vec<u8> {
    // Built from raw bytes so non-UTF-8 content in either side is preserved.
    let mut merged: Vec<u8> = Vec::new();
    merged.extend_from_slice(b"<<<<<<< project\n");
    merged.extend_from_slice(real);
    merged.extend_from_slice(b"\n=======\n");
    merged.extend_from_slice(draft);
    merged.extend_from_slice(b"\n>>>>>>> ui-draft\n");
    merged
}

/// Whether `real` already is an unresolved Apply conflict for `draft`.
fn is_pending_merge(real: &[u8], draft: &[u8]) -> bool {
    let mut tail = b"\n=======\n".to_vec();
    tail.extend_from_slice(draft);
    tail.extend_from_slice(b"\n>>>>>>> ui-draft\n");
    real.starts_with(b"<<<<<<< project\n") && real.ends_with(&tail)
}

fn fail(report: &mut ApplyReport, rel: &str, err: &io::Error) {
    report.failed_files.push(ApplyFailure {
        path: rel.to_owned(),
        error: err.to_string(),
    });
}

fn execute_step(
    fs_ops: &dyn ApplyFs,
    project_dir: &Path,
    step: Step<'_>,
    report: &mut ApplyReport,
) {
    let Step {
        rel,
        real_file,
        expect,
        expect_exec,
        kind,
    } = step;
    let pre_exec = match inspect_project_target(fs_ops, project_dir, rel) {
        Ok(TargetCheck::Ready { executable, .. }) => {
            if expect.is_some() && executable != expect_exec {
                match kind {
                    StepKind::Delete => report.delete_conflicts.push(rel.to_owned()),
                    _ => report.conflict_files.push(rel.to_owned()),
                }
                return;
            }
            executable
        }
        Ok(TargetCheck::Conflict) => {
            match kind {
                StepKind::Delete => report.delete_conflicts.push(rel.to_owned()),
                _ => report.conflict_files.push(rel.to_owned()),
            }
            return;
        }
        Err(err) => {
            fail(report, rel, &err);
            return;
        }
    };
    // Re-verify: the project file must still be what the plan decided on.
    match read_real(fs_ops, &real_file) {
        Ok(now) if now == expect => {}
        Ok(_) => {
            match kind {
                StepKind::Delete => report.delete_conflicts.push(rel.to_owned()),
                _ => report.conflict_files.push(rel.to_owned()),
            }
            return;
        }
        Err(err) => {
            fail(report, rel, &err);
            return;
        }
    }
    let pre = match &expect {
        None => FileState::Absent,
        Some(bytes) => FileState::from_bytes(bytes, pre_exec),
    };
    let outcome = match kind {
        StepKind::Delete => fs_ops.remove_file(&real_file),
        StepKind::Write(bytes) => write_with_parents(fs_ops, &real_file, bytes),
        StepKind::Merge(draft) => write_with_parents(
            fs_ops,
            &real_file,
            &merge_markers(expect.as_deref().unwrap_or_default(), draft),
        ),
        StepKind::Sidecar(draft) => match write_sidecar(fs_ops, &real_file, draft) {
            Ok(()) => {
                report.conflict_files.push(rel.to_owned());
                return;
            }
            Err(err) => Err(err),
        },
    };
    match (outcome, &kind) {
        (Ok(()), StepKind::Merge(_)) => report.conflict_files.push(rel.to_owned()),
        (Ok(()), StepKind::Delete) => {
            report.applied_files.push(rel.to_owned());
            report.applied_changes.push(AppliedChange {
                path: rel.to_owned(),
                pre,
                post: FileState::Absent,
            });
        }
        (Ok(()), StepKind::Write(bytes)) => {
            let post_exec = match fs_ops.path_kind(&real_file) {
                Ok(PathKind::File { executable }) => executable,
                _ => pre_exec,
            };
            report.applied_files.push(rel.to_owned());
            report.applied_changes.push(AppliedChange {
                path: rel.to_owned(),
                pre,
                post: FileState::from_bytes(bytes, post_exec),
            });
        }
        (Ok(()), StepKind::Sidecar(_)) => {}
        (Err(err), _) => fail(report, rel, &err),
    }
}

fn write_with_parents(fs_ops: &dyn ApplyFs, path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs_ops.create_dir_all(parent)?;
    }
    fs_ops.write(path, bytes)
}

/// Drop the draft's bytes beside the project file as `<name>.ui-draft`,
/// never overwriting an unrelated pre-existing sidecar (`.ui-draft.1`, ...).
fn write_sidecar(fs_ops: &dyn ApplyFs, real_file: &Path, draft: &[u8]) -> io::Result<()> {
    for attempt in 0..100u32 {
        let mut name = real_file.as_os_str().to_owned();
        name.push(".ui-draft");
        if attempt > 0 {
            name.push(format!(".{attempt}"));
        }
        let candidate = PathBuf::from(name);
        match read_real(fs_ops, &candidate)? {
            None => return fs_ops.write(&candidate, draft),
            Some(existing) if existing == draft => return Ok(()),
            Some(_) => {}
        }
    }
    Err(io::Error::other("too many existing .ui-draft sidecars"))
}

/// Heuristic binary check: a NUL byte in the first 8 KiB.
fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|byte| *byte == 0)
}

/// Deterministic 64-bit FNV-1a fingerprint, hex encoded.
fn fingerprint(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Permanently remove a draft folder.
pub fn discard_draft(draft_dir: &Path) -> io::Result<()> {
    if draft_dir.exists() {
        fs::remove_dir_all(draft_dir)?;
    }
    Ok(())
}

fn rev_dir(draft_dir: &Path, rev: u32) -> PathBuf {
    draft_dir.join(REVS_DIR_NAME).join(format!("rev-{rev}"))
}

fn snapshot_revision(draft_dir: &Path, rev: u32) -> io::Result<()> {
    let dst = rev_dir(draft_dir, rev);
    if dst.exists() {
        fs::remove_dir_all(&dst)?;
    }
    fs::create_dir_all(&dst)?;
    let mut copied = 0usize;
    copy_dir_recursive(draft_dir, draft_dir, &dst, &mut copied)?;
    Ok(())
}

fn collect_rel_paths(root: &Path) -> HashSet<String> {
    collect_file_bytes(root).into_keys().collect()
}

fn collect_file_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    if root.is_dir() {
        walk_bytes(root, root, &mut out);
    }
    out
}

fn walk_bytes(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !SKIP_DIRS.contains(&name_str.as_ref()) {
                walk_bytes(root, &path, out);
            }
        } else if meta.is_file() && !META_FILES.contains(&name_str.as_ref()) {
            if let (Ok(rel), Ok(bytes)) = (path.strip_prefix(root), fs::read(&path)) {
                out.insert(rel.to_string_lossy().replace('\\', "/"), bytes);
            }
        }
    }
}

fn diff_stats(
    prev: &BTreeMap<String, Vec<u8>>,
    curr: &BTreeMap<String, Vec<u8>>,
) -> (u32, u32, u32) {
    let mut keys: HashSet<&String> = HashSet::new();
    keys.extend(prev.keys());
    keys.extend(curr.keys());
    let (mut files, mut ins, mut del) = (0u32, 0u32, 0u32);
    for k in keys {
        let a = prev.get(k);
        let b = curr.get(k);
        if a == b {
            continue;
        }
        files += 1;
        let la = a.map(|v| count_lines(v)).unwrap_or(0);
        let lb = b.map(|v| count_lines(v)).unwrap_or(0);
        if lb >= la {
            ins += (lb - la) as u32;
        } else {
            del += (la - lb) as u32;
        }
    }
    (files, ins, del)
}

fn count_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|&&b| b == b'\n').count() + 1
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
