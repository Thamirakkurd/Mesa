//! Checkpoint snapshots and deterministic commit helpers for guest git repos.
//!
//! Every git invocation is executed inside the configured PRoot guest through
//! [`GitContext`]; there is no host `git` on Android. User-provided strings are
//! shell-quoted before they enter the short-lived script and never reach a log.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::{error_detail, strip_exit_marker};
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::util::shell::shell_quote;

/// Guest execution context shared by checkpoint and section-worktree helpers.
#[derive(Clone, Debug)]
pub struct GitContext {
    launcher: ShellLauncher,
    workspace: PathBuf,
}

impl GitContext {
    /// Bind `workspace` at `/workspace` in the guest and run git via `launcher`.
    pub fn new(launcher: ShellLauncher, workspace: PathBuf) -> Self {
        Self {
            launcher,
            workspace,
        }
    }

    /// Host workspace root that is bind-mounted at `/workspace` in the guest.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Path of `path` as seen by the guest shell.
    pub fn guest_path(&self, path: &Path) -> String {
        match &self.launcher {
            ShellLauncher::Proot { .. } => {
                let relative = path
                    .strip_prefix(&self.workspace)
                    .unwrap_or(path)
                    .to_string_lossy()
                    .trim_start_matches('/')
                    .to_owned();
                if relative.is_empty() {
                    "/workspace".to_owned()
                } else {
                    format!("/workspace/{relative}")
                }
            }
            ShellLauncher::Direct { .. } => path.to_string_lossy().into_owned(),
        }
    }

    /// Run one git command in the guest and return its UTF-8 stdout.
    pub(crate) fn run(
        &self,
        repo_dir: &Path,
        index: Option<&str>,
        args: &[&str],
    ) -> Result<String, String> {
        self.run_inner(repo_dir, index, args, None)
    }

    /// Content fingerprint of all uncommitted work in `repo_dir`: the
    /// tracked diff against `HEAD` plus every untracked, non-ignored file
    /// (name and content). The `HEAD` SHA is included, so a commit also changes it.
    /// Equal fingerprints mean nothing was written.
    pub(crate) fn worktree_fingerprint(&self, repo_dir: &Path) -> Result<String, String> {
        // The HEAD SHA is part of the fingerprint so a stage that commits its
        // own edits (clean tree, new HEAD) still counts as having written.
        // An unborn branch has no HEAD; that simply hashes as empty.
        let head = self
            .run(repo_dir, None, &["rev-parse", "--verify", "-q", "HEAD"])
            .unwrap_or_default();
        let tracked = self.run_inner(
            repo_dir,
            None,
            &["diff", "HEAD", "--no-color", "--binary"],
            Some(" | git hash-object --stdin"),
        )?;
        let names = self.run(
            repo_dir,
            None,
            &["ls-files", "-z", "--others", "--exclude-standard"],
        )?;
        let contents = if names.is_empty() {
            String::new()
        } else {
            self.run_inner(
                repo_dir,
                None,
                &["ls-files", "-z", "--others", "--exclude-standard"],
                Some(" | xargs -0 git hash-object --"),
            )?
        };
        let mut hasher = Sha256::new();
        for part in [&head, &tracked, &names, &contents] {
            hasher.update(part.trim().as_bytes());
            hasher.update([0u8]);
        }
        Ok(format!("{:x}", hasher.finalize()))
    }

    /// Like [`Self::run`], but the guest truncates stdout to `max_bytes`
    /// before it crosses back to the host, bounding allocation on huge diffs.
    pub(crate) fn run_capped(
        &self,
        repo_dir: &Path,
        args: &[&str],
        max_bytes: usize,
    ) -> Result<String, String> {
        let pipe = format!(" | head -c {max_bytes}");
        self.run_inner(repo_dir, None, args, Some(&pipe))
    }

    fn run_inner(
        &self,
        repo_dir: &Path,
        index: Option<&str>,
        args: &[&str],
        pipe: Option<&str>,
    ) -> Result<String, String> {
        let label = args.first().copied().unwrap_or("");
        let guest = self.guest_path(repo_dir);
        let options = LaunchOptions {
            no_seccomp: false,
            cols: 80,
            rows: 24,
            workspace: Some(self.workspace.clone()),
            // Mount the full workspace root (`/workspace`) so git worktree
            // commands running from `/workspace/<project>` and commands
            // running from `/workspace/.mesa-worktrees/<run>/sec-<n>` always
            // see the exact same host filesystem; `git_script` runs `cd`.
            // A linked-worktree checkout (`.git` is a *file* there) also
            // works under this mount: its `gitdir:` pointer resolves to a
            // path inside the same `/workspace` mount.
            guest_cwd: Some("/workspace".to_owned()),
            exec: None,
            extra_env: Vec::new(),
        };
        let plan = build_exec_plan(&self.launcher, &options).map_err(|err| err.to_string())?;
        let script = git_script(&guest, args, pipe);
        let mut command = plan.into_std_command(&["-c", &script]);
        command.env("GIT_TERMINAL_PROMPT", "0");
        command.env("GIT_AUTHOR_NAME", "Mesa");
        command.env("GIT_AUTHOR_EMAIL", "mesa@localhost");
        command.env("GIT_COMMITTER_NAME", "Mesa");
        command.env("GIT_COMMITTER_EMAIL", "mesa@localhost");
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        decode_git_output(label, command.output().map_err(|err| err.to_string())?)
    }
}

/// Render a guest shell script that reports git's real exit code in-band.
fn git_script(repo: &str, args: &[&str], pipe: Option<&str>) -> String {
    let mut command = vec!["git".to_owned()];
    command.extend(args.iter().copied().map(shell_quote));
    let command = format!("{}{}", command.join(" "), pipe.unwrap_or_default());
    format!(
        "set +e\ncd {repo}\n\
         if [ $? -ne 0 ]; then code=1; else {command}; code=$?; fi\n\
         printf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        repo = shell_quote(repo),
        command = command,
    )
}

/// Decode stdout as data and stderr as a bounded, non-secret failure detail.
fn decode_git_output(label: &str, output: Output) -> Result<String, String> {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let (clean, code) = strip_exit_marker(&stdout);
    if code == Some(0) {
        return Ok(clean);
    }
    let detail = error_detail(&stderr)
        .or_else(|| error_detail(&clean))
        .unwrap_or_else(|| {
            let fallback = if clean.is_empty() { &stderr } else { &clean };
            fallback.trim().chars().take(400).collect()
        });
    Err(format!("git {label} failed: {detail}"))
}

/// Build a unique disposable index path for `repo_dir`.
///
/// A normal checkout has `.git` as a directory, so the index lives at
/// `<repo>/.git/mesa-index-…`. A linked worktree instead has `.git` as a
/// *file* (`gitdir: …/main/.git/worktrees/<name>`): joining onto it would
/// produce `<worktree>/.git/mesa-index-…`, whose parent is a file, so git
/// fails outright. Resolve the real gitdir first (`--git-dir` prints it
/// relative to the worktree root for linked worktrees) and fall back to
/// the plain `.git` directory when that fails.
fn temp_index_path(ctx: &GitContext, repo_dir: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("mesa-index-{}-{counter}-{nanos}", std::process::id());
    let git_dir = ctx
        .run(repo_dir, None, &["rev-parse", "--git-dir"])
        .ok()
        .and_then(|raw| resolve_git_dir(ctx.workspace(), repo_dir, raw.trim()))
        .or_else(|| gitdir_from_dot_git_file(ctx.workspace(), repo_dir))
        .unwrap_or_else(|| repo_dir.join(".git"));
    git_dir.join(name)
}

/// Map a guest path (`/workspace/...`) onto the host workspace root.
fn guest_to_host(workspace: &Path, guest: &Path) -> Option<PathBuf> {
    let rest = guest.strip_prefix("/workspace").ok()?;
    Some(workspace.join(rest))
}

/// Turn the guest-side output of `git rev-parse --git-dir` into an existing
/// *host* directory: relative paths hang off `repo_dir`, absolute guest paths
/// are translated through the workspace bind, and plain host paths are kept.
fn resolve_git_dir(workspace: &Path, repo_dir: &Path, raw: &str) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Some(repo_dir.join(path)).filter(|dir| dir.is_dir());
    }
    guest_to_host(workspace, &path)
        .filter(|dir| dir.is_dir())
        .or_else(|| Some(path).filter(|dir| dir.is_dir()))
}

/// Fallback when git cannot be asked: read `<repo>/.git` as a `gitdir:` file
/// (linked worktrees) or accept it when it is already a directory.
fn gitdir_from_dot_git_file(workspace: &Path, repo_dir: &Path) -> Option<PathBuf> {
    let dot_git = repo_dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let target = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    if target.is_empty() {
        return None;
    }
    let path = PathBuf::from(target);
    if path.is_absolute() {
        guest_to_host(workspace, &path)
            .filter(|dir| dir.is_dir())
            .or_else(|| Some(path).filter(|dir| dir.is_dir()))
    } else {
        Some(repo_dir.join(path)).filter(|dir| dir.is_dir())
    }
}

/// Remove the temporary index on every exit path, including errors and panics.
struct TempIndex(PathBuf);

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Reject anything outside `[A-Za-z0-9._/-]`, empty segments and dot segments.
pub(crate) fn validate_ref_name(ref_name: &str) -> Result<(), String> {
    let safe = !ref_name.is_empty()
        && !ref_name.starts_with('-')
        && !ref_name
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.'))
        && ref_name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '/' | '-'));
    if safe {
        Ok(())
    } else {
        Err(format!("unsafe checkpoint ref name: {ref_name}"))
    }
}

/// Reject paths that could escape the repository or target git internals.
pub(crate) fn validate_tracked_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.starts_with(".git/")
        && !path.split('/').any(|part| part == ".." || part.is_empty())
}

/// Snapshot the working tree into a commit and store it under a checkpoint ref.
pub fn capture_tree_snapshot(
    ctx: &GitContext,
    repo_dir: &Path,
    ref_name: &str,
) -> Result<String, String> {
    if !repo_dir.join(".git").exists() {
        return Err(format!("not a git repository: {}", repo_dir.display()));
    }
    validate_ref_name(ref_name)?;
    capture_tree(ctx, repo_dir, ref_name)
}

fn capture_tree(ctx: &GitContext, repo_dir: &Path, ref_name: &str) -> Result<String, String> {
    let index = TempIndex(temp_index_path(ctx, repo_dir));
    let guest_index = ctx.guest_path(&index.0);
    ctx.run(repo_dir, Some(&guest_index), &["add", "-A"])?;
    let tree = ctx.run(repo_dir, Some(&guest_index), &["write-tree"])?;
    let parent = ctx
        .run(repo_dir, None, &["rev-parse", "--verify", "HEAD"])
        .ok()
        .map(|sha| sha.trim().to_owned());
    let mut args = vec!["commit-tree", tree.trim(), "-m", "mesa checkpoint"];
    if let Some(parent) = parent.as_deref() {
        args.extend_from_slice(&["-p", parent]);
    }
    let sha = ctx.run(repo_dir, None, &args)?.trim().to_owned();
    let reference = format!("refs/mesa/checkpoints/{ref_name}");
    ctx.run(
        repo_dir,
        None,
        &["update-ref", reference.as_str(), sha.as_str()],
    )?;
    Ok(sha)
}

/// Sum the per-file counts between two checkpoints.
pub fn diff_stats(
    ctx: &GitContext,
    repo_dir: &Path,
    pre_ref: &str,
    post_ref: &str,
) -> Result<DiffStats, String> {
    validate_ref_name(pre_ref)?;
    validate_ref_name(post_ref)?;
    let raw = ctx.run(
        repo_dir,
        None,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--numstat",
            "-z",
            pre_ref,
            post_ref,
        ],
    )?;
    Ok(parse_numstat(&raw))
}

/// Totals and paths reported by `git diff --numstat`.
#[derive(Default)]
pub struct DiffStats {
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub file_paths: Vec<String>,
}

/// Parse `add<TAB>delete<TAB>path` records from `git diff --numstat -z`:
/// one record per file, NUL-terminated, so paths containing spaces or
/// non-ASCII bytes survive without C-quoting (the line-based format
/// quotes them and the old `.trim()` cropped the quotes). Binary lines
/// (`-\t-\t...`) count as zero.
pub fn parse_numstat(raw: &str) -> DiffStats {
    let mut stats = DiffStats::default();
    let mut tokens = raw.split('\0');
    while let Some(record) = tokens.next() {
        let mut fields = record.splitn(3, '\t');
        let added = fields.next().unwrap_or("");
        let deleted = fields.next().unwrap_or("");
        let inline_path = fields.next();
        // `-z` output is never C-quoted and records never carry leading
        // or trailing separators, so the path is used verbatim: a file
        // whose name genuinely starts with a space must survive.
        let path = match inline_path {
            Some("") => {
                // Rename/copy under `-z`: `add\tdel\t\0old\0new\0`. The
                // stat record has an empty path and the two paths follow as
                // their own NUL-terminated tokens; the new path is the one
                // git add/commit needs.
                let _old = tokens.next();
                match tokens.next() {
                    Some(new) if !new.is_empty() => new.to_owned(),
                    _ => continue,
                }
            }
            Some(path) => normalize_numstat_path(path),
            None => continue,
        };
        let added = added.parse::<u32>().unwrap_or(0);
        let deleted = deleted.parse::<u32>().unwrap_or(0);
        stats.files_changed = stats.files_changed.saturating_add(1);
        stats.insertions = stats.insertions.saturating_add(added);
        stats.deletions = stats.deletions.saturating_add(deleted);
        stats.file_paths.push(path);
    }
    stats
}

/// Resolve a `--numstat` rename (`old => new`, possibly brace-compressed
/// `dir/{old => new}/file`) to the destination path git add/commit needs.
fn normalize_numstat_path(path: &str) -> String {
    let Some((before, after)) = path.split_once(" => ") else {
        return path.to_owned();
    };
    if let Some((head, _)) = before.split_once('{') {
        let mut parts = after.splitn(2, '}');
        let new_inner = parts.next().unwrap_or_default();
        let rest = parts.next().unwrap_or_default();
        return format!("{head}{new_inner}{rest}");
    }
    after.to_owned()
}

/// Load a bounded unified diff between two checkpoints.
pub fn load_unified_diff(
    ctx: &GitContext,
    repo_dir: &Path,
    pre_ref: &str,
    post_ref: &str,
) -> Result<Vec<DiffFile>, String> {
    const MAX_BYTES: usize = 256 * 1024;
    validate_ref_name(pre_ref)?;
    validate_ref_name(post_ref)?;
    let raw = ctx.run_capped(
        repo_dir,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "-z",
            "--unified=3",
            "--no-color",
            pre_ref,
            post_ref,
        ],
        MAX_BYTES + 1,
    )?;
    let (capped, bounded) = truncate_at_char_boundary(&raw, MAX_BYTES);
    let mut files = parse_unified_diff(bounded);
    let last = if capped { files.last_mut() } else { None };
    if let Some(last) = last {
        last.truncated = true;
    }
    Ok(files)
}

/// One file section from a unified diff, including its individual hunks.
#[derive(Clone, Default)]
pub struct DiffFile {
    pub path: String,
    pub status: String,
    pub insertions: u32,
    pub deletions: u32,
    pub hunks: Vec<String>,
    pub truncated: bool,
}

/// Truncate at a UTF-8 character boundary, reporting whether clipping occurred.
fn truncate_at_char_boundary(text: &str, limit: usize) -> (bool, &str) {
    if text.len() <= limit {
        return (false, text);
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (true, &text[..end])
}

/// Split raw unified diff text into per-file records with hunk blocks.
pub fn parse_unified_diff(raw: &str) -> Vec<DiffFile> {
    let mut files = Vec::new();
    let mut current: Option<DiffFile> = None;
    let mut in_hunk = false;
    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            if let Some(file) = current.take() {
                files.push(file);
            }
            let mut file = DiffFile::default();
            // Fallback path for binary diffs, which carry no ---/+++ lines.
            if let Some(last) = line.split_whitespace().last() {
                file.path = strip_ab(last);
            }
            current = Some(file);
            in_hunk = false;
            continue;
        }
        let Some(file) = current.as_mut() else {
            continue;
        };
        if line.starts_with("@@") {
            file.hunks.push(line.to_owned());
            in_hunk = true;
            continue;
        }
        if !in_hunk {
            parse_file_header(file, line);
            continue;
        }
        if let Some(hunk) = file.hunks.last_mut() {
            hunk.push('\n');
            hunk.push_str(line);
        }
        if line.starts_with('+') {
            file.insertions = file.insertions.saturating_add(1);
        } else if line.starts_with('-') {
            file.deletions = file.deletions.saturating_add(1);
        }
    }
    if let Some(file) = current {
        files.push(file);
    }
    files
}

/// Consume the `---`/`+++` lines that precede a file's first hunk.
fn parse_file_header(file: &mut DiffFile, line: &str) {
    if line.starts_with("Binary files ") {
        file.status = "binary".to_owned();
    } else if let Some(value) = line.strip_prefix("--- ") {
        if value == "/dev/null" {
            file.status = "added".to_owned();
            return;
        }
        if file.status.is_empty() {
            file.status = "modified".to_owned();
        }
        if file.path.is_empty() {
            file.path = strip_ab(value);
        }
    } else if let Some(value) = line.strip_prefix("+++ ") {
        if value == "/dev/null" {
            file.status = "deleted".to_owned();
        } else {
            file.path = strip_ab(value);
            if file.status.is_empty() {
                file.status = "modified".to_owned();
            }
        }
    }
}

fn strip_ab(value: &str) -> String {
    value
        .strip_prefix("a/")
        .or_else(|| value.strip_prefix("b/"))
        .unwrap_or(value)
        .to_owned()
}

/// Build a short, stable commit message from a prompt hint and change counts.
pub fn deterministic_commit_message(
    prompt_hint: &str,
    files: &[String],
    insertions: u32,
    deletions: u32,
) -> String {
    let collapsed = prompt_hint.split_whitespace().collect::<Vec<_>>().join(" ");
    let snippet: String = collapsed.chars().take(72).collect();
    format!(
        "mesa: {snippet} ({} files, +{insertions}/-{deletions})",
        files.len()
    )
}

/// Commit only the turn's paths, returning the new HEAD, or `None` when clean.
///
/// An empty or unsafe path list is a deliberate no-op: it is never safe to fall
/// back to `git add -A`, which would sweep the user's own uncommitted changes.
pub fn auto_commit_changes(
    ctx: &GitContext,
    repo_dir: &Path,
    message: &str,
    paths: &[String],
) -> Result<Option<String>, String> {
    let scoped: Vec<&str> = paths
        .iter()
        .map(String::as_str)
        .filter(|path| validate_tracked_path(path))
        .collect();
    if scoped.is_empty() {
        return Ok(None);
    }
    let status = scoped_args(&["status", "--porcelain", "-z", "--"], &scoped);
    if ctx.run(repo_dir, None, &status)?.trim().is_empty() {
        return Ok(None);
    }
    let add = scoped_args(&["add", "-A", "--"], &scoped);
    ctx.run(repo_dir, None, &add)?;
    // A pathspec on `commit` ignores any unrelated changes the user had staged.
    let commit = scoped_args(&["commit", "-m", message, "--"], &scoped);
    ctx.run(repo_dir, None, &commit)?;
    let sha = ctx.run(repo_dir, None, &["rev-parse", "HEAD"])?;
    Ok(Some(sha.trim().to_owned()))
}

fn scoped_args<'a>(prefix: &[&'a str], paths: &[&'a str]) -> Vec<&'a str> {
    let mut args = prefix.to_vec();
    args.extend_from_slice(paths);
    args
}

/// Restore tracked files from `pre_ref` and delete files added after it.
pub fn revert_to_checkpoint(
    ctx: &GitContext,
    repo_dir: &Path,
    pre_ref: &str,
    post_ref: &str,
) -> Result<(), String> {
    validate_ref_name(pre_ref)?;
    validate_ref_name(post_ref)?;
    // `--worktree` leaves the user's index untouched; `checkout <ref> -- .`
    // would stage previously-untracked files.
    let source = format!("--source={pre_ref}");
    ctx.run(
        repo_dir,
        None,
        &["restore", source.as_str(), "--worktree", "--", "."],
    )?;
    let added = ctx.run(
        repo_dir,
        None,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "-z",
            "--diff-filter=A",
            pre_ref,
            post_ref,
        ],
    )?;
    for path in added.split('\0') {
        let path = path.trim();
        if !validate_tracked_path(path) {
            continue;
        }
        match fs::remove_file(repo_dir.join(path)) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("failed to remove {path}: {err}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use tempfile::tempdir;

    use super::{
        auto_commit_changes, capture_tree_snapshot, deterministic_commit_message, diff_stats,
        gitdir_from_dot_git_file, load_unified_diff, parse_numstat, parse_unified_diff,
        resolve_git_dir, revert_to_checkpoint, GitContext,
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
}
