//! Mesa 10D.1: restoring a revision never costs the user their live files. Each
//! test works on disposable folders and uses the per-thread fault injection of the
//! parent module, so every failure is deterministic and no test sleeps.

use super::*;

use super::restore::{execute, plan_restore};

/// A project folder, its prepared draft (rev-0 baseline) and the temp root.
fn setup(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("demo");
    let draft = root.path().join(".mesa-drafts").join("demo");
    for (rel, body) in files {
        put(&project, rel, body);
    }
    assert!(!prepare_draft(&project, &draft).unwrap());
    (root, project, draft)
}

fn put(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap();
    rel.to_string_lossy().replace('\\', "/")
}

fn is_link(path: &Path) -> bool {
    let meta = fs::symlink_metadata(path).unwrap();
    meta.file_type().is_symlink()
}

fn mtime(path: &Path) -> SystemTime {
    let meta = fs::metadata(path).unwrap();
    meta.modified().unwrap()
}

/// Record `draft` as the next revision after `parent` and expect a revision.
fn record(draft: &Path, parent: u32, saved_max: u32) {
    let committed = record_next_revision(draft, parent, saved_max, "edit");
    assert!(committed.unwrap().is_some());
}

/// Every file under `dir`, recursively, keyed by slash-separated path. A draft's
/// own revision store is left out; snapshots are compared one by one.
fn files_under(dir: &Path) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    collect(dir, dir, &mut found);
    found
}

fn collect(root: &Path, dir: &Path, found: &mut BTreeMap<String, String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let rel = relative(root, &path);
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            if rel != REVS_DIR_NAME {
                collect(root, &path, found);
            }
        } else if meta.is_file() {
            found.insert(rel, text(&path));
        } else {
            found.insert(rel, "<link>".to_owned());
        }
    }
}

fn snapshot(draft: &Path, rev: u32) -> BTreeMap<String, String> {
    files_under(&draft.join(REVS_DIR_NAME).join(format!("rev-{rev}")))
}

/// Names of restore work directories left in the revision store.
fn work_dirs(draft: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(draft.join(REVS_DIR_NAME))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".restore-"))
        .collect();
    names.sort();
    names
}

/// A draft with revision 1 recorded: two edited files, one live-only file and
/// ignored build output, then one more unrecorded edit on top.
fn edited_draft() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let files = [("a.kt", "a0\n"), ("b.kt", "b0\n"), ("c.kt", "c0\n")];
    let (root, project, draft) = setup(&files);
    put(&draft, "a.kt", "a1\n");
    put(&draft, "b.kt", "b1\n");
    put(&draft, "live_only.kt", "mine\n");
    put(&draft, "build/out.bin", "ignored");
    record(&draft, 0, 0);
    put(&draft, "a.kt", "a2 unrecorded\n");
    (root, project, draft)
}

#[test]
fn a_failed_stage_copy_leaves_every_original_and_published_file_untouched() {
    let (_root, project, draft) = edited_draft();
    let live = files_under(&draft);
    let (rev0, rev1) = (snapshot(&draft, 0), snapshot(&draft, 1));
    let project_before = files_under(&project);

    // Two files must be restored. The first stages, the second fails.
    inject_failure(Stage::Copy, 1);
    let err = revert_draft_revision(&draft, 0).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("injected Copy failure"), "{message}");

    assert_eq!(files_under(&draft), live);
    assert_eq!(text(&draft.join("live_only.kt")), "mine\n");
    assert_eq!(text(&draft.join("build").join("out.bin")), "ignored");
    assert_eq!(snapshot(&draft, 0), rev0);
    assert_eq!(snapshot(&draft, 1), rev1);
    assert_eq!(files_under(&project), project_before);
    assert!(work_dirs(&draft).is_empty());

    // The retry restores the snapshot, removes only the live-only file and keeps
    // the ignored build output.
    revert_draft_revision(&draft, 0).unwrap();
    let restored = files_under(&draft);
    assert_eq!(restored["a.kt"], "a0\n");
    assert_eq!(restored["b.kt"], "b0\n");
    assert_eq!(restored["c.kt"], "c0\n");
    assert!(!restored.contains_key("live_only.kt"));
    assert_eq!(restored["build/out.bin"], "ignored");
    assert!(work_dirs(&draft).is_empty());
    assert_eq!(snapshot(&draft, 1), rev1);
}

#[test]
fn a_late_install_failure_is_rolled_back_and_the_retry_succeeds() {
    let (_root, _project, draft) = edited_draft();
    let live = files_under(&draft);
    let (rev0, rev1) = (snapshot(&draft, 0), snapshot(&draft, 1));

    // Every displaced file has moved and one snapshot file is installed when the
    // second install fails.
    inject_failure(Stage::Install, 1);
    let err = revert_draft_revision(&draft, 0).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("injected Install failure"), "{message}");

    assert_eq!(files_under(&draft), live);
    assert_eq!(snapshot(&draft, 0), rev0);
    assert_eq!(snapshot(&draft, 1), rev1);
    // A rolled-back restore cleans up after itself.
    assert!(work_dirs(&draft).is_empty());

    revert_draft_revision(&draft, 0).unwrap();
    assert_eq!(text(&draft.join("a.kt")), "a0\n");
    assert_eq!(text(&draft.join("b.kt")), "b0\n");
    assert!(!draft.join("live_only.kt").exists());
    assert!(work_dirs(&draft).is_empty());
}

#[test]
fn a_failed_rollback_keeps_the_originals_and_reports_where_they_are() {
    let (_root, _project, draft) = edited_draft();
    let (rev0, rev1) = (snapshot(&draft, 0), snapshot(&draft, 1));

    // The first install fails, and so does the first step of the rollback.
    inject_failure(Stage::Install, 0);
    inject_failure(Stage::Rollback, 0);
    let err = revert_draft_revision(&draft, 0).unwrap_err();
    let message = err.to_string();

    let work = work_dirs(&draft);
    assert_eq!(work.len(), 1, "{work:?}");
    let dir = draft.join(REVS_DIR_NAME).join(&work[0]);
    assert!(message.contains("rollback failed"), "{message}");
    assert!(message.contains(&dir.display().to_string()), "{message}");

    // Every displaced original is recoverable from the reported directory.
    let kept = files_under(&dir.join("old"));
    assert_eq!(kept["a.kt"], "a2 unrecorded\n");
    assert_eq!(kept["b.kt"], "b1\n");
    assert_eq!(kept["live_only.kt"], "mine\n");
    assert_eq!(snapshot(&draft, 0), rev0);
    assert_eq!(snapshot(&draft, 1), rev1);

    // The leftover is not a revision and does not change the next number. A retry
    // succeeds and never removes it.
    assert_eq!(latest_snapshot_rev(&draft).unwrap(), 1);
    assert_eq!(next_revision_number(&draft, 0).unwrap(), 2);
    revert_draft_revision(&draft, 0).unwrap();
    assert_eq!(text(&draft.join("a.kt")), "a0\n");
    assert_eq!(text(&draft.join("b.kt")), "b0\n");
    assert_eq!(files_under(&dir.join("old"))["live_only.kt"], "mine\n");
    assert_eq!(work_dirs(&draft), work);
}

#[test]
fn a_directory_where_a_file_belongs_blocks_the_restore_before_any_change() {
    let (_root, _project, draft) = setup(&[("lib.kt", "lib\n"), ("other.kt", "o0\n")]);
    fs::remove_file(draft.join("lib.kt")).unwrap();
    put(&draft, "lib.kt/inner.kt", "inner\n");
    put(&draft, "other.kt", "o1\n");
    let live = files_under(&draft);

    let err = revert_draft_revision(&draft, 0).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("lib.kt"), "{err}");
    assert_eq!(files_under(&draft), live);
    assert!(work_dirs(&draft).is_empty());
}

#[cfg(unix)]
#[test]
fn a_linked_directory_in_the_way_is_never_followed() {
    use std::os::unix::fs::symlink;

    let (root, _project, draft) = setup(&[("src/Main.kt", "m0\n"), ("other.kt", "o0\n")]);
    let outside = root.path().join("outside");
    put(&outside, "Main.kt", "outside\n");
    fs::remove_dir_all(draft.join("src")).unwrap();
    symlink(&outside, draft.join("src")).unwrap();
    put(&draft, "other.kt", "o1\n");

    let err = revert_draft_revision(&draft, 0).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("symbolic link"), "{err}");
    assert_eq!(text(&outside.join("Main.kt")), "outside\n");
    assert!(is_link(&draft.join("src")));
    assert_eq!(text(&draft.join("other.kt")), "o1\n");
    assert!(work_dirs(&draft).is_empty());
}

#[cfg(unix)]
#[test]
fn a_linked_file_in_the_way_is_never_followed() {
    use std::os::unix::fs::symlink;

    let (root, _project, draft) = setup(&[("Main.kt", "m0\n"), ("other.kt", "o0\n")]);
    let secret = root.path().join("secret.txt");
    fs::write(&secret, "secret\n").unwrap();
    fs::remove_file(draft.join("Main.kt")).unwrap();
    symlink(&secret, draft.join("Main.kt")).unwrap();
    put(&draft, "other.kt", "o1\n");

    assert!(revert_draft_revision(&draft, 0).is_err());
    assert_eq!(text(&secret), "secret\n");
    assert!(is_link(&draft.join("Main.kt")));
    assert_eq!(text(&draft.join("other.kt")), "o1\n");
    assert!(work_dirs(&draft).is_empty());
}

#[cfg(unix)]
#[test]
fn a_snapshot_file_swapped_for_a_link_is_never_copied() {
    use std::os::unix::fs::symlink;

    let (root, _project, draft) = setup(&[("a.kt", "a0\n")]);
    put(&draft, "a.kt", "a1\n");
    let planned = plan_restore(&draft, 0).unwrap();

    // After the plan, a file in history is replaced by a link to something else.
    let secret = root.path().join("secret.txt");
    fs::write(&secret, "secret\n").unwrap();
    let in_history = draft.join(REVS_DIR_NAME).join("rev-0").join("a.kt");
    fs::remove_file(&in_history).unwrap();
    symlink(&secret, &in_history).unwrap();

    assert!(execute(&draft, &planned).is_err());
    assert_eq!(text(&draft.join("a.kt")), "a1\n");
    assert_eq!(text(&secret), "secret\n");
    assert!(work_dirs(&draft).is_empty());
}

#[test]
fn a_file_replaced_by_a_directory_in_the_snapshot_is_restored() {
    let (_root, _project, draft) = setup(&[("x/y.kt", "y0\n"), ("keep.kt", "k\n")]);
    fs::remove_dir_all(draft.join("x")).unwrap();
    put(&draft, "x", "now a file\n");

    revert_draft_revision(&draft, 0).unwrap();

    assert_eq!(text(&draft.join("x").join("y.kt")), "y0\n");
    assert_eq!(text(&draft.join("keep.kt")), "k\n");
    assert!(work_dirs(&draft).is_empty());
}

#[test]
fn a_failed_directory_swap_puts_the_users_file_back() {
    let (_root, _project, draft) = setup(&[("x/y.kt", "y0\n")]);
    fs::remove_dir_all(draft.join("x")).unwrap();
    put(&draft, "x", "now a file\n");

    inject_failure(Stage::Install, 0);
    assert!(revert_draft_revision(&draft, 0).is_err());

    // The directory the restore made is gone and the user's file is back.
    assert_eq!(text(&draft.join("x")), "now a file\n");
    assert!(work_dirs(&draft).is_empty());
}

#[test]
fn a_file_that_changes_after_planning_is_put_back_not_overwritten() {
    let (_root, _project, draft) = setup(&[("a.kt", "a0\n")]);
    put(&draft, "a.kt", "a1\n");
    let planned = plan_restore(&draft, 0).unwrap();

    // The user keeps typing between the plan and the restore.
    put(&draft, "a.kt", "a2, written later and longer\n");

    let err = execute(&draft, &planned).unwrap_err();
    assert!(err.to_string().contains("changed"), "{err}");
    assert_eq!(text(&draft.join("a.kt")), "a2, written later and longer\n");
    assert!(work_dirs(&draft).is_empty());
}

#[test]
fn a_restore_keeps_ignored_content_and_leaves_matching_files_alone() {
    let (_root, _project, draft) = setup(&[("a.kt", "a0\n"), ("same.kt", "same\n")]);
    put(&draft, "build/out.bin", "ignored");
    put(&draft, "node_modules/pkg/index.js", "dep");
    put(&draft, ".mesa-harness.json", "{}");
    put(&draft, ".mesa-draft-status.json", "{}");
    put(&draft, "a.kt", "a1\n");
    record(&draft, 0, 0);
    let same_before = mtime(&draft.join("same.kt"));

    revert_draft_revision(&draft, 0).unwrap();

    assert_eq!(text(&draft.join("a.kt")), "a0\n");
    assert_eq!(text(&draft.join("build").join("out.bin")), "ignored");
    assert_eq!(text(&draft.join("node_modules/pkg/index.js")), "dep");
    assert_eq!(text(&draft.join(".mesa-harness.json")), "{}");
    assert_eq!(text(&draft.join(".mesa-draft-status.json")), "{}");
    assert_eq!(mtime(&draft.join("same.kt")), same_before);
    assert!(work_dirs(&draft).is_empty());

    // Restoring again changes nothing and leaves no work directory.
    revert_draft_revision(&draft, 0).unwrap();
    assert_eq!(text(&draft.join("a.kt")), "a0\n");
    assert!(work_dirs(&draft).is_empty());
}

#[test]
fn empty_snapshot_directories_are_recreated() {
    let (_root, _project, draft) = setup(&[("a.kt", "a0\n")]);
    // Replace the baseline with one that also holds an empty directory.
    fs::create_dir_all(draft.join("res").join("empty")).unwrap();
    fs::remove_dir_all(draft.join(REVS_DIR_NAME).join("rev-0")).unwrap();
    init_draft_git(&draft).unwrap();
    fs::remove_dir_all(draft.join("res")).unwrap();

    revert_draft_revision(&draft, 0).unwrap();

    assert!(draft.join("res").join("empty").is_dir());
    assert!(work_dirs(&draft).is_empty());
}
