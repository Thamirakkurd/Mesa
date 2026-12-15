use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::tempdir;

use crate::git::checkpoint::{resolve_admin_dir, GitContext};
use crate::shell::ShellLauncher;
use crate::ui_draft::workspace::{apply_draft_to_project, prepare_draft, AppliedChange, FileState};

use super::{
    active_operation_marker, commit_applied_changes, commit_applied_changes_with_hook,
    commit_applied_changes_with_publish_seams, commit_applied_changes_with_seams,
    validate_change_set, ApplyCommitOutcome, CommitSeams, PublishSeams,
};

fn direct_ctx(workspace: &Path) -> GitContext {
    GitContext::new(
        ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        },
        workspace.to_path_buf(),
    )
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_git_ok(repo: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn init_repo_with_identity(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    run_git_ok(repo, &["init", "-q", "-b", "main"]);
    run_git_ok(repo, &["config", "user.name", "Local Author"]);
    run_git_ok(repo, &["config", "user.email", "local@example.test"]);
}

fn commit_all(repo: &Path, message: &str) -> String {
    run_git_ok(repo, &["add", "-A"]);
    run_git_ok(repo, &["commit", "-q", "-m", message]);
    head_sha(repo)
}

fn head_sha(repo: &Path) -> String {
    String::from_utf8(run_git_ok(repo, &["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_owned()
}

fn nul_lines(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

fn staged_paths(repo: &Path) -> Vec<String> {
    nul_lines(&run_git_ok(
        repo,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--cached",
            "--name-only",
            "-z",
        ],
    ))
}

fn worktree_paths(repo: &Path) -> Vec<String> {
    nul_lines(&run_git_ok(
        repo,
        &["-c", "core.quotePath=false", "diff", "--name-only", "-z"],
    ))
}

fn untracked_paths(repo: &Path) -> Vec<String> {
    nul_lines(&run_git_ok(
        repo,
        &[
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    ))
}

fn committed_paths(repo: &Path, old_head: &str, new_head: &str) -> Vec<String> {
    nul_lines(&run_git_ok(
        repo,
        &[
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            old_head,
            new_head,
        ],
    ))
}

#[test]
fn apply_commits_only_added_modified_deleted_and_preserves_unrelated_work() {
    if !git_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let repo = ws.join("proj");
    let draft = ws.join(".mesa-drafts").join("proj");
    init_repo_with_identity(&repo);

    fs::write(repo.join("modify.txt"), "before\n").unwrap();
    fs::write(repo.join("delete.txt"), "remove me\n").unwrap();
    fs::write(repo.join("staged.txt"), "s0\n").unwrap();
    fs::write(repo.join("unstaged.txt"), "u0\n").unwrap();
    fs::write(repo.join("partial.txt"), "line1\nline2\n").unwrap();
    let base_head = commit_all(&repo, "initial");

    assert!(!prepare_draft(&repo, &draft).unwrap());

    // Unrelated user work in the repository.
    fs::write(repo.join("staged.txt"), "s1-staged\n").unwrap();
    run_git_ok(&repo, &["add", "--", "staged.txt"]);
    fs::write(repo.join("unstaged.txt"), "u1-worktree\n").unwrap();
    fs::write(repo.join("untracked.txt"), "untracked-body\n").unwrap();
    // Partially staged file: stage hunk 1, then change further on disk.
    fs::write(repo.join("partial.txt"), "line1-staged\nline2\n").unwrap();
    run_git_ok(&repo, &["add", "--", "partial.txt"]);
    fs::write(repo.join("partial.txt"), "line1-staged\nline2-worktree\n").unwrap();

    // Draft changes: add, modify, delete.
    fs::write(draft.join("added.txt"), "new file\n").unwrap();
    fs::write(draft.join("modify.txt"), "after\n").unwrap();
    fs::remove_file(draft.join("delete.txt")).unwrap();

    let report = apply_draft_to_project(&draft, &repo).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.applied_changes.len(), 3);

    let ctx = direct_ctx(ws);
    let outcome = commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: update trio",
        &report.applied_changes,
    );
    let ApplyCommitOutcome::Committed {
        commit_id,
        files_committed,
        ..
    } = outcome
    else {
        panic!("expected Committed, got {outcome:?}");
    };
    assert_eq!(files_committed, 3);
    assert_eq!(commit_id, head_sha(&repo));
    assert_ne!(commit_id, base_head);

    // Repo-local identity was preserved.
    let ident = String::from_utf8(run_git_ok(
        &repo,
        &["log", "-1", "--format=%an<%ae>|%cn<%ce>"],
    ))
    .unwrap();
    assert_eq!(
        ident.trim(),
        "Local Author<local@example.test>|Local Author<local@example.test>"
    );

    // Exact committed files and contents.
    let mut committed = committed_paths(&repo, &base_head, &commit_id);
    committed.sort();
    assert_eq!(committed, vec!["added.txt", "delete.txt", "modify.txt"]);
    assert_eq!(
        run_git_ok(&repo, &["show", &format!("{commit_id}:added.txt")]),
        b"new file\n"
    );
    assert_eq!(
        run_git_ok(&repo, &["show", &format!("{commit_id}:modify.txt")]),
        b"after\n"
    );
    assert!(!Command::new("git")
        .current_dir(&repo)
        .args(["cat-file", "-e", &format!("{commit_id}:delete.txt")])
        .status()
        .unwrap()
        .success());

    // Remaining staged, unstaged, and untracked work is completely intact.
    let mut staged = staged_paths(&repo);
    staged.sort();
    assert_eq!(staged, vec!["partial.txt", "staged.txt"]);
    assert_eq!(run_git_ok(&repo, &["show", ":staged.txt"]), b"s1-staged\n");
    assert_eq!(
        run_git_ok(&repo, &["show", ":partial.txt"]),
        b"line1-staged\nline2\n"
    );

    let mut unstaged = worktree_paths(&repo);
    unstaged.sort();
    assert_eq!(unstaged, vec!["partial.txt", "unstaged.txt"]);
    assert_eq!(
        fs::read(repo.join("unstaged.txt")).unwrap(),
        b"u1-worktree\n"
    );
    assert_eq!(
        fs::read(repo.join("partial.txt")).unwrap(),
        b"line1-staged\nline2-worktree\n"
    );
    assert_eq!(untracked_paths(&repo), vec!["untracked.txt"]);
    assert_eq!(
        fs::read(repo.join("untracked.txt")).unwrap(),
        b"untracked-body\n"
    );
}

#[test]
fn apply_commits_literal_special_names_without_touching_decoys() {
    if !git_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let repo = ws.join("proj");
    let draft = ws.join(".mesa-drafts").join("proj");
    init_repo_with_identity(&repo);

    let dir_space = "dir space/file name.txt";
    let glob_name = "*.txt";
    let dash_name = "-leading-dash.txt";
    let magic_icase = ":(icase)magic.txt";
    let magic_invert = ":!invert.txt";
    let quote_glob = "quote'\"[1]?.txt";

    fs::create_dir_all(repo.join("dir space")).unwrap();
    fs::write(repo.join(dir_space), "space0\n").unwrap();
    fs::write(repo.join(glob_name), "glob0\n").unwrap();
    fs::write(repo.join(dash_name), "dash0\n").unwrap();
    fs::write(repo.join(magic_icase), "magic0\n").unwrap();
    fs::write(repo.join("decoy.txt"), "decoy0\n").unwrap();
    fs::write(repo.join("magic.txt"), "real-magic0\n").unwrap();
    fs::write(repo.join("invert.txt"), "real-invert0\n").unwrap();
    let base_head = commit_all(&repo, "initial");

    assert!(!prepare_draft(&repo, &draft).unwrap());

    // Modify decoys in repo (staged + unstaged + untracked) — must stay untouched!
    fs::write(repo.join("decoy.txt"), "decoy-staged\n").unwrap();
    run_git_ok(&repo, &["--literal-pathspecs", "add", "--", "decoy.txt"]);
    fs::write(repo.join("magic.txt"), "magic-unstaged\n").unwrap();
    fs::write(repo.join("invert.txt"), "invert-unstaged\n").unwrap();
    fs::write(repo.join("untracked decoy.txt"), "keep-untracked\n").unwrap();

    // Edit literal names in draft (modify, delete, create).
    fs::write(draft.join(dir_space), "space1\n").unwrap();
    fs::write(draft.join(glob_name), "glob1\n").unwrap();
    fs::remove_file(draft.join(dash_name)).unwrap();
    fs::write(draft.join(magic_icase), "magic1\n").unwrap();
    fs::write(draft.join(magic_invert), "invert1\n").unwrap();
    fs::write(draft.join(quote_glob), "quote1\n").unwrap();

    let report = apply_draft_to_project(&draft, &repo).unwrap();
    assert!(report.is_clean());
    assert_eq!(report.applied_changes.len(), 6);

    let ctx = direct_ctx(ws);
    let outcome = commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: literal names",
        &report.applied_changes,
    );
    let ApplyCommitOutcome::Committed { commit_id, .. } = outcome else {
        panic!("expected Committed, got {outcome:?}");
    };

    let mut committed = committed_paths(&repo, &base_head, &commit_id);
    committed.sort();
    let mut expected = vec![
        dir_space.to_owned(),
        glob_name.to_owned(),
        dash_name.to_owned(),
        magic_icase.to_owned(),
        magic_invert.to_owned(),
        quote_glob.to_owned(),
    ];
    expected.sort();
    assert_eq!(committed, expected);

    // Every decoy remained completely untouched by the commit.
    assert_eq!(staged_paths(&repo), vec!["decoy.txt"]);
    let mut unstaged = worktree_paths(&repo);
    unstaged.sort();
    assert_eq!(unstaged, vec!["invert.txt", "magic.txt"]);
    assert_eq!(untracked_paths(&repo), vec!["untracked decoy.txt"]);
}

#[test]
fn apply_refuses_targeted_staged_hunks_staged_deletion_and_preapply_unstaged_edits() {
    if !git_available() {
        return;
    }
    let ctx_dir = tempdir().unwrap();
    let ctx = direct_ctx(ctx_dir.path());

    // Case A: targeted file has existing staged hunk in real index.
    {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("proj");
        let draft = dir.path().join(".mesa-drafts").join("proj");
        init_repo_with_identity(&repo);
        fs::write(repo.join("a.txt"), "v1\n").unwrap();
        let base_head = commit_all(&repo, "init");
        assert!(!prepare_draft(&repo, &draft).unwrap());

        fs::write(repo.join("a.txt"), "v1\nstaged-hunk\n").unwrap();
        run_git_ok(&repo, &["add", "--", "a.txt"]);
        fs::write(repo.join("a.txt"), "v1\n").unwrap(); // matches rev-0 so Apply writes cleanly

        fs::write(draft.join("a.txt"), "v2\n").unwrap();
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        let outcome = commit_applied_changes(&ctx, &repo, "UI draft: a", &report.applied_changes);
        assert!(matches!(
            outcome,
            ApplyCommitOutcome::StaleOrOverlapping { .. }
        ));
        assert_eq!(head_sha(&repo), base_head);
        assert_eq!(staged_paths(&repo), vec!["a.txt"]);
        assert_eq!(run_git_ok(&repo, &["show", ":a.txt"]), b"v1\nstaged-hunk\n");
        assert_eq!(fs::read(repo.join("a.txt")).unwrap(), b"v2\n");
    }

    // Case B: targeted file has staged deletion in real index.
    {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("proj");
        let draft = dir.path().join(".mesa-drafts").join("proj");
        init_repo_with_identity(&repo);
        fs::write(repo.join("gone.txt"), "v1\n").unwrap();
        let base_head = commit_all(&repo, "init");
        run_git_ok(&repo, &["rm", "-q", "--", "gone.txt"]);
        assert!(!prepare_draft(&repo, &draft).unwrap());

        fs::write(draft.join("gone.txt"), "recreated-by-draft\n").unwrap();
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        let outcome =
            commit_applied_changes(&ctx, &repo, "UI draft: gone", &report.applied_changes);
        assert!(matches!(
            outcome,
            ApplyCommitOutcome::StaleOrOverlapping { .. }
        ));
        assert_eq!(head_sha(&repo), base_head);
        assert_eq!(staged_paths(&repo), vec!["gone.txt"]);
        assert_eq!(
            fs::read(repo.join("gone.txt")).unwrap(),
            b"recreated-by-draft\n"
        );
    }

    // Case C: baseline contained pre-existing unstaged edits relative to the index.
    {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("proj");
        let draft = dir.path().join(".mesa-drafts").join("proj");
        init_repo_with_identity(&repo);
        fs::write(repo.join("b.txt"), "committed\n").unwrap();
        let base_head = commit_all(&repo, "init");

        fs::write(repo.join("b.txt"), "committed\npre-existing-unstaged\n").unwrap();
        assert!(!prepare_draft(&repo, &draft).unwrap());

        fs::write(draft.join("b.txt"), "draft-v2\n").unwrap();
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        let outcome = commit_applied_changes(&ctx, &repo, "UI draft: b", &report.applied_changes);
        assert!(matches!(
            outcome,
            ApplyCommitOutcome::StaleOrOverlapping { .. }
        ));
        assert_eq!(head_sha(&repo), base_head);
        assert!(staged_paths(&repo).is_empty());
        assert_eq!(fs::read(repo.join("b.txt")).unwrap(), b"draft-v2\n");
    }
}

#[test]
fn apply_refuses_late_write_recreated_deletion_and_post_snapshot_change() {
    if !git_available() {
        return;
    }
    let ctx_dir = tempdir().unwrap();
    let ctx = direct_ctx(ctx_dir.path());

    // Case A: late write after Apply, before commit starts.
    {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("proj");
        let draft = dir.path().join(".mesa-drafts").join("proj");
        init_repo_with_identity(&repo);
        fs::write(repo.join("a.txt"), "v1\n").unwrap();
        let base_head = commit_all(&repo, "init");
        assert!(!prepare_draft(&repo, &draft).unwrap());

        fs::write(draft.join("a.txt"), "v2\n").unwrap();
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        fs::write(repo.join("a.txt"), "late user edit\n").unwrap();
        let outcome =
            commit_applied_changes(&ctx, &repo, "UI draft: late", &report.applied_changes);
        assert!(matches!(
            outcome,
            ApplyCommitOutcome::StaleOrOverlapping { .. }
        ));
        assert_eq!(head_sha(&repo), base_head);
        assert_eq!(fs::read(repo.join("a.txt")).unwrap(), b"late user edit\n");
    }

    // Case B: recreated deletion after Apply, before commit starts.
    {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("proj");
        let draft = dir.path().join(".mesa-drafts").join("proj");
        init_repo_with_identity(&repo);
        fs::write(repo.join("del.txt"), "v1\n").unwrap();
        let base_head = commit_all(&repo, "init");
        assert!(!prepare_draft(&repo, &draft).unwrap());

        fs::remove_file(draft.join("del.txt")).unwrap();
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        fs::write(repo.join("del.txt"), "user recreated\n").unwrap();
        let outcome = commit_applied_changes(&ctx, &repo, "UI draft: del", &report.applied_changes);
        assert!(matches!(
            outcome,
            ApplyCommitOutcome::StaleOrOverlapping { .. }
        ));
        assert_eq!(head_sha(&repo), base_head);
        assert_eq!(fs::read(repo.join("del.txt")).unwrap(), b"user recreated\n");
    }

    // Case C: user edits right after verified snapshot, before `git commit` runs.
    {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("proj");
        let draft = dir.path().join(".mesa-drafts").join("proj");
        init_repo_with_identity(&repo);
        fs::write(repo.join("c.txt"), "v1\n").unwrap();
        let base_head = commit_all(&repo, "init");
        assert!(!prepare_draft(&repo, &draft).unwrap());

        fs::write(draft.join("c.txt"), "v2\n").unwrap();
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        let repo_clone = repo.clone();
        let outcome = commit_applied_changes_with_hook(
            &ctx,
            &repo,
            "UI draft: post-snap",
            &report.applied_changes,
            move || {
                fs::write(repo_clone.join("c.txt"), "post-snapshot bytes\n").unwrap();
            },
        );
        assert!(matches!(
            outcome,
            ApplyCommitOutcome::StaleOrOverlapping { .. }
        ));
        assert_eq!(head_sha(&repo), base_head);
        assert_eq!(
            fs::read(repo.join("c.txt")).unwrap(),
            b"post-snapshot bytes\n"
        );
    }

    // Case D: worktree mutation while `git commit` is running (via pre-commit hook)
    // must NEVER be reread into the commit; verified blob is committed and user bytes survive.
    {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("proj");
        let draft = dir.path().join(".mesa-drafts").join("proj");
        init_repo_with_identity(&repo);
        fs::write(repo.join("d.txt"), "v1\n").unwrap();
        let base_head = commit_all(&repo, "init");
        assert!(!prepare_draft(&repo, &draft).unwrap());

        let hook_path = repo.join(".git/hooks/pre-commit");
        fs::write(
            &hook_path,
            "#!/bin/sh\nprintf 'hook-worktree-bytes\\n' > d.txt\nexit 0\n",
        )
        .unwrap();
        fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();

        fs::write(draft.join("d.txt"), "verified-apply-bytes\n").unwrap();
        let report = apply_draft_to_project(&draft, &repo).unwrap();
        assert!(report.is_clean());

        let outcome =
            commit_applied_changes(&ctx, &repo, "UI draft: hook edit", &report.applied_changes);
        let ApplyCommitOutcome::Committed { commit_id, .. } = outcome else {
            panic!("expected Committed, got {outcome:?}");
        };
        assert_ne!(commit_id, base_head);
        assert_eq!(
            run_git_ok(&repo, &["show", &format!("{commit_id}:d.txt")]),
            b"verified-apply-bytes\n"
        );
        assert_eq!(
            fs::read(repo.join("d.txt")).unwrap(),
            b"hook-worktree-bytes\n"
        );
        assert!(staged_paths(&repo).is_empty());
        assert_eq!(worktree_paths(&repo), vec!["d.txt"]);
    }
}

#[test]
fn apply_supports_linked_worktree_and_refuses_enclosing_or_missing_git() {
    if !git_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let ws = dir.path();

    // Linked worktree whose `.git` is a file (`gitdir: ...`).
    let main_repo = ws.join("main");
    let wt_repo = ws.join("wt");
    let draft = ws.join(".mesa-drafts").join("wt");
    init_repo_with_identity(&main_repo);
    fs::write(main_repo.join("file.txt"), "v1\n").unwrap();
    fs::write(main_repo.join("other.txt"), "o1\n").unwrap();
    commit_all(&main_repo, "init");

    run_git_ok(
        &main_repo,
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            wt_repo.to_str().unwrap(),
        ],
    );
    assert!(wt_repo.join(".git").is_file());
    let wt_base = head_sha(&wt_repo);

    assert!(!prepare_draft(&wt_repo, &draft).unwrap());
    fs::write(wt_repo.join("other.txt"), "o2-staged\n").unwrap();
    run_git_ok(&wt_repo, &["add", "--", "other.txt"]);
    fs::write(wt_repo.join("wt-untracked.txt"), "keep\n").unwrap();

    fs::write(draft.join("file.txt"), "v2-wt\n").unwrap();
    let report = apply_draft_to_project(&draft, &wt_repo).unwrap();
    assert!(report.is_clean());

    let ctx = direct_ctx(ws);
    let outcome = commit_applied_changes(&ctx, &wt_repo, "UI draft: wt", &report.applied_changes);
    let ApplyCommitOutcome::Committed { commit_id, .. } = outcome else {
        panic!("expected Committed in linked worktree, got {outcome:?}");
    };
    assert_eq!(
        committed_paths(&wt_repo, &wt_base, &commit_id),
        vec!["file.txt"]
    );
    assert_eq!(staged_paths(&wt_repo), vec!["other.txt"]);
    assert_eq!(untracked_paths(&wt_repo), vec!["wt-untracked.txt"]);

    // Missing .git metadata.
    let plain_dir = ws.join("plain");
    fs::create_dir_all(&plain_dir).unwrap();
    fs::write(plain_dir.join("x.txt"), "x\n").unwrap();
    let fake_change = vec![AppliedChange {
        path: "x.txt".to_owned(),
        pre: FileState::Absent,
        post: FileState::from_bytes(b"x\n", false),
    }];
    assert!(matches!(
        commit_applied_changes(&ctx, &plain_dir, "UI draft: plain", &fake_change),
        ApplyCommitOutcome::NoGitCheckout { .. }
    ));

    // Nested inside an enclosing unrelated repository — must refuse without touching parent.
    let enclosing = ws.join("enclosing");
    init_repo_with_identity(&enclosing);
    fs::write(enclosing.join("root.txt"), "r\n").unwrap();
    let enc_head = commit_all(&enclosing, "enclosing init");
    let nested = enclosing.join("subproj");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("x.txt"), "x\n").unwrap();
    assert!(matches!(
        commit_applied_changes(&ctx, &nested, "UI draft: nested", &fake_change),
        ApplyCommitOutcome::NoGitCheckout { .. }
    ));
    assert_eq!(head_sha(&enclosing), enc_head);
}

#[test]
fn apply_handles_empty_invalid_launcher_hook_mode_symlink_and_unborn_repo() {
    if !git_available() {
        return;
    }
    let dir = tempdir().unwrap();
    let ws = dir.path();
    let ctx = direct_ctx(ws);

    // Empty change set is a NoOp.
    let repo = ws.join("repo");
    init_repo_with_identity(&repo);
    assert!(matches!(
        commit_applied_changes(&ctx, &repo, "UI draft: empty", &[]),
        ApplyCommitOutcome::NoOp { .. }
    ));

    // Invalid sets rejected as a whole.
    let valid_state = FileState::from_bytes(b"hi", false);
    for bad in [
        vec![AppliedChange {
            path: "../escape.txt".to_owned(),
            pre: FileState::Absent,
            post: valid_state.clone(),
        }],
        vec![AppliedChange {
            path: ".git/config".to_owned(),
            pre: FileState::Absent,
            post: valid_state.clone(),
        }],
        vec![AppliedChange {
            path: "/abs.txt".to_owned(),
            pre: FileState::Absent,
            post: valid_state.clone(),
        }],
        vec![
            AppliedChange {
                path: "dup.txt".to_owned(),
                pre: FileState::Absent,
                post: valid_state.clone(),
            },
            AppliedChange {
                path: "dup.txt".to_owned(),
                pre: FileState::Absent,
                post: valid_state.clone(),
            },
        ],
        vec![AppliedChange {
            path: "same.txt".to_owned(),
            pre: valid_state.clone(),
            post: valid_state.clone(),
        }],
        vec![
            AppliedChange {
                path: "a".to_owned(),
                pre: FileState::Absent,
                post: valid_state.clone(),
            },
            AppliedChange {
                path: "a/b".to_owned(),
                pre: FileState::Absent,
                post: valid_state,
            },
        ],
    ] {
        assert!(validate_change_set(&bad, "UI draft: bad").is_err());
        assert!(matches!(
            commit_applied_changes(&ctx, &repo, "UI draft: bad", &bad),
            ApplyCommitOutcome::InvalidChangeSet { .. }
        ));
    }

    // Unborn repo initial commit works and distinguishes empty file from absent.
    fs::write(repo.join("empty.txt"), b"").unwrap();
    let unborn_changes = vec![AppliedChange {
        path: "empty.txt".to_owned(),
        pre: FileState::Absent,
        post: FileState::from_bytes(b"", false),
    }];
    let unborn_out = commit_applied_changes(&ctx, &repo, "UI draft: unborn", &unborn_changes);
    let ApplyCommitOutcome::Committed { commit_id, .. } = unborn_out else {
        panic!("expected unborn commit, got {unborn_out:?}");
    };
    assert_eq!(commit_id, head_sha(&repo));

    // Rejecting pre-commit hook leaves applied file on disk and preserves unrelated staging.
    fs::write(repo.join("unrelated.txt"), "u0\n").unwrap();
    commit_all(&repo, "add unrelated");
    fs::write(repo.join("unrelated.txt"), "u-staged\n").unwrap();
    run_git_ok(&repo, &["add", "--", "unrelated.txt"]);

    let hook_path = repo.join(".git/hooks/pre-commit");
    fs::write(
        &hook_path,
        "#!/bin/sh\necho 'rejected by test hook' >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(repo.join("new.txt"), "applied-content\n").unwrap();
    let before_hook = head_sha(&repo);
    let hook_changes = vec![AppliedChange {
        path: "new.txt".to_owned(),
        pre: FileState::Absent,
        post: FileState::from_bytes(b"applied-content\n", false),
    }];
    assert!(matches!(
        commit_applied_changes(&ctx, &repo, "UI draft: hook reject", &hook_changes),
        ApplyCommitOutcome::GitFailure { .. }
    ));
    assert_eq!(head_sha(&repo), before_hook);
    assert_eq!(staged_paths(&repo), vec!["unrelated.txt"]);
    assert_eq!(
        fs::read(repo.join("new.txt")).unwrap(),
        b"applied-content\n"
    );
    fs::remove_file(&hook_path).unwrap();

    // Unavailable launcher.
    let bad_ctx = GitContext::new(
        ShellLauncher::Direct {
            program: PathBuf::from("/nonexistent/mesa-missing-sh"),
            args: Vec::new(),
        },
        ws.to_path_buf(),
    );
    assert!(matches!(
        commit_applied_changes(&bad_ctx, &repo, "UI draft: no shell", &hook_changes),
        ApplyCommitOutcome::UnavailableLauncher { .. }
    ));

    // Mode preservation (`100755`) and conservative mode-change rejection.
    fs::write(repo.join("run.sh"), "#!/bin/sh\necho 1\n").unwrap();
    fs::set_permissions(repo.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    commit_all(&repo, "add exec script");
    fs::write(repo.join("run.sh"), "#!/bin/sh\necho 2\n").unwrap();
    let exec_changes = vec![AppliedChange {
        path: "run.sh".to_owned(),
        pre: FileState::from_bytes(b"#!/bin/sh\necho 1\n", true),
        post: FileState::from_bytes(b"#!/bin/sh\necho 2\n", true),
    }];
    let exec_out = commit_applied_changes(&ctx, &repo, "UI draft: exec", &exec_changes);
    assert!(matches!(exec_out, ApplyCommitOutcome::Committed { .. }));
    let tree_mode =
        String::from_utf8(run_git_ok(&repo, &["ls-tree", "HEAD", "--", "run.sh"])).unwrap();
    assert!(tree_mode.starts_with("100755 "), "{tree_mode}");

    // Post-Apply mode change rejected.
    fs::write(repo.join("run.sh"), "#!/bin/sh\necho 3\n").unwrap();
    fs::set_permissions(repo.join("run.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    let mode_changed = vec![AppliedChange {
        path: "run.sh".to_owned(),
        pre: FileState::from_bytes(b"#!/bin/sh\necho 2\n", true),
        post: FileState::from_bytes(b"#!/bin/sh\necho 3\n", true),
    }];
    assert!(matches!(
        commit_applied_changes(&ctx, &repo, "UI draft: mode flip", &mode_changed),
        ApplyCommitOutcome::StaleOrOverlapping { .. }
    ));

    // Symlink replacement on disk rejected conservatively.
    fs::write(repo.join("real_target.txt"), "x\n").unwrap();
    symlink("real_target.txt", repo.join("sym.txt")).unwrap();
    let sym_changes = vec![AppliedChange {
        path: "sym.txt".to_owned(),
        pre: FileState::Absent,
        post: FileState::from_bytes(b"x\n", false),
    }];
    assert!(matches!(
        commit_applied_changes(&ctx, &repo, "UI draft: sym", &sym_changes),
        ApplyCommitOutcome::StaleOrOverlapping { .. }
    ));
}

#[test]
fn apply_notices_distinguish_verified_commit_id_from_all_skips_and_failures() {
    let committed = ApplyCommitOutcome::Committed {
        commit_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        files_committed: 2,
        summary: "UI draft: polish".to_owned(),
        index_note: None,
        index_incomplete: false,
    };
    let (ok, text) = committed.to_notice();
    assert!(ok);
    assert!(text.contains("0123456789abcdef0123456789abcdef01234567"));
    assert!(text.starts_with("Committed "));

    let others = [
        ApplyCommitOutcome::NoOp {
            reason: "nothing changed".to_owned(),
        },
        ApplyCommitOutcome::NoGitCheckout {
            reason: "missing .git".to_owned(),
        },
        ApplyCommitOutcome::InvalidChangeSet {
            reason: "bad path".to_owned(),
        },
        ApplyCommitOutcome::UnavailableLauncher {
            reason: "launcher missing".to_owned(),
        },
        ApplyCommitOutcome::StaleOrOverlapping {
            reason: "late edit".to_owned(),
        },
        ApplyCommitOutcome::GitFailure {
            reason: "hook failed".to_owned(),
        },
        ApplyCommitOutcome::PublicationUnsupported {
            reason: "no reference locks".to_owned(),
        },
    ];
    for other in others {
        let (_ok, msg) = other.to_notice();
        assert!(!msg.starts_with("Committed "), "misleading notice: {msg}");
        assert!(!msg.contains("0123456789abcdef"));
    }

    // An incomplete index reconciliation is a warning, never an ordinary success.
    let incomplete = ApplyCommitOutcome::Committed {
        commit_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        files_committed: 1,
        summary: "UI draft: polish".to_owned(),
        index_note: Some(
            "commit 0123456789abcdef0123456789abcdef01234567 was created, but the real Git index was not fully reconciled"
                .to_owned(),
        ),
        index_incomplete: true,
    };
    let (ok, text) = incomplete.to_notice();
    assert!(!ok);
    assert!(!text.starts_with("Committed "), "{text}");
    assert!(text.contains("NOT fully reconciled"));
    assert!(text.contains("0123456789abcdef0123456789abcdef01234567"));
}

fn init_repo(repo: &Path) -> GitContext {
    fs::create_dir_all(repo).unwrap();
    init_repo_with_identity(repo);
    direct_ctx(repo)
}

fn git(repo: &Path, args: &[&str]) -> String {
    String::from_utf8_lossy(&run_git_ok(repo, args))
        .trim()
        .to_owned()
}

#[test]
fn skips_ignored_addition_while_keeping_tracked_and_negated_rules() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(
        repo.join(".gitignore"),
        "local.properties\n*.log\n!keep.log\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::write(repo.join("sub/.gitignore"), "nested.tmp\n").unwrap();
    fs::write(repo.join("tracked.txt"), "v1\n").unwrap();
    git(
        &repo,
        &["add", ".gitignore", "sub/.gitignore", "tracked.txt"],
    );
    git(&repo, &["commit", "-m", "init"]);
    let head_before = git(&repo, &["rev-parse", "HEAD"]);

    // Ignored addition alongside a tracked edit: entire commit must be skipped, files kept on disk.
    fs::write(repo.join("local.properties"), "secret=synthetic\n").unwrap();
    fs::write(repo.join("tracked.txt"), "v2\n").unwrap();
    let ignored_changes = vec![
        AppliedChange {
            path: "local.properties".to_owned(),
            pre: FileState::Absent,
            post: FileState::from_bytes(b"secret=synthetic\n", false),
        },
        AppliedChange {
            path: "tracked.txt".to_owned(),
            pre: FileState::from_bytes(b"v1\n", false),
            post: FileState::from_bytes(b"v2\n", false),
        },
    ];
    let outcome = commit_applied_changes(&ctx, &repo, "UI draft: ignored", &ignored_changes);
    assert!(
        matches!(outcome, ApplyCommitOutcome::StaleOrOverlapping { .. }),
        "expected skip for ignored addition, got {outcome:?}"
    );
    let (_, notice) = outcome.to_notice();
    assert!(!notice.contains("secret=synthetic"));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        fs::read_to_string(repo.join("local.properties")).unwrap(),
        "secret=synthetic\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("tracked.txt")).unwrap(),
        "v2\n"
    );

    // Nested ignore rule must also skip.
    fs::write(repo.join("sub/nested.tmp"), "tmp\n").unwrap();
    let nested_changes = vec![AppliedChange {
        path: "sub/nested.tmp".to_owned(),
        pre: FileState::Absent,
        post: FileState::from_bytes(b"tmp\n", false),
    }];
    assert!(matches!(
        commit_applied_changes(&ctx, &repo, "UI draft: nested", &nested_changes),
        ApplyCommitOutcome::StaleOrOverlapping { .. }
    ));
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);

    // Negated rule (!keep.log) + tracked edit must succeed.
    fs::write(repo.join("keep.log"), "kept\n").unwrap();
    let ok_changes = vec![
        AppliedChange {
            path: "keep.log".to_owned(),
            pre: FileState::Absent,
            post: FileState::from_bytes(b"kept\n", false),
        },
        AppliedChange {
            path: "tracked.txt".to_owned(),
            pre: FileState::from_bytes(b"v1\n", false),
            post: FileState::from_bytes(b"v2\n", false),
        },
    ];
    let ok_outcome = commit_applied_changes(&ctx, &repo, "UI draft: negated", &ok_changes);
    assert!(
        matches!(ok_outcome, ApplyCommitOutcome::Committed { .. }),
        "expected commit for negated rule, got {ok_outcome:?}"
    );
}

#[test]
fn respects_gitattributes_clean_filter_on_applied_bytes() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join(".gitattributes"), "*.filt filter=synthclean\n").unwrap();
    fs::write(repo.join("a.filt"), "raw-init\n").unwrap();
    git(&repo, &["add", ".gitattributes", "a.filt"]);
    git(&repo, &["commit", "-m", "init"]);
    git(
        &repo,
        &[
            "config",
            "filter.synthclean.clean",
            "sed 's/RAW_TOKEN/CLEANED_TOKEN/g'",
        ],
    );
    git(&repo, &["config", "filter.synthclean.required", "true"]);

    fs::write(repo.join("a.filt"), "hello RAW_TOKEN\n").unwrap();
    let changes = vec![AppliedChange {
        path: "a.filt".to_owned(),
        pre: FileState::from_bytes(b"raw-init\n", false),
        post: FileState::from_bytes(b"hello RAW_TOKEN\n", false),
    }];
    let outcome = commit_applied_changes(&ctx, &repo, "UI draft: clean filter", &changes);
    assert!(
        matches!(outcome, ApplyCommitOutcome::Committed { .. }),
        "expected commit with clean filter, got {outcome:?}"
    );
    assert_eq!(git(&repo, &["show", "HEAD:a.filt"]), "hello CLEANED_TOKEN");
    assert_eq!(
        fs::read_to_string(repo.join("a.filt")).unwrap(),
        "hello RAW_TOKEN\n"
    );
}

fn install_hook(hooks_dir: &Path, name: &str, body: &str) {
    fs::create_dir_all(hooks_dir).unwrap();
    let path = hooks_dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn target_change() -> Vec<AppliedChange> {
    vec![AppliedChange {
        path: "target.txt".to_owned(),
        pre: FileState::from_bytes(b"v1\n", false),
        post: FileState::from_bytes(b"v2\n", false),
    }]
}

/// Repo with a committed `target.txt` (v1), an unrelated file staged with
/// newer bytes, and the applied `target.txt` (v2) on disk.
fn repo_with_pending_target(repo: &Path) -> (GitContext, String) {
    let ctx = init_repo(repo);
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    fs::write(repo.join("unrelated.txt"), "u0\n").unwrap();
    git(repo, &["add", "target.txt", "unrelated.txt"]);
    git(repo, &["commit", "-m", "init"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("unrelated.txt"), "u1-staged\n").unwrap();
    git(repo, &["add", "unrelated.txt"]);
    fs::write(repo.join("target.txt"), "v2\n").unwrap();
    (ctx, head)
}

/// A refusal must preserve the branch, the real index and the applied files.
fn assert_refusal_preserved(repo: &Path, head: &str) {
    assert_eq!(git(repo, &["rev-parse", "main"]), head);
    assert_eq!(staged_paths(repo), vec!["unrelated.txt"]);
    assert_eq!(git(repo, &["show", ":unrelated.txt"]), "u1-staged");
    assert_eq!(git(repo, &["show", ":target.txt"]), "v1");
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v2\n");
}

fn refusal_reason(outcome: ApplyCommitOutcome) -> String {
    match outcome {
        ApplyCommitOutcome::StaleOrOverlapping { reason }
        | ApplyCommitOutcome::GitFailure { reason } => reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn refuses_active_merge_and_unrelated_unmerged_conflict_including_worktree() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    git(&repo, &["add", "base.txt", "target.txt"]);
    git(&repo, &["commit", "-m", "init"]);
    let init_sha = git(&repo, &["rev-parse", "HEAD"]);

    git(&repo, &["checkout", "-b", "side"]);
    fs::write(repo.join("side.txt"), "side\n").unwrap();
    git(&repo, &["add", "side.txt"]);
    git(&repo, &["commit", "-m", "side"]);

    git(&repo, &["checkout", "main"]);
    fs::write(repo.join("main.txt"), "main\n").unwrap();
    git(&repo, &["add", "main.txt"]);
    git(&repo, &["commit", "-m", "main"]);

    // Clean pending merge (--no-commit --no-ff) on unrelated files.
    git(&repo, &["merge", "--no-commit", "--no-ff", "side"]);
    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("target.txt"), "v2\n").unwrap();
    let changes = target_change();
    let outcome = commit_applied_changes(&ctx, &repo, "UI draft: during merge", &changes);
    let reason = refusal_reason(outcome);
    assert!(reason.contains("active Git merge operation"), "{reason}");
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert!(repo.join(".git/MERGE_HEAD").exists());
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v2\n");
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    git(&repo, &["merge", "--abort"]);
    let main_tip = git(&repo, &["rev-parse", "main"]);

    // Linked worktree with its own pending merge must also refuse without touching main.
    let wt = dir.path().join("wt");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "wt-branch",
            wt.to_str().unwrap(),
            "main",
        ],
    );
    git(&wt, &["merge", "--no-commit", "--no-ff", "side"]);
    let wt_tip = git(&wt, &["rev-parse", "wt-branch"]);
    let wt_staged_before = staged_paths(&wt);
    assert_eq!(wt_staged_before, vec!["side.txt"]);
    let admin = PathBuf::from(git(&wt, &["rev-parse", "--absolute-git-dir"]));
    assert!(admin.ends_with(".git/worktrees/wt"), "{}", admin.display());
    assert!(admin.join("MERGE_HEAD").exists());
    assert!(!repo.join(".git/MERGE_HEAD").exists());

    // Matching bytes: the on-disk file is exactly the expected post-state.
    fs::write(wt.join("target.txt"), "v2-wt\n").unwrap();
    let wt_changes = vec![AppliedChange {
        path: "target.txt".to_owned(),
        pre: FileState::from_bytes(b"v1\n", false),
        post: FileState::from_bytes(b"v2-wt\n", false),
    }];
    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &wt,
        "UI draft: wt merge",
        &wt_changes,
    ));
    assert!(reason.contains("active Git merge operation"), "{reason}");
    assert_eq!(git(&wt, &["rev-parse", "wt-branch"]), wt_tip);
    assert_eq!(git(&repo, &["rev-parse", "main"]), main_tip);
    assert!(admin.join("MERGE_HEAD").exists());
    assert_eq!(staged_paths(&wt), wt_staged_before);
    assert_eq!(
        fs::read_to_string(wt.join("target.txt")).unwrap(),
        "v2-wt\n"
    );
    fs::write(wt.join("target.txt"), "v1\n").unwrap();
    git(&wt, &["merge", "--abort"]);

    // A real unrelated unmerged index entry (base.txt) must survive refusals.
    git(&wt, &["checkout", "-b", "theirs", &init_sha]);
    fs::write(wt.join("base.txt"), "theirs\n").unwrap();
    git(&wt, &["add", "base.txt"]);
    git(&wt, &["commit", "-m", "theirs"]);
    git(&wt, &["checkout", "wt-branch"]);
    fs::write(wt.join("base.txt"), "ours\n").unwrap();
    git(&wt, &["add", "base.txt"]);
    git(&wt, &["commit", "-m", "ours"]);
    let conflicted = Command::new("git")
        .current_dir(&wt)
        .args(["merge", "theirs"])
        .output()
        .unwrap();
    assert!(!conflicted.status.success());
    let unmerged_before = git(&wt, &["ls-files", "--unmerged"]);
    assert!(unmerged_before.contains("base.txt"));
    let conflict_tip = git(&wt, &["rev-parse", "wt-branch"]);
    fs::write(wt.join("target.txt"), "v2-wt\n").unwrap();

    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &wt,
        "UI draft: wt conflict",
        &wt_changes,
    ));
    assert!(reason.contains("active Git merge operation"), "{reason}");
    assert_eq!(git(&wt, &["ls-files", "--unmerged"]), unmerged_before);
    assert_eq!(git(&wt, &["rev-parse", "wt-branch"]), conflict_tip);

    // With the operation marker gone the unmerged entries alone still refuse.
    git(&wt, &["merge", "--quit"]);
    assert!(!admin.join("MERGE_HEAD").exists());
    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &wt,
        "UI draft: wt unmerged",
        &wt_changes,
    ));
    assert!(reason.contains("unmerged"), "{reason}");
    assert_eq!(git(&wt, &["ls-files", "--unmerged"]), unmerged_before);
    assert_eq!(git(&wt, &["rev-parse", "wt-branch"]), conflict_tip);
    assert_eq!(
        fs::read_to_string(wt.join("target.txt")).unwrap(),
        "v2-wt\n"
    );
}

#[test]
fn operation_markers_are_read_from_the_translated_admin_dir() {
    let host = tempdir().unwrap();
    let ws = host.path();
    let admin = ws.join("main/.git/worktrees/wt");
    fs::create_dir_all(&admin).unwrap();
    let repo = ws.join("wt");
    fs::create_dir_all(&repo).unwrap();

    // Guest root `/workspace` and host root differ; the translated directory is
    // the one that is checked, locked and replaced.
    let guest_raw = "/workspace/main/.git/worktrees/wt";
    let resolved = resolve_admin_dir(ws, &repo, guest_raw, true).unwrap();
    assert_eq!(resolved, admin);
    assert_eq!(active_operation_marker(&resolved).unwrap(), None);
    fs::write(admin.join("MERGE_HEAD"), "0000\n").unwrap();
    assert_eq!(
        active_operation_marker(&resolved).unwrap(),
        Some(("MERGE_HEAD", "merge"))
    );
    // The guest path is not a host path: it fails closed instead of being used verbatim.
    assert!(resolve_admin_dir(ws, &repo, "/workspace/other/.git", true).is_err());
}

#[test]
fn refuses_same_sha_branch_switch_while_waiting() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    git(&repo, &["add", "target.txt"]);
    git(&repo, &["commit", "-m", "init"]);
    git(&repo, &["branch", "other"]);
    let head_before = git(&repo, &["rev-parse", "HEAD"]);

    fs::write(repo.join("target.txt"), "v2\n").unwrap();
    let changes = target_change();
    let outcome =
        commit_applied_changes_with_hook(&ctx, &repo, "UI draft: switch", &changes, || {
            git(&repo, &["checkout", "other"]);
        });
    let reason = refusal_reason(outcome);
    assert!(reason.contains("branch"), "{reason}");
    assert_eq!(git(&repo, &["rev-parse", "main"]), head_before);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head_before);
}

#[test]
fn refuses_equal_sha_switch_from_detached_head_and_commits_when_unchanged() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_pending_target(&repo);
    git(&repo, &["branch", "other"]);
    git(&repo, &["checkout", "--detach"]);

    let changes = target_change();
    let outcome = commit_applied_changes_with_hook(
        &ctx,
        &repo,
        "UI draft: detached switch",
        &changes,
        || {
            git(&repo, &["checkout", "other"]);
        },
    );
    let reason = refusal_reason(outcome);
    assert!(reason.contains("branch"), "{reason}");
    assert_eq!(git(&repo, &["rev-parse", "main"]), head);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head);
    assert_eq!(staged_paths(&repo), vec!["unrelated.txt"]);
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v2\n");

    // Still detached and untouched: the commit lands on the detached HEAD only.
    git(&repo, &["checkout", "--detach", "main"]);
    let outcome = commit_applied_changes(&ctx, &repo, "UI draft: detached", &changes);
    let ApplyCommitOutcome::Committed {
        commit_id,
        index_incomplete,
        ..
    } = outcome
    else {
        panic!("expected a detached commit, got {outcome:?}");
    };
    assert!(!index_incomplete);
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_id);
    assert_eq!(git(&repo, &["rev-parse", &format!("{commit_id}^")]), head);
    assert!(!Command::new("git")
        .current_dir(&repo)
        .args(["symbolic-ref", "-q", "HEAD"])
        .status()
        .unwrap()
        .success());
    assert_eq!(git(&repo, &["rev-parse", "main"]), head);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head);
    assert_eq!(staged_paths(&repo), vec!["unrelated.txt"]);
}

#[test]
fn refuses_branch_retarget_on_an_unborn_initial_commit() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("new.txt"), "n\n").unwrap();
    let changes = vec![AppliedChange {
        path: "new.txt".to_owned(),
        pre: FileState::Absent,
        post: FileState::from_bytes(b"n\n", false),
    }];
    let outcome =
        commit_applied_changes_with_hook(&ctx, &repo, "UI draft: unborn switch", &changes, || {
            git(&repo, &["symbolic-ref", "HEAD", "refs/heads/other"]);
        });
    let reason = refusal_reason(outcome);
    assert!(reason.contains("branch"), "{reason}");
    for branch in ["refs/heads/main", "refs/heads/other"] {
        assert!(!Command::new("git")
            .current_dir(&repo)
            .args(["rev-parse", "--verify", "-q", branch])
            .status()
            .unwrap()
            .success());
    }
    assert_eq!(fs::read_to_string(repo.join("new.txt")).unwrap(), "n\n");
}

#[test]
fn refuses_branch_switch_during_a_hook() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_pending_target(&repo);
    git(&repo, &["branch", "other"]);
    install_hook(
        &repo.join(".git/hooks"),
        "pre-commit",
        "git symbolic-ref HEAD refs/heads/other",
    );

    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: hook switch",
        &target_change(),
    ));
    assert!(reason.contains("branch"), "{reason}");
    assert!(reason.contains("after repository hooks"), "{reason}");
    assert_eq!(git(&repo, &["rev-parse", "main"]), head);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head);
    assert_eq!(staged_paths(&repo), vec!["unrelated.txt"]);
    assert_eq!(git(&repo, &["show", ":target.txt"]), "v1");
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v2\n");
}

#[test]
fn rejecting_message_hooks_stop_publication_and_preserve_state() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_pending_target(&repo);
    let hooks = repo.join(".git/hooks");
    let counter = repo.join(".git/post-commit-count");
    install_hook(
        &hooks,
        "post-commit",
        "echo run >> \"$(git rev-parse --git-dir)/post-commit-count\"",
    );

    // commit-msg refusal.
    install_hook(
        &hooks,
        "commit-msg",
        "echo 'message rejected by test hook' >&2\nexit 1",
    );
    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: reject message",
        &target_change(),
    ));
    assert!(reason.contains("commit-msg hook rejected"), "{reason}");
    assert_refusal_preserved(&repo, &head);
    fs::remove_file(hooks.join("commit-msg")).unwrap();

    // prepare-commit-msg refusal.
    install_hook(&hooks, "prepare-commit-msg", "exit 1");
    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: reject prepare",
        &target_change(),
    ));
    assert!(
        reason.contains("prepare-commit-msg hook rejected"),
        "{reason}"
    );
    assert_refusal_preserved(&repo, &head);
    fs::remove_file(hooks.join("prepare-commit-msg")).unwrap();

    // A hook that empties the message aborts like `git commit` does.
    install_hook(&hooks, "commit-msg", ": > \"$1\"");
    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: empty message",
        &target_change(),
    ));
    assert!(reason.contains("empty"), "{reason}");
    assert_refusal_preserved(&repo, &head);

    // post-commit never ran for any refusal.
    assert!(!counter.exists());
}

#[test]
fn message_hooks_may_edit_the_message_and_post_commit_runs_once() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_pending_target(&repo);
    let hooks = repo.join(".git/hooks");
    install_hook(
        &hooks,
        "prepare-commit-msg",
        "[ \"$2\" = message ] || exit 1\necho 'Prepared-By: hook' >> \"$1\"",
    );
    install_hook(
        &hooks,
        "commit-msg",
        "grep -q 'Prepared-By: hook' \"$1\" || exit 1\necho 'Signed-off-by: Hook <hook@example.test>' >> \"$1\"",
    );
    install_hook(
        &hooks,
        "post-commit",
        "echo run >> \"$(git rev-parse --git-dir)/post-commit-count\"",
    );

    let outcome = commit_applied_changes(&ctx, &repo, "UI draft: edit message", &target_change());
    let ApplyCommitOutcome::Committed {
        commit_id,
        index_incomplete,
        ..
    } = outcome
    else {
        panic!("expected Committed, got {outcome:?}");
    };
    assert!(!index_incomplete);
    let body = git(&repo, &["log", "-1", "--format=%B"]);
    assert!(body.starts_with("UI draft: edit message"), "{body}");
    assert!(body.contains("Prepared-By: hook"), "{body}");
    assert!(
        body.contains("Signed-off-by: Hook <hook@example.test>"),
        "{body}"
    );
    assert_eq!(
        committed_paths(&repo, &head, &commit_id),
        vec!["target.txt"]
    );
    assert_eq!(
        fs::read_to_string(repo.join(".git/post-commit-count"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(staged_paths(&repo), vec!["unrelated.txt"]);
}

#[test]
fn honors_configured_hooks_path_for_message_hooks() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_pending_target(&repo);
    let custom = dir.path().join("custom-hooks");
    install_hook(&custom, "commit-msg", "echo 'custom path' >&2\nexit 1");
    git(
        &repo,
        &["config", "core.hooksPath", custom.to_str().unwrap()],
    );
    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: hooks path",
        &target_change(),
    ));
    assert!(reason.contains("commit-msg hook rejected"), "{reason}");
    assert_refusal_preserved(&repo, &head);
}

#[test]
fn rejects_late_staged_tree_change_from_message_hook() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_pending_target(&repo);
    let hooks = repo.join(".git/hooks");
    install_hook(
        &hooks,
        "commit-msg",
        "echo extra > extra.txt\ngit add extra.txt",
    );
    install_hook(
        &hooks,
        "post-commit",
        "echo run >> \"$(git rev-parse --git-dir)/post-commit-count\"",
    );
    let reason = refusal_reason(commit_applied_changes(
        &ctx,
        &repo,
        "UI draft: late stage",
        &target_change(),
    ));
    assert!(reason.contains("modified the staged tree"), "{reason}");
    assert_refusal_preserved(&repo, &head);
    assert!(!git(&repo, &["ls-files"]).contains("extra.txt"));
    assert!(!repo.join(".git/post-commit-count").exists());
}

#[test]
fn reconcile_protects_concurrent_stage_lock_contention_and_atomic_failure() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("a.txt"), "v1\n").unwrap();
    fs::write(repo.join("del.txt"), "gone\n").unwrap();
    git(&repo, &["add", "a.txt", "del.txt"]);
    git(&repo, &["commit", "-m", "init"]);

    // 1. Lock contention during reconciliation: commit succeeds, distinct warning includes
    // the commit ID, the competing lock is left exactly as found.
    fs::write(repo.join("a.txt"), "v2\n").unwrap();
    let c1 = vec![AppliedChange {
        path: "a.txt".to_owned(),
        pre: FileState::from_bytes(b"v1\n", false),
        post: FileState::from_bytes(b"v2\n", false),
    }];
    let lock_path = repo.join(".git/index.lock");
    let out1 = commit_applied_changes_with_seams(
        &ctx,
        &repo,
        "UI draft: lock",
        &c1,
        CommitSeams {
            before_commit: || {},
            before_reconcile: || {
                fs::write(&lock_path, "held").unwrap();
            },
            inject_reconcile_upsert_failure: false,
        },
    );
    assert_eq!(fs::read_to_string(&lock_path).unwrap(), "held");
    let _ = fs::remove_file(&lock_path);
    let (ok, notice) = out1.to_notice();
    match out1 {
        ApplyCommitOutcome::Committed {
            commit_id,
            index_note: Some(note),
            index_incomplete: true,
            ..
        } => {
            assert_eq!(commit_id, git(&repo, &["rev-parse", "HEAD"]));
            assert!(note.contains(&commit_id));
            assert!(note.contains("index.lock"));
            assert!(note.contains("a.txt"));
            assert!(note.contains("git status") && note.contains("git diff --cached"));
            assert!(
                !note.contains("git reset"),
                "unsafe recovery advice: {note}"
            );
            assert!(!ok);
            assert!(notice.contains("NOT fully reconciled"), "{notice}");
        }
        other => panic!("expected incomplete Committed with lock note, got {other:?}"),
    }

    // 2. Injected upsert failure on mixed deletion + addition: no partial update to real index.
    git(&repo, &["reset", "--hard", "HEAD"]);
    fs::remove_file(repo.join("del.txt")).unwrap();
    fs::write(repo.join("add.txt"), "added\n").unwrap();
    let c2 = vec![
        AppliedChange {
            path: "del.txt".to_owned(),
            pre: FileState::from_bytes(b"gone\n", false),
            post: FileState::Absent,
        },
        AppliedChange {
            path: "add.txt".to_owned(),
            pre: FileState::Absent,
            post: FileState::from_bytes(b"added\n", false),
        },
    ];
    let out2 = commit_applied_changes_with_seams(
        &ctx,
        &repo,
        "UI draft: atomic fail",
        &c2,
        CommitSeams {
            before_commit: || {},
            before_reconcile: || {},
            inject_reconcile_upsert_failure: true,
        },
    );
    match out2 {
        ApplyCommitOutcome::Committed {
            commit_id,
            index_note: Some(note),
            index_incomplete: true,
            ..
        } => {
            assert!(note.contains(&commit_id));
            assert!(note.contains("del.txt") && note.contains("add.txt"));
            assert!(
                !note.contains("git reset"),
                "unsafe recovery advice: {note}"
            );
        }
        other => panic!("expected incomplete Committed, got {other:?}"),
    }
    // Real index must still have del.txt and must NOT have add.txt (no partial update).
    let staged_files = git(&repo, &["ls-files"]);
    assert!(staged_files.contains("del.txt"));
    assert!(!staged_files.contains("add.txt"));
    assert!(!repo.join(".git/index.lock").exists());
}

#[test]
fn reconcile_preserves_concurrent_staging_of_newer_bytes_and_partial_edits() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    fs::write(repo.join("partial.txt"), "p1\np2\n").unwrap();
    git(&repo, &["add", "target.txt", "partial.txt"]);
    git(&repo, &["commit", "-m", "init"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("target.txt"), "v2\n").unwrap();

    let outcome = commit_applied_changes_with_seams(
        &ctx,
        &repo,
        "UI draft: concurrent staging",
        &target_change(),
        CommitSeams {
            before_commit: || {},
            // During the reconcile seam the user stages newer target bytes and a
            // partially staged unrelated file.
            before_reconcile: || {
                fs::write(repo.join("target.txt"), "v3-newer\n").unwrap();
                git(&repo, &["add", "target.txt"]);
                fs::write(repo.join("partial.txt"), "p1-staged\np2\n").unwrap();
                git(&repo, &["add", "partial.txt"]);
                fs::write(repo.join("partial.txt"), "p1-staged\np2-worktree\n").unwrap();
            },
            inject_reconcile_upsert_failure: false,
        },
    );
    let ApplyCommitOutcome::Committed {
        commit_id,
        index_note: Some(note),
        index_incomplete,
        ..
    } = outcome
    else {
        panic!("expected Committed with a preservation note, got {outcome:?}");
    };
    // Preserving the user's staging is not an incomplete reconciliation.
    assert!(!index_incomplete);
    assert_eq!(commit_id, git(&repo, &["rev-parse", "HEAD"]));
    assert_ne!(commit_id, base);
    assert!(
        note.contains(&commit_id) && note.contains("target.txt"),
        "{note}"
    );
    assert!(
        !note.contains("git reset"),
        "unsafe recovery advice: {note}"
    );
    assert!(note.contains("git status") && note.contains("git diff --cached"));

    // Exact staged and worktree bytes.
    assert_eq!(
        run_git_ok(&repo, &["show", &format!("{commit_id}:target.txt")]),
        b"v2\n"
    );
    assert_eq!(run_git_ok(&repo, &["show", ":target.txt"]), b"v3-newer\n");
    assert_eq!(
        run_git_ok(&repo, &["show", ":partial.txt"]),
        b"p1-staged\np2\n"
    );
    assert_eq!(fs::read(repo.join("target.txt")).unwrap(), b"v3-newer\n");
    assert_eq!(
        fs::read(repo.join("partial.txt")).unwrap(),
        b"p1-staged\np2-worktree\n"
    );
    let mut staged = staged_paths(&repo);
    staged.sort();
    assert_eq!(staged, vec!["partial.txt", "target.txt"]);
    assert!(!repo.join(".git/index.lock").exists());
}

// ---------------------------------------------------------------------------
// Task 02.3: publication is conditional on the checkout identity under Git's
// reference locks.
// ---------------------------------------------------------------------------

fn try_git(repo: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .expect("spawn git")
}

/// `git symbolic-ref -q HEAD`: the branch `HEAD` names, `None` when detached.
fn head_symref(repo: &Path) -> Option<String> {
    let out = try_git(repo, &["symbolic-ref", "-q", "HEAD"]);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn install_post_commit_counter(repo: &Path) {
    install_hook(
        &repo.join(".git/hooks"),
        "post-commit",
        "echo run >> \"$(git rev-parse --git-dir)/post-commit-count\"",
    );
}

fn post_commit_count(repo: &Path) -> usize {
    fs::read_to_string(repo.join(".git/post-commit-count"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

fn assert_no_ref_locks(repo: &Path) {
    for name in ["HEAD", "refs/heads/main", "refs/heads/other"] {
        let path = repo.join(".git").join(format!("{name}.lock"));
        assert!(!path.exists(), "leftover Mesa lock for {name}");
    }
}

/// Like `repo_with_pending_target`, plus a partially staged unrelated file:
/// the index holds `p1-staged` while the worktree holds `p2-worktree` too.
fn repo_with_partial_work(repo: &Path) -> (GitContext, String) {
    let ctx = init_repo(repo);
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    fs::write(repo.join("unrelated.txt"), "u0\n").unwrap();
    fs::write(repo.join("partial.txt"), "p1\np2\n").unwrap();
    git(repo, &["add", "target.txt", "unrelated.txt", "partial.txt"]);
    git(repo, &["commit", "-m", "init"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("unrelated.txt"), "u1-staged\n").unwrap();
    git(repo, &["add", "unrelated.txt"]);
    fs::write(repo.join("partial.txt"), "p1-staged\np2\n").unwrap();
    git(repo, &["add", "partial.txt"]);
    fs::write(repo.join("partial.txt"), "p1-staged\np2-worktree\n").unwrap();
    fs::write(repo.join("target.txt"), "v2\n").unwrap();
    (ctx, head)
}

/// Exact staged and worktree bytes of everything except the committed target.
fn assert_unrelated_work_preserved(repo: &Path) {
    assert_eq!(
        run_git_ok(repo, &["show", ":unrelated.txt"]),
        b"u1-staged\n"
    );
    assert_eq!(
        run_git_ok(repo, &["show", ":partial.txt"]),
        b"p1-staged\np2\n"
    );
    assert_eq!(
        fs::read(repo.join("unrelated.txt")).unwrap(),
        b"u1-staged\n"
    );
    assert_eq!(
        fs::read(repo.join("partial.txt")).unwrap(),
        b"p1-staged\np2-worktree\n"
    );
    assert_eq!(fs::read(repo.join("target.txt")).unwrap(), b"v2\n");
}

/// A refusal leaves the real index exactly as the user had it.
fn assert_refusal_leaves_index_alone(repo: &Path) {
    assert_eq!(run_git_ok(repo, &["show", ":target.txt"]), b"v1\n");
    assert_eq!(staged_paths(repo), vec!["partial.txt", "unrelated.txt"]);
    assert_unrelated_work_preserved(repo);
}

#[test]
fn publication_refuses_detached_head_switched_to_an_equal_id_branch_before_locks() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_partial_work(&repo);
    git(&repo, &["branch", "other"]);
    git(&repo, &["checkout", "--detach"]);
    install_post_commit_counter(&repo);
    assert_eq!(head_symref(&repo), None);

    let outcome = commit_applied_changes_with_publish_seams(
        &ctx,
        &repo,
        "UI draft: detached race",
        &target_change(),
        PublishSeams {
            before_locks: Some(Box::new(|| {
                git(&repo, &["checkout", "other"]);
            })),
            ..PublishSeams::default()
        },
    );
    let reason = refusal_reason(outcome);
    assert!(reason.contains("branch"), "{reason}");

    // Checking only the branch tips would miss the bug: HEAD must still name
    // the branch the user selected, not be detached again.
    assert_eq!(head_symref(&repo).as_deref(), Some("refs/heads/other"));
    assert_eq!(git(&repo, &["rev-parse", "main"]), head);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head);
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(post_commit_count(&repo), 0);
    assert_no_ref_locks(&repo);
    assert_refusal_leaves_index_alone(&repo);
}

#[test]
fn publication_refuses_named_branch_switched_to_an_equal_id_branch_before_locks() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_partial_work(&repo);
    git(&repo, &["branch", "other"]);
    install_post_commit_counter(&repo);
    assert_eq!(head_symref(&repo).as_deref(), Some("refs/heads/main"));

    let outcome = commit_applied_changes_with_publish_seams(
        &ctx,
        &repo,
        "UI draft: branch race",
        &target_change(),
        PublishSeams {
            before_locks: Some(Box::new(|| {
                git(&repo, &["checkout", "other"]);
            })),
            ..PublishSeams::default()
        },
    );
    let reason = refusal_reason(outcome);
    assert!(reason.contains("branch"), "{reason}");

    assert_eq!(head_symref(&repo).as_deref(), Some("refs/heads/other"));
    assert_eq!(git(&repo, &["rev-parse", "main"]), head);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head);
    assert_eq!(post_commit_count(&repo), 0);
    assert_no_ref_locks(&repo);
    assert_refusal_leaves_index_alone(&repo);
}

#[test]
fn publication_refuses_unborn_branch_retargeted_before_locks() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("new.txt"), "n\n").unwrap();
    let changes = vec![AppliedChange {
        path: "new.txt".to_owned(),
        pre: FileState::Absent,
        post: FileState::from_bytes(b"n\n", false),
    }];
    install_post_commit_counter(&repo);

    let outcome = commit_applied_changes_with_publish_seams(
        &ctx,
        &repo,
        "UI draft: unborn race",
        &changes,
        PublishSeams {
            before_locks: Some(Box::new(|| {
                git(&repo, &["symbolic-ref", "HEAD", "refs/heads/other"]);
            })),
            ..PublishSeams::default()
        },
    );
    let reason = refusal_reason(outcome);
    assert!(reason.contains("branch"), "{reason}");
    assert_eq!(head_symref(&repo).as_deref(), Some("refs/heads/other"));
    for branch in ["refs/heads/main", "refs/heads/other"] {
        assert!(!try_git(&repo, &["rev-parse", "--verify", "-q", branch])
            .status
            .success());
    }
    assert_eq!(post_commit_count(&repo), 0);
    assert_no_ref_locks(&repo);
    assert_eq!(fs::read(repo.join("new.txt")).unwrap(), b"n\n");
    assert!(staged_paths(&repo).is_empty());
}

#[test]
fn prepared_transaction_blocks_a_switch_and_named_branch_still_commits_once() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_partial_work(&repo);
    git(&repo, &["branch", "other"]);
    install_post_commit_counter(&repo);

    let outcome = commit_applied_changes_with_publish_seams(
        &ctx,
        &repo,
        "UI draft: prepared named",
        &target_change(),
        PublishSeams {
            while_prepared: Some(Box::new(|| {
                // Git holds the checkout and the branch while the transaction
                // is prepared, so selecting another branch cannot succeed.
                assert!(repo.join(".git/HEAD.lock").exists());
                assert!(repo.join(".git/refs/heads/main.lock").exists());
                let switched = try_git(&repo, &["symbolic-ref", "HEAD", "refs/heads/other"]);
                assert!(!switched.status.success(), "switch must be blocked");
            })),
            ..PublishSeams::default()
        },
    );
    let ApplyCommitOutcome::Committed {
        commit_id,
        index_incomplete,
        ..
    } = outcome
    else {
        panic!("expected Committed, got {outcome:?}");
    };
    assert!(!index_incomplete);
    assert_eq!(head_symref(&repo).as_deref(), Some("refs/heads/main"));
    assert_eq!(git(&repo, &["rev-parse", "main"]), commit_id);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head);
    assert_eq!(git(&repo, &["rev-parse", &format!("{commit_id}^")]), head);
    assert_eq!(
        committed_paths(&repo, &head, &commit_id),
        vec!["target.txt"]
    );
    assert_eq!(post_commit_count(&repo), 1);
    assert_no_ref_locks(&repo);
    assert_eq!(run_git_ok(&repo, &["show", ":target.txt"]), b"v2\n");
    assert_eq!(staged_paths(&repo), vec!["partial.txt", "unrelated.txt"]);
    assert_unrelated_work_preserved(&repo);
}

#[test]
fn prepared_transaction_blocks_a_switch_and_detached_head_still_commits_once() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_partial_work(&repo);
    git(&repo, &["branch", "other"]);
    git(&repo, &["checkout", "--detach"]);
    install_post_commit_counter(&repo);

    let outcome = commit_applied_changes_with_publish_seams(
        &ctx,
        &repo,
        "UI draft: prepared detached",
        &target_change(),
        PublishSeams {
            while_prepared: Some(Box::new(|| {
                assert!(repo.join(".git/HEAD.lock").exists());
                let switched = try_git(&repo, &["symbolic-ref", "HEAD", "refs/heads/other"]);
                assert!(!switched.status.success(), "switch must be blocked");
            })),
            ..PublishSeams::default()
        },
    );
    let ApplyCommitOutcome::Committed {
        commit_id,
        index_incomplete,
        ..
    } = outcome
    else {
        panic!("expected Committed, got {outcome:?}");
    };
    assert!(!index_incomplete);
    assert_eq!(head_symref(&repo), None);
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), commit_id);
    assert_eq!(git(&repo, &["rev-parse", &format!("{commit_id}^")]), head);
    assert_eq!(git(&repo, &["rev-parse", "main"]), head);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head);
    assert_eq!(post_commit_count(&repo), 1);
    assert_no_ref_locks(&repo);
    assert_eq!(staged_paths(&repo), vec!["partial.txt", "unrelated.txt"]);
    assert_unrelated_work_preserved(&repo);
}

#[test]
fn competing_reference_locks_are_preserved_and_mesa_locks_are_released() {
    for foreign in ["refs/heads/main.lock", "HEAD.lock"] {
        let dir = tempdir().unwrap();
        let repo = dir.path().join("repo");
        let (ctx, head) = repo_with_partial_work(&repo);
        install_post_commit_counter(&repo);
        let foreign_path = repo.join(".git").join(foreign);
        fs::write(&foreign_path, "held by someone else\n").unwrap();

        let outcome = commit_applied_changes_with_publish_seams(
            &ctx,
            &repo,
            "UI draft: contended",
            &target_change(),
            PublishSeams::default(),
        );
        let reason = refusal_reason(outcome);
        assert!(!reason.is_empty());

        // The competing lock is exactly as it was; no lock of Mesa's remains.
        assert_eq!(
            fs::read_to_string(&foreign_path).unwrap(),
            "held by someone else\n",
            "{foreign}"
        );
        for lock in ["HEAD.lock", "refs/heads/main.lock"] {
            if lock != foreign {
                assert!(!repo.join(".git").join(lock).exists(), "{lock}");
            }
        }
        assert_eq!(git(&repo, &["rev-parse", "main"]), head);
        assert_eq!(post_commit_count(&repo), 0);
        assert_refusal_leaves_index_alone(&repo);
    }
}

#[test]
fn unconfirmed_commit_is_inspected_and_reported_as_published_exactly_once() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let (ctx, head) = repo_with_partial_work(&repo);
    install_post_commit_counter(&repo);

    let outcome = commit_applied_changes_with_publish_seams(
        &ctx,
        &repo,
        "UI draft: lost ack",
        &target_change(),
        PublishSeams {
            lose_commit_ack: true,
            ..PublishSeams::default()
        },
    );
    let ApplyCommitOutcome::Committed {
        commit_id,
        index_incomplete,
        ..
    } = outcome
    else {
        panic!("expected Committed, got {outcome:?}");
    };
    assert!(!index_incomplete);
    assert_eq!(git(&repo, &["rev-parse", "main"]), commit_id);
    assert_eq!(git(&repo, &["rev-parse", &format!("{commit_id}^")]), head);
    assert_eq!(post_commit_count(&repo), 1);
    assert_no_ref_locks(&repo);
}
