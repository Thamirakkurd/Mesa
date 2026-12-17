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
//! planned digest (or still be absent for a deletion). A replacement is staged in
//! an exclusively created sibling file and published only after the destination
//! has been checked once more: ancestors, mode, presence and digest. A deletion is
//! checked again right before its removal. The path's bodies are dropped before
//! the next path.
//!
//! The only file bodies held at once are the bodies of the active path: at most
//! two (the project file and the draft file of a text merge). The peak therefore
//! depends on the largest file, not on how many files changed. Path records grow
//! with the number of paths, which is the only per-file cost.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::files::safe_join;

use super::{
    fill, load_harness_manifest, snapshot_dir, AppliedChange, ApplyFailure, ApplyReport, FileState,
    Fnv1a, META_FILES, SKIP_DIRS, STATS_CHUNK_BYTES,
};

/// Staged file names tried before giving up on finding a free one.
const TEMP_ATTEMPTS: u32 = 100;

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

/// Digest of parts written in order, computed without joining them into a buffer.
fn content_of_parts(parts: &[&[u8]]) -> Content {
    let mut sha = Sha256::new();
    let mut len = 0u64;
    let mut binary = false;
    for &part in parts {
        let window = (BINARY_WINDOW as u64).saturating_sub(len) as usize;
        binary = binary || part[..window.min(part.len())].contains(&0);
        sha.update(part);
        len += part.len() as u64;
    }
    Content {
        sha256: sha.finalize().into(),
        len,
        binary,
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

/// Whether the file at `path` holds exactly `bytes`. The file is compared one
/// chunk at a time, so no second copy of it is ever held.
fn equals_held(fs_ops: &dyn ApplyFs, path: &Path, bytes: &[u8]) -> io::Result<bool> {
    let mut reader = match fs_ops.open(path) {
        Ok(reader) => reader,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(scan_error(path, &err)),
    };
    let mut chunk = Held::zeroed(STATS_CHUNK_BYTES);
    let mut offset = 0usize;
    loop {
        let read = fill(&mut *reader, &mut chunk).map_err(|err| scan_error(path, &err))?;
        if read == 0 {
            return Ok(offset == bytes.len());
        }
        let end = offset + read;
        if end > bytes.len() || chunk[..read] != bytes[offset..end] {
            return Ok(false);
        }
        offset = end;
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

/// How a verified file is published over its destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Publish {
    /// Atomically replace an existing regular file. `rename` within one directory
    /// never follows a link at the destination.
    Replace,
    /// Publish a name that must be absent. A hard link never replaces an existing
    /// name, so a competing creator is reported instead of overwritten.
    New,
}

/// A staged temporary file: written through `Write`, then made durable with `sync`.
pub(super) trait Staged: Write {
    fn sync(&mut self) -> io::Result<()>;
}

impl Staged for File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

/// Filesystem operations Apply performs on the user's real project and on the
/// draft/baseline scans. A seam so tests can inject deterministic I/O errors.
pub(super) trait ApplyFs {
    /// Open a file for streaming reads.
    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>>;
    /// Create a new temporary file beside `dest`, under a name that did not exist.
    /// `mode` gives the exact permission bits; `None` is the default creation mode.
    fn create_temp(&self, dest: &Path, mode: Option<u32>)
        -> io::Result<(PathBuf, Box<dyn Staged>)>;
    /// Publish the staged `temp` at `dest`. On success `temp` no longer exists.
    fn publish_temp(&self, temp: &Path, dest: &Path, how: Publish) -> io::Result<()>;
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn path_kind(&self, path: &Path) -> io::Result<PathKind>;
    /// Permission bits (`0o7777`) of a regular file; `None` when absent or not one.
    fn mode(&self, path: &Path) -> io::Result<Option<u32>>;
}

pub(super) struct RealFs;

impl ApplyFs for RealFs {
    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>> {
        Ok(Box::new(File::open(path)?))
    }

    fn create_temp(
        &self,
        dest: &Path,
        mode: Option<u32>,
    ) -> io::Result<(PathBuf, Box<dyn Staged>)> {
        let dir = dest
            .parent()
            .ok_or_else(|| io::Error::other("destination has no parent directory"))?;
        let name = dest
            .file_name()
            .ok_or_else(|| io::Error::other("destination has no file name"))?;
        for attempt in 0..TEMP_ATTEMPTS {
            let mut temp_name = OsString::from(".");
            temp_name.push(name);
            temp_name.push(format!(".mesa-apply-{}-{attempt}.tmp", std::process::id()));
            let temp = dir.join(temp_name);
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(if mode.is_some() { 0o600 } else { 0o666 });
            }
            match options.open(&temp) {
                Ok(file) => {
                    if let Err(err) = mode.map_or(Ok(()), |bits| set_mode(&file, bits)) {
                        drop(file);
                        let _ = fs::remove_file(&temp);
                        return Err(err);
                    }
                    let writer: Box<dyn Staged> = Box::new(file);
                    return Ok((temp, writer));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free temporary file name",
        ))
    }

    fn publish_temp(&self, temp: &Path, dest: &Path, how: Publish) -> io::Result<()> {
        match how {
            Publish::Replace => fs::rename(temp, dest),
            Publish::New => {
                fs::hard_link(temp, dest)?;
                fs::remove_file(temp).map_err(|err| {
                    let kept = dest.display();
                    let message = format!("{kept} was published; its staged name remains: {err}");
                    io::Error::new(err.kind(), message)
                })
            }
        }
    }

    fn mode(&self, path: &Path) -> io::Result<Option<u32>> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => Ok(Some(mode_bits(&meta))),
            Ok(_) => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(scan_error(path, &err)),
        }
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

/// Permission bits of a regular file, `0o7777`.
#[cfg(unix)]
fn mode_bits(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn mode_bits(meta: &fs::Metadata) -> u32 {
    if meta.permissions().readonly() {
        0o444
    } else {
        0o644
    }
}

#[cfg(unix)]
fn set_mode(file: &File, bits: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(bits))
}

#[cfg(not(unix))]
fn set_mode(file: &File, bits: u32) -> io::Result<()> {
    let _ = (file, bits);
    Ok(())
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
    // The baseline must be a real directory, checked the same way as every snapshot.
    let base = scan_tree(fs_ops, &snapshot_dir(draft_dir, 0)?, &HashSet::new())?;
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

/// The project path for `rel`, once its ancestors and executable bit still match
/// what the plan saw.
fn checked_target(
    fs_ops: &dyn ApplyFs,
    project_dir: &Path,
    rel: &str,
    expected: Expected,
) -> Result<PathBuf, Stop> {
    match inspect_project_target(fs_ops, project_dir, rel)? {
        TargetCheck::Ready { path, executable } => {
            if matches!(expected, Some((_, planned)) if planned != executable) {
                return Err(Stop::ProjectChanged);
            }
            Ok(path)
        }
        TargetCheck::Conflict => Err(Stop::ProjectChanged),
    }
}

/// Everything Apply relies on for one project target, checked again right before
/// it is published or removed: ancestors, executable bit, full mode and content.
/// A text merge that holds the project bytes compares the file with them in
/// chunks, so no third body is built beside the two held ones.
fn recheck_target(
    fs_ops: &dyn ApplyFs,
    project_dir: &Path,
    rel: &str,
    expected: Expected,
    mode: Option<u32>,
    held: Option<&[u8]>,
) -> Result<(), Stop> {
    let path = checked_target(fs_ops, project_dir, rel, expected)?;
    if fs_ops.mode(&path)? != mode {
        return Err(Stop::ProjectChanged);
    }
    let unchanged = match held {
        Some(bytes) => equals_held(fs_ops, &path, bytes)?,
        None => probe(fs_ops, &path)? == expected.map(|(content, _)| content),
    };
    if unchanged {
        Ok(())
    } else {
        Err(Stop::ProjectChanged)
    }
}

fn run_step(
    fs_ops: &dyn ApplyFs,
    draft_dir: &Path,
    project_dir: &Path,
    step: &Step,
) -> Result<Done, Stop> {
    let rel = step.rel.as_str();
    let real_file = checked_target(fs_ops, project_dir, rel, step.expected)?;
    let mode = fs_ops.mode(&real_file)?;
    // The project content must still be what the plan decided on. Only a text
    // merge keeps its bytes; every other action digests the file in chunks.
    let hint = step.expected.map_or(0, |(content, _)| content.len);
    let (now, real_body) = read_project(fs_ops, &real_file, step.action == Action::Merge, hint)?;
    if now != step.expected.map(|(content, _)| content) {
        return Err(Stop::ProjectChanged);
    }
    let pre = match step.expected {
        None => FileState::Absent,
        Some((content, executable)) => content.state(executable),
    };
    let recheck = || recheck_target(fs_ops, project_dir, rel, step.expected, mode, None);

    match step.action {
        Action::Delete => {
            // The draft must still have no file here: a recreated file means this
            // is no longer a deletion.
            if !plain_ancestors(fs_ops, draft_dir, rel)?
                || fs_ops.path_kind(&draft_dir.join(rel))? != PathKind::Missing
            {
                return Err(Stop::DraftChanged);
            }
            // Checked again immediately before the removal, so a late edit is kept.
            let target = checked_target(fs_ops, project_dir, rel, step.expected)?;
            recheck_target(fs_ops, project_dir, rel, step.expected, mode, None)?;
            fs_ops.remove_file(&target)?;
            if fs_ops.path_kind(&target)? != PathKind::Missing {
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
            publish_verified(fs_ops, &real_file, &[&body[..]], mode, recheck)?;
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
            let parts: [&[u8]; 5] = [MERGE_OPEN, real_bytes, MERGE_MID, &body[..], MERGE_CLOSE];
            let held: Option<&[u8]> = Some(real_bytes);
            let recheck = || recheck_target(fs_ops, project_dir, rel, step.expected, mode, held);
            publish_verified(fs_ops, &real_file, &parts, mode, recheck)?;
            confirm_written(fs_ops, &real_file, content_of_parts(&parts))?;
            Ok(Done::Conflict)
        }
        Action::Sidecar => {
            let (content, body) = verified_draft(fs_ops, draft_dir, rel, step.draft)?;
            write_sidecar(fs_ops, &real_file, &body[..], content)?;
            Ok(Done::Conflict)
        }
    }
}

/// Stage `parts` beside `dest`, then publish them over it. The staged file is
/// synced and `recheck` must still find the destination as planned before the
/// publication. Any failure removes the staged file and leaves `dest` as it was.
///
/// A final check followed by a rename cannot exclude every concurrent change: a
/// writer that changes `dest` between `recheck` and the rename can still be
/// overwritten. That window is documented in ARCHITECTURE.md §18.
fn publish_verified(
    fs_ops: &dyn ApplyFs,
    dest: &Path,
    parts: &[&[u8]],
    mode: Option<u32>,
    recheck: impl FnOnce() -> Result<(), Stop>,
) -> Result<(), Stop> {
    // An existing file keeps its exact mode, so a read-only file is refused
    // rather than replaced with a writable one.
    if mode.is_some_and(|bits| bits & 0o200 == 0) {
        return Err(Stop::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is read-only; it was left untouched", dest.display()),
        )));
    }
    let how = if mode.is_some() {
        Publish::Replace
    } else {
        Publish::New
    };
    if let Some(parent) = dest.parent() {
        fs_ops.create_dir_all(parent)?;
    }
    let (temp, mut writer) = fs_ops.create_temp(dest, mode)?;
    let written = write_staged(&mut *writer, parts);
    drop(writer);
    let outcome = written
        .map_err(Stop::Io)
        .and_then(|()| recheck())
        .and_then(|()| fs_ops.publish_temp(&temp, dest, how).map_err(publish_stop));
    if outcome.is_err() {
        let _ = fs_ops.remove_file(&temp);
    }
    outcome
}

/// Write each part in order, then flush and sync. Every partial write is retried
/// by `write_all`, and any error stops before publication.
fn write_staged(writer: &mut dyn Staged, parts: &[&[u8]]) -> io::Result<()> {
    for &part in parts {
        writer.write_all(part)?;
    }
    writer.flush()?;
    writer.sync()
}

/// A publication that found its name already taken is a changed project, not an
/// I/O failure.
fn publish_stop(err: io::Error) -> Stop {
    if err.kind() == io::ErrorKind::AlreadyExists {
        Stop::ProjectChanged
    } else {
        Stop::Io(err)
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

/// `<name>.ui-draft`, or the numbered `<name>.ui-draft.<attempt>`.
fn sidecar_path(real_file: &Path, attempt: u32) -> PathBuf {
    let mut name = real_file.as_os_str().to_owned();
    name.push(".ui-draft");
    if attempt > 0 {
        name.push(format!(".{attempt}"));
    }
    PathBuf::from(name)
}

/// Whether `path` is a regular file holding exactly `content`. Links and special
/// entries are never opened.
fn is_identical_file(fs_ops: &dyn ApplyFs, path: &Path, content: Content) -> io::Result<bool> {
    if !matches!(fs_ops.path_kind(path)?, PathKind::File { .. }) {
        return Ok(false);
    }
    Ok(probe(fs_ops, path)? == Some(content))
}

/// Drop the draft's bytes beside the project file as `<name>.ui-draft`, or the
/// first free numbered name. A name that is occupied by anything other than an
/// identical regular file is skipped, never opened, replaced or followed. A
/// competing creator is never overwritten: its identical file is reused.
fn write_sidecar(
    fs_ops: &dyn ApplyFs,
    real_file: &Path,
    draft: &[u8],
    content: Content,
) -> io::Result<()> {
    for attempt in 0..100u32 {
        let candidate = sidecar_path(real_file, attempt);
        if is_identical_file(fs_ops, &candidate, content)? {
            return Ok(());
        }
        if fs_ops.path_kind(&candidate)? != PathKind::Missing {
            continue;
        }
        match publish_verified(fs_ops, &candidate, &[draft], None, || Ok(())) {
            Ok(()) => return Ok(()),
            Err(Stop::Io(err)) => return Err(err),
            // Another creator took the name first. Reuse its file only if it is
            // identical; otherwise leave it alone and try the next number.
            Err(_) => {
                if is_identical_file(fs_ops, &candidate, content)? {
                    return Ok(());
                }
            }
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
