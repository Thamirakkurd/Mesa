//! Checkpoint snapshots and deterministic commit helpers for guest git repos.
//!
//! Every git invocation is executed inside the configured PRoot guest through
//! [`GitContext`]; there is no host `git` on Android. User-provided strings are
//! shell-quoted before they enter the short-lived script and never reach a log.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::{error_detail, strip_exit_marker};
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::util::process::output_within;
use crate::util::shell::shell_quote;

/// A git command that takes longer than this is stuck.
const GIT_LIMIT: Duration = Duration::from_secs(120);

/// Structured error returned by [`GitContext::run_with_options`] so callers
/// can distinguish an unavailable shell/git launcher from a git or hook error.
#[derive(Debug, Clone)]
pub(crate) enum GitRunError {
    LauncherUnavailable(String),
    CommandFailed { code: i32, detail: String },
}

impl std::fmt::Display for GitRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LauncherUnavailable(detail) => write!(f, "{detail}"),
            Self::CommandFailed { detail, .. } => write!(f, "{detail}"),
        }
    }
}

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

    /// `true` when git runs inside the PRoot guest, so absolute paths it prints
    /// (`/workspace/...`) are guest paths that must be translated to host paths.
    pub(crate) fn maps_guest_paths(&self) -> bool {
        matches!(self.launcher, ShellLauncher::Proot { .. })
    }

    /// Path of `path` as seen by the guest shell.
    pub fn guest_path(&self, path: &Path) -> String {
        match &self.launcher {
            ShellLauncher::Proot { .. } => {
                let rel_buf = path
                    .strip_prefix(&self.workspace)
                    .ok()
                    .map(Path::to_path_buf)
                    .or_else(|| {
                        let canon_ws = self.workspace.canonicalize().ok()?;
                        let canon_path = path.canonicalize().ok()?;
                        canon_path
                            .strip_prefix(&canon_ws)
                            .ok()
                            .map(Path::to_path_buf)
                    });
                let relative = rel_buf
                    .as_deref()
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

    fn build_git_command(
        &self,
        script: &str,
        index: Option<&str>,
        preserve_identity: bool,
    ) -> Result<std::process::Command, String> {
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
        let mut command = plan.into_std_command(&["-c", script]);
        command.env("GIT_TERMINAL_PROMPT", "0");
        if preserve_identity {
            command.env("GIT_LITERAL_PATHSPECS", "1");
        } else {
            command.env("GIT_AUTHOR_NAME", "Mesa");
            command.env("GIT_AUTHOR_EMAIL", "mesa@localhost");
            command.env("GIT_COMMITTER_NAME", "Mesa");
            command.env("GIT_COMMITTER_EMAIL", "mesa@localhost");
        }
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        Ok(command)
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
        let script = git_script(&guest, args, pipe);
        let mut command = self.build_git_command(&script, index, false)?;
        let output = output_within(&mut command, GIT_LIMIT).map_err(|err| err.to_string())?;
        decode_git_output(label, output)
    }

    /// Run several commands in `repo_dir` as one program: every start of the guest costs time.
    fn run_steps(&self, repo_dir: &Path, label: &str, steps: &str) -> Result<String, String> {
        let script = script_in(&self.guest_path(repo_dir), &format!("(\n{steps})"));
        let mut command = self.build_git_command(&script, None, false)?;
        let output = output_within(&mut command, GIT_LIMIT).map_err(|err| err.to_string())?;
        decode_git_output(label, output)
    }

    /// Run one git command with optional raw stdin bytes and optional
    /// preservation of the repository's configured author/committer identity.
    pub(crate) fn run_with_options(
        &self,
        repo_dir: &Path,
        index: Option<&str>,
        args: &[&str],
        stdin: Option<&[u8]>,
        preserve_identity: bool,
    ) -> Result<String, GitRunError> {
        crate::shell::launch::prepare_launch(&self.launcher)
            .map_err(GitRunError::LauncherUnavailable)?;
        let label = args.first().copied().unwrap_or("");
        let guest = self.guest_path(repo_dir);
        let script = git_script(&guest, args, None);
        let mut command = self
            .build_git_command(&script, index, preserve_identity)
            .map_err(GitRunError::LauncherUnavailable)?;
        let (stdout, stderr) = if let Some(input) = stdin {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = command
                .spawn()
                .map_err(|err| GitRunError::LauncherUnavailable(err.to_string()))?;
            let mut child_in = child.stdin.take();
            let mut child_out = child.stdout.take();
            let mut child_err = child.stderr.take();
            let (out_buf, err_buf) = std::thread::scope(|scope| {
                let write_handle = scope.spawn(move || {
                    if let Some(mut pipe_in) = child_in.take() {
                        let _ = pipe_in.write_all(input);
                    }
                });
                let err_handle = scope.spawn(move || {
                    let mut buf = Vec::new();
                    if let Some(mut pipe_err) = child_err.take() {
                        let _ = pipe_err.read_to_end(&mut buf);
                    }
                    buf
                });
                let mut out_buf = Vec::new();
                if let Some(mut pipe_out) = child_out.take() {
                    let _ = pipe_out.read_to_end(&mut out_buf);
                }
                let _ = write_handle.join();
                let err_buf = err_handle.join().unwrap_or_default();
                (out_buf, err_buf)
            });
            let _ = child.wait();
            (out_buf, err_buf)
        } else {
            command.stdin(Stdio::null());
            let output = command
                .output()
                .map_err(|err| GitRunError::LauncherUnavailable(err.to_string()))?;
            (output.stdout, output.stderr)
        };
        decode_git_result(label, &stdout, &stderr)
    }

    /// Spawn `git update-ref -m <reflog> --stdin` with piped stdin, stdout and
    /// stderr so the caller can drive a live transaction (`start`, `prepare`,
    /// `commit`/`abort`) with a two-way handshake. The caller owns the child and
    /// must wrap it in [`super::ref_session::RefSession`], which bounds every wait
    /// and cleans the child up on every exit path.
    pub(crate) fn spawn_update_ref_stdin(
        &self,
        repo_dir: &Path,
        reflog: &str,
    ) -> Result<std::process::Child, GitRunError> {
        crate::shell::launch::prepare_launch(&self.launcher)
            .map_err(GitRunError::LauncherUnavailable)?;
        let guest = self.guest_path(repo_dir);
        let script = git_script(&guest, &["update-ref", "-m", reflog, "--stdin"], None);
        let mut command = self
            .build_git_command(&script, None, true)
            .map_err(GitRunError::LauncherUnavailable)?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
            .spawn()
            .map_err(|err| GitRunError::LauncherUnavailable(err.to_string()))
    }

    /// Stream `git cat-file blob <oid>` without holding the blob in memory
    /// and return its exact byte length and SHA-256 digest.
    pub(crate) fn read_blob_sha256(
        &self,
        repo_dir: &Path,
        oid: &str,
    ) -> Result<(u64, [u8; 32]), GitRunError> {
        crate::shell::launch::prepare_launch(&self.launcher)
            .map_err(GitRunError::LauncherUnavailable)?;
        let guest = self.guest_path(repo_dir);
        let script = format!(
            "set +e\ncd {repo}\n\
             if [ $? -ne 0 ]; then code=1; else git cat-file blob {oid}; code=$?; fi\n\
             printf '\\n@@MESA_EXIT %d\\n' \"$code\" >&2\n",
            repo = shell_quote(&guest),
            oid = shell_quote(oid),
        );
        let mut command = self
            .build_git_command(&script, None, true)
            .map_err(GitRunError::LauncherUnavailable)?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .map_err(|err| GitRunError::LauncherUnavailable(err.to_string()))?;
        let mut child_out = child.stdout.take();
        let mut child_err = child.stderr.take();
        let (hash_res, err_buf) = std::thread::scope(|scope| {
            let err_handle = scope.spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut pipe_err) = child_err.take() {
                    let _ = pipe_err.read_to_end(&mut buf);
                }
                buf
            });
            let mut hasher = Sha256::new();
            let mut total: u64 = 0;
            let mut chunk = [0u8; 64 * 1024];
            let read_res = if let Some(mut pipe_out) = child_out.take() {
                loop {
                    match pipe_out.read(&mut chunk) {
                        Ok(0) => break Ok(()),
                        Ok(n) => {
                            total = total.saturating_add(n as u64);
                            hasher.update(&chunk[..n]);
                        }
                        Err(err) => break Err(err),
                    }
                }
            } else {
                Ok(())
            };
            let err_buf = err_handle.join().unwrap_or_default();
            (
                read_res.map(|()| (total, hasher.finalize().into())),
                err_buf,
            )
        });
        let _ = child.wait();
        let stderr = String::from_utf8_lossy(&err_buf).into_owned();
        let (clean_err, code) = strip_exit_marker(&stderr);
        match code {
            Some(0) => hash_res.map_err(|err| GitRunError::CommandFailed {
                code: 1,
                detail: format!("failed reading blob {oid}: {err}"),
            }),
            None => Err(GitRunError::LauncherUnavailable(if clean_err.is_empty() {
                format!("guest shell exited without status while reading blob {oid}")
            } else {
                clean_err
            })),
            Some(127) => Err(GitRunError::LauncherUnavailable(if clean_err.is_empty() {
                "git binary is unavailable in guest".to_owned()
            } else {
                clean_err
            })),
            Some(code) => {
                let detail = error_detail(&clean_err).unwrap_or_else(|| {
                    if clean_err.is_empty() {
                        format!("git cat-file blob {oid} exited with code {code}")
                    } else {
                        clean_err.chars().take(400).collect()
                    }
                });
                Err(GitRunError::CommandFailed { code, detail })
            }
        }
    }
}

/// Render a guest shell script that reports git's real exit code in-band.
fn git_script(repo: &str, args: &[&str], pipe: Option<&str>) -> String {
    let mut command = vec!["git".to_owned()];
    command.extend(args.iter().copied().map(shell_quote));
    let command = format!("{}{}", command.join(" "), pipe.unwrap_or_default());
    script_in(repo, &command)
}

/// Run `command` in `repo` and print its real exit code at the end.
fn script_in(repo: &str, command: &str) -> String {
    format!(
        "set +e\ncd {repo}\n\
         if [ $? -ne 0 ]; then code=1; else {command}; code=$?; fi\n\
         printf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        repo = shell_quote(repo),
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

/// Decode guest git output into a typed launcher-vs-command error.
fn decode_git_result(label: &str, stdout: &[u8], stderr: &[u8]) -> Result<String, GitRunError> {
    let stdout = String::from_utf8_lossy(stdout).into_owned();
    let stderr = String::from_utf8_lossy(stderr).into_owned();
    let (clean, code) = strip_exit_marker(&stdout);
    match code {
        Some(0) => Ok(clean),
        None => {
            let detail = error_detail(&stderr)
                .or_else(|| error_detail(&clean))
                .unwrap_or_else(|| {
                    let fallback = if stderr.trim().is_empty() {
                        &clean
                    } else {
                        &stderr
                    };
                    fallback.trim().chars().take(400).collect()
                });
            Err(GitRunError::LauncherUnavailable(if detail.is_empty() {
                format!("guest shell exited without status while running git {label}")
            } else {
                detail
            }))
        }
        Some(127) => {
            let detail =
                error_detail(&stderr).unwrap_or_else(|| stderr.trim().chars().take(400).collect());
            Err(GitRunError::LauncherUnavailable(if detail.is_empty() {
                "git binary is unavailable in guest".to_owned()
            } else {
                detail
            }))
        }
        Some(code) => {
            let detail = error_detail(&stderr)
                .or_else(|| error_detail(&clean))
                .unwrap_or_else(|| {
                    let fallback = if clean.is_empty() { &stderr } else { &clean };
                    fallback.trim().chars().take(400).collect()
                });
            Err(GitRunError::CommandFailed {
                code,
                detail: if detail.is_empty() {
                    format!("git {label} exited with code {code}")
                } else {
                    detail
                },
            })
        }
    }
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
pub(crate) fn temp_index_path(ctx: &GitContext, repo_dir: &Path) -> PathBuf {
    let git_dir = ctx
        .run(repo_dir, None, &["rev-parse", "--git-dir"])
        .ok()
        .and_then(|raw| resolve_git_dir(ctx.workspace(), repo_dir, raw.trim()))
        .or_else(|| gitdir_from_dot_git_file(ctx.workspace(), repo_dir))
        .unwrap_or_else(|| repo_dir.join(".git"));
    temp_admin_path(&git_dir, "mesa-index")
}

/// Build a unique disposable path `<prefix>-<pid>-<n>-<nanos>` inside an
/// already resolved Git administrative directory.
pub(crate) fn temp_admin_path(git_dir: &Path, prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    git_dir.join(format!("{prefix}-{}-{counter}-{nanos}", std::process::id()))
}

/// Map a guest path (`/workspace/...`) onto the host workspace root.
pub(crate) fn guest_to_host(workspace: &Path, guest: &Path) -> Option<PathBuf> {
    let rest = guest.strip_prefix("/workspace").ok()?;
    Some(workspace.join(rest))
}

/// Turn the guest-side output of `git rev-parse --git-dir` into an existing
/// *host* directory: relative paths hang off `repo_dir`, absolute guest paths
/// are translated through the workspace bind, and plain host paths are kept.
pub(crate) fn resolve_git_dir(workspace: &Path, repo_dir: &Path, raw: &str) -> Option<PathBuf> {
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

/// Resolve the path printed by `git rev-parse --git-dir` into an existing host
/// directory, failing closed (an `Err` with the reason) instead of guessing.
///
/// Relative paths hang off `repo_dir`. When git ran inside PRoot
/// (`guest_mapped`), an absolute path is a *guest* path: it must live under
/// `/workspace`, may not contain `..`, and is translated through the workspace
/// bind. Otherwise (host git) an absolute path is already a host path. The
/// result must exist and be a directory; an unreadable entry is an error, never
/// treated as absent.
pub(crate) fn resolve_admin_dir(
    workspace: &Path,
    repo_dir: &Path,
    raw: &str,
    guest_mapped: bool,
) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("git reported an empty administrative directory".to_owned());
    }
    let path = Path::new(raw);
    let host = if !path.is_absolute() {
        repo_dir.join(path)
    } else if guest_mapped {
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(format!("guest path '{raw}' contains '..'"));
        }
        guest_to_host(workspace, path)
            .ok_or_else(|| format!("guest path '{raw}' is outside /workspace"))?
    } else {
        path.to_path_buf()
    };
    match fs::metadata(&host) {
        Ok(meta) if meta.is_dir() => Ok(host),
        Ok(_) => Err(format!("'{}' is not a directory", host.display())),
        Err(err) => Err(format!("cannot access '{}': {err}", host.display())),
    }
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
pub(crate) struct TempIndex(pub(crate) PathBuf);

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
        && !path.contains('\0')
        && !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || part == ".git")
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
    let index = shell_quote(&ctx.guest_path(&index.0));
    // From a copy of the real index, git reads only the files that have changed.
    let steps = format!(
        "cp -p \"$(git rev-parse --git-path index)\" {index} 2>/dev/null\n\
         GIT_INDEX_FILE={index} git add -A || exit 1\n\
         tree=$(GIT_INDEX_FILE={index} git write-tree) || exit 1\n\
         parent=$(git rev-parse -q --verify HEAD)\n\
         sha=$(git commit-tree \"$tree\" ${{parent:+-p \"$parent\"}} -m 'mesa checkpoint') || exit 1\n\
         git update-ref refs/mesa/checkpoints/{ref_name} \"$sha\" || exit 1\n\
         printf '%s' \"$sha\"\n"
    );
    let sha = ctx.run_steps(repo_dir, "snapshot", &steps)?;
    Ok(sha.trim().to_owned())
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
        if path.is_empty() {
            continue;
        }
        if !validate_tracked_path(path) {
            continue;
        }
        let Ok(target) = crate::files::safe_join(repo_dir, path) else {
            continue;
        };
        match fs::symlink_metadata(&target) {
            Ok(meta) if !meta.file_type().is_symlink() && !meta.is_dir() => {}
            Ok(_) | Err(_) => continue,
        }
        match fs::remove_file(&target) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("failed to remove {path}: {err}")),
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "checkpoint_tests.rs"]
mod tests;
