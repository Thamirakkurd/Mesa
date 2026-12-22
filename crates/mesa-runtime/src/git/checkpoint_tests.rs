use std::fs;
use std::path::PathBuf;

use tempfile::tempdir;

use super::{
    auto_commit_changes, capture_tree_snapshot, deterministic_commit_message, diff_stats,
    gitdir_from_dot_git_file, load_unified_diff, parse_numstat, parse_unified_diff,
    resolve_admin_dir, resolve_git_dir, revert_to_checkpoint, GitContext,
};
use crate::shell::ShellLauncher;

fn direct_context(workspace: &std::path::Path) -> GitContext {
    GitContext::new(
        ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        },
        workspace.to_path_buf(),
    )
}

#[test]
fn admin_dir_resolution_maps_guest_roots_and_fails_closed() {
    let host = tempdir().unwrap();
    let ws = host.path();
    let admin = ws.join("main/.git/worktrees/wt");
    fs::create_dir_all(&admin).unwrap();
    let repo = ws.join("wt");
    fs::create_dir_all(&repo).unwrap();

    // Guest root (/workspace) and host root differ: translate through the bind.
    assert_eq!(
        resolve_admin_dir(ws, &repo, "/workspace/main/.git/worktrees/wt\n", true).unwrap(),
        admin
    );
    // Host git: an absolute path is already a host path.
    assert_eq!(
        resolve_admin_dir(ws, &repo, admin.to_str().unwrap(), false).unwrap(),
        admin
    );
    // Relative paths hang off the checkout.
    fs::create_dir_all(repo.join(".git")).unwrap();
    assert_eq!(
        resolve_admin_dir(ws, &repo, ".git", true).unwrap(),
        repo.join(".git")
    );
    // A guest path is never treated as a host path, and escapes fail closed.
    assert!(resolve_admin_dir(ws, &repo, admin.to_str().unwrap(), true).is_err());
    assert!(resolve_admin_dir(ws, &repo, "/workspace/../etc", true).is_err());
    assert!(resolve_admin_dir(ws, &repo, "/workspace/missing/.git", true).is_err());
    assert!(resolve_admin_dir(ws, &repo, "", true).is_err());
    let file = ws.join("plain-file");
    fs::write(&file, "x").unwrap();
    assert!(resolve_admin_dir(ws, &repo, file.to_str().unwrap(), false).is_err());
}

#[test]
fn numstat_parser_handles_z_renames_and_binary_stats() {
    let raw = concat!(
        "3\t1\tsrc/main.rs\0",
        "5\t2\t\0old/name.rs\0new/name.rs\0",
        "-\t-\tlogo.png\0",
        "-\t-\t\0old.bin\0new.bin\0",
        "1\t0\tlast.txt\0",
    );
    let stats = parse_numstat(raw);
    assert_eq!(stats.files_changed, 5);
    assert_eq!(stats.insertions, 3 + 5 + 1);
    assert_eq!(stats.deletions, 1 + 2);
    assert_eq!(
        stats.file_paths,
        [
            "src/main.rs",
            "new/name.rs",
            "logo.png",
            "new.bin",
            "last.txt"
        ]
    );
}

#[test]
fn git_dir_resolution_translates_guest_paths_and_dot_git_files() {
    let dir = tempdir().expect("tempdir");
    let ws = dir.path();
    let gitdir = ws.join("main/.git/worktrees/sec-1");
    fs::create_dir_all(&gitdir).expect("gitdir");
    let repo = ws.join(".mesa-worktrees/run/sec-1");
    fs::create_dir_all(&repo).expect("repo");
    let guest = "/workspace/main/.git/worktrees/sec-1";
    assert_eq!(resolve_git_dir(ws, &repo, guest), Some(gitdir.clone()));
    assert_eq!(resolve_git_dir(ws, &repo, "/workspace/missing"), None);
    // `.git` is a FILE in a linked worktree.
    fs::write(repo.join(".git"), format!("gitdir: {guest}\n")).expect("dot git");
    assert_eq!(gitdir_from_dot_git_file(ws, &repo), Some(gitdir));
}

#[test]
fn numstat_parser_sums_files() {
    let raw = concat!(
        "3\t1\tsrc/main.rs\0",
        "0\t0\tassets/logo.png\0",
        "-\t-\tbinary.bin\0"
    );
    let stats = parse_numstat(raw);
    assert_eq!(stats.files_changed, 3);
    assert_eq!(stats.insertions, 3);
    assert_eq!(stats.deletions, 1);
    assert_eq!(
        stats.file_paths,
        vec!["src/main.rs", "assets/logo.png", "binary.bin"]
    );
}

#[test]
fn numstat_parser_keeps_spaced_and_non_ascii_paths_intact() {
    // `git diff --numstat -z` emits NUL-terminated records with the
    // raw path bytes: spaces and multi-byte UTF-8 reach us verbatim,
    // where the old line format C-quoted them (`"caf\303\251.txt"`)
    // and `.trim()` cropped the quotes away.
    let raw = concat!(
        "2\t0\tmy folder/café note.txt\0",
        "1\t1\t leading space.txt\0"
    );
    let stats = parse_numstat(raw);
    assert_eq!(stats.files_changed, 2);
    assert_eq!(stats.insertions, 3);
    assert_eq!(
        stats.file_paths,
        vec!["my folder/café note.txt", " leading space.txt"]
    );
}

#[test]
fn unified_diff_parser_tracks_files_and_hunks() {
    let raw = concat!(
        "diff --git a/old.txt b/old.txt\n",
        "--- a/old.txt\n",
        "+++ b/old.txt\n",
        "@@ -1 +1 @@\n",
        "-original\n",
        "+updated\n",
        "diff --git a/new.txt b/new.txt\n",
        "new file mode 100644\n",
        "--- /dev/null\n",
        "+++ b/new.txt\n",
        "@@ -0,0 +1 @@\n",
        "+fresh\n",
    );
    let files = parse_unified_diff(raw);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "old.txt");
    assert_eq!(files[0].status, "modified");
    assert_eq!(files[0].insertions, 1);
    assert_eq!(files[0].deletions, 1);
    assert_eq!(files[0].hunks.len(), 1);
    assert!(files[0].hunks[0].starts_with("@@ -1 +1 @@"));
    assert!(files[0].hunks[0].contains("-original\n+updated"));
    assert_eq!(files[1].path, "new.txt");
    assert_eq!(files[1].status, "added");
    assert_eq!(files[1].insertions, 1);
    assert_eq!(files[1].deletions, 0);
    assert!(!files[1].truncated);
}

#[test]
fn commit_message_is_deterministic() {
    let files = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
    assert_eq!(
        deterministic_commit_message("  fix   the bug  ", &files, 42, 11),
        "mesa: fix the bug (3 files, +42/-11)"
    );
    let long = "z".repeat(100);
    let message = deterministic_commit_message(&long, &[], 0, 0);
    let expected = format!("mesa: {} (0 files", "z".repeat(72));
    assert!(message.starts_with(expected.as_str()));
}

#[test]
fn temp_repo_checkpoint_round_trip() {
    let dir = tempdir().expect("tempdir");
    let repo = dir.path();
    let ctx = direct_context(dir.path().parent().unwrap_or(dir.path()));
    if ctx.run(repo, None, &["--version"]).is_err() {
        return;
    }
    ctx.run(repo, None, &["init", "-q"]).expect("git init");
    fs::write(repo.join("hello.txt"), "original\n").expect("initial file");
    ctx.run(repo, None, &["add", "hello.txt"])
        .expect("add initial");
    ctx.run(repo, None, &["commit", "-m", "initial"])
        .expect("initial commit");

    let pre = capture_tree_snapshot(&ctx, repo, "pre").expect("pre snapshot");
    fs::write(repo.join("hello.txt"), "changed\n").expect("modify file");
    fs::write(repo.join("added.txt"), "new\n").expect("new file");
    let post = capture_tree_snapshot(&ctx, repo, "post").expect("post snapshot");

    let stats = diff_stats(&ctx, repo, &pre, &post).expect("diff stats");
    assert_eq!(stats.files_changed, 2);
    assert_eq!(stats.insertions, 2);
    assert_eq!(stats.deletions, 1);
    assert!(stats.file_paths.iter().any(|path| path == "hello.txt"));
    assert!(stats.file_paths.iter().any(|path| path == "added.txt"));

    let files = load_unified_diff(&ctx, repo, &pre, &post).expect("unified diff");
    assert_eq!(files.len(), 2);
    assert!(files
        .iter()
        .any(|file| file.path == "hello.txt" && !file.hunks.is_empty()));

    revert_to_checkpoint(&ctx, repo, &pre, &post).expect("revert");
    assert_eq!(
        fs::read_to_string(repo.join("hello.txt")).expect("read restored"),
        "original\n"
    );
    assert!(!repo.join("added.txt").exists());

    fs::write(repo.join("next.txt"), "later\n").expect("file for auto commit");
    let paths = vec!["next.txt".to_owned()];
    let sha = auto_commit_changes(&ctx, repo, "mesa: test", &paths).expect("auto commit");
    assert!(sha.expect("commit sha").trim().len() > 7);
}
