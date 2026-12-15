use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::tempdir;

use crate::git::checkpoint::GitContext;
use crate::shell::ShellLauncher;
use crate::ui_draft::workspace::{apply_draft_to_project, prepare_draft, AppliedChange, FileState};

use super::{
    commit_applied_changes, commit_applied_changes_with_hook, commit_applied_changes_with_seams,
    validate_change_set, ApplyCommitOutcome,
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
    ];
    for other in others {
        let (_ok, msg) = other.to_notice();
        assert!(!msg.starts_with("Committed "), "misleading notice: {msg}");
        assert!(!msg.contains("0123456789abcdef"));
    }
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

#[test]
fn refuses_active_merge_and_unrelated_unmerged_conflict_including_worktree() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    git(&repo, &["add", "base.txt", "target.txt"]);
    git(&repo, &["commit", "-m", "init"]);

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
    let changes = vec![AppliedChange {
        path: "target.txt".to_owned(),
        pre: FileState::from_bytes(b"v1\n", false),
        post: FileState::from_bytes(b"v2\n", false),
    }];
    let outcome = commit_applied_changes(&ctx, &repo, "UI draft: during merge", &changes);
    assert!(
        matches!(outcome, ApplyCommitOutcome::StaleOrOverlapping { .. }),
        "expected skip during active merge, got {outcome:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert!(repo.join(".git/MERGE_HEAD").exists());
    assert_eq!(fs::read_to_string(repo.join("target.txt")).unwrap(), "v2\n");
    git(&repo, &["merge", "--abort"]);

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
    fs::write(wt.join("target.txt"), "v2-wt\n").unwrap();
    let wt_outcome = commit_applied_changes(&ctx, &wt, "UI draft: wt merge", &changes);
    assert!(matches!(
        wt_outcome,
        ApplyCommitOutcome::StaleOrOverlapping { .. }
    ));
    assert_eq!(
        fs::read_to_string(wt.join("target.txt")).unwrap(),
        "v2-wt\n"
    );
    git(&wt, &["merge", "--abort"]);
}

#[test]
fn rejects_pre_commit_hook_that_stages_unrelated_or_replacement_bytes() {
    let dir = tempdir().unwrap();
    let repo = dir.path().join("repo");
    let ctx = init_repo(&repo);
    fs::write(repo.join("target.txt"), "v1\n").unwrap();
    git(&repo, &["add", "target.txt"]);
    git(&repo, &["commit", "-m", "init"]);
    let head_before = git(&repo, &["rev-parse", "HEAD"]);

    // Hook 1: stages an unrelated synthetic file.
    let hook_path = repo.join(".git/hooks/pre-commit");
    fs::write(
        &hook_path,
        "#!/bin/sh\necho extra > extra.txt\ngit add extra.txt\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fs::write(repo.join("target.txt"), "v2\n").unwrap();
    let changes = vec![AppliedChange {
        path: "target.txt".to_owned(),
        pre: FileState::from_bytes(b"v1\n", false),
        post: FileState::from_bytes(b"v2\n", false),
    }];
    let outcome1 = commit_applied_changes(&ctx, &repo, "UI draft: hook extra", &changes);
    assert!(
        matches!(outcome1, ApplyCommitOutcome::GitFailure { .. }),
        "expected rejection when hook stages extra file, got {outcome1:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);

    // Hook 2: stages replacement bytes for the target itself.
    fs::write(
        &hook_path,
        "#!/bin/sh\necho hijacked > target.txt\ngit add target.txt\nexit 0\n",
    )
    .unwrap();
    fs::write(repo.join("target.txt"), "v2\n").unwrap();
    let outcome2 = commit_applied_changes(&ctx, &repo, "UI draft: hook replace", &changes);
    assert!(
        matches!(outcome2, ApplyCommitOutcome::GitFailure { .. }),
        "expected rejection when hook replaces target bytes, got {outcome2:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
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
    let changes = vec![AppliedChange {
        path: "target.txt".to_owned(),
        pre: FileState::from_bytes(b"v1\n", false),
        post: FileState::from_bytes(b"v2\n", false),
    }];
    let outcome =
        commit_applied_changes_with_hook(&ctx, &repo, "UI draft: switch", &changes, || {
            git(&repo, &["checkout", "other"]);
        });
    assert!(
        matches!(outcome, ApplyCommitOutcome::StaleOrOverlapping { .. }),
        "expected skip on same-SHA branch switch, got {outcome:?}"
    );
    assert_eq!(git(&repo, &["rev-parse", "main"]), head_before);
    assert_eq!(git(&repo, &["rev-parse", "other"]), head_before);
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

    // 1. Lock contention during reconciliation: commit succeeds, distinct warning includes commit ID.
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
        || {},
        || {
            fs::write(&lock_path, "held").unwrap();
        },
        false,
    );
    let _ = fs::remove_file(&lock_path);
    match out1 {
        ApplyCommitOutcome::Committed {
            commit_id,
            index_note: Some(note),
            ..
        } => {
            assert!(note.contains(&commit_id));
            assert!(note.contains("index.lock"));
        }
        other => panic!("expected Committed with lock note, got {other:?}"),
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
        || {},
        || {},
        true,
    );
    assert!(matches!(
        out2,
        ApplyCommitOutcome::Committed {
            index_note: Some(_),
            ..
        }
    ));
    // Real index must still have del.txt and must NOT have add.txt (no partial update).
    let staged_files = git(&repo, &["ls-files"]);
    assert!(staged_files.contains("del.txt"));
    assert!(!staged_files.contains("add.txt"));
}
