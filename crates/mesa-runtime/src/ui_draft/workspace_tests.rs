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
    let (files, ins, _del) = commit_draft_revision(&draft, 1, "edit").unwrap().unwrap();
    assert_eq!(files, 1);
    assert!(ins >= 1);
    // Mesa's own snapshot/status writes are never a user change.
    assert!(commit_draft_revision(&draft, 2, "noop").unwrap().is_none());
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
    commit_draft_revision(&draft, 1, "edit").unwrap().unwrap();
    // Resume: nothing is wiped, even if the project moved on.
    fs::write(project.join("Main.kt"), "changed upstream\n").unwrap();
    assert!(prepare_draft(&project, &draft).unwrap());
    assert_eq!(
        fs::read_to_string(draft.join("Main.kt")).unwrap(),
        "v1\nedited\n"
    );
    assert_eq!(latest_snapshot_rev(&draft), 1);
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

// ---- Apply data-protection regressions (deterministic fault injection) ----

/// Real filesystem plus path-suffix matched failures and a "concurrent
/// edit" hook, so tests never depend on OS permissions or timing.
#[derive(Default)]
struct FaultFs {
    fail_read: Vec<&'static str>,
    fail_remove: Vec<&'static str>,
    /// `(path suffix, reads allowed first, replacement bytes)`: once that
    /// many reads happened the file is replaced, as if edited concurrently.
    swap_after: std::sync::Mutex<Vec<(&'static str, usize, Vec<u8>)>>,
}

fn hit(list: &[&str], path: &Path) -> bool {
    list.iter().any(|suffix| path.ends_with(suffix))
}

fn injected() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "injected")
}

impl ApplyFs for FaultFs {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if hit(&self.fail_read, path) {
            return Err(injected());
        }
        {
            let mut swaps = self.swap_after.lock().unwrap();
            if let Some(i) = swaps.iter().position(|(s, _, _)| path.ends_with(s)) {
                if swaps[i].1 == 0 {
                    let (_, _, bytes) = swaps.remove(i);
                    fs::write(path, bytes)?;
                } else {
                    swaps[i].1 -= 1;
                }
            }
        }
        fs::read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        fs::write(path, bytes)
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
        fail_read: vec!["real/a.txt"],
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
            fail_read: vec![suffix],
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
    let faults = FaultFs::default();
    // Planning reads once; the re-check read sees the concurrent edit.
    faults
        .swap_after
        .lock()
        .unwrap()
        .push(("real/a.txt", 1, b"late\n".to_vec()));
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
    fs::write(draft.join("b.txt"), b"b1-changed\n").unwrap();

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
    assert_eq!(fs::read(project.join("b.txt")).unwrap(), b"b1-changed\n");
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
