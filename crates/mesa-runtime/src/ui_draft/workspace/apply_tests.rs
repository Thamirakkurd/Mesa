//! Mesa 10E: Draft Apply plans without touching the project, rechecks every path
//! before it changes one, and holds file bodies only for the active path. Every
//! failure is injected per path through `FaultFs`, so each case is deterministic
//! and runs on disposable folders.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;

use super::apply::{
    apply_draft_with, held_peak, held_peak_reset, ApplyFs, PathKind, Publish, RealFs, Staged,
};
use super::*;

/// Real filesystem with deterministic, per-path faults. Opens of a path are
/// counted from 1, so a fault can hit planning (open 1) or the execution
/// recheck (open 2).
#[derive(Default)]
struct FaultFs {
    seen: RefCell<BTreeMap<PathBuf, usize>>,
    /// Fail the `nth` open of a path ending in the suffix.
    fail_open: Vec<(&'static str, usize)>,
    /// Deliver `bytes` bytes of the `nth` open, then fail the read.
    fail_read_after: Vec<(&'static str, usize, u64)>,
    /// Replace the file's bytes right before its `nth` open (a concurrent edit).
    replace_before_open: Vec<(&'static str, usize, Vec<u8>)>,
    /// Create `target` with `bytes` right before the `nth` open of the suffix.
    create_before_open: Vec<(&'static str, usize, PathBuf, Vec<u8>)>,
    fail_remove: Vec<&'static str>,
    /// After publishing a path ending in the suffix, set `target`'s mode.
    chmod_after_write: Vec<(&'static str, PathBuf, u32)>,
    /// Accept this many bytes of a staged file for the suffix, then fail.
    short_stage: Vec<(&'static str, usize)>,
    /// Write `target` with `bytes` after a staged file for the suffix is written
    /// and before it is synced and rechecked: a concurrent edit in that window.
    edit_after_stage: Vec<(&'static str, PathBuf, Vec<u8>)>,
    /// Create the destination with `bytes` right before it is published, as a
    /// competing creator would.
    create_before_publish: Vec<(&'static str, Vec<u8>)>,
    /// Fail the publication of a path ending in the suffix.
    fail_publish: Vec<&'static str>,
}

/// A staged file that fails after `short_after` bytes, and that writes `edit`
/// right before it is synced.
struct FaultWriter {
    inner: Box<dyn Staged>,
    short_after: Option<usize>,
    edit: Option<(PathBuf, Vec<u8>)>,
}

impl Write for FaultWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some(left) = self.short_after.as_mut() else {
            return self.inner.write(buf);
        };
        if *left == 0 {
            return Err(injected());
        }
        let cap = buf.len().min(*left);
        let written = self.inner.write(&buf[..cap])?;
        *left -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Staged for FaultWriter {
    fn sync(&mut self) -> io::Result<()> {
        if let Some((target, bytes)) = self.edit.take() {
            fs::write(target, bytes)?;
        }
        self.inner.sync()
    }
}

impl FaultFs {
    fn bump(&self, path: &Path) -> usize {
        let mut seen = self.seen.borrow_mut();
        let count = seen.entry(path.to_path_buf()).or_insert(0);
        *count += 1;
        *count
    }
}

/// Reader that fails once `left` bytes were delivered.
struct FailAfter {
    inner: File,
    left: u64,
}

impl Read for FailAfter {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Err(injected());
        }
        let cap = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let read = self.inner.read(&mut buf[..cap])?;
        self.left -= read as u64;
        Ok(read)
    }
}

fn hit(list: &[&str], path: &Path) -> bool {
    list.iter().any(|suffix| path.ends_with(suffix))
}

fn injected() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "injected")
}

impl ApplyFs for FaultFs {
    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>> {
        let nth = self.bump(path);
        for (suffix, at, bytes) in &self.replace_before_open {
            if path.ends_with(*suffix) && nth == *at {
                fs::write(path, bytes)?;
            }
        }
        for (suffix, at, target, bytes) in &self.create_before_open {
            if path.ends_with(*suffix) && nth == *at {
                fs::write(target, bytes)?;
            }
        }
        if self
            .fail_open
            .iter()
            .any(|(suffix, at)| path.ends_with(*suffix) && nth == *at)
        {
            return Err(injected());
        }
        let file = File::open(path)?;
        match self
            .fail_read_after
            .iter()
            .find(|(suffix, at, _)| path.ends_with(*suffix) && nth == *at)
        {
            Some((_, _, after)) => Ok(Box::new(FailAfter {
                inner: file,
                left: *after,
            })),
            None => Ok(Box::new(file)),
        }
    }

    fn create_temp(
        &self,
        dest: &Path,
        mode: Option<u32>,
    ) -> io::Result<(PathBuf, Box<dyn Staged>)> {
        let (temp, inner) = RealFs.create_temp(dest, mode)?;
        let short_after = self
            .short_stage
            .iter()
            .find(|(suffix, _)| dest.ends_with(*suffix))
            .map(|(_, bytes)| *bytes);
        let edit = self
            .edit_after_stage
            .iter()
            .find(|(suffix, _, _)| dest.ends_with(*suffix))
            .map(|(_, target, bytes)| (target.clone(), bytes.clone()));
        if short_after.is_none() && edit.is_none() {
            return Ok((temp, inner));
        }
        let writer: Box<dyn Staged> = Box::new(FaultWriter {
            inner,
            short_after,
            edit,
        });
        Ok((temp, writer))
    }

    fn publish_temp(&self, temp: &Path, dest: &Path, how: Publish) -> io::Result<()> {
        if hit(&self.fail_publish, dest) {
            return Err(injected());
        }
        for (suffix, bytes) in &self.create_before_publish {
            if dest.ends_with(*suffix) {
                fs::write(dest, bytes)?;
            }
        }
        RealFs.publish_temp(temp, dest, how)?;
        for (suffix, target, mode) in &self.chmod_after_write {
            if dest.ends_with(*suffix) {
                fs::set_permissions(target, fs::Permissions::from_mode(*mode))?;
            }
        }
        Ok(())
    }

    fn mode(&self, path: &Path) -> io::Result<Option<u32>> {
        RealFs.mode(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        if hit(&self.fail_remove, path) {
            return Err(injected());
        }
        fs::remove_file(path)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)
    }

    fn path_kind(&self, path: &Path) -> io::Result<PathKind> {
        RealFs.path_kind(path)
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    project: PathBuf,
    draft: PathBuf,
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// Project seeded with `files`, then a draft (rev-0 baseline) copied from it.
fn fixture<B: AsRef<[u8]>>(files: &[(&str, B)]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("real");
    let draft = dir.path().join(".mesa-drafts").join("draft");
    fs::create_dir_all(&project).unwrap();
    for (rel, bytes) in files {
        put(&project, rel, bytes.as_ref());
    }
    assert!(!prepare_draft(&project, &draft).unwrap());
    Fixture {
        _dir: dir,
        project,
        draft,
    }
}

#[test]
fn clean_draft_deletion_removes_unmodified_project_file() {
    let fx = fixture(&[("my file.txt", b"a\n"), ("keep.txt", b"k\n")]);
    fs::remove_file(fx.draft.join("my file.txt")).unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(report.applied_files, vec!["my file.txt".to_owned()]);
    assert!(report.is_clean());
    assert!(!fx.project.join("my file.txt").exists());
    assert_eq!(fs::read(fx.project.join("keep.txt")).unwrap(), b"k\n");
}

#[test]
fn draft_deletion_keeps_independently_edited_project_file() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    fs::write(fx.project.join("a.txt"), b"mine\n").unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(report.applied_files.is_empty());
    assert_eq!(report.delete_conflicts, vec!["a.txt".to_owned()]);
    assert!(!report.is_clean());
    assert!(report.problem_summary().unwrap().contains("a.txt"));
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"mine\n");
}

#[test]
fn draft_deletion_of_already_absent_project_file_is_a_noop() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    fs::remove_file(fx.project.join("a.txt")).unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(report.applied_files.is_empty());
    assert_eq!(report.unchanged_files, vec!["a.txt".to_owned()]);
    assert!(report.is_clean());
}

#[test]
fn deletion_over_a_replaced_directory_is_kept_not_removed() {
    let fx = fixture(&[("a", b"a\n")]);
    fs::remove_file(fx.draft.join("a")).unwrap();
    fs::remove_file(fx.project.join("a")).unwrap();
    put(&fx.project, "a/inner.txt", b"x");
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(report.delete_conflicts, vec!["a".to_owned()]);
    assert!(fx.project.join("a/inner.txt").exists());
}

#[test]
fn unreadable_project_file_aborts_before_any_write() {
    let fx = fixture(&[("a.txt", b"a\n"), ("b.txt", b"b\n")]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    fs::write(fx.draft.join("b.txt"), b"b2\n").unwrap();
    let faults = FaultFs {
        fail_open: vec![("real/a.txt", 1)],
        ..FaultFs::default()
    };
    let err = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert!(err.to_string().contains("a.txt"));
    // Nothing was written or removed, even for the readable file.
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
    assert_eq!(fs::read(fx.project.join("b.txt")).unwrap(), b"b\n");
}

#[test]
fn unreadable_draft_or_baseline_file_is_an_error_not_a_deletion() {
    let fx = fixture(&[("a.txt", b"a\n"), ("b.txt", b"b\n")]);
    for suffix in ["draft/b.txt", ".mesa-revs/rev-0/a.txt"] {
        let faults = FaultFs {
            fail_open: vec![(suffix, 1)],
            ..FaultFs::default()
        };
        let err = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{suffix}");
        assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
        assert_eq!(fs::read(fx.project.join("b.txt")).unwrap(), b"b\n");
    }
}

#[test]
fn missing_baseline_is_an_error_and_leaves_the_project_untouched() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    fs::remove_dir_all(fx.draft.join(REVS_DIR_NAME).join("rev-0")).unwrap();
    let err = apply_draft_to_project(&fx.draft, &fx.project).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
}

#[test]
fn failed_delete_is_reported_not_applied_and_a_retry_recovers() {
    let fx = fixture(&[("a.txt", b"a\n"), ("b.txt", b"b\n")]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    fs::write(fx.draft.join("b.txt"), b"b2\n").unwrap();
    let faults = FaultFs {
        fail_remove: vec!["real/a.txt"],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(report.applied_files, vec!["b.txt".to_owned()]);
    assert_eq!(report.failed_files.len(), 1);
    assert_eq!(report.failed_files[0].path, "a.txt");
    assert!(!report.is_clean());
    assert!(fx.project.join("a.txt").exists());
    // The draft is intact, so Apply again finishes the job.
    let retry = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(retry.applied_files, vec!["a.txt".to_owned()]);
    assert!(retry.is_clean());
    assert!(!fx.project.join("a.txt").exists());
    assert_eq!(fs::read(fx.project.join("b.txt")).unwrap(), b"b2\n");
}

#[test]
fn project_edit_between_plan_and_delete_is_rechecked_and_kept() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    let faults = FaultFs {
        // Open 1 is the planning probe; open 2 is the execution recheck.
        replace_before_open: vec![("real/a.txt", 2, b"late\n".to_vec())],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert!(report.applied_files.is_empty());
    assert_eq!(report.delete_conflicts, vec!["a.txt".to_owned()]);
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"late\n");
}

#[test]
fn binary_conflict_never_overwrites_an_unrelated_sidecar() {
    let fx = fixture(&[("logo.bin", [0u8, 1])]);
    fs::write(fx.draft.join("logo.bin"), [9u8, 0, 255]).unwrap();
    fs::write(fx.project.join("logo.bin"), [7u8, 0, 1]).unwrap();
    fs::write(fx.project.join("logo.bin.ui-draft"), b"unrelated").unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(report.conflict_files, vec!["logo.bin".to_owned()]);
    assert_eq!(fs::read(fx.project.join("logo.bin")).unwrap(), [7u8, 0, 1]);
    assert_eq!(
        fs::read(fx.project.join("logo.bin.ui-draft")).unwrap(),
        b"unrelated"
    );
    assert_eq!(
        fs::read(fx.project.join("logo.bin.ui-draft.1")).unwrap(),
        [9u8, 0, 255]
    );
    // Repeating Apply reuses the identical sidecar instead of piling up more.
    let again = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(again.conflict_files, vec!["logo.bin".to_owned()]);
    assert!(!fx.project.join("logo.bin.ui-draft.2").exists());
}

#[test]
fn repeated_apply_is_a_noop_and_does_not_nest_conflict_markers() {
    let fx = fixture(&[("a.txt", b"a\n"), ("b.txt", b"b\n"), ("c.txt", b"c\n")]);
    fs::write(fx.draft.join("a.txt"), b"a2\n").unwrap();
    fs::remove_file(fx.draft.join("b.txt")).unwrap();
    put(&fx.draft, "new/d.txt", b"d\n");
    fs::write(fx.draft.join("c.txt"), b"theirs\n").unwrap();
    fs::write(fx.project.join("c.txt"), b"mine\n").unwrap();

    let first = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(
        first.applied_files,
        vec![
            "a.txt".to_owned(),
            "b.txt".to_owned(),
            "new/d.txt".to_owned(),
        ]
    );
    assert_eq!(first.conflict_files, vec!["c.txt".to_owned()]);
    let conflicted = fs::read(fx.project.join("c.txt")).unwrap();

    let second = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(second.applied_files.is_empty());
    assert_eq!(
        second.unchanged_files,
        vec![
            "a.txt".to_owned(),
            "b.txt".to_owned(),
            "new/d.txt".to_owned(),
        ]
    );
    assert_eq!(second.conflict_files, vec!["c.txt".to_owned()]);
    assert_eq!(fs::read(fx.project.join("c.txt")).unwrap(), conflicted);
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a2\n");
    assert!(!fx.project.join("b.txt").exists());
}

#[test]
fn applied_changes_distinguishes_absent_empty_and_excludes_conflicts() {
    let fx = fixture(&[
        ("empty_to_full.txt", b"".as_slice()),
        ("full_to_empty.txt", b"data".as_slice()),
        ("conflict.txt", b"base".as_slice()),
        ("same.txt", b"same".as_slice()),
    ]);
    fs::write(fx.draft.join("empty_to_full.txt"), b"filled").unwrap();
    fs::write(fx.draft.join("full_to_empty.txt"), b"").unwrap();
    fs::write(fx.draft.join("new_empty.txt"), b"").unwrap();
    fs::write(fx.draft.join("conflict.txt"), b"draft").unwrap();
    fs::write(fx.project.join("conflict.txt"), b"real").unwrap();

    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(!report.is_clean());
    assert_eq!(report.conflict_files, vec!["conflict.txt".to_owned()]);
    assert_eq!(
        report.applied_files,
        vec![
            "empty_to_full.txt".to_owned(),
            "full_to_empty.txt".to_owned(),
            "new_empty.txt".to_owned(),
        ]
    );
    assert_eq!(report.applied_changes.len(), 3);
    assert_eq!(
        report.applied_changes[0],
        AppliedChange {
            path: "empty_to_full.txt".to_owned(),
            pre: FileState::from_bytes(b"", false),
            post: FileState::from_bytes(b"filled", false),
        }
    );
    assert_eq!(
        report.applied_changes[1],
        AppliedChange {
            path: "full_to_empty.txt".to_owned(),
            pre: FileState::from_bytes(b"data", false),
            post: FileState::from_bytes(b"", false),
        }
    );
    assert_eq!(
        report.applied_changes[2],
        AppliedChange {
            path: "new_empty.txt".to_owned(),
            pre: FileState::Absent,
            post: FileState::from_bytes(b"", false),
        }
    );
    assert_ne!(FileState::Absent, FileState::from_bytes(b"", false));
}

#[test]
fn partial_failure_then_retry_never_broadens_retry_commit_scope() {
    let ok_git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok_git {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let project = ws.join("proj");
    let draft = ws.join(".mesa-drafts").join("proj");
    fs::create_dir_all(&project).unwrap();

    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&project)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["config", "user.name", "Local Author"]);
    run_git(&["config", "user.email", "local@example.test"]);
    fs::write(project.join("a.txt"), b"a0\n").unwrap();
    fs::write(project.join("b.txt"), b"b0\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-q", "-m", "init"]);
    let base_head = run_git(&["rev-parse", "HEAD"]).trim().to_owned();

    assert!(!prepare_draft(&project, &draft).unwrap());
    fs::remove_file(draft.join("a.txt")).unwrap();
    fs::write(draft.join("b.txt"), b"b1\n").unwrap();

    // Git's stat check can miss a same-size rewrite (b0 -> b1) when the
    // file's mtime lands in the same timestamp tick as the index write.
    // Wait past a whole second so the applied b.txt has a distinct mtime.
    std::thread::sleep(std::time::Duration::from_millis(1100));

    // First Apply: b.txt succeeds, a.txt delete fails -> unclean, no commit.
    let faults = FaultFs {
        fail_remove: vec!["proj/a.txt"],
        ..FaultFs::default()
    };
    let first = apply_draft_with(&faults, &draft, &project).unwrap();
    assert!(!first.is_clean());
    assert_eq!(first.applied_files, vec!["b.txt".to_owned()]);
    assert_eq!(first.applied_changes.len(), 1);
    assert_eq!(first.failed_files.len(), 1);
    assert_eq!(run_git(&["rev-parse", "HEAD"]).trim(), base_head);

    // Retry Apply: b.txt is unchanged so it must NOT enter retry.applied_changes.
    let retry = apply_draft_to_project(&draft, &project).unwrap();
    assert!(retry.is_clean());
    assert_eq!(retry.unchanged_files, vec!["b.txt".to_owned()]);
    assert_eq!(retry.applied_files, vec!["a.txt".to_owned()]);
    assert_eq!(retry.applied_changes.len(), 1);
    assert_eq!(retry.applied_changes[0].path, "a.txt");

    let ctx = crate::git::checkpoint::GitContext::new(
        crate::shell::ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        },
        ws.to_path_buf(),
    );
    let outcome = crate::ui_draft::git_apply::commit_applied_changes(
        &ctx,
        &project,
        "UI draft: retry a only",
        &retry.applied_changes,
    );
    let crate::ui_draft::git_apply::ApplyCommitOutcome::Committed { commit_id, .. } = outcome
    else {
        panic!("expected Committed, got {outcome:?}");
    };
    let committed = run_git(&[
        "-c",
        "core.quotePath=false",
        "diff-tree",
        "--no-commit-id",
        "--name-only",
        "-r",
        &base_head,
        &commit_id,
    ]);
    // Only a.txt was committed by the retry; b.txt stays unstaged in worktree.
    assert_eq!(committed.trim(), "a.txt");
    assert_eq!(run_git(&["diff", "--name-only"]).trim(), "b.txt");
    assert_eq!(fs::read(project.join("b.txt")).unwrap(), b"b1\n");
}

#[test]
fn symlink_target_or_ancestor_is_treated_as_conflict_and_untouched() {
    let fx = fixture(&[
        ("a.txt", b"a\n".as_slice()),
        ("keep.txt", b"keep\n".as_slice()),
    ]);
    fs::write(fx.draft.join("a.txt"), b"draft\n").unwrap();
    fs::remove_file(fx.project.join("a.txt")).unwrap();
    std::os::unix::fs::symlink("keep.txt", fx.project.join("a.txt")).unwrap();

    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(!report.is_clean());
    assert!(report.applied_changes.is_empty());
    assert_eq!(report.conflict_files, vec!["a.txt".to_owned()]);
    assert_eq!(fs::read(fx.project.join("keep.txt")).unwrap(), b"keep\n");
    assert!(fs::symlink_metadata(fx.project.join("a.txt"))
        .unwrap()
        .file_type()
        .is_symlink());
}

#[test]
fn unreadable_last_file_aborts_with_zero_writes_sidecars_or_deletions() {
    let fx = fixture(&[("a.txt", b"a\n"), ("b.txt", b"b\n"), ("z.txt", b"z\n")]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    fs::write(fx.draft.join("b.txt"), b"b2\n").unwrap();
    fs::write(fx.draft.join("z.txt"), b"z2\n").unwrap();
    let faults = FaultFs {
        // `z.txt` sorts last, so every earlier path is already planned when it fails.
        fail_open: vec![("real/z.txt", 1)],
        ..FaultFs::default()
    };
    let err = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
    assert_eq!(fs::read(fx.project.join("b.txt")).unwrap(), b"b\n");
    assert_eq!(fs::read(fx.project.join("z.txt")).unwrap(), b"z\n");
    assert_eq!(fs::read_dir(&fx.project).unwrap().count(), 3);
}

#[test]
fn late_read_failure_during_execution_leaves_only_that_file_untouched() {
    let fx = fixture(&[("a.txt", b"a\n".as_slice()), ("b.txt", b"b\n".as_slice())]);
    fs::write(fx.draft.join("a.txt"), b"a2\n").unwrap();
    fs::write(fx.draft.join("b.txt"), b"b2\n").unwrap();
    let faults = FaultFs {
        // Planning (open 1) reads fine; the execution recheck (open 2) fails after one byte.
        fail_read_after: vec![("real/a.txt", 2, 1)],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(report.applied_files, vec!["b.txt".to_owned()]);
    assert_eq!(report.applied_changes.len(), 1);
    assert_eq!(report.failed_files.len(), 1);
    assert_eq!(report.failed_files[0].path, "a.txt");
    assert!(!report.is_clean());
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
    assert_eq!(fs::read(fx.project.join("b.txt")).unwrap(), b"b2\n");
}

#[test]
fn draft_file_recreated_before_deletion_keeps_the_project_file() {
    let fx = fixture(&[("a.txt", b"a\n".as_slice())]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    let faults = FaultFs {
        // The file comes back between planning and the deletion's recheck.
        create_before_open: vec![("real/a.txt", 2, fx.draft.join("a.txt"), b"back\n".to_vec())],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert!(report.applied_files.is_empty());
    assert!(report.applied_changes.is_empty());
    assert_eq!(report.failed_files.len(), 1);
    assert_eq!(report.failed_files[0].path, "a.txt");
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
}

#[test]
fn same_length_draft_edit_after_planning_is_never_written() {
    let fx = fixture(&[("a.txt", b"v1\n".as_slice())]);
    fs::write(fx.draft.join("a.txt"), b"v2\n").unwrap();
    let faults = FaultFs {
        // Planning reads v2 (open 1); the write's source check (open 2) sees v3.
        replace_before_open: vec![("draft/a.txt", 2, b"v3\n".to_vec())],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert!(report.applied_files.is_empty());
    assert_eq!(report.failed_files.len(), 1);
    assert_eq!(report.failed_files[0].path, "a.txt");
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"v1\n");
    // The draft still holds the new bytes, so Apply again writes exactly those.
    let retry = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(retry.is_clean());
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"v3\n");
}

#[test]
fn changed_executable_bit_leaves_that_target_untouched() {
    let fx = fixture(&[("a.txt", b"a\n".as_slice()), ("b.sh", b"b\n".as_slice())]);
    fs::write(fx.draft.join("a.txt"), b"a2\n").unwrap();
    fs::write(fx.draft.join("b.sh"), b"b2\n").unwrap();
    let faults = FaultFs {
        // Writing a.txt (planned first) makes b.sh executable before b.sh is decided.
        chmod_after_write: vec![("real/a.txt", fx.project.join("b.sh"), 0o755)],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(report.applied_files, vec!["a.txt".to_owned()]);
    assert_eq!(report.conflict_files, vec!["b.sh".to_owned()]);
    assert_eq!(fs::read(fx.project.join("b.sh")).unwrap(), b"b\n");
}

#[test]
fn ignored_project_directories_are_never_read_or_touched() {
    let fx = fixture(&[("a.txt", b"a\n".as_slice())]);
    put(&fx.project, "build/out.bin", &[0u8, 1]);
    fs::write(fx.draft.join("a.txt"), b"b\n").unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.applied_files, vec!["a.txt".to_owned()]);
    assert_eq!(
        fs::read(fx.project.join("build/out.bin")).unwrap(),
        [0u8, 1]
    );
}

#[test]
fn empty_project_file_is_removed_as_a_file_not_as_absent() {
    let fx = fixture(&[("empty.txt", b"".as_slice())]);
    fs::remove_file(fx.draft.join("empty.txt")).unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(report.applied_files, vec!["empty.txt".to_owned()]);
    assert_eq!(report.applied_changes.len(), 1);
    assert_eq!(
        report.applied_changes[0].pre,
        FileState::from_bytes(b"", false)
    );
    assert_eq!(report.applied_changes[0].post, FileState::Absent);
    assert!(!fx.project.join("empty.txt").exists());
}

#[test]
fn draft_link_replacing_a_tracked_file_is_never_a_project_deletion() {
    let fx = fixture(&[
        ("a.txt", b"a\n".as_slice()),
        ("keep.txt", b"k\n".as_slice()),
    ]);
    fs::remove_file(fx.draft.join("a.txt")).unwrap();
    std::os::unix::fs::symlink("keep.txt", fx.draft.join("a.txt")).unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(report.applied_files.is_empty());
    assert!(report.delete_conflicts.is_empty());
    assert_eq!(report.failed_files.len(), 1);
    assert_eq!(report.failed_files[0].path, "a.txt");
    assert!(!report.is_clean());
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
}

#[test]
fn ambiguous_draft_names_are_rejected_before_any_write() {
    use std::os::unix::ffi::OsStrExt;
    for name in [OsStr::from_bytes(b"bad\xff.txt"), OsStr::new("x\\y.txt")] {
        let fx = fixture(&[("a.txt", b"a\n".as_slice())]);
        fs::write(fx.draft.join("a.txt"), b"changed\n").unwrap();
        fs::write(fx.draft.join(name), b"odd\n").unwrap();
        let err = apply_draft_to_project(&fx.draft, &fx.project).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{name:?}");
        assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
    }
}

/// Size of each changed file in the memory test. Every file is at this size, so
/// only the number of files varies between runs.
const BODY_CAP: usize = 32 * 1024;

/// Peak file-body bytes held by one Apply over `count` changed project files
/// (writes, text merges and binary sidecars, in equal shares).
fn peak_for(count: usize) -> usize {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("real");
    let draft = root.path().join(".mesa-drafts").join("draft");
    fs::create_dir_all(&project).unwrap();
    let text = vec![b'a'; BODY_CAP];
    let binary = vec![0u8; BODY_CAP];
    for n in 0..count {
        match n % 3 {
            0 => put(&project, &format!("w{n:04}.txt"), &text),
            1 => put(&project, &format!("m{n:04}.txt"), &text),
            _ => put(&project, &format!("s{n:04}.bin"), &binary),
        }
    }
    assert!(!prepare_draft(&project, &draft).unwrap());
    for n in 0..count {
        match n % 3 {
            0 => fs::write(draft.join(format!("w{n:04}.txt")), vec![b'b'; BODY_CAP]).unwrap(),
            1 => {
                fs::write(draft.join(format!("m{n:04}.txt")), vec![b'b'; BODY_CAP]).unwrap();
                fs::write(project.join(format!("m{n:04}.txt")), vec![b'c'; BODY_CAP]).unwrap();
            }
            _ => {
                let mut draft_bin = vec![0u8; BODY_CAP];
                draft_bin[BODY_CAP - 1] = 1;
                fs::write(draft.join(format!("s{n:04}.bin")), draft_bin).unwrap();
                let mut real_bin = vec![0u8; BODY_CAP];
                real_bin[BODY_CAP - 1] = 2;
                fs::write(project.join(format!("s{n:04}.bin")), real_bin).unwrap();
            }
        }
    }
    held_peak_reset();
    let report = apply_draft_to_project(&draft, &project).unwrap();
    assert!(report.failed_files.is_empty(), "{:?}", report.failed_files);
    assert_eq!(
        report.applied_files.len() + report.conflict_files.len(),
        count
    );
    held_peak()
}

#[test]
fn peak_file_body_bytes_do_not_grow_with_the_number_of_changed_files() {
    // Two bodies at most (a merge's project and draft), plus one hashing chunk.
    let bound = 2 * BODY_CAP + STATS_CHUNK_BYTES;
    let small = peak_for(4);
    let large = peak_for(240);
    assert!(
        small > 0 && small <= bound,
        "small peak {small} exceeds {bound}"
    );
    assert!(
        large > 0 && large <= bound,
        "large peak {large} exceeds {bound}"
    );
}

/// Sorted names in `dir`, so a test can prove that no staged file was left behind.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn project_edit_after_recheck_is_kept_and_reported_for_a_write() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::write(fx.draft.join("a.txt"), b"draft\n").unwrap();
    let faults = FaultFs {
        // Open 2 of the draft is its execution read, after the project recheck.
        create_before_open: vec![(
            "draft/a.txt",
            2,
            fx.project.join("a.txt"),
            b"mine\n".to_vec(),
        )],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"mine\n");
    assert_eq!(report.conflict_files, vec!["a.txt".to_owned()]);
    assert!(report.applied_files.is_empty());
    assert!(report.applied_changes.is_empty());
    assert!(!report.is_clean());
    assert_eq!(entries(&fx.project), vec!["a.txt".to_owned()]);
}

#[test]
fn target_that_appears_after_planning_is_kept_for_a_new_file() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    put(&fx.draft, "new.txt", b"draft\n");
    let target = fx.project.join("new.txt");
    let faults = FaultFs {
        create_before_open: vec![("draft/new.txt", 2, target, b"mine\n".to_vec())],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(fs::read(fx.project.join("new.txt")).unwrap(), b"mine\n");
    assert_eq!(report.conflict_files, vec!["new.txt".to_owned()]);
    assert!(report.applied_files.is_empty());
    assert!(report.applied_changes.is_empty());
    assert!(!report.is_clean());
    assert_eq!(
        entries(&fx.project),
        vec!["a.txt".to_owned(), "new.txt".to_owned()]
    );
}

#[test]
fn project_edit_during_a_pending_text_merge_is_kept() {
    let fx = fixture(&[("a.txt", b"base\n")]);
    fs::write(fx.project.join("a.txt"), b"real\n").unwrap();
    fs::write(fx.draft.join("a.txt"), b"draft\n").unwrap();
    let faults = FaultFs {
        create_before_open: vec![(
            "draft/a.txt",
            2,
            fx.project.join("a.txt"),
            b"late\n".to_vec(),
        )],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    // The merge must not be written over the independent edit.
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"late\n");
    assert_eq!(report.conflict_files, vec!["a.txt".to_owned()]);
    assert!(report.applied_changes.is_empty());
    assert_eq!(entries(&fx.project), vec!["a.txt".to_owned()]);
}

#[test]
fn short_write_then_error_keeps_the_original_and_leaves_no_staged_file() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::write(fx.draft.join("a.txt"), b"a much longer draft\n").unwrap();
    let faults = FaultFs {
        short_stage: vec![("real/a.txt", 5)],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert!(report.applied_changes.is_empty());
    assert_eq!(report.failed_files.len(), 1);
    assert_eq!(report.failed_files[0].path, "a.txt");
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
    assert_eq!(entries(&fx.project), vec!["a.txt".to_owned()]);
}

#[test]
fn failed_publication_keeps_the_original_and_a_retry_applies() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::write(fx.draft.join("a.txt"), b"b\n").unwrap();
    let faults = FaultFs {
        fail_publish: vec!["real/a.txt"],
        ..FaultFs::default()
    };
    let first = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert!(first.applied_files.is_empty());
    assert_eq!(first.failed_files.len(), 1);
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
    assert_eq!(entries(&fx.project), vec!["a.txt".to_owned()]);

    let retry = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(retry.is_clean());
    assert_eq!(retry.applied_files, vec!["a.txt".to_owned()]);
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"b\n");
    assert_eq!(entries(&fx.project), vec!["a.txt".to_owned()]);
}

#[test]
fn project_edit_after_staging_is_caught_before_replacement() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::write(fx.draft.join("a.txt"), b"draft\n").unwrap();
    let faults = FaultFs {
        edit_after_stage: vec![("real/a.txt", fx.project.join("a.txt"), b"late\n".to_vec())],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"late\n");
    assert_eq!(report.conflict_files, vec!["a.txt".to_owned()]);
    assert!(report.applied_changes.is_empty());
    assert_eq!(entries(&fx.project), vec!["a.txt".to_owned()]);
}

#[test]
fn new_file_created_before_publication_is_never_replaced() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    put(&fx.draft, "new.txt", b"draft\n");
    let faults = FaultFs {
        create_before_publish: vec![("real/new.txt", b"mine\n".to_vec())],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(fs::read(fx.project.join("new.txt")).unwrap(), b"mine\n");
    assert_eq!(report.conflict_files, vec!["new.txt".to_owned()]);
    assert!(report.applied_changes.is_empty());
    assert_eq!(
        entries(&fx.project),
        vec!["a.txt".to_owned(), "new.txt".to_owned()]
    );
}

#[test]
fn replacement_keeps_the_exact_mode_of_an_executable() {
    let fx = fixture(&[("run.sh", b"run\n")]);
    let executable = fs::Permissions::from_mode(0o755);
    fs::set_permissions(fx.project.join("run.sh"), executable).unwrap();
    fs::write(fx.draft.join("run.sh"), b"run2\n").unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(report.is_clean());
    assert_eq!(fs::read(fx.project.join("run.sh")).unwrap(), b"run2\n");
    let meta = fs::metadata(fx.project.join("run.sh")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o7777, 0o755);
    assert_eq!(
        report.applied_changes[0].post,
        FileState::from_bytes(b"run2\n", true)
    );
    assert_eq!(entries(&fx.project), vec!["run.sh".to_owned()]);
}

#[test]
fn read_only_project_file_is_refused_and_untouched() {
    let fx = fixture(&[("a.txt", b"a\n")]);
    fs::write(fx.draft.join("a.txt"), b"b\n").unwrap();
    let read_only = fs::Permissions::from_mode(0o444);
    fs::set_permissions(fx.project.join("a.txt"), read_only).unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert!(report.applied_files.is_empty());
    assert_eq!(report.failed_files.len(), 1);
    assert_eq!(report.failed_files[0].path, "a.txt");
    assert_eq!(fs::read(fx.project.join("a.txt")).unwrap(), b"a\n");
    assert_eq!(entries(&fx.project), vec!["a.txt".to_owned()]);
}

#[test]
fn dangling_sidecar_link_is_skipped_and_never_followed() {
    let fx = fixture(&[("logo.bin", [0u8, 1])]);
    fs::write(fx.draft.join("logo.bin"), [9u8, 0, 255]).unwrap();
    fs::write(fx.project.join("logo.bin"), [7u8, 0, 1]).unwrap();
    std::os::unix::fs::symlink("ghost.bin", fx.project.join("logo.bin.ui-draft")).unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(report.conflict_files, vec!["logo.bin".to_owned()]);
    assert!(fs::symlink_metadata(fx.project.join("logo.bin.ui-draft"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(!fx.project.join("ghost.bin").exists());
    assert_eq!(
        fs::read(fx.project.join("logo.bin.ui-draft.1")).unwrap(),
        [9u8, 0, 255]
    );
}

#[test]
fn directory_at_sidecar_name_is_skipped() {
    let fx = fixture(&[("logo.bin", [0u8, 1])]);
    fs::write(fx.draft.join("logo.bin"), [9u8, 0, 255]).unwrap();
    fs::write(fx.project.join("logo.bin"), [7u8, 0, 1]).unwrap();
    fs::create_dir(fx.project.join("logo.bin.ui-draft")).unwrap();
    let report = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(report.conflict_files, vec!["logo.bin".to_owned()]);
    assert!(fx.project.join("logo.bin.ui-draft").is_dir());
    assert_eq!(
        fs::read(fx.project.join("logo.bin.ui-draft.1")).unwrap(),
        [9u8, 0, 255]
    );
}

#[test]
fn competing_sidecar_creator_is_never_overwritten() {
    let fx = fixture(&[("logo.bin", [0u8, 1])]);
    fs::write(fx.draft.join("logo.bin"), [9u8, 0, 255]).unwrap();
    fs::write(fx.project.join("logo.bin"), [7u8, 0, 1]).unwrap();
    let faults = FaultFs {
        create_before_publish: vec![("logo.bin.ui-draft", b"rival".to_vec())],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(report.conflict_files, vec!["logo.bin".to_owned()]);
    assert_eq!(
        fs::read(fx.project.join("logo.bin.ui-draft")).unwrap(),
        b"rival"
    );
    assert_eq!(
        fs::read(fx.project.join("logo.bin.ui-draft.1")).unwrap(),
        [9u8, 0, 255]
    );
}

#[test]
fn identical_competing_sidecar_is_reused() {
    let fx = fixture(&[("logo.bin", [0u8, 1])]);
    fs::write(fx.draft.join("logo.bin"), [9u8, 0, 255]).unwrap();
    fs::write(fx.project.join("logo.bin"), [7u8, 0, 1]).unwrap();
    let faults = FaultFs {
        create_before_publish: vec![("logo.bin.ui-draft", vec![9u8, 0, 255])],
        ..FaultFs::default()
    };
    let report = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(report.conflict_files, vec!["logo.bin".to_owned()]);
    assert!(!fx.project.join("logo.bin.ui-draft.1").exists());
    assert_eq!(
        entries(&fx.project),
        vec!["logo.bin".to_owned(), "logo.bin.ui-draft".to_owned()]
    );
}

#[test]
fn failed_sidecar_publication_is_reported_and_retry_recovers() {
    let fx = fixture(&[("logo.bin", [0u8, 1])]);
    fs::write(fx.draft.join("logo.bin"), [9u8, 0, 255]).unwrap();
    fs::write(fx.project.join("logo.bin"), [7u8, 0, 1]).unwrap();
    let faults = FaultFs {
        fail_publish: vec!["logo.bin.ui-draft"],
        ..FaultFs::default()
    };
    let first = apply_draft_with(&faults, &fx.draft, &fx.project).unwrap();
    assert_eq!(first.failed_files.len(), 1);
    assert_eq!(first.failed_files[0].path, "logo.bin");
    assert_eq!(fs::read(fx.project.join("logo.bin")).unwrap(), [7u8, 0, 1]);
    assert_eq!(entries(&fx.project), vec!["logo.bin".to_owned()]);

    let retry = apply_draft_to_project(&fx.draft, &fx.project).unwrap();
    assert_eq!(retry.conflict_files, vec!["logo.bin".to_owned()]);
    assert_eq!(
        fs::read(fx.project.join("logo.bin.ui-draft")).unwrap(),
        [9u8, 0, 255]
    );
}
