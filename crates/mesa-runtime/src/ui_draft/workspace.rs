//! Isolated `.mesa-drafts/<project_root>/` workspace lifecycle:
//! pure-Rust copy, snapshot revisions (`.mesa-revs/rev-0..N`), revert,
//! 3-way merge Apply (excluding harness files), Discard, and status JSON.
//!
//! Never spawns host `git` (Android has no `/system/bin/git`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
#[cfg(test)]
use sha2::{Digest, Sha256};

use crate::files::safe_join;

use super::{DraftStatusSnapshot, DRAFT_META_FILES, DRAFT_SKIP_DIRS};

mod apply;
#[cfg(test)]
mod apply_tests;
mod restore;
#[cfg(test)]
mod restore_tests;

pub use apply::apply_draft_to_project;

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
    #[cfg(test)]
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
/// A draft folder that already holds a usable `rev-0` baseline is **reused as
/// is**: resuming keeps every edit and the full revision history. An empty or
/// missing folder gets a fresh copy and its baseline. A folder that holds edits
/// but no usable baseline is left untouched and reported as a recovery error;
/// it is never silently recreated. Returns `true` when an existing draft was
/// reused.
pub fn prepare_draft(project_dir: &Path, draft_dir: &Path) -> io::Result<bool> {
    match snapshot_dir(draft_dir, 0) {
        Ok(_) => return Ok(true),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Draft baseline rev-0 is unusable ({err}); the draft was preserved. \
                     Discard the draft to start again."
                ),
            ));
        }
    }
    if draft_holds_edits(draft_dir)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Draft folder holds edits but no usable rev-0 baseline; it was preserved. \
             Discard the draft to start again.",
        ));
    }
    copy_to_draft(project_dir, draft_dir)?;
    init_draft_git(draft_dir)?;
    Ok(false)
}

/// Highest revision number with a snapshot directory in `draft_dir` (0 when
/// none). A listing that cannot be read is an error, never a lower number.
pub fn latest_snapshot_rev(draft_dir: &Path) -> io::Result<u32> {
    Ok(snapshot_revs(draft_dir)?
        .iter()
        .next_back()
        .copied()
        .unwrap_or(0))
}

/// Copy the user files of `src_dir` into `dst_dir`, skipping build outputs,
/// `.git`, Mesa metadata and `.mesa-revs`. It only adds files: an existing
/// draft is never removed here. [`prepare_draft`] is the guarded entry point.
pub fn copy_to_draft(src_dir: &Path, dst_dir: &Path) -> io::Result<usize> {
    let source = inventory(src_dir)?;
    fs::create_dir_all(dst_dir)?;
    copy_inventory(&source, dst_dir)?;
    Ok(source.files.len())
}

/// Monotonic suffix that keeps staging directory names unique within a process.
static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// Regular files and directories of one tree, keyed by slash-separated path.
/// Built by a fallible walk: an unreadable directory or entry is an error,
/// never an empty or partial tree.
#[derive(Debug, Default)]
struct TreeInventory {
    dirs: BTreeSet<String>,
    files: BTreeMap<String, FileEntry>,
}

#[derive(Debug)]
struct FileEntry {
    path: PathBuf,
    len: u64,
}

/// List every directory and file under `root`. Symlinks are skipped, and so
/// are `SKIP_DIRS` and `META_FILES`, exactly as the copier always did.
fn inventory(root: &Path) -> io::Result<TreeInventory> {
    let mut tree = TreeInventory::default();
    walk_inventory(root, "", &mut tree)?;
    Ok(tree)
}

fn walk_inventory(dir: &Path, prefix: &str, tree: &mut TreeInventory) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let os_name = entry.file_name();
        let name = os_name.to_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("a file name under {} is not valid UTF-8", dir.display()),
            )
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if meta.is_dir() {
            if SKIP_DIRS.contains(&name) {
                continue;
            }
            walk_inventory(&path, &rel, tree)?;
            tree.dirs.insert(rel);
        } else if meta.is_file() {
            if META_FILES.contains(&name) {
                continue;
            }
            tree.files.insert(
                rel,
                FileEntry {
                    path,
                    len: meta.len(),
                },
            );
        }
    }
    Ok(())
}

/// Copy every directory and file of `source` under `dst_root`. Each copied
/// file must have the length the walk recorded, or the copy is rejected.
fn copy_inventory(source: &TreeInventory, dst_root: &Path) -> io::Result<()> {
    for rel in &source.dirs {
        fs::create_dir_all(safe_join(dst_root, rel).map_err(io::Error::other)?)?;
    }
    for (rel, entry) in &source.files {
        let target = safe_join(dst_root, rel).map_err(io::Error::other)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fault_point(Stage::Copy)?;
        let copied = fs::copy(&entry.path, &target)?;
        if copied != entry.len {
            return Err(io::Error::other(format!(
                "{rel} changed while it was being copied"
            )));
        }
    }
    Ok(())
}

/// A staging directory under `.mesa-revs`. Dropping it removes exactly this
/// directory, unless it was published.
struct Staged {
    dir: PathBuf,
    armed: bool,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if self.armed {
            // Scoped to the one directory this operation created.
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Copy the draft's user files into a fresh staging directory under
/// `.mesa-revs` and check the copy against the source before anything is
/// published. The staged bytes are what revision stats and publication use.
fn stage_draft(draft_dir: &Path) -> io::Result<Staged> {
    let revs = ensure_revs_dir(draft_dir)?;
    let source = inventory(draft_dir)?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = revs.join(format!(".staging-{}-{nanos}-{seq}", std::process::id()));
    fs::create_dir(&dir)?;
    let staged = Staged { dir, armed: true };
    copy_inventory(&source, &staged.dir)?;
    let copy = inventory(&staged.dir)?;
    let same_files = copy.files.len() == source.files.len()
        && source
            .files
            .iter()
            .all(|(rel, entry)| copy.files.get(rel).is_some_and(|c| c.len == entry.len));
    if !same_files {
        return Err(io::Error::other("the staged copy does not match the draft"));
    }
    Ok(staged)
}

/// Move a validated staging directory to its final name. The destination must
/// be unclaimed: a published snapshot is never removed or replaced.
fn publish(mut staged: Staged, dst: &Path) -> io::Result<()> {
    ensure_unclaimed(dst)?;
    fs::rename(&staged.dir, dst)?;
    staged.armed = false;
    Ok(())
}

fn ensure_unclaimed(dst: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dst) {
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} already exists; a published revision is never replaced",
                dst.display()
            ),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Create `.mesa-revs` when it is missing. A symlink or a non-directory there
/// is rejected rather than followed.
fn ensure_revs_dir(draft_dir: &Path) -> io::Result<PathBuf> {
    let revs = draft_dir.join(REVS_DIR_NAME);
    if !plain_dir_state(&revs)? {
        fs::create_dir_all(&revs)?;
    }
    Ok(revs)
}

/// `Ok(true)` for a real directory, `Ok(false)` when nothing is there, and an
/// error for a symlink or any other entry. Such a path is never followed.
fn plain_dir_state(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a plain directory", path.display()),
        )),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// The published snapshot `rev`, which must be a real directory.
fn snapshot_dir(draft_dir: &Path, rev: u32) -> io::Result<PathBuf> {
    let revs = draft_dir.join(REVS_DIR_NAME);
    let dir = rev_dir(draft_dir, rev);
    if plain_dir_state(&revs)? && plain_dir_state(&dir)? {
        return Ok(dir);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("Draft revision rev-{rev} not found"),
    ))
}

/// Every revision number that names an entry in `.mesa-revs`. Names outside
/// the `rev-<digits>` shape are ignored; anything out of range is an error.
fn snapshot_revs(draft_dir: &Path) -> io::Result<BTreeSet<u32>> {
    let revs = draft_dir.join(REVS_DIR_NAME);
    let mut found = BTreeSet::new();
    if !plain_dir_state(&revs)? {
        return Ok(found);
    }
    for entry in fs::read_dir(&revs)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(digits) = name.strip_prefix("rev-") else {
            continue;
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let rev = digits.parse::<u32>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("revision {name} is out of range"),
            )
        })?;
        found.insert(rev);
    }
    Ok(found)
}

/// Whether `draft_dir` holds anything beyond an empty revision store.
fn draft_holds_edits(draft_dir: &Path) -> io::Result<bool> {
    let entries = match fs::read_dir(draft_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let empty_revs = entry.file_name().to_str() == Some(REVS_DIR_NAME)
            && fs::read_dir(entry.path())?.next().is_none();
        if !empty_revs {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Paths Mesa injected into the draft. They are never user changes.
fn harness_paths(draft_dir: &Path) -> HashSet<String> {
    load_harness_manifest(draft_dir).files.into_iter().collect()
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

/// Snapshot the draft's current user files as `rev-0`, the baseline every later
/// revision is compared against. An existing `rev-0` is never replaced.
pub fn init_draft_git(draft_dir: &Path) -> io::Result<()> {
    let staged = stage_draft(draft_dir)?;
    publish(staged, &rev_dir(draft_dir, 0))
}

/// A revision that was published, with its stats against the parent it was
/// compared to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommittedRevision {
    pub rev: u32,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
}

/// Publish the draft's user files as revision `rev` when they differ from the
/// saved snapshot `parent`. Returns `None`, and publishes nothing, when they
/// match `parent`.
///
/// The comparison covers the bytes that get published. The draft is copied to
/// a staging directory, the copy is checked, its files are compared with
/// `parent` one pair at a time with bounded reads, and only then is it renamed
/// into place. `rev` must not exist yet; a published snapshot is never replaced.
pub fn commit_draft_revision(
    draft_dir: &Path,
    parent: u32,
    rev: u32,
    _label: &str,
) -> io::Result<Option<CommittedRevision>> {
    let parent_dir = snapshot_dir(draft_dir, parent)?;
    let dst = rev_dir(draft_dir, rev);
    ensure_unclaimed(&dst)?;
    let staged = stage_draft(draft_dir)?;
    let (files_changed, insertions, deletions) =
        diff_trees(&parent_dir, &staged.dir, &harness_paths(draft_dir))?;
    if files_changed == 0 {
        return Ok(None);
    }
    publish(staged, &dst)?;
    Ok(Some(CommittedRevision {
        rev,
        files_changed,
        insertions,
        deletions,
    }))
}

/// The number a new revision takes: one above the highest snapshot on disk and
/// the highest saved history row, checked for overflow. A listing that fails
/// is an error, never a zero.
pub fn next_revision_number(draft_dir: &Path, saved_max: u32) -> io::Result<u32> {
    latest_snapshot_rev(draft_dir)?
        .max(saved_max)
        .checked_add(1)
        .ok_or_else(|| io::Error::other("draft revision numbers are exhausted"))
}

/// Record the draft's edits as the next revision, compared with `parent`.
/// Nothing is allocated when the edits match `parent`.
pub fn record_next_revision(
    draft_dir: &Path,
    parent: u32,
    saved_max: u32,
    label: &str,
) -> io::Result<Option<CommittedRevision>> {
    let rev = next_revision_number(draft_dir, saved_max)?;
    commit_draft_revision(draft_dir, parent, rev, label)
}

/// Snapshots on disk that have no saved history row. Each carries its stats
/// against the nearest lower snapshot, or zeros for the lowest one. Opening a
/// draft uses this to recover a revision whose row failed to save.
pub fn unrecorded_revisions(
    draft_dir: &Path,
    recorded: &HashSet<u32>,
) -> io::Result<Vec<CommittedRevision>> {
    let skip = harness_paths(draft_dir);
    let mut previous: Option<PathBuf> = None;
    let mut missing = Vec::new();
    for rev in snapshot_revs(draft_dir)? {
        let dir = snapshot_dir(draft_dir, rev)?;
        if !recorded.contains(&rev) {
            let (files_changed, insertions, deletions) = match &previous {
                Some(lower) => diff_trees(lower, &dir, &skip)?,
                None => (0, 0, 0),
            };
            missing.push(CommittedRevision {
                rev,
                files_changed,
                insertions,
                deletions,
            });
        }
        previous = Some(dir);
    }
    Ok(missing)
}

/// Restore the draft's user files to snapshot `rev`, removing user files the
/// snapshot does not have. Snapshots are only read, never changed.
///
/// The restore is planned and staged before any live file moves, replaced and
/// removed files stay recoverable until it succeeds, and a failed install is rolled
/// back. See `restore.rs`.
pub fn revert_draft_revision(draft_dir: &Path, rev: u32) -> io::Result<()> {
    restore::restore_snapshot(draft_dir, rev)
}

/// Whether the draft's user files equal snapshot `rev`, leaving out harness files
/// exactly as revision stats do. Files are compared one bounded chunk at a time.
pub fn draft_matches_revision(draft_dir: &Path, rev: u32) -> io::Result<bool> {
    let snap = snapshot_dir(draft_dir, rev)?;
    let (changed, _, _) = diff_trees(&snap, draft_dir, &harness_paths(draft_dir))?;
    Ok(changed == 0)
}

/// Streaming 64-bit FNV-1a. Its hex form is the harness fingerprint, so a file
/// can be fingerprinted one chunk at a time without holding its bytes.
struct Fnv1a(u64);

impl Fnv1a {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn hex(&self) -> String {
        format!("{:016x}", self.0)
    }
}

/// Deterministic 64-bit FNV-1a fingerprint, hex encoded.
fn fingerprint(bytes: &[u8]) -> String {
    let mut hash = Fnv1a::new();
    hash.update(bytes);
    hash.hex()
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

/// Largest read the revision stats issue on one file. A file pair is compared
/// in lockstep through two buffers of this size, so memory does not grow with
/// the size of user files.
const STATS_CHUNK_BYTES: usize = 64 * 1024;

/// Steps of the revision path that tests can fail on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Copying one file into a staging directory.
    Copy,
    /// One round of reading a file pair for the comparison.
    Read,
    /// Moving one staged file into the live draft during a restore.
    Install,
    /// Putting one file back while a failed restore is rolled back.
    Rollback,
}

#[cfg(test)]
thread_local! {
    static INJECTED: std::cell::RefCell<Vec<(Stage, usize)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Make the call at `stage` after `after` successful ones fail on this thread.
/// Each stage holds one pending failure, so several stages can be armed at once.
#[cfg(test)]
fn inject_failure(stage: Stage, after: usize) {
    INJECTED.with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|(armed, _)| *armed != stage);
        list.push((stage, after));
    });
}

#[cfg(test)]
fn fault_point(stage: Stage) -> io::Result<()> {
    INJECTED.with(|list| {
        let mut list = list.borrow_mut();
        let Some(at) = list.iter().position(|(armed, _)| *armed == stage) else {
            return Ok(());
        };
        if list[at].1 == 0 {
            list.remove(at);
            return Err(io::Error::other(format!("injected {stage:?} failure")));
        }
        list[at].1 -= 1;
        Ok(())
    })
}

#[cfg(not(test))]
#[inline]
fn fault_point(_stage: Stage) -> io::Result<()> {
    Ok(())
}

/// Result of comparing one file pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PairDiff {
    /// The bytes differ, or the file exists on only one side.
    changed: bool,
    old_lines: u64,
    new_lines: u64,
}

/// Changed files and line deltas between two trees, leaving out the
/// `skip` paths on both sides. Files are read one pair at a time.
fn diff_trees(
    old_root: &Path,
    new_root: &Path,
    skip: &HashSet<String>,
) -> io::Result<(u32, u32, u32)> {
    let old = inventory(old_root)?;
    let new = inventory(new_root)?;
    let keys: BTreeSet<&String> = old
        .files
        .keys()
        .chain(new.files.keys())
        .filter(|rel| !skip.contains(*rel))
        .collect();
    let (mut files, mut insertions, mut deletions) = (0u32, 0u32, 0u32);
    for rel in keys {
        let mut old_file = open_entry(old.files.get(rel))?;
        let mut new_file = open_entry(new.files.get(rel))?;
        let pair = compare_streams(
            old_file.as_mut().map(|file| file as &mut dyn Read),
            new_file.as_mut().map(|file| file as &mut dyn Read),
            STATS_CHUNK_BYTES,
        )?;
        if !pair.changed {
            continue;
        }
        files = files.saturating_add(1);
        if pair.new_lines >= pair.old_lines {
            insertions = insertions.saturating_add(to_u32(pair.new_lines - pair.old_lines));
        } else {
            deletions = deletions.saturating_add(to_u32(pair.old_lines - pair.new_lines));
        }
    }
    Ok((files, insertions, deletions))
}

fn open_entry(entry: Option<&FileEntry>) -> io::Result<Option<File>> {
    entry.map(|entry| File::open(&entry.path)).transpose()
}

/// Compare two byte streams in lockstep, `chunk` bytes at a time. Each side's
/// line count is its newline count plus one, or zero when it is empty.
fn compare_streams(
    mut old: Option<&mut dyn Read>,
    mut new: Option<&mut dyn Read>,
    chunk: usize,
) -> io::Result<PairDiff> {
    let mut diff = PairDiff {
        changed: old.is_some() != new.is_some(),
        old_lines: 0,
        new_lines: 0,
    };
    let (mut old_buf, mut new_buf) = (vec![0u8; chunk], vec![0u8; chunk]);
    let (mut old_bytes, mut new_bytes) = (0u64, 0u64);
    let (mut old_newlines, mut new_newlines) = (0u64, 0u64);
    loop {
        fault_point(Stage::Read)?;
        let old_read = match old.as_mut() {
            Some(reader) => fill(&mut **reader, &mut old_buf)?,
            None => 0,
        };
        let new_read = match new.as_mut() {
            Some(reader) => fill(&mut **reader, &mut new_buf)?,
            None => 0,
        };
        if old_read != new_read || old_buf[..old_read] != new_buf[..new_read] {
            diff.changed = true;
        }
        old_bytes += old_read as u64;
        new_bytes += new_read as u64;
        old_newlines += count_newlines(&old_buf[..old_read]);
        new_newlines += count_newlines(&new_buf[..new_read]);
        if old_read == 0 && new_read == 0 {
            break;
        }
    }
    diff.old_lines = line_count(old_bytes, old_newlines);
    diff.new_lines = line_count(new_bytes, new_newlines);
    Ok(diff)
}

/// Fill `buf` from `reader` unless the input ends first. Every read is bounded
/// by the length of `buf`.
fn fill(reader: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

fn count_newlines(bytes: &[u8]) -> u64 {
    bytes.iter().filter(|&&byte| byte == b'\n').count() as u64
}

fn line_count(bytes: u64, newlines: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        newlines + 1
    }
}

fn to_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_rust_revisions_revert_and_apply_exclude_harness() {
        let root = std::env::temp_dir().join(format!("mesa-ws-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let project = root.join("demo");
        let draft = root.join(".mesa-drafts").join("demo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Main.kt"), "line1\n").unwrap();
        fs::write(project.join("Keep.kt"), "unchanged\n").unwrap();

        copy_to_draft(&project, &draft).unwrap();
        init_draft_git(&draft).unwrap();

        fs::write(draft.join("Main.kt"), "line1\nline2\n").unwrap();
        fs::write(draft.join("Harness.kt"), "injected\n").unwrap();
        record_harness_file(&draft, "Harness.kt").unwrap();
        let committed = commit_draft_revision(&draft, 0, 1, "edit")
            .unwrap()
            .unwrap();
        assert_eq!(committed.files_changed, 1);
        assert!(committed.insertions >= 1);
        // Mesa's own snapshot/status writes are never a user change.
        assert!(commit_draft_revision(&draft, 1, 2, "noop")
            .unwrap()
            .is_none());
        assert!(!draft.join(REVS_DIR_NAME).join("rev-2").exists());

        let report = apply_draft_to_project(&draft, &project).unwrap();
        assert_eq!(report.applied_files, vec!["Main.kt".to_owned()]);
        assert!(report.conflict_files.is_empty());
        assert!(!project.join("Harness.kt").exists());
        assert_eq!(
            fs::read_to_string(project.join("Main.kt")).unwrap(),
            "line1\nline2\n"
        );

        revert_draft_revision(&draft, 0).unwrap();
        assert_eq!(
            fs::read_to_string(draft.join("Main.kt")).unwrap(),
            "line1\n"
        );
        assert!(!draft.join("Harness.kt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_draft_reuses_existing_edits_and_history() {
        let root = std::env::temp_dir().join(format!("mesa-ws-resume-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let project = root.join("demo");
        let draft = root.join(".mesa-drafts").join("demo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Main.kt"), "v1\n").unwrap();
        assert!(!prepare_draft(&project, &draft).unwrap());
        fs::write(draft.join("Main.kt"), "v1\nedited\n").unwrap();
        commit_draft_revision(&draft, 0, 1, "edit")
            .unwrap()
            .unwrap();
        // Resume: nothing is wiped, even if the project moved on.
        fs::write(project.join("Main.kt"), "changed upstream\n").unwrap();
        assert!(prepare_draft(&project, &draft).unwrap());
        assert_eq!(
            fs::read_to_string(draft.join("Main.kt")).unwrap(),
            "v1\nedited\n"
        );
        assert_eq!(latest_snapshot_rev(&draft).unwrap(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn injected_manifest_is_excluded_only_until_edited_and_binary_conflicts_are_exact() {
        let root = std::env::temp_dir().join(format!("mesa-ws-inject-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let project = root.join("demo");
        let draft = root.join(".mesa-drafts").join("demo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Cargo.toml"), "[package]\n").unwrap();
        fs::write(project.join("logo.bin"), [0u8, 1, 2, 3]).unwrap();
        prepare_draft(&project, &draft).unwrap();
        // Mesa injects into Cargo.toml: excluded from Apply.
        fs::write(
            draft.join("Cargo.toml"),
            "[package]\n[features]\nweb = []\n",
        )
        .unwrap();
        record_harness_file(&draft, "Cargo.toml").unwrap();
        let report = apply_draft_to_project(&draft, &project).unwrap();
        assert!(report.applied_files.is_empty());
        // A later user edit is no longer blacklisted.
        fs::write(
            draft.join("Cargo.toml"),
            "[package]\n[features]\nweb = []\n# mine\n",
        )
        .unwrap();
        let report = apply_draft_to_project(&draft, &project).unwrap();
        assert_eq!(report.applied_files, vec!["Cargo.toml".to_owned()]);
        // Binary conflict: project untouched, draft bytes copied exactly.
        fs::write(draft.join("logo.bin"), [9u8, 0, 255, 254]).unwrap();
        fs::write(project.join("logo.bin"), [7u8, 0, 1]).unwrap();
        let report = apply_draft_to_project(&draft, &project).unwrap();
        assert_eq!(report.conflict_files, vec!["logo.bin".to_owned()]);
        assert_eq!(fs::read(project.join("logo.bin")).unwrap(), vec![7u8, 0, 1]);
        assert_eq!(
            fs::read(project.join("logo.bin.ui-draft")).unwrap(),
            vec![9u8, 0, 255, 254]
        );
        let _ = fs::remove_dir_all(&root);
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// Write `files` into a project and prepare its draft (rev-0 baseline).
    fn prepared(root: &Path, files: &[(&str, &str)]) -> (PathBuf, PathBuf) {
        let project = root.join("demo");
        let draft = root.join(".mesa-drafts").join("demo");
        for (rel, body) in files {
            let path = project.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        assert!(!prepare_draft(&project, &draft).unwrap());
        (project, draft)
    }

    #[test]
    fn revert_then_edit_allocates_above_every_existing_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let (project, draft) = prepared(root.path(), &[("Main.kt", "v0\n")]);
        fs::write(draft.join("Main.kt"), "v1\n").unwrap();
        let one = record_next_revision(&draft, 0, 0, "one").unwrap().unwrap();
        assert_eq!(one.rev, 1);
        fs::write(draft.join("Main.kt"), "v2\n").unwrap();
        let two = record_next_revision(&draft, 1, 1, "two").unwrap().unwrap();
        assert_eq!(two.rev, 2);
        assert_eq!(
            (two.files_changed, two.insertions, two.deletions),
            (1, 0, 0)
        );

        // Revert the live draft to 1, then edit: the number is 3, not 2 again.
        revert_draft_revision(&draft, 1).unwrap();
        assert_eq!(read(&draft.join("Main.kt")), "v1\n");
        fs::write(draft.join("Main.kt"), "v1\nedit\n").unwrap();
        let three = record_next_revision(&draft, 1, 2, "edit").unwrap().unwrap();
        assert_eq!(three.rev, 3);
        assert_eq!(
            (three.files_changed, three.insertions, three.deletions),
            (1, 1, 0)
        );

        // The original rev-2 keeps its bytes, and every revision restores exactly.
        let revs = draft.join(REVS_DIR_NAME);
        assert_eq!(read(&revs.join("rev-2").join("Main.kt")), "v2\n");
        for (rev, expected) in [(0, "v0\n"), (1, "v1\n"), (2, "v2\n"), (3, "v1\nedit\n")] {
            revert_draft_revision(&draft, rev).unwrap();
            assert_eq!(read(&draft.join("Main.kt")), expected, "rev-{rev}");
        }
        // The real project was never touched.
        assert_eq!(read(&project.join("Main.kt")), "v0\n");
    }

    #[test]
    fn an_unchanged_draft_after_a_revert_records_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "v0\n")]);
        fs::write(draft.join("Main.kt"), "v1\n").unwrap();
        record_next_revision(&draft, 0, 0, "one").unwrap().unwrap();
        revert_draft_revision(&draft, 0).unwrap();
        // The watcher reports the revert's own writes: the tree matches its parent.
        assert!(record_next_revision(&draft, 0, 1, "echo")
            .unwrap()
            .is_none());
        assert_eq!(latest_snapshot_rev(&draft).unwrap(), 1);
    }

    #[test]
    fn stats_compare_with_the_selected_parent_not_the_previous_number() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "a\nb\n")]);
        fs::write(draft.join("Main.kt"), "a\nb\nc\nd\n").unwrap();
        record_next_revision(&draft, 0, 0, "grow").unwrap().unwrap();
        revert_draft_revision(&draft, 0).unwrap();
        fs::write(draft.join("Main.kt"), "a\n").unwrap();
        // Against rev-0 the draft lost one line. Against rev-1 it would be three.
        let shrink = record_next_revision(&draft, 0, 1, "shrink")
            .unwrap()
            .unwrap();
        assert_eq!(shrink.rev, 2);
        assert_eq!(
            (shrink.files_changed, shrink.insertions, shrink.deletions),
            (1, 0, 1)
        );
    }

    #[test]
    fn the_next_number_is_above_disk_and_saved_history_with_checked_arithmetic() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "v0\n")]);
        let revs = draft.join(REVS_DIR_NAME);
        fs::create_dir_all(revs.join("rev-9")).unwrap();
        // A disk-only higher number and a saved-only higher number both win.
        assert_eq!(next_revision_number(&draft, 0).unwrap(), 10);
        assert_eq!(next_revision_number(&draft, 12).unwrap(), 13);
        // Names outside the rev-<digits> shape are not revisions.
        fs::create_dir_all(revs.join(".staging-x")).unwrap();
        fs::write(revs.join("notes.txt"), "keep").unwrap();
        assert_eq!(next_revision_number(&draft, 0).unwrap(), 10);
        // The largest representable number cannot be exceeded.
        fs::create_dir_all(revs.join(format!("rev-{}", u32::MAX))).unwrap();
        assert!(next_revision_number(&draft, 0).is_err());
    }

    #[test]
    fn gaps_are_kept_and_an_unreadable_store_is_an_error_not_zero() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "v0\n")]);
        let revs = draft.join(REVS_DIR_NAME);
        fs::create_dir_all(revs.join("rev-5")).unwrap();
        assert_eq!(next_revision_number(&draft, 0).unwrap(), 6);

        fs::remove_dir_all(&revs).unwrap();
        fs::write(&revs, "not a directory").unwrap();
        assert!(latest_snapshot_rev(&draft).is_err());
        assert!(next_revision_number(&draft, 0).is_err());
        assert!(record_next_revision(&draft, 0, 0, "edit").is_err());
    }

    #[test]
    fn an_existing_destination_is_never_replaced() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "v0\n")]);
        let published = draft.join(REVS_DIR_NAME).join("rev-1");
        fs::create_dir_all(&published).unwrap();
        fs::write(published.join("marker"), "published").unwrap();
        fs::write(draft.join("Main.kt"), "v1\n").unwrap();

        let err = commit_draft_revision(&draft, 0, 1, "again").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(read(&published.join("marker")), "published");
    }

    #[test]
    fn a_failed_copy_publishes_nothing_and_removes_only_its_own_staging() {
        let root = tempfile::tempdir().unwrap();
        let files: Vec<(String, String)> = (0..4)
            .map(|n| (format!("f{n}.kt"), format!("body {n}\n")))
            .collect();
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        let (_project, draft) = prepared(root.path(), &refs);
        let revs = draft.join(REVS_DIR_NAME);
        fs::write(revs.join("notes.txt"), "not ours").unwrap();
        fs::write(draft.join("f0.kt"), "changed\n").unwrap();

        // The first file copies, the second fails.
        inject_failure(Stage::Copy, 1);
        assert!(commit_draft_revision(&draft, 0, 1, "copy").is_err());
        assert!(!revs.join("rev-1").exists());
        assert_eq!(read(&revs.join("notes.txt")), "not ours");
        let leftovers = fs::read_dir(&revs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".staging-"))
            .count();
        assert_eq!(leftovers, 0);

        // The same edit publishes once the fault is gone.
        let retry = commit_draft_revision(&draft, 0, 1, "retry")
            .unwrap()
            .unwrap();
        assert_eq!(retry.rev, 1);
        assert_eq!(read(&revs.join("rev-1").join("f0.kt")), "changed\n");
    }

    #[test]
    fn a_failed_read_during_the_comparison_publishes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "v0\n")]);
        fs::write(draft.join("Main.kt"), "v1\n").unwrap();

        inject_failure(Stage::Read, 0);
        assert!(commit_draft_revision(&draft, 0, 1, "read").is_err());
        assert!(!draft.join(REVS_DIR_NAME).join("rev-1").exists());

        let retry = commit_draft_revision(&draft, 0, 1, "retry")
            .unwrap()
            .unwrap();
        assert_eq!(retry.files_changed, 1);
    }

    struct CountingReader {
        left: usize,
        byte: u8,
        largest_request: usize,
    }

    impl Read for CountingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.largest_request = self.largest_request.max(buf.len());
            let n = buf.len().min(self.left);
            buf[..n].fill(self.byte);
            self.left -= n;
            Ok(n)
        }
    }

    #[test]
    fn comparison_reads_never_request_more_than_one_chunk() {
        let size = 3 * STATS_CHUNK_BYTES + 17;
        let mut old = CountingReader {
            left: size,
            byte: b'x',
            largest_request: 0,
        };
        let mut new = CountingReader {
            left: size,
            byte: b'y',
            largest_request: 0,
        };
        let diff = compare_streams(
            Some(&mut old as &mut dyn Read),
            Some(&mut new as &mut dyn Read),
            STATS_CHUNK_BYTES,
        )
        .unwrap();
        assert!(diff.changed);
        assert_eq!((diff.old_lines, diff.new_lines), (1, 1));
        assert!(old.largest_request <= STATS_CHUNK_BYTES);
        assert!(new.largest_request <= STATS_CHUNK_BYTES);
    }

    #[test]
    fn many_files_publish_whole_and_ignored_paths_never_count() {
        let root = tempfile::tempdir().unwrap();
        let files: Vec<(String, String)> = (0..300)
            .map(|n| (format!("src/f{n:03}.kt"), format!("fn f{n}() {{}}\n")))
            .collect();
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        let (_project, draft) = prepared(root.path(), &refs);

        // Build output is an ignored path: it alone is not a revision.
        fs::create_dir_all(draft.join("target")).unwrap();
        fs::write(draft.join("target").join("out.bin"), "build").unwrap();
        assert!(record_next_revision(&draft, 0, 0, "build")
            .unwrap()
            .is_none());

        fs::write(draft.join("src").join("f150.kt"), "fn changed() {}\n").unwrap();
        let committed = record_next_revision(&draft, 0, 0, "edit").unwrap().unwrap();
        assert_eq!(committed.rev, 1);
        assert_eq!(committed.files_changed, 1);

        let snap = draft.join(REVS_DIR_NAME).join("rev-1");
        assert_eq!(inventory(&snap).unwrap().files.len(), 300);
        assert!(!snap.join("target").exists());
    }

    #[test]
    fn a_draft_with_edits_but_no_baseline_is_preserved_and_reported() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("demo");
        let draft = root.path().join(".mesa-drafts").join("demo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Main.kt"), "upstream\n").unwrap();
        fs::create_dir_all(&draft).unwrap();
        fs::write(draft.join("Mine.kt"), "my edits\n").unwrap();

        let err = prepare_draft(&project, &draft).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(read(&draft.join("Mine.kt")), "my edits\n");
        assert!(!draft.join("Main.kt").exists());

        // A baseline that is not a directory is preserved too, not replaced.
        fs::create_dir_all(draft.join(REVS_DIR_NAME)).unwrap();
        fs::write(draft.join(REVS_DIR_NAME).join("rev-0"), "file").unwrap();
        assert!(prepare_draft(&project, &draft).is_err());
        assert_eq!(read(&draft.join(REVS_DIR_NAME).join("rev-0")), "file");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_snapshots_are_rejected_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "v0\n")]);
        let revs = draft.join(REVS_DIR_NAME);
        std::os::unix::fs::symlink(revs.join("rev-0"), revs.join("rev-1")).unwrap();
        assert!(revert_draft_revision(&draft, 1).is_err());

        fs::write(draft.join("Main.kt"), "v1\n").unwrap();
        assert!(commit_draft_revision(&draft, 1, 2, "link").is_err());
        assert_eq!(read(&revs.join("rev-0").join("Main.kt")), "v0\n");
    }

    #[test]
    fn only_snapshots_without_a_history_row_are_recovered() {
        let root = tempfile::tempdir().unwrap();
        let (_project, draft) = prepared(root.path(), &[("Main.kt", "a\n")]);
        fs::write(draft.join("Main.kt"), "a\nb\n").unwrap();
        record_next_revision(&draft, 0, 0, "one").unwrap().unwrap();
        fs::write(draft.join("Main.kt"), "a\nb\nc\n").unwrap();
        record_next_revision(&draft, 1, 1, "two").unwrap().unwrap();

        let recorded: HashSet<u32> = [0, 2].into_iter().collect();
        let missing = unrecorded_revisions(&draft, &recorded).unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].rev, 1);
        // rev-0 has two lines and rev-1 has three, so one line was inserted.
        assert_eq!(
            (
                missing[0].files_changed,
                missing[0].insertions,
                missing[0].deletions
            ),
            (1, 1, 0)
        );

        let all: HashSet<u32> = [0, 1, 2].into_iter().collect();
        assert!(unrecorded_revisions(&draft, &all).unwrap().is_empty());
    }
}
