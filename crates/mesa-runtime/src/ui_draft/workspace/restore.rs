//! Restore a draft's user files to a published snapshot without risking the live
//! files.
//!
//! The restore is planned first and changes nothing while it plans: both trees are
//! inventoried, each live file is compared with its snapshot counterpart, and every
//! destination is checked for symbolic links and file/directory collisions. The
//! snapshot files that must be installed are then copied into a private work
//! directory under `.mesa-revs`, outside the watched content and outside revision
//! discovery (`rev-<digits>` names only). Only after that does the first live file
//! move.
//!
//! Live files that are replaced or removed are moved into the work directory, never
//! deleted, so every original stays recoverable until the whole restore has
//! succeeded. A failed install is rolled back from that directory. A failed rollback
//! keeps the work directory and reports where it is. The draft is never cleared
//! recursively: only files the plan names move, and directories are only created.
//! Ignored content (`SKIP_DIRS`, Mesa metadata files, symbolic links) is not part of
//! either inventory and is never touched.

// The parent's imports (`fs`, `io`, `Path`, the collections, `Read`, `Ordering`,
// `SystemTime`) and its private helpers are shared on purpose.
use super::*;

/// Name prefix of a restore's work directory inside `.mesa-revs`. It does not
/// match `rev-<digits>`, so revision discovery never sees it.
const WORK_PREFIX: &str = ".restore-";

/// Left in a work directory for whoever finds it after an interrupted restore.
const RECOVERY_NOTE: &str = "old/ holds the draft files an interrupted restore moved aside.\n";

/// A live file as the plan saw it. It is checked again once the file has moved.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    len: u64,
    modified: Option<SystemTime>,
}

/// A snapshot file to install.
#[derive(Debug)]
struct Source {
    path: PathBuf,
    len: u64,
}

/// What a restore will do. Building it changes nothing on disk.
#[derive(Debug)]
pub(super) struct Plan {
    /// Live files that move into the work directory: removed or replaced.
    displaced: BTreeMap<String, Seen>,
    /// Snapshot files to install: the ones that differ from the live tree.
    install: BTreeMap<String, Source>,
    /// Snapshot directories that must exist afterwards.
    dirs: BTreeSet<String>,
}

/// Restore the draft's user files to snapshot `rev`.
pub(super) fn restore_snapshot(draft_dir: &Path, rev: u32) -> io::Result<()> {
    let plan = plan_restore(draft_dir, rev)?;
    execute(draft_dir, &plan)
}

/// Inventory both trees and validate every transition. Nothing is modified.
pub(super) fn plan_restore(draft_dir: &Path, rev: u32) -> io::Result<Plan> {
    let snap = snapshot_dir(draft_dir, rev)?;
    let target = inventory(&snap)?;
    let live = inventory(draft_dir)?;
    plan_between(draft_dir, &target, &live)
}

fn plan_between(
    draft_dir: &Path,
    target: &TreeInventory,
    live: &TreeInventory,
) -> io::Result<Plan> {
    let mut displaced = BTreeMap::new();
    for (rel, have) in &live.files {
        if !target.files.contains_key(rel) {
            displaced.insert(rel.clone(), seen(&have.path)?);
        }
    }
    let mut install = BTreeMap::new();
    for (rel, want) in &target.files {
        if let Some(have) = live.files.get(rel) {
            // Recorded before the comparison, so a later change is noticed.
            let before = seen(&have.path)?;
            if same_file(have, want)? {
                continue;
            }
            displaced.insert(rel.clone(), before);
        }
        let source = Source {
            path: want.path.clone(),
            len: want.len,
        };
        install.insert(rel.clone(), source);
    }
    for rel in install.keys() {
        check_destination(draft_dir, rel, &displaced, Leaf::File)?;
    }
    for rel in &target.dirs {
        check_destination(draft_dir, rel, &displaced, Leaf::Dir)?;
    }
    Ok(Plan {
        displaced,
        install,
        dirs: target.dirs.clone(),
    })
}

/// Apply a plan. Either every file ends up as planned, or every file that moved is
/// put back and the cause is returned.
pub(super) fn execute(draft_dir: &Path, plan: &Plan) -> io::Result<()> {
    if plan.install.is_empty() && plan.displaced.is_empty() {
        // Only empty directories can be missing. Creating them risks no file.
        let mut made = Vec::new();
        for rel in &plan.dirs {
            ensure_dir(draft_dir, rel, &mut made)?;
        }
        return Ok(());
    }
    let mut work = Workdir::create(draft_dir)?;
    stage_files(plan, &work)?;
    let mut journal = Journal::default();
    let outcome = run_steps(draft_dir, plan, &work, &mut journal);
    let Err(cause) = outcome else {
        work.finish();
        return Ok(());
    };
    match roll_back(draft_dir, &work, &journal) {
        // The work directory holds only staged copies now. Dropping it removes it.
        Ok(()) => Err(cause),
        Err(failure) => {
            work.keep();
            Err(stuck(&work.dir, &cause, &failure))
        }
    }
}

/// The error for a restore that could not be rolled back.
fn stuck(dir: &Path, cause: &io::Error, failure: &io::Error) -> io::Error {
    let note = format!("originals are kept in {}", dir.display());
    io::Error::other(format!("{cause}; rollback failed ({failure}); {note}"))
}

/// A private directory under `.mesa-revs` holding staged copies (`new/`) and the
/// displaced originals (`old/`). Dropping it removes exactly this directory.
struct Workdir {
    dir: PathBuf,
    armed: bool,
}

impl Workdir {
    fn create(draft_dir: &Path) -> io::Result<Self> {
        let revs = ensure_revs_dir(draft_dir)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("{WORK_PREFIX}{}-{nanos}-{seq}", std::process::id());
        let dir = revs.join(name);
        fs::create_dir(&dir)?;
        let work = Self { dir, armed: true };
        fs::create_dir(work.staged())?;
        fs::create_dir(work.originals())?;
        let _ = fs::write(work.dir.join("README.txt"), RECOVERY_NOTE);
        Ok(work)
    }

    fn staged(&self) -> PathBuf {
        self.dir.join("new")
    }

    fn originals(&self) -> PathBuf {
        self.dir.join("old")
    }

    /// Keep the directory: it holds the only copy of something.
    fn keep(&mut self) {
        self.armed = false;
    }

    /// The restore succeeded, so the originals are no longer needed.
    fn finish(&mut self) {
        self.armed = false;
        if let Err(err) = fs::remove_dir_all(&self.dir) {
            let dir = self.dir.display();
            log::warn!("restore left {dir} behind: {err}");
        }
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        if self.armed {
            // Scoped to the one directory this operation created.
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// What moved so far, so a failure can put it back.
#[derive(Default)]
struct Journal {
    /// Live files moved into `old/`.
    moved_aside: Vec<String>,
    /// Staged files moved into the draft.
    installed: Vec<String>,
    /// Directories this restore created, parents first.
    made_dirs: Vec<PathBuf>,
}

/// Copy every file to install into `new/`. Live files are not touched.
fn stage_files(plan: &Plan, work: &Workdir) -> io::Result<()> {
    let staged = work.staged();
    for (rel, want) in &plan.install {
        let dst = join_rel(&staged, rel)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        // A snapshot file that became a link, or changed length, is never copied.
        let meta = fs::symlink_metadata(&want.path)?;
        if !meta.is_file() || meta.len() != want.len {
            return Err(other_about(rel, "changed inside its snapshot"));
        }
        fault_point(Stage::Copy)?;
        let copied = fs::copy(&want.path, &dst)?;
        if copied != want.len {
            return Err(other_about(rel, "changed while it was staged"));
        }
    }
    Ok(())
}

fn run_steps(
    draft_dir: &Path,
    plan: &Plan,
    work: &Workdir,
    journal: &mut Journal,
) -> io::Result<()> {
    let originals = work.originals();
    for (rel, planned) in &plan.displaced {
        let live = join_rel(draft_dir, rel)?;
        let aside = join_rel(&originals, rel)?;
        if let Some(parent) = aside.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(live, &aside)?;
        journal.moved_aside.push(rel.clone());
        // What moved must be what the plan saw. If not, the caller puts it back.
        if seen(&aside)? != *planned {
            return Err(other_about(rel, "changed while the restore ran"));
        }
    }
    for rel in &plan.dirs {
        ensure_dir(draft_dir, rel, &mut journal.made_dirs)?;
    }
    let staged = work.staged();
    for rel in plan.install.keys() {
        let live = join_rel(draft_dir, rel)?;
        if let Some((parent, _)) = rel.rsplit_once('/') {
            ensure_dir(draft_dir, parent, &mut journal.made_dirs)?;
        }
        // A path that was free when planned must still be free.
        ensure_free(&live, rel, "appeared while the restore ran")?;
        fault_point(Stage::Install)?;
        fs::rename(join_rel(&staged, rel)?, &live)?;
        journal.installed.push(rel.clone());
    }
    Ok(())
}

/// Undo what `journal` records, newest first. Installed files go back into `new/`
/// and displaced originals go back to their paths. Directories this restore made
/// are removed only when empty.
fn roll_back(draft_dir: &Path, work: &Workdir, journal: &Journal) -> io::Result<()> {
    let staged = work.staged();
    let originals = work.originals();
    for rel in journal.installed.iter().rev() {
        fault_point(Stage::Rollback)?;
        fs::rename(join_rel(draft_dir, rel)?, join_rel(&staged, rel)?)?;
    }
    for dir in journal.made_dirs.iter().rev() {
        // A directory that is not empty stays. A file that needs its path says so.
        let _ = fs::remove_dir(dir);
    }
    for rel in journal.moved_aside.iter().rev() {
        fault_point(Stage::Rollback)?;
        let live = join_rel(draft_dir, rel)?;
        ensure_free(&live, rel, "exists again; original kept")?;
        fs::rename(join_rel(&originals, rel)?, &live)?;
    }
    Ok(())
}

/// What the end of a destination path is expected to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leaf {
    File,
    Dir,
}

/// Check every component of `root/rel` before anything moves. A symbolic link is
/// never followed. A regular file in the way is accepted only when the plan moves
/// it aside first; a directory where a file belongs is not.
fn check_destination(
    root: &Path,
    rel: &str,
    displaced: &BTreeMap<String, Seen>,
    leaf: Leaf,
) -> io::Result<()> {
    let mut path = root.to_path_buf();
    let mut prefix = String::new();
    let parts: Vec<&str> = rel.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        check_component(rel, part)?;
        path.push(part);
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            // Nothing exists from here on, so it will all be created.
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let last = index + 1 == parts.len();
        if meta.file_type().is_symlink() {
            return Err(blocked(rel, "a symbolic link is in the way"));
        }
        if meta.is_dir() {
            if last && leaf == Leaf::File {
                return Err(blocked(rel, "a directory is where the file belongs"));
            }
        } else if meta.is_file() {
            if !displaced.contains_key(&prefix) {
                return Err(blocked(rel, "a file Mesa does not manage is in the way"));
            }
            // The plan moves it aside first, so nothing below it exists yet.
            return Ok(());
        } else {
            return Err(blocked(rel, "a special file is in the way"));
        }
    }
    Ok(())
}

/// Create `root/rel` and any missing parents one component at a time. Each existing
/// component must be a real directory, so a link swapped in after the plan is caught.
fn ensure_dir(root: &Path, rel: &str, made: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut path = root.to_path_buf();
    for part in rel.split('/') {
        check_component(rel, part)?;
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(blocked(rel, "a link or file is in the way")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&path)?;
                made.push(path.clone());
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Fail unless nothing exists at `path`. A link is reported, never followed.
fn ensure_free(path: &Path, rel: &str, what: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(already_there(rel, what)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn check_component(rel: &str, part: &str) -> io::Result<()> {
    if part.is_empty() || part == "." || part == ".." || part.contains(['\\', '\0']) {
        return Err(blocked(rel, "the path is not a plain relative path"));
    }
    Ok(())
}

/// `root` plus the slash-separated `rel`, without following anything.
fn join_rel(root: &Path, rel: &str) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    for part in rel.split('/') {
        check_component(rel, part)?;
        path.push(part);
    }
    Ok(path)
}

fn blocked(rel: &str, why: &str) -> io::Error {
    let message = format!("cannot restore {rel}: {why}; the draft was not changed");
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn already_there(rel: &str, what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, format!("{rel} {what}"))
}

fn other_about(rel: &str, what: &str) -> io::Error {
    io::Error::other(format!("{rel} {what}"))
}

/// A regular file's length and modification time. Anything else is an error.
fn seen(path: &Path) -> io::Result<Seen> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        let message = format!("{} is no longer a regular file", path.display());
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(Seen {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// Whether the live file already has the snapshot file's bytes and permissions.
/// Compared one bounded chunk at a time.
fn same_file(have: &FileEntry, want: &FileEntry) -> io::Result<bool> {
    if have.len != want.len {
        return Ok(false);
    }
    let have_meta = fs::symlink_metadata(&have.path)?;
    let want_meta = fs::symlink_metadata(&want.path)?;
    if have_meta.permissions() != want_meta.permissions() {
        return Ok(false);
    }
    let mut have_file = open_entry(Some(have))?;
    let mut want_file = open_entry(Some(want))?;
    let pair = compare_streams(
        have_file.as_mut().map(|file| file as &mut dyn Read),
        want_file.as_mut().map(|file| file as &mut dyn Read),
        STATS_CHUNK_BYTES,
    )?;
    Ok(!pair.changed)
}
