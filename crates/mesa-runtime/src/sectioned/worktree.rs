//! Git-only section worktrees: isolated branches and token-free merges.
//!
//! Every git command runs inside the configured vroot guest through
//! [`GitContext`]. A merge is a plain `git merge`: no model is consulted.

use std::path::{Path, PathBuf};

use crate::git::checkpoint::{validate_ref_name, validate_tracked_path, GitContext};

/// Result of merging one section branch into the main worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Clean merge: the worktree and the section branch have been removed.
    Merged { commit_sha: String },
    /// Conflict: unmerged paths and hunks; branch and worktree stay intact.
    Conflict {
        files: Vec<String>,
        hunks: Vec<String>,
    },
}

const MAX_HUNK_LINES: usize = 256;
const MAX_DIFF_LINES: usize = 512;

/// `<workspace_root>/.mesa-worktrees/<run_id>/sec-<n>` for one section.
pub fn worktree_dir(workspace_root: &Path, run_id: &str, section: u32) -> PathBuf {
    workspace_root
        .join(".mesa-worktrees")
        .join(safe_component(run_id))
        .join(format!("sec-{section}"))
}

/// `mesa/<run_id>/sec-<n>` branch name for one section.
pub fn section_branch(run_id: &str, section: u32) -> String {
    format!("mesa/{}/sec-{}", safe_component(run_id), section)
}

fn safe_component(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if filtered.is_empty() {
        "run".to_owned()
    } else {
        filtered
    }
}

fn validate_worktree_path(path: &str) -> Result<&str, String> {
    if path.is_empty()
        || path.contains('\0')
        || path.split('/').any(|part| matches!(part, "." | ".."))
    {
        return Err(format!("unsafe worktree path: {path}"));
    }
    Ok(path)
}

/// Create an isolated worktree on a fresh section branch at `base_ref`.
pub fn create_worktree(
    ctx: &GitContext,
    repo_dir: &Path,
    worktree_dir: &Path,
    branch: &str,
    base_ref: &str,
) -> Result<(), String> {
    validate_ref_name(branch)?;
    validate_ref_name(base_ref)?;
    let guest = ctx.guest_path(worktree_dir);
    let path = validate_worktree_path(&guest)?;
    ctx.run(
        repo_dir,
        None,
        &["worktree", "add", "-b", branch, path, base_ref],
    )?;
    Ok(())
}

/// Store current HEAD at `refs/mesa/pre-merge/<run_id>` before merging.
pub fn save_pre_merge_checkpoint(
    ctx: &GitContext,
    repo_dir: &Path,
    run_id: &str,
) -> Result<String, String> {
    let sha = ctx
        .run(repo_dir, None, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned();
    if sha.is_empty() || !sha.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err("could not resolve HEAD for the pre-merge checkpoint".to_owned());
    }
    let reference = format!("refs/mesa/pre-merge/{}", safe_component(run_id));
    validate_ref_name(&reference)?;
    ctx.run(repo_dir, None, &["update-ref", &reference, &sha])?;
    Ok(sha)
}

/// Commit an agent's edits inside its throwaway section worktree.
///
/// `git add -A` is safe here: the worktree is isolated and holds no user files.
/// Returns `None` when the worktree is clean. Identity comes from `GitContext`.
pub fn commit_section_changes(
    ctx: &GitContext,
    worktree_repo: &Path,
    title: &str,
) -> Result<Option<String>, String> {
    let status = ctx.run(worktree_repo, None, &["status", "--porcelain"])?;
    if status.trim().is_empty() {
        return Ok(None);
    }
    let message = format!("mesa: section {title}");
    ctx.run(worktree_repo, None, &["add", "-A"])?;
    let staged = ctx.run(worktree_repo, None, &["diff", "--cached", "--name-only"])?;
    if staged.trim().is_empty() {
        return Ok(None);
    }
    ctx.run(worktree_repo, None, &["commit", "-m", message.as_str()])?;
    let sha = ctx
        .run(worktree_repo, None, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned();
    Ok(Some(sha))
}

/// Merge another section's branch into this section's own worktree. On a
/// conflict the worktree stays as it was.
pub fn take_in_branch(ctx: &GitContext, worktree_dir: &Path, branch: &str) -> Result<(), String> {
    validate_ref_name(branch)?;
    ctx.run(worktree_dir, None, &["merge", "--no-edit", branch])
        .map(|_| ())
        .inspect_err(|_| abort_merge(ctx, worktree_dir))
}

/// Merge a section branch with a plain git merge; never call a model.
pub fn merge_section_branch(
    ctx: &GitContext,
    repo_dir: &Path,
    worktree_dir: &Path,
    branch: &str,
    title: &str,
) -> Result<MergeOutcome, String> {
    validate_ref_name(branch)?;
    let message = format!("mesa: merge {title}");
    if let Err(err) = ctx.run(
        repo_dir,
        None,
        &["merge", "--no-ff", "-m", message.as_str(), branch],
    ) {
        return collect_conflict(ctx, repo_dir, err);
    }
    let sha = ctx
        .run(repo_dir, None, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned();
    remove_worktree(ctx, repo_dir, worktree_dir)?;
    ctx.run(repo_dir, None, &["branch", "-d", branch])?;
    Ok(MergeOutcome::Merged { commit_sha: sha })
}

/// Re-enter a section merge for the AI resolver and leave it in progress.
///
/// [`collect_conflict`] aborts the failed merge so the checkout stays clean
/// for retry/drop. The resolver needs the real conflict markers, so the
/// merge is replayed with `--no-commit` right before it is spawned. The
/// caller must finish with [`conclude_resolved_merge`] or [`abort_merge`].
/// Returns the unmerged paths.
pub fn begin_resolver_merge(
    ctx: &GitContext,
    repo_dir: &Path,
    branch: &str,
) -> Result<Vec<String>, String> {
    validate_ref_name(branch)?;
    // A stale half-finished merge would make the replay fail outright.
    let _ = ctx.run(repo_dir, None, &["merge", "--abort"]);
    let outcome = ctx.run(repo_dir, None, &["merge", "--no-ff", "--no-commit", branch]);
    let unmerged = unmerged_paths(ctx, repo_dir);
    if let Err(err) = outcome {
        if unmerged.is_empty() {
            let _ = ctx.run(repo_dir, None, &["merge", "--abort"]);
            return Err(err);
        }
    }
    Ok(unmerged)
}

/// Abort an in-progress merge, ignoring "no merge to abort".
pub fn abort_merge(ctx: &GitContext, repo_dir: &Path) {
    let _ = ctx.run(repo_dir, None, &["merge", "--abort"]);
}

fn unmerged_paths(ctx: &GitContext, repo_dir: &Path) -> Vec<String> {
    path_list(ctx, repo_dir, &["diff", "--name-only", "--diff-filter=U"])
}

/// What the last commit changed on its first parent.
fn changed_paths(ctx: &GitContext, repo_dir: &Path) -> Vec<String> {
    path_list(ctx, repo_dir, &["diff", "--name-only", "HEAD^1", "HEAD"])
}

fn path_list(ctx: &GitContext, repo_dir: &Path, args: &[&str]) -> Vec<String> {
    ctx.run(repo_dir, None, args)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|path| validate_tracked_path(path))
        .map(str::to_owned)
        .collect()
}

/// Whether `bytes` still contains a `<<<<<<<` … `>>>>>>>` conflict region.
fn has_conflict_markers(bytes: &[u8]) -> bool {
    let mut open = false;
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.starts_with(b"<<<<<<<") {
            open = true;
        } else if open && line.starts_with(b">>>>>>>") {
            return true;
        }
    }
    false
}

/// Conclude the merge the AI resolver just edited, without re-merging.
///
/// Verifies no conflict markers remain in the unmerged files, stages them,
/// requires the index to hold no unmerged entries, then finishes the
/// in-progress merge with `git commit --no-edit` and cleans up the section
/// worktree and branch. A resolver that committed the merge itself, although
/// it was told not to, has concluded it as well. On `Err` the merge is left in progress so the
/// caller decides whether to abort.
pub fn conclude_resolved_merge(
    ctx: &GitContext,
    repo_dir: &Path,
    worktree_dir: &Path,
    branch: &str,
) -> Result<MergeOutcome, String> {
    validate_ref_name(branch)?;
    let merging = ["rev-parse", "-q", "--verify", "MERGE_HEAD"];
    let committed = ctx.run(repo_dir, None, &merging).is_err();
    let unmerged = if committed {
        ctx.run(
            repo_dir,
            None,
            &["merge-base", "--is-ancestor", branch, "HEAD"],
        )
        .map_err(|_| "no merge in progress to conclude".to_owned())?;
        changed_paths(ctx, repo_dir)
    } else {
        unmerged_paths(ctx, repo_dir)
    };
    for path in &unmerged {
        // A resolver may delete a file (modify/delete conflicts): nothing
        // left on disk means no markers to find.
        if let Ok(bytes) = std::fs::read(repo_dir.join(path)) {
            if has_conflict_markers(&bytes) {
                return Err(format!("conflict markers remain in {path}"));
            }
        }
    }
    if !committed {
        if !unmerged.is_empty() {
            let mut args: Vec<&str> = vec!["add", "--"];
            args.extend(unmerged.iter().map(String::as_str));
            ctx.run(repo_dir, None, &args)?;
        }
        if !unmerged_paths(ctx, repo_dir).is_empty() {
            return Err("unmerged paths remain after staging".to_owned());
        }
        ctx.run(repo_dir, None, &["commit", "--no-edit"])?;
    }
    let sha = ctx
        .run(repo_dir, None, &["rev-parse", "HEAD"])?
        .trim()
        .to_owned();
    remove_worktree(ctx, repo_dir, worktree_dir)?;
    ctx.run(repo_dir, None, &["branch", "-d", branch])?;
    Ok(MergeOutcome::Merged { commit_sha: sha })
}

/// Capture unmerged paths and hunks, then abort while keeping branch/worktree.
fn collect_conflict(
    ctx: &GitContext,
    repo_dir: &Path,
    merge_error: String,
) -> Result<MergeOutcome, String> {
    let names = ctx
        .run(repo_dir, None, &["diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default();
    let diff = ctx
        .run(repo_dir, None, &["diff", "--no-color", "--unified=3"])
        .unwrap_or_default();
    let files: Vec<String> = names
        .lines()
        .map(str::trim)
        .filter(|path| validate_tracked_path(path))
        .map(str::to_owned)
        .collect();
    let hunks: Vec<String> = diff
        .lines()
        .take(MAX_HUNK_LINES)
        .map(str::to_owned)
        .collect();
    // Abort only after the conflict text has been captured in full.
    let _ = ctx.run(repo_dir, None, &["merge", "--abort"]);
    if files.is_empty() {
        return Err(merge_error);
    }
    Ok(MergeOutcome::Conflict { files, hunks })
}

/// Bounded working-tree diff for the reviewer stage (empty when clean).
///
/// Executor stages edit the main checkout directly, so its uncommitted
/// diff is the review surface. Output is capped at [`MAX_DIFF_LINES`].
///
/// Untracked files are invisible to `git diff HEAD`, so a section that
/// *created* a file (a new module, a new test) reviewed as an empty diff
/// even though real work landed. Intent-to-add (`git add -N`) every
/// untracked path first so new files appear as additions in the diff;
/// tracked/staged changes are untouched.
pub fn bounded_diff_text(ctx: &GitContext, repo_dir: &Path) -> Result<String, String> {
    // Intent-to-add needs guest paths relative to the repo root; the
    // shell script below runs `cd <guest-repo> && git add -N -- <path>…`.
    // Intent-to-add failures (e.g. a file that vanished between listing
    // and adding) must not fail the review — worst case a file is absent
    // from the diff, which is no worse than today.
    let untracked = ctx.run(
        repo_dir,
        None,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    );
    if let Ok(raw) = untracked {
        let paths: Vec<&str> = raw
            .split('\0')
            .filter(|path| !path.trim().is_empty())
            .collect();
        if !paths.is_empty() {
            let mut args: Vec<&str> = vec!["add", "-N", "--"];
            args.extend(paths);
            let _ = ctx.run(repo_dir, None, &args);
        }
    }
    let raw = ctx.run(
        repo_dir,
        None,
        &["diff", "--no-color", "--unified=3", "HEAD"],
    )?;
    Ok(cap_diff_lines(&raw))
}

/// Cap diff text at [`MAX_DIFF_LINES`] lines, marking truncation.
fn cap_diff_lines(raw: &str) -> String {
    let mut out = String::new();
    for (index, line) in raw.lines().enumerate() {
        if index >= MAX_DIFF_LINES {
            out.push_str("\n... (diff truncated)");
            break;
        }
        if index > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

/// Remove a section worktree from git's bookkeeping and disk.
pub fn remove_worktree(
    ctx: &GitContext,
    repo_dir: &Path,
    worktree_dir: &Path,
) -> Result<(), String> {
    let guest = ctx.guest_path(worktree_dir);
    let path = validate_worktree_path(&guest)?;
    ctx.run(repo_dir, None, &["worktree", "remove", "--force", path])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::shell::ShellLauncher;

    /// A real repository with one commit, and two sections that start from it.
    struct Repo {
        dir: tempfile::TempDir,
        git: GitContext,
    }

    impl Repo {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let shell = ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: Vec::new(),
            };
            let git = GitContext::new(shell, dir.path().to_path_buf());
            let repo = Self { dir, git };
            fs::create_dir(repo.main()).unwrap();
            repo.run(&["init", "-q"]);
            repo.write(&repo.main(), "file", "start\n");
            repo.run(&["add", "-A"]);
            repo.run(&["commit", "-q", "-m", "start"]);
            for number in [1, 2] {
                let branch = section_branch("run", number);
                create_worktree(
                    &repo.git,
                    &repo.main(),
                    &repo.section(number),
                    &branch,
                    "HEAD",
                )
                .unwrap();
            }
            repo
        }

        fn main(&self) -> PathBuf {
            self.dir.path().join("repo")
        }

        fn section(&self, number: u32) -> PathBuf {
            worktree_dir(self.dir.path(), "run", number)
        }

        fn run(&self, args: &[&str]) -> String {
            self.git.run(&self.main(), None, args).unwrap()
        }

        fn write(&self, dir: &Path, name: &str, text: &str) {
            fs::write(dir.join(name), text).unwrap();
        }

        /// The conflict of section 1 with the main checkout, replayed for a resolver.
        fn in_conflict() -> Self {
            let repo = Self::new();
            repo.write(&repo.section(1), "file", "section\n");
            commit_section_changes(&repo.git, &repo.section(1), "one").unwrap();
            repo.write(&repo.main(), "file", "main\n");
            repo.run(&["commit", "-q", "-a", "-m", "main"]);
            let branch = section_branch("run", 1);
            let files = begin_resolver_merge(&repo.git, &repo.main(), &branch).unwrap();
            assert_eq!(files, ["file"]);
            repo
        }

        fn conclude(&self) -> Result<MergeOutcome, String> {
            let branch = section_branch("run", 1);
            conclude_resolved_merge(&self.git, &self.main(), &self.section(1), &branch)
        }
    }

    #[test]
    fn a_section_builds_on_the_files_of_the_one_before() {
        let repo = Repo::new();
        repo.write(&repo.section(1), "new.rs", "fn new() {}\n");
        commit_section_changes(&repo.git, &repo.section(1), "one").unwrap();
        let branch = section_branch("run", 1);
        take_in_branch(&repo.git, &repo.section(2), &branch).unwrap();
        let there = fs::read_to_string(repo.section(2).join("new.rs"));
        assert_eq!(there.unwrap(), "fn new() {}\n");

        // Both land in the main checkout, one after the other.
        repo.write(&repo.section(2), "new.rs", "fn new() {}\nfn more() {}\n");
        commit_section_changes(&repo.git, &repo.section(2), "two").unwrap();
        for number in [1, 2] {
            let branch = section_branch("run", number);
            let dir = repo.section(number);
            let merged = merge_section_branch(&repo.git, &repo.main(), &dir, &branch, "it");
            assert!(matches!(merged, Ok(MergeOutcome::Merged { .. })));
        }
        let landed = fs::read_to_string(repo.main().join("new.rs")).unwrap();
        assert_eq!(landed, "fn new() {}\nfn more() {}\n");
    }

    #[test]
    fn a_section_that_cannot_take_in_another_stays_as_it_was() {
        let repo = Repo::new();
        for (number, text) in [(1, "one\n"), (2, "two\n")] {
            repo.write(&repo.section(number), "file", text);
            commit_section_changes(&repo.git, &repo.section(number), text).unwrap();
        }
        let own = repo.section(2);
        assert!(take_in_branch(&repo.git, &own, &section_branch("run", 1)).is_err());
        assert_eq!(fs::read_to_string(own.join("file")).unwrap(), "two\n");
        let status = repo.git.run(&own, None, &["status", "--porcelain"]);
        assert_eq!(status.unwrap(), "");
    }

    #[test]
    fn a_resolved_merge_is_concluded_whoever_commits_it() {
        for commits_itself in [false, true] {
            let repo = Repo::in_conflict();
            repo.write(&repo.main(), "file", "both\n");
            if commits_itself {
                repo.run(&["commit", "-q", "-a", "--no-edit"]);
            }
            let concluded = repo.conclude();
            assert!(matches!(concluded, Ok(MergeOutcome::Merged { .. })));
            assert_eq!(repo.run(&["show", "HEAD:file"]), "both");
            assert!(!repo.section(1).exists());
        }
    }

    #[test]
    fn a_merge_with_markers_in_it_is_no_solution() {
        for commits_itself in [false, true] {
            let repo = Repo::in_conflict();
            if commits_itself {
                repo.run(&["commit", "-q", "-a", "--no-edit"]);
            }
            assert!(repo.conclude().unwrap_err().contains("markers remain"));
        }
        let repo = Repo::in_conflict();
        abort_merge(&repo.git, &repo.main());
        assert!(repo
            .conclude()
            .unwrap_err()
            .contains("no merge in progress"));
    }

    #[test]
    fn worktree_layout_is_stable_and_sanitized() {
        let root = Path::new("/data/user/0/com.thamir.mesa/files/workspace");
        assert_eq!(
            worktree_dir(root, "run-1", 0),
            root.join(".mesa-worktrees/run-1/sec-0")
        );
        assert_eq!(section_branch("run-1", 2), "mesa/run-1/sec-2");
        assert_eq!(safe_component("a/b c"), "a_b_c");
        assert_eq!(safe_component(""), "run");
    }

    #[test]
    fn diff_cap_bounds_lines_and_marks_truncation() {
        let raw = (0..600)
            .map(|n| format!("line{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let capped = cap_diff_lines(&raw);
        assert_eq!(capped.lines().count(), 513);
        assert!(capped.ends_with("... (diff truncated)"));
        assert_eq!(cap_diff_lines("a\nb"), "a\nb");
    }

    #[test]
    fn conflict_marker_scan_needs_an_open_and_close() {
        assert!(has_conflict_markers(
            b"a\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> br\n"
        ));
        assert!(!has_conflict_markers(b"Title\n=======\nbody\n"));
        assert!(!has_conflict_markers(b"<<<<<<< unterminated\n"));
        assert!(!has_conflict_markers(&[0xff, 0x00, b'\n', 0xfe]));
    }
}
