//! Draft Apply: copies a draft's user changes into the real project (Mesa 10E).
//!
//! Apply runs in two phases.
//!
//! **Planning reads only.** The baseline (`rev-0`) and the draft are scanned into
//! sorted path records that hold digests (`Content`), never file bodies. Each
//! changed path is then probed in the project, streaming in fixed chunks. Nothing
//! is written while planning runs, so an unreadable file anywhere aborts with zero
//! writes, sidecars or deletions.
//!
//! **Execution handles one path at a time.** Before each write or removal the
//! target and its ancestors are checked again, the project content and executable
//! bit must still match the plan, and the draft source must still match its
//! planned digest (or still be absent for a deletion). Only the bytes that were
//! verified are written, and the path's bodies are dropped before the next path.
//!
//! The only file bodies held at once are the bodies of the active path: at most
//! two (the project file and the draft file of a text merge). The peak therefore
//! depends on the largest file, not on how many files changed. Path records grow
//! with the number of paths, which is the only per-file cost.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::files::safe_join;

use super::{
    fill, load_harness_manifest, rev_dir, AppliedChange, ApplyFailure, ApplyReport, FileState,
    Fnv1a, META_FILES, SKIP_DIRS, STATS_CHUNK_BYTES,
};

/// Text markers Apply writes around both versions of a text conflict. They are
/// written as parts, so the merged file never exists as one extra buffer.
const MERGE_OPEN: &[u8] = b"<<<<<<< project\n";
const MERGE_MID: &[u8] = b"\n=======\n";
const MERGE_CLOSE: &[u8] = b"\n>>>>>>> ui-draft\n";

/// Bytes of a file the binary check reads: a NUL in the first 8 KiB.
const BINARY_WINDOW: usize = 8192;

const DRAFT_CHANGED: &str =
    "the draft changed after planning; nothing was written for this file, run Apply again";
const LINK_REPLACED: &str =
    "the draft replaces this tracked file with a symlink; the project file was left untouched";

/// File content held in memory. Every body Apply keeps goes through this type, so
/// tests can measure how many bytes are held at once.
struct Held(Vec<u8>);

#[cfg(test)]
thread_local! {
    static HELD_LIVE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HELD_PEAK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Held {
    fn zeroed(len: usize) -> Self {
        Self::wrap(vec![0u8; len])
    }

    fn wrap(bytes: Vec<u8>) -> Self {
        #[cfg(test)]
        {
            let now = HELD_LIVE.with(|live| {
                let now = live.get() + bytes.capacity();
                live.set(now);
                now
            });
            HELD_PEAK.with(|peak| peak.set(peak.get().max(now)));
        }
        Self(bytes)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        #[cfg(test)]
        {
            let capacity = self.0.capacity();
            HELD_LIVE.with(|live| live.set(live.get().saturating_sub(capacity)));
        }
    }
}

impl Deref for Held {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl DerefMut for Held {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// Restart the peak measurement from the bytes held right now (tests only).
#[cfg(test)]
pub(super) fn held_peak_reset() {
    let live = HELD_LIVE.with(std::cell::Cell::get);
    HELD_PEAK.with(|peak| peak.set(live));
}

/// The most file-body bytes held at once since the last reset (tests only).
#[cfg(test)]
pub(super) fn held_peak() -> usize {
    HELD_PEAK.with(std::cell::Cell::get)
}

/// Digest of one file: enough to decide equality, never the bytes themselves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Content {
    sha256: [u8; 32],
    len: u64,
    /// Whether the first 8 KiB contain a NUL byte.
    binary: bool,
}

impl Content {
    fn state(self, executable: bool) -> FileState {
        FileState::File {
            sha256: self.sha256,
            len: self.len,
            executable,
        }
    }
}

/// Stream `reader` into a digest, `STATS_CHUNK_BYTES` at a time. No more than one
/// chunk is held, however large the file is.
fn digest_stream(reader: &mut dyn Read, mut fnv: Option<&mut Fnv1a>) -> io::Result<Content> {
    let mut chunk = Held::zeroed(STATS_CHUNK_BYTES);
    let mut sha = Sha256::new();
    let mut len = 0u64;
    let mut binary = false;
    loop {
        let read = fill(reader, &mut chunk)?;
        if read == 0 {
            break;
        }
        let bytes = &chunk[..read];
        let window = (BINARY_WINDOW as u64).saturating_sub(len) as usize;
        binary = binary || bytes[..window.min(read)].contains(&0);
        sha.update(bytes);
        if let Some(hasher) = fnv.as_mut() {
            hasher.update(bytes);
        }
        len += read as u64;
    }
    Ok(Content {
        sha256: sha.finalize().into(),
        len,
        binary,
    })
}

/// Digest of bytes that are already held.
fn content_of_bytes(bytes: &[u8]) -> Content {
    Content {
        sha256: Sha256::digest(bytes).into(),
        len: bytes.len() as u64,
        binary: is_binary(bytes),
    }
}

/// Digest of a file that must exist (a scan or a planned source).
fn digest_file(fs_ops: &dyn ApplyFs, path: &Path, fnv: Option<&mut Fnv1a>) -> io::Result<Content> {
    let mut reader = fs_ops.open(path).map_err(|err| scan_error(path, &err))?;
    digest_stream(&mut *reader, fnv).map_err(|err| scan_error(path, &err))
}

/// Digest of a project file: `Ok(None)` only when it does not exist.
fn probe(fs_ops: &dyn ApplyFs, path: &Path) -> io::Result<Option<Content>> {
    match digest_file(fs_ops, path, None) {
        Ok(content) => Ok(Some(content)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Read a file's bytes once, into a buffer sized from the plan. `Ok(None)` only
/// when the file does not exist.
fn read_held(fs_ops: &dyn ApplyFs, path: &Path, hint: u64) -> io::Result<Option<Held>> {
    let mut reader = match fs_ops.open(path) {
        Ok(reader) => reader,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(scan_error(path, &err)),
    };
    let mut bytes = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| scan_error(path, &err))?;
    Ok(Some(Held::wrap(bytes)))
}

/// Read a project file for the execution recheck. Its bytes are kept only when
/// `keep` is set (a text merge must splice them); otherwise it is digested in chunks.
fn read_project(
    fs_ops: &dyn ApplyFs,
    path: &Path,
    keep: bool,
    hint: u64,
) -> io::Result<(Option<Content>, Option<Held>)> {
    if !keep {
        return Ok((probe(fs_ops, path)?, None));
    }
    let body = read_held(fs_ops, path, hint)?;
    let content = body.as_deref().map(content_of_bytes);
    Ok((content, body))
}

/// Sorted path records of one tree: digests of regular files, the harness
/// fingerprints requested for listed files, and the symbolic links that were
/// skipped. No file body is stored.
struct Tree {
    files: BTreeMap<String, Content>,
    fingerprints: BTreeMap<String, String>,
    links: BTreeSet<String>,
}

/// Complete, fallible scan of `root`: any unreadable directory, entry or file
/// aborts, so an incomplete view can never pass for a deletion.
fn scan_tree(fs_ops: &dyn ApplyFs, root: &Path, wanted: &HashSet<&str>) -> io::Result<Tree> {
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is missing", root.display()),
        ));
    }
    let mut tree = Tree {
        files: BTreeMap::new(),
        fingerprints: BTreeMap::new(),
        links: BTreeSet::new(),
    };
    scan_dir(fs_ops, root, "", wanted, &mut tree)?;
    Ok(tree)
}

fn scan_dir(
    fs_ops: &dyn ApplyFs,
    dir: &Path,
    prefix: &str,
    wanted: &HashSet<&str>,
    tree: &mut Tree,
) -> io::Result<()> {
    for entry in fs::read_dir(dir).map_err(|err| scan_error(dir, &err))? {
        let entry = entry.map_err(|err| scan_error(dir, &err))?;
        let path = entry.path();
        let file_name = entry.file_name();
        // A name that is not UTF-8, or that holds a backslash, has no unambiguous
        // relative path. Rejecting it keeps two names from ever sharing one key.
        let name = file_name
            .to_str()
            .ok_or_else(|| rejected(&path, "file name is not UTF-8"))?;
        if name.contains('\\') {
            return Err(rejected(
                &path,
                "file name contains a backslash, so its path is ambiguous",
            ));
        }
        let rel = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let meta = fs::symlink_metadata(&path).map_err(|err| scan_error(&path, &err))?;
        if meta.file_type().is_symlink() {
            // Never followed or applied, but remembered: a link where a tracked
            // file used to be must never turn into a project deletion.
            tree.links.insert(rel);
        } else if meta.is_dir() {
            if !SKIP_DIRS.contains(&name) {
                scan_dir(fs_ops, &path, &rel, wanted, tree)?;
            }
        } else if meta.is_file() && !META_FILES.contains(&name) {
            let mut hasher = wanted.contains(rel.as_str()).then(Fnv1a::new);
            let content = digest_file(fs_ops, &path, hasher.as_mut())?;
            if let Some(hasher) = hasher {
                tree.fingerprints.insert(rel.clone(), hasher.hex());
            }
            if tree.files.insert(rel.clone(), content).is_some() {
                return Err(rejected(&path, "path collides with another entry"));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PathKind {
    Missing,
    File { executable: bool },
    Dir,
    Symlink,
}

/// Filesystem operations Apply performs on the user's real project and on the
/// draft/baseline scans. A seam so tests can inject deterministic I/O errors.
pub(super) trait ApplyFs {
    /// Open a file for streaming reads.
    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>>;
    /// Create or truncate `path` and write `parts` in order.
    fn write(&self, path: &Path, parts: &[&[u8]]) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn path_kind(&self, path: &Path) -> io::Result<PathKind>;
}

pub(super) struct RealFs;

impl ApplyFs for RealFs {
    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>> {
        Ok(Box::new(File::open(path)?))
    }

    fn write(&self, path: &Path, parts: &[&[u8]]) -> io::Result<()> {
        let mut file = File::create(path)?;
        for part in parts {
            file.write_all(part)?;
        }
        Ok(())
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

pub(super) fn apply_draft_with(
    fs_ops: &dyn ApplyFs,
    draft_dir: &Path,
    project_dir: &Path,
) -> io::Result<ApplyReport> {
    let manifest = load_harness_manifest(draft_dir);
    let listed: HashSet<&str> = manifest.fingerprints.keys().map(String::as_str).collect();
    let base = scan_tree(fs_ops, &rev_dir(draft_dir, 0), &HashSet::new())?;
    let draft = scan_tree(fs_ops, draft_dir, &listed)?;
    // Only genuinely Mesa-injected files are excluded: files Mesa created, or user
    // files (e.g. `Cargo.toml`) still byte-identical to Mesa's injection. A listed
    // user file edited since is applied normally.
    let excluded: HashSet<&str> = manifest
        .files
        .iter()
        .map(String::as_str)
        .filter(|rel| {
            if !base.files.contains_key(*rel) {
                return true;
            }
            match (
                manifest.fingerprints.get(*rel),
                draft.fingerprints.get(*rel),
            ) {
                (Some(stored), Some(now)) => stored == now,
                _ => true,
            }
        })
        .collect();

    let mut paths: BTreeSet<&str> = BTreeSet::new();
    paths.extend(base.files.keys().map(String::as_str));
    paths.extend(draft.files.keys().map(String::as_str));

    // Phase 1: plan. Reads only; any error aborts before the first write.
    let mut planner = Planner {
        fs_ops,
        project_dir,
        draft_links: &draft.links,
        report: ApplyReport::default(),
        steps: Vec::new(),
    };
    for rel in paths {
        if META_FILES.contains(&rel) || excluded.contains(rel) {
            continue;
        }
        planner.plan_path(
            rel,
            base.files.get(rel).copied(),
            draft.files.get(rel).copied(),
        )?;
    }
    let mut report = planner.report;
    let steps = planner.steps;

    // Phase 2: execute, one path at a time. Each step's bodies are dropped before
    // the next step starts.
    for step in steps {
        execute_step(fs_ops, draft_dir, project_dir, &step, &mut report);
    }
    Ok(report)
}

/// What Apply intends to do to one project path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// Replace/create with the draft's bytes (project unchanged since baseline).
    Write,
    /// Remove a project file that still equals its baseline.
    Delete,
    /// Text conflict: write conflict markers around both versions.
    Merge,
    /// Binary conflict: keep the project file, drop the draft beside it.
    Sidecar,
}

/// The project file a planned decision relies on: `None` means it must be absent.
type Expected = Option<(Content, bool)>;

/// One planned path: the decision and the state it relies on. Holds no bodies.
struct Step {
    rel: String,
    action: Action,
    expected: Expected,
    /// The draft source at planning time; `None` for a deletion.
    draft: Option<Content>,
}

/// Planning state. Decisions are recorded in `steps`; nothing is written here.
struct Planner<'a> {
    fs_ops: &'a dyn ApplyFs,
    project_dir: &'a Path,
    draft_links: &'a BTreeSet<String>,
    report: ApplyReport,
    steps: Vec<Step>,
}

impl Planner<'_> {
    fn plan_path(
        &mut self,
        rel: &str,
        base: Option<Content>,
        curr: Option<Content>,
    ) -> io::Result<()> {
        if base == curr {
            return Ok(());
        }
        // The draft has no file here only because a symbolic link replaced it,
        // which Apply never follows. That is not a deletion.
        if curr.is_none() && base.is_some() && link_covers(self.draft_links, rel) {
            self.report.failed_files.push(ApplyFailure {
                path: rel.to_owned(),
                error: LINK_REPLACED.to_owned(),
            });
            return Ok(());
        }
        let (real_file, expect_exec) =
            match inspect_project_target(self.fs_ops, self.project_dir, rel)? {
                TargetCheck::Ready { path, executable } => (path, executable),
                TargetCheck::Conflict => {
                    // The project replaced this path (or an ancestor) with a directory or symlink.
                    if curr.is_some() {
                        self.report.conflict_files.push(rel.to_owned());
                    } else {
                        self.report.delete_conflicts.push(rel.to_owned());
                    }
                    return Ok(());
                }
            };
        let real = probe(self.fs_ops, &real_file)?;
        let Some(curr) = curr else {
            // Draft deleted a file that existed at the baseline: remove it only
            // while the project copy is still byte-identical to that baseline.
            match real {
                None => self.report.unchanged_files.push(rel.to_owned()),
                Some(real) if base == Some(real) => self.steps.push(Step {
                    rel: rel.to_owned(),
                    action: Action::Delete,
                    expected: Some((real, expect_exec)),
                    draft: None,
                }),
                Some(_) => self.report.delete_conflicts.push(rel.to_owned()),
            }
            return Ok(());
        };
        if real == Some(curr) {
            self.report.unchanged_files.push(rel.to_owned());
            return Ok(());
        }
        let action = if base == real {
            Action::Write
        } else if curr.binary || real.is_some_and(|content| content.binary) {
            Action::Sidecar
        } else {
            // A repeat of an earlier conflict is recognised at execution, where
            // the project bytes are already in hand.
            Action::Merge
        };
        self.steps.push(Step {
            rel: rel.to_owned(),
            action,
            expected: real.map(|content| (content, expect_exec)),
            draft: Some(curr),
        });
        Ok(())
    }
}

/// Whether `rel` or one of its ancestors is a skipped symbolic link in the draft.
fn link_covers(links: &BTreeSet<String>, rel: &str) -> bool {
    if links.is_empty() {
        return false;
    }
    rel.match_indices('/')
        .map(|(at, _)| &rel[..at])
        .chain(std::iter::once(rel))
        .any(|path| links.contains(path))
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

/// Outcome of one path that execution got to decide.
enum Done {
    /// A confirmed write or deletion.
    Applied(AppliedChange),
    /// Conflict markers or a sidecar were written, or a repeat conflict was left
    /// as it was. Reported as a conflict, never as an applied change.
    Conflict,
}

/// Why one path did not change, or failed.
enum Stop {
    /// The project file no longer matches the plan, so it is kept.
    ProjectChanged,
    /// The draft source no longer matches the plan.
    DraftChanged,
    /// An I/O error, reported for this path only.
    Io(io::Error),
}

impl From<io::Error> for Stop {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

fn execute_step(
    fs_ops: &dyn ApplyFs,
    draft_dir: &Path,
    project_dir: &Path,
    step: &Step,
    report: &mut ApplyReport,
) {
    match run_step(fs_ops, draft_dir, project_dir, step) {
        Ok(Done::Applied(change)) => {
            report.applied_files.push(change.path.clone());
            report.applied_changes.push(change);
        }
        Ok(Done::Conflict) => report.conflict_files.push(step.rel.clone()),
        Err(Stop::ProjectChanged) => project_changed(report, step),
        Err(Stop::DraftChanged) => report.failed_files.push(ApplyFailure {
            path: step.rel.clone(),
            error: DRAFT_CHANGED.to_owned(),
        }),
        Err(Stop::Io(err)) => fail(report, &step.rel, &err),
    }
}

fn run_step(
    fs_ops: &dyn ApplyFs,
    draft_dir: &Path,
    project_dir: &Path,
    step: &Step,
) -> Result<Done, Stop> {
    let rel = step.rel.as_str();
    // The target and its ancestors must still be plain, with the executable bit the plan saw.
    let real_file = match inspect_project_target(fs_ops, project_dir, rel)? {
        TargetCheck::Ready { path, executable } => {
            if matches!(step.expected, Some((_, planned)) if planned != executable) {
                return Err(Stop::ProjectChanged);
            }
            path
        }
        TargetCheck::Conflict => return Err(Stop::ProjectChanged),
    };
    // The project content must still be what the plan decided on.
    let hint = step.expected.map_or(0, |(content, _)| content.len);
    let (now, real_body) = read_project(fs_ops, &real_file, step.action == Action::Merge, hint)?;
    if now != step.expected.map(|(content, _)| content) {
        return Err(Stop::ProjectChanged);
    }
    let pre = match step.expected {
        None => FileState::Absent,
        Some((content, executable)) => content.state(executable),
    };

    match step.action {
        Action::Delete => {
            // The draft must still have no file here: a recreated file means this
            // is no longer a deletion.
            if !plain_ancestors(fs_ops, draft_dir, rel)?
                || fs_ops.path_kind(&draft_dir.join(rel))? != PathKind::Missing
            {
                return Err(Stop::DraftChanged);
            }
            fs_ops.remove_file(&real_file)?;
            if fs_ops.path_kind(&real_file)? != PathKind::Missing {
                return Err(Stop::Io(io::Error::other(
                    "file still present after removal",
                )));
            }
            Ok(Done::Applied(AppliedChange {
                path: rel.to_owned(),
                pre,
                post: FileState::Absent,
            }))
        }
        Action::Write => {
            let (content, body) = verified_draft(fs_ops, draft_dir, rel, step.draft)?;
            write_with_parents(fs_ops, &real_file, &[&body[..]])?;
            let post = confirm_written(fs_ops, &real_file, content)?;
            Ok(Done::Applied(AppliedChange {
                path: rel.to_owned(),
                pre,
                post,
            }))
        }
        Action::Merge => {
            let (_, body) = verified_draft(fs_ops, draft_dir, rel, step.draft)?;
            let real_bytes: &[u8] = real_body.as_deref().unwrap_or_default();
            if is_pending_merge(real_bytes, &body[..]) {
                return Ok(Done::Conflict);
            }
            write_with_parents(
                fs_ops,
                &real_file,
                &[MERGE_OPEN, real_bytes, MERGE_MID, &body[..], MERGE_CLOSE],
            )?;
            Ok(Done::Conflict)
        }
        Action::Sidecar => {
            let (content, body) = verified_draft(fs_ops, draft_dir, rel, step.draft)?;
            write_sidecar(fs_ops, &real_file, &body[..], content)?;
            Ok(Done::Conflict)
        }
    }
}

/// Read the draft source for `rel` and check that it is still the planned file.
/// The bytes returned are the bytes the caller writes.
fn verified_draft(
    fs_ops: &dyn ApplyFs,
    draft_dir: &Path,
    rel: &str,
    planned: Option<Content>,
) -> Result<(Content, Held), Stop> {
    let planned = planned.ok_or(Stop::DraftChanged)?;
    if !plain_ancestors(fs_ops, draft_dir, rel)? {
        return Err(Stop::DraftChanged);
    }
    let path = draft_dir.join(rel);
    // Check the kind before opening: a link must never be followed or read.
    if !matches!(fs_ops.path_kind(&path)?, PathKind::File { .. }) {
        return Err(Stop::DraftChanged);
    }
    let body = read_held(fs_ops, &path, planned.len)?.ok_or(Stop::DraftChanged)?;
    let content = content_of_bytes(&body[..]);
    if content != planned {
        return Err(Stop::DraftChanged);
    }
    Ok((content, body))
}

/// Whether every ancestor of `rel` under `root` is a real directory. A missing
/// ancestor is fine: the file below it is then absent.
fn plain_ancestors(fs_ops: &dyn ApplyFs, root: &Path, rel: &str) -> io::Result<bool> {
    let segments: Vec<&str> = rel.split('/').collect();
    let mut cur = root.to_path_buf();
    for seg in &segments[..segments.len() - 1] {
        cur.push(seg);
        match fs_ops.path_kind(&cur)? {
            PathKind::Dir => {}
            PathKind::Missing => return Ok(true),
            PathKind::File { .. } | PathKind::Symlink => return Ok(false),
        }
    }
    Ok(true)
}

/// Re-read a file just written and return its confirmed state. Anything other
/// than the bytes that were written is an error, so it is never reported applied.
fn confirm_written(fs_ops: &dyn ApplyFs, path: &Path, written: Content) -> io::Result<FileState> {
    let PathKind::File { executable } = fs_ops.path_kind(path)? else {
        return Err(io::Error::other(format!(
            "{} is not a regular file after writing",
            path.display()
        )));
    };
    if probe(fs_ops, path)? != Some(written) {
        return Err(io::Error::other(format!(
            "{} does not hold the bytes that were written",
            path.display()
        )));
    }
    Ok(written.state(executable))
}

fn project_changed(report: &mut ApplyReport, step: &Step) {
    match step.action {
        Action::Delete => report.delete_conflicts.push(step.rel.clone()),
        _ => report.conflict_files.push(step.rel.clone()),
    }
}

fn fail(report: &mut ApplyReport, rel: &str, err: &io::Error) {
    report.failed_files.push(ApplyFailure {
        path: rel.to_owned(),
        error: err.to_string(),
    });
}

fn write_with_parents(fs_ops: &dyn ApplyFs, path: &Path, parts: &[&[u8]]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs_ops.create_dir_all(parent)?;
    }
    fs_ops.write(path, parts)
}

/// Drop the draft's bytes beside the project file as `<name>.ui-draft`,
/// never overwriting an unrelated pre-existing sidecar (`.ui-draft.1`, ...).
fn write_sidecar(
    fs_ops: &dyn ApplyFs,
    real_file: &Path,
    draft: &[u8],
    content: Content,
) -> io::Result<()> {
    for attempt in 0..100u32 {
        let mut name = real_file.as_os_str().to_owned();
        name.push(".ui-draft");
        if attempt > 0 {
            name.push(format!(".{attempt}"));
        }
        let candidate = PathBuf::from(name);
        match probe(fs_ops, &candidate)? {
            None => return fs_ops.write(&candidate, &[draft]),
            Some(existing) if existing == content => return Ok(()),
            Some(_) => {}
        }
    }
    Err(io::Error::other("too many existing .ui-draft sidecars"))
}

/// Whether `real` already is an unresolved Apply conflict for `draft`: it starts
/// with the open marker and ends with the separator, the draft and the close
/// marker. Checked in place, so no marker-wrapped copy of the draft is built.
fn is_pending_merge(real: &[u8], draft: &[u8]) -> bool {
    let tail_len = MERGE_MID.len() + draft.len() + MERGE_CLOSE.len();
    let Some(start) = real.len().checked_sub(tail_len) else {
        return false;
    };
    let draft_at = start + MERGE_MID.len();
    let close_at = draft_at + draft.len();
    real.starts_with(MERGE_OPEN)
        && &real[start..draft_at] == MERGE_MID
        && &real[draft_at..close_at] == draft
        && &real[close_at..] == MERGE_CLOSE
}

/// Heuristic binary check: a NUL byte in the first 8 KiB.
fn is_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_WINDOW).any(|byte| *byte == 0)
}

fn scan_error(path: &Path, err: &io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

fn rejected(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {reason}", path.display()),
    )
}
