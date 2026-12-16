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
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::{error_detail, strip_exit_marker};
use crate::shell::{build_exec_plan, LaunchOptions, ShellLauncher};
use crate::util::shell::shell_quote;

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

    /// Run one git command and return its stdout as raw bytes.
    ///
    /// Unlike [`Self::run`], stdout is never decoded as UTF-8: the in-band exit
    /// marker is split off the byte stream and everything before it is returned
    /// verbatim, so NUL-delimited records with odd path bytes reach the caller
    /// unchanged. Only stderr (a failure detail) is decoded lossily.
    pub(crate) fn run_raw(
        &self,
        repo_dir: &Path,
        index: Option<&str>,
        args: &[&str],
    ) -> Result<Vec<u8>, String> {
        let label = args.first().copied().unwrap_or("");
        let guest = self.guest_path(repo_dir);
        let script = git_script(&guest, args, None);
        let mut command = self.build_git_command(&script, index, false)?;
        let output = command.output().map_err(|err| err.to_string())?;
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let (stdout, code) = split_exit_marker_bytes(&output.stdout);
        if code == Some(0) {
            return Ok(stdout.to_vec());
        }
        let clean = String::from_utf8_lossy(stdout).into_owned();
        let detail = error_detail(&stderr)
            .or_else(|| error_detail(&clean))
            .unwrap_or_else(|| {
                let fallback = if clean.is_empty() { &stderr } else { &clean };
                fallback.trim().chars().take(400).collect()
            });
        Err(format!("git {label} failed: {detail}"))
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
        decode_git_output(label, command.output().map_err(|err| err.to_string())?)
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
    format!(
        "set +e\ncd {repo}\n\
         if [ $? -ne 0 ]; then code=1; else {command}; code=$?; fi\n\
         printf '\\n@@MESA_EXIT %d\\n' \"$code\"\n",
        repo = shell_quote(repo),
        command = command,
    )
}

/// Split the in-band exit marker off raw stdout bytes.
///
/// The marker is always the final line the guest script prints, so it is
/// recognised only as a trailing `\n@@MESA_EXIT <code>` suffix. Everything
/// before it is returned byte-for-byte: NUL-delimited git records are never
/// decoded, trimmed or re-joined, and a non-UTF-8 path byte survives intact.
fn split_exit_marker_bytes(raw: &[u8]) -> (&[u8], Option<i32>) {
    let body = raw.strip_suffix(b"\n").unwrap_or(raw);
    let Some(index) = body.iter().rposition(|byte| *byte == b'\n') else {
        return (raw, None);
    };
    let Some(value) = body[index + 1..].strip_prefix(b"@@MESA_EXIT ") else {
        return (raw, None);
    };
    let Some(code) = std::str::from_utf8(value)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok())
    else {
        return (raw, None);
    };
    (&raw[..index], Some(code))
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
        && !path.starts_with(".git/")
        && !path.split('/').any(|part| part == ".." || part.is_empty())
}

/// Check every existing parent directory of `path` under `repo_dir`.
///
/// Missing parents are legitimate (a revert recreates them), but anything that
/// already exists on the way must be a real directory: a symlinked or
/// non-directory parent would redirect the write outside the repository, so it
/// is rejected instead of followed. `path` itself is not inspected here.
fn check_parent_chain(repo_dir: &Path, path: &str) -> Result<(), String> {
    let mut current = repo_dir.to_path_buf();
    let components: Vec<&str> = path.split('/').collect();
    for component in &components[..components.len() - 1] {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "refusing to revert through symlinked parent {}",
                    current.display()
                ));
            }
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "refusing to revert through non-directory parent {}",
                    current.display()
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(format!("cannot inspect {}: {err}", current.display()));
            }
        }
    }
    Ok(())
}

/// Reject a revert path during planning: it must be a plain in-repository
/// relative path and every existing parent on the way must be a real
/// directory (never a symlink or a file).
fn validate_revert_path(repo_dir: &Path, path: &str) -> Result<(), String> {
    if !validate_tracked_path(path) || has_forbidden_revert_component(path) {
        return Err(format!("refusing to revert unsafe path {path:?}"));
    }
    check_parent_chain(repo_dir, path)
}

/// A `.` or `.git` component at any depth. `validate_tracked_path` only
/// guards a leading `.git/`, so `sub/.git/hooks/x` or `a/./b` would otherwise
/// reach the working tree. The `.git` comparison ignores ASCII case so a
/// case-insensitive filesystem cannot alias git's administrative directory.
fn has_forbidden_revert_component(path: &str) -> bool {
    path.split('/')
        .any(|part| part == "." || part.eq_ignore_ascii_case(".git"))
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

/// One path-level change between two checkpoints, as reported by
/// `git diff --raw -z`. Renames are split into a delete plus an add so each
/// side is handled like any other path.
#[derive(Clone, Debug)]
struct RawDiffEntry {
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
    status: char,
    path: String,
}

/// What a path currently looks like in the working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WorktreeState {
    Missing,
    File { oid: String, executable: bool },
}

/// A single mutation the revert will perform, together with the working-tree
/// state it expects to find immediately before touching the path and, for
/// restores, the state it must find afterwards.
#[derive(Clone, Debug)]
enum RevertAction {
    Restore {
        path: String,
        expected: WorktreeState,
        target: WorktreeState,
    },
    Delete {
        path: String,
        expected: WorktreeState,
    },
}

impl RevertAction {
    fn path(&self) -> &str {
        match self {
            RevertAction::Restore { path, .. } | RevertAction::Delete { path, .. } => path,
        }
    }

    fn expected(&self) -> &WorktreeState {
        match self {
            RevertAction::Restore { expected, .. } | RevertAction::Delete { expected, .. } => {
                expected
            }
        }
    }
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

/// Inspect `path` under `repo_dir`: existence, file type, blob id and the
/// executable bit. Symlinks, directories and other special files are refused
/// rather than silently followed or overwritten.
fn worktree_state(ctx: &GitContext, repo_dir: &Path, path: &str) -> Result<WorktreeState, String> {
    let full = repo_dir.join(path);
    let meta = match fs::symlink_metadata(&full) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(WorktreeState::Missing),
        Err(err) => return Err(format!("could not inspect {path}: {err}")),
    };
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return Err(format!("refusing to revert {path}: it is a symlink"));
    }
    if !file_type.is_file() {
        return Err(format!("refusing to revert {path}: unsupported file type"));
    }
    // `--path` makes hash-object apply the same filters a checkout would, so
    // the id matches what git compares against the checkpoint blobs.
    let path_arg = format!("--path={path}");
    let oid = ctx
        .run(
            repo_dir,
            None,
            &["hash-object", path_arg.as_str(), "--", path],
        )?
        .trim()
        .to_owned();
    if oid.is_empty() {
        return Err(format!("could not hash {path}"));
    }
    Ok(WorktreeState::File {
        oid,
        executable: is_executable(&meta),
    })
}

/// A short, user-facing description of a working-tree state.
fn describe_state(state: &WorktreeState) -> String {
    match state {
        WorktreeState::Missing => "missing".to_owned(),
        WorktreeState::File { oid, executable } => {
            let mode = if *executable { "100755" } else { "100644" };
            format!("blob {oid} (mode {mode})")
        }
    }
}

fn mode_is_supported(mode: &str, path: &str) -> Result<(), String> {
    match mode {
        "100644" | "100755" => Ok(()),
        "120000" => Err(format!(
            "refusing to revert {path}: symlinks are not supported"
        )),
        "160000" => Err(format!(
            "refusing to revert {path}: submodules are not supported"
        )),
        "000000" | "040000" | "40000" => Err(format!(
            "refusing to revert {path}: unsupported entry mode {mode}"
        )),
        other => Err(format!(
            "refusing to revert {path}: unsupported entry mode {other}"
        )),
    }
}

fn state_matches(state: &WorktreeState, oid: &str, mode: &str) -> bool {
    match state {
        WorktreeState::Missing => false,
        WorktreeState::File {
            oid: current,
            executable,
        } => current == oid && *executable == (mode == "100755"),
    }
}

/// Parse `git diff --raw --no-abbrev -z` output from its raw bytes.
///
/// The NUL byte is the only record separator, so filenames may contain CRLF,
/// spaces or any other byte that is valid UTF-8; nothing here splits lines or
/// substitutes replacement characters. Every record must be a `:<old mode>
/// <new mode> <old oid> <new oid> <status>` header followed by exactly one
/// non-empty, valid-UTF-8 path, and each of the two fields must be terminated
/// by its own NUL: output cut off mid-record (including a path missing its
/// terminator) is an error, never a shorter plan. Empty output is the valid
/// "no changes" answer; a stray empty record is not.
fn parse_raw_diff(raw: &[u8]) -> Result<Vec<RawDiffEntry>, String> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let Some(body) = raw.strip_suffix(&[0]) else {
        return Err("truncated diff output: final record is not NUL-terminated".to_owned());
    };
    let mut fields = body.split(|byte| *byte == 0);
    let mut entries = Vec::new();
    while let Some(header) = fields.next() {
        if header.is_empty() {
            return Err("diff output contained an empty record".to_owned());
        }
        let header = std::str::from_utf8(header)
            .map_err(|_| "diff header was not valid UTF-8".to_owned())?;
        let Some(rest) = header.strip_prefix(':') else {
            return Err(format!("unexpected diff header {header:?}"));
        };
        let parts: Vec<&str> = rest.split(' ').collect();
        if parts.len() != 5 {
            return Err(format!("malformed diff header {header:?}"));
        }
        for mode in [parts[0], parts[1]] {
            if mode.len() != 6 || !mode.chars().all(|ch| ch.is_ascii_digit()) {
                return Err(format!("malformed mode {mode:?} in diff header"));
            }
        }
        for oid in [parts[2], parts[3]] {
            if oid.len() != 40 || !oid.chars().all(|ch| ch.is_ascii_hexdigit()) {
                return Err(format!("malformed object id {oid:?} in diff header"));
            }
        }
        let mut status = parts[4].chars();
        let status = match (status.next(), status.next()) {
            (Some(ch), None) => ch,
            _ => return Err(format!("malformed status {:?} in diff header", parts[4])),
        };
        let Some(path) = fields.next() else {
            return Err("truncated diff output".to_owned());
        };
        if path.is_empty() {
            return Err("diff output contained an empty path".to_owned());
        }
        let path =
            std::str::from_utf8(path).map_err(|_| "diff path was not valid UTF-8".to_owned())?;
        entries.push(RawDiffEntry {
            old_mode: parts[0].to_owned(),
            new_mode: parts[1].to_owned(),
            old_oid: parts[2].to_owned(),
            new_oid: parts[3].to_owned(),
            status,
            path: path.to_owned(),
        });
    }
    Ok(entries)
}

/// Build the full revert plan without touching the working tree. Any path that
/// is unsafe, unsupported or no longer in the state the turn left it in aborts
/// the whole plan so a revert is all-or-nothing.
fn plan_revert(
    ctx: &GitContext,
    repo_dir: &Path,
    pre_ref: &str,
    post_ref: &str,
) -> Result<Vec<RevertAction>, String> {
    // Raw bytes, not decoded text: a path may contain any non-NUL byte and
    // must reach the parser exactly as git emitted it.
    let raw = ctx.run_raw(
        repo_dir,
        None,
        &[
            "-c",
            "core.quotePath=false",
            "diff",
            "--raw",
            // Raw diff abbreviates object names by default, which would never
            // equal the full ids `hash-object` reports.
            "--no-abbrev",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            pre_ref,
            post_ref,
        ],
    )?;
    let entries = parse_raw_diff(&raw)?;
    let mut plan = Vec::new();
    for entry in entries {
        validate_revert_path(repo_dir, &entry.path)?;
        let current = worktree_state(ctx, repo_dir, &entry.path)?;
        match entry.status {
            'A' => {
                mode_is_supported(&entry.new_mode, &entry.path)?;
                // The turn added this path: remove it only while it still
                // holds exactly what the turn wrote.
                if current == WorktreeState::Missing {
                    continue;
                }
                if !state_matches(&current, &entry.new_oid, &entry.new_mode) {
                    return Err(format!(
                        "not reverting: {} changed after the turn",
                        entry.path
                    ));
                }
                plan.push(RevertAction::Delete {
                    expected: WorktreeState::File {
                        oid: entry.new_oid,
                        executable: entry.new_mode == "100755",
                    },
                    path: entry.path,
                });
            }
            'D' => {
                mode_is_supported(&entry.old_mode, &entry.path)?;
                // Already restored by the user: nothing to do.
                if state_matches(&current, &entry.old_oid, &entry.old_mode) {
                    continue;
                }
                if current != WorktreeState::Missing {
                    return Err(format!(
                        "not reverting: {} changed after the turn",
                        entry.path
                    ));
                }
                plan.push(RevertAction::Restore {
                    path: entry.path,
                    expected: WorktreeState::Missing,
                    target: WorktreeState::File {
                        oid: entry.old_oid,
                        executable: entry.old_mode == "100755",
                    },
                });
            }
            'M' | 'T' => {
                mode_is_supported(&entry.old_mode, &entry.path)?;
                mode_is_supported(&entry.new_mode, &entry.path)?;
                if state_matches(&current, &entry.old_oid, &entry.old_mode) {
                    continue;
                }
                if !state_matches(&current, &entry.new_oid, &entry.new_mode) {
                    return Err(format!(
                        "not reverting: {} changed after the turn",
                        entry.path
                    ));
                }
                plan.push(RevertAction::Restore {
                    expected: WorktreeState::File {
                        oid: entry.new_oid,
                        executable: entry.new_mode == "100755",
                    },
                    target: WorktreeState::File {
                        oid: entry.old_oid,
                        executable: entry.old_mode == "100755",
                    },
                    path: entry.path,
                });
            }
            other => {
                return Err(format!(
                    "not reverting: unsupported change type {other} for {}",
                    entry.path
                ));
            }
        }
    }
    Ok(plan)
}

/// Confirm a planned path still looks the way planning saw it. A concurrent
/// edit turns into an error instead of being overwritten.
fn recheck_before_mutation(
    ctx: &GitContext,
    repo_dir: &Path,
    action: &RevertAction,
) -> Result<(), String> {
    // Parents can be swapped for symlinks after planning, so the chain is
    // re-validated immediately before the write, not only while planning.
    check_parent_chain(repo_dir, action.path())?;
    let current = worktree_state(ctx, repo_dir, action.path())?;
    if current != *action.expected() {
        return Err(format!(
            "not reverting: {} changed while reverting",
            action.path()
        ));
    }
    Ok(())
}

fn apply_revert_action(
    ctx: &GitContext,
    repo_dir: &Path,
    pre_ref: &str,
    action: &RevertAction,
) -> Result<(), String> {
    recheck_before_mutation(ctx, repo_dir, action)?;
    match action {
        RevertAction::Restore { path, target, .. } => {
            // `--worktree` leaves HEAD and the index exactly as they were, and
            // `--literal-pathspecs` stops glob/magic characters in real file
            // names from being interpreted as a pathspec.
            let source = format!("--source={pre_ref}");
            if let Err(err) = ctx.run(
                repo_dir,
                None,
                &[
                    "--literal-pathspecs",
                    "restore",
                    source.as_str(),
                    "--worktree",
                    "--",
                    path.as_str(),
                ],
            ) {
                // git can fail after writing part of the file, so never
                // report this as if the path were untouched.
                return Err(format!(
                    "restore of {path} failed and may have modified it: {err}"
                ));
            }
            // Confirm the restore landed instead of assuming success.
            let after = match worktree_state(ctx, repo_dir, path) {
                Ok(after) => after,
                Err(err) => {
                    return Err(format!(
                        "restore of {path} wrote to disk but could not be verified: {err}"
                    ));
                }
            };
            let matches = match (target, &after) {
                (WorktreeState::Missing, WorktreeState::Missing) => true,
                (
                    WorktreeState::File { oid, executable },
                    WorktreeState::File {
                        oid: current,
                        executable: current_executable,
                    },
                ) => oid == current && executable == current_executable,
                _ => false,
            };
            if matches {
                Ok(())
            } else {
                // The write happened, so name the path and what was actually
                // found rather than claiming the revert simply did not run.
                Err(format!(
                    "restore of {path} wrote to disk but did not reach the expected state (found {})",
                    describe_state(&after)
                ))
            }
        }
        RevertAction::Delete { path, .. } => match fs::remove_file(repo_dir.join(path.as_str())) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("failed to remove {path}: {err}")),
        },
    }
}

/// Undo the working-tree changes a turn made between `pre_ref` and `post_ref`.
///
/// Only paths that differ between the two checkpoints are touched, and each is
/// reverted only while it still matches what the turn left behind. Unrelated
/// edits, HEAD and the index are preserved; a path edited after the turn makes
/// the whole revert fail before anything is written.
pub fn revert_to_checkpoint(
    ctx: &GitContext,
    repo_dir: &Path,
    pre_ref: &str,
    post_ref: &str,
) -> Result<(), String> {
    validate_ref_name(pre_ref)?;
    validate_ref_name(post_ref)?;
    let plan = plan_revert(ctx, repo_dir, pre_ref, post_ref)?;
    let total = plan.len();
    for (position, action) in plan.iter().enumerate() {
        if let Err(err) = apply_revert_action(ctx, repo_dir, pre_ref, action) {
            // Report how far the revert actually got; callers must not treat
            // this as success. `err` names the affected path and whether it may
            // already have been written.
            let verified = if position == 0 {
                "no path was verified as reverted".to_owned()
            } else {
                format!("{position} of {total} paths were verified as reverted")
            };
            return Err(format!(
                "revert failed ({verified}; later paths were left untouched): {err}"
            ));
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
        apply_revert_action, auto_commit_changes, capture_tree_snapshot, check_parent_chain,
        deterministic_commit_message, diff_stats, gitdir_from_dot_git_file, load_unified_diff,
        parse_numstat, parse_raw_diff, parse_unified_diff, plan_revert, resolve_admin_dir,
        resolve_git_dir, revert_to_checkpoint, split_exit_marker_bytes, validate_revert_path,
        GitContext,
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
        let ctx = direct_context(dir.path());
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

    /// Fresh repository with one committed file, or `None` when git is absent.
    fn revert_repo() -> Option<(tempfile::TempDir, GitContext)> {
        let dir = tempdir().expect("tempdir");
        let ctx = direct_context(dir.path());
        if ctx.run(dir.path(), None, &["--version"]).is_err() {
            return None;
        }
        let repo = dir.path();
        ctx.run(repo, None, &["init", "-q"]).expect("git init");
        ctx.run(repo, None, &["config", "user.email", "t@example.com"])
            .expect("email");
        ctx.run(repo, None, &["config", "user.name", "Test"])
            .expect("name");
        fs::write(repo.join("keep.txt"), "keep\n").expect("keep");
        fs::write(repo.join("edit.txt"), "one\n").expect("edit");
        ctx.run(repo, None, &["add", "-A"]).expect("add");
        ctx.run(repo, None, &["commit", "-q", "-m", "initial"])
            .expect("commit");
        Some((dir, ctx))
    }

    fn read(repo: &std::path::Path, path: &str) -> Option<String> {
        fs::read_to_string(repo.join(path)).ok()
    }

    #[test]
    fn revert_preserves_unrelated_edits() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        fs::write(repo.join("unrelated.txt"), "before\n").unwrap();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join("edit.txt"), "two\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();
        fs::write(repo.join("unrelated.txt"), "after\n").unwrap();

        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        assert_eq!(read(repo, "edit.txt").as_deref(), Some("one\n"));
        assert_eq!(read(repo, "unrelated.txt").as_deref(), Some("after\n"));
    }

    #[test]
    fn revert_keeps_modified_additions_and_reports_failure() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let pre = capture_tree_snapshot(&ctx, dir.path(), "pre").unwrap();
        fs::write(dir.path().join("added.txt"), "turn\n").unwrap();
        let post = capture_tree_snapshot(&ctx, dir.path(), "post").unwrap();
        fs::write(dir.path().join("added.txt"), "mine\n").unwrap();

        let err = revert_to_checkpoint(&ctx, dir.path(), &pre, &post).unwrap_err();
        assert!(err.contains("added.txt"), "{err}");
        assert_eq!(read(dir.path(), "added.txt").as_deref(), Some("mine\n"));
    }

    #[test]
    fn revert_restores_recreated_deletion_only_when_absent() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::remove_file(repo.join("keep.txt")).unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        // User recreated the file with their own content: preserve it.
        fs::write(repo.join("keep.txt"), "mine\n").unwrap();
        let err = revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap_err();
        assert!(err.contains("keep.txt"), "{err}");
        assert_eq!(read(repo, "keep.txt").as_deref(), Some("mine\n"));

        // Still deleted: the revert restores the original content.
        fs::remove_file(repo.join("keep.txt")).unwrap();
        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        assert_eq!(read(repo, "keep.txt").as_deref(), Some("keep\n"));
    }

    #[test]
    fn revert_handles_clean_changes_and_renames() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::rename(repo.join("edit.txt"), repo.join("moved.txt")).unwrap();
        fs::write(repo.join("moved.txt"), "one\ntwo\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        assert_eq!(read(repo, "edit.txt").as_deref(), Some("one\n"));
        assert!(!repo.join("moved.txt").exists());
    }

    #[test]
    fn revert_preserves_head_and_index() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join("edit.txt"), "two\n").unwrap();
        fs::write(repo.join("staged.txt"), "staged\n").unwrap();
        ctx.run(repo, None, &["add", "staged.txt"]).unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();
        let head_before = ctx.run(repo, None, &["rev-parse", "HEAD"]).unwrap();
        let index_before = ctx.run(repo, None, &["ls-files", "--stage", "-z"]).unwrap();

        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        assert_eq!(
            ctx.run(repo, None, &["rev-parse", "HEAD"]).unwrap(),
            head_before
        );
        assert_eq!(
            ctx.run(repo, None, &["ls-files", "--stage", "-z"]).unwrap(),
            index_before
        );
        assert_eq!(read(repo, "edit.txt").as_deref(), Some("one\n"));
    }

    #[test]
    fn revert_handles_literal_filenames() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let odd = "sp ace/üñï.txt";
        fs::create_dir_all(repo.join("sp ace")).unwrap();
        fs::write(repo.join(odd), "orig\n").unwrap();
        ctx.run(repo, None, &["add", "-A"]).unwrap();
        ctx.run(repo, None, &["commit", "-q", "-m", "odd"]).unwrap();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join(odd), "changed\n").unwrap();
        fs::write(repo.join("sp ace/new file.txt"), "new\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        assert_eq!(read(repo, odd).as_deref(), Some("orig\n"));
        assert!(!repo.join("sp ace/new file.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn revert_rejects_symlinks() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        std::os::unix::fs::symlink("edit.txt", repo.join("link")).unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        let err = revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap_err();
        assert!(err.contains("link"), "{err}");
        assert!(repo
            .join("link")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn revert_aborts_on_concurrent_edit() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        fs::write(repo.join("a.txt"), "a0\n").unwrap();
        fs::write(repo.join("b.txt"), "b0\n").unwrap();
        ctx.run(repo, None, &["add", "-A"]).unwrap();
        ctx.run(repo, None, &["commit", "-q", "-m", "more"])
            .unwrap();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join("a.txt"), "a1\n").unwrap();
        fs::write(repo.join("b.txt"), "b1\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();
        fs::write(repo.join("b.txt"), "racing\n").unwrap();

        let err = revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap_err();
        assert!(err.contains("b.txt"), "{err}");
        assert_eq!(read(repo, "b.txt").as_deref(), Some("racing\n"));
        // Planning happens before any write, so a.txt is untouched too.
        assert_eq!(read(repo, "a.txt").as_deref(), Some("a1\n"));
    }

    #[test]
    fn revert_is_repeatable() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join("edit.txt"), "two\n").unwrap();
        fs::write(repo.join("added.txt"), "new\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        assert_eq!(read(repo, "edit.txt").as_deref(), Some("one\n"));
        assert!(!repo.join("added.txt").exists());
    }

    #[test]
    fn exit_marker_is_split_from_raw_bytes_without_decoding() {
        let (body, code) = split_exit_marker_bytes(b":x\0odd\xffname\0\n@@MESA_EXIT 0\n");
        assert_eq!(code, Some(0));
        assert_eq!(body, b":x\0odd\xffname\0");
        // No marker means the bytes are returned untouched.
        let (body, code) = split_exit_marker_bytes(b":x\0a\nb\0");
        assert_eq!(code, None);
        assert_eq!(body, b":x\0a\nb\0");
    }

    #[test]
    fn raw_diff_parser_keeps_odd_filenames_and_rejects_invalid_records() {
        let header = ":100644 100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb M";
        // Embedded CRLF, a literal space and a tab stay part of the path.
        let mut raw = header.as_bytes().to_vec();
        raw.push(0);
        raw.extend_from_slice("\rcrlf file\tname.txt\0".as_bytes());
        let entries = parse_raw_diff(&raw).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "\rcrlf file\tname.txt");
        assert_eq!(entries[0].old_oid, "a".repeat(40));

        // Invalid UTF-8 path bytes are rejected before anything is written.
        let mut invalid = header.as_bytes().to_vec();
        invalid.push(0);
        invalid.extend_from_slice(b"bad\xffname\0");
        let err = parse_raw_diff(&invalid).unwrap_err();
        assert!(err.contains("UTF-8"), "{err}");

        // Malformed records are rejected strictly.
        assert!(parse_raw_diff(b":100644 100644 a b M\0path\0").is_err());
        assert!(parse_raw_diff(b":100644 100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb M")
            .is_err());
        assert!(parse_raw_diff(format!("{header}\0").as_bytes()).is_err());
        assert!(parse_raw_diff(b"not-a-header\0path\0").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn revert_rejects_parent_swapped_for_symlink_after_post_snapshot() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let outside = tempdir().unwrap();
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::write(repo.join("sub/nested.txt"), "orig\n").unwrap();
        ctx.run(repo, None, &["add", "-A"]).unwrap();
        ctx.run(repo, None, &["commit", "-q", "-m", "nested"])
            .unwrap();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join("sub/nested.txt"), "changed\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        // Replace the parent *after* the post snapshot was taken.
        fs::remove_dir_all(repo.join("sub")).unwrap();
        std::os::unix::fs::symlink(outside.path(), repo.join("sub")).unwrap();

        let err = revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap_err();
        assert!(err.contains("sub"), "{err}");
        assert!(!outside.path().join("nested.txt").exists());
    }

    #[test]
    fn revert_rechecks_parent_chain_after_planning() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        fs::create_dir_all(repo.join("sub")).unwrap();
        fs::write(repo.join("sub/nested.txt"), "orig\n").unwrap();
        ctx.run(repo, None, &["add", "-A"]).unwrap();
        ctx.run(repo, None, &["commit", "-q", "-m", "nested"])
            .unwrap();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join("sub/nested.txt"), "changed\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        // Planning succeeds while the parent is a real directory...
        let plan = plan_revert(&ctx, repo, &pre, &post).expect("plan");
        assert_eq!(plan.len(), 1);

        // ...but a parent that is no longer a real directory afterwards is
        // caught again immediately before the write.
        fs::remove_dir_all(repo.join("sub")).unwrap();
        fs::write(repo.join("sub"), "now a file\n").unwrap();
        let err = apply_revert_action(&ctx, repo, &pre, &plan[0]).unwrap_err();
        assert!(err.contains("sub"), "{err}");
        assert_eq!(read(repo, "sub").as_deref(), Some("now a file\n"));
    }

    #[test]
    fn revert_reports_edit_made_between_plan_and_apply() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join("edit.txt"), "two\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();

        let plan = plan_revert(&ctx, repo, &pre, &post).expect("plan");
        assert_eq!(plan.len(), 1);
        // A concurrent edit between planning and applying must abort.
        fs::write(repo.join("edit.txt"), "racing\n").unwrap();
        let err = apply_revert_action(&ctx, repo, &pre, &plan[0]).unwrap_err();
        assert!(err.contains("edit.txt"), "{err}");
        assert_eq!(read(repo, "edit.txt").as_deref(), Some("racing\n"));
    }

    #[test]
    fn revert_rejects_invalid_filename_bytes_before_writing() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        // Valid UTF-8 in the repository, but a path whose bytes are not valid
        // UTF-8 is never accepted by the parser.
        let header = ":100644 100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb M";
        let mut raw = header.as_bytes().to_vec();
        raw.push(0);
        raw.extend_from_slice(b"bad\xffname\0");
        assert!(parse_raw_diff(&raw).is_err());
        // The repository is untouched by the rejected record.
        assert_eq!(read(repo, "edit.txt").as_deref(), Some("one\n"));
        assert!(ctx.run(repo, None, &["rev-parse", pre.as_str()]).is_ok());
    }

    #[test]
    fn revert_handles_crlf_spaces_and_leaves_unrelated_files_alone() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let odd = "crlf file\r\nname.txt";
        fs::write(repo.join(odd), "orig\n").unwrap();
        ctx.run(repo, None, &["add", "-A"]).unwrap();
        ctx.run(repo, None, &["commit", "-q", "-m", "odd"]).unwrap();
        fs::write(repo.join("unrelated.txt"), "before\n").unwrap();
        let pre = capture_tree_snapshot(&ctx, repo, "pre").unwrap();
        fs::write(repo.join(odd), "changed\n").unwrap();
        let post = capture_tree_snapshot(&ctx, repo, "post").unwrap();
        fs::write(repo.join("unrelated.txt"), "after\n").unwrap();

        revert_to_checkpoint(&ctx, repo, &pre, &post).unwrap();
        assert_eq!(read(repo, odd).as_deref(), Some("orig\n"));
        // Unrelated files (tracked or not) keep their contents.
        assert_eq!(read(repo, "unrelated.txt").as_deref(), Some("after\n"));
        assert_eq!(read(repo, "keep.txt").as_deref(), Some("keep\n"));
    }

    #[cfg(unix)]
    #[test]
    fn parent_chain_rejects_unsafe_components_but_keeps_missing_parents() {
        let dir = tempdir().unwrap();
        let repo = dir.path();
        let outside = tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), repo.join("link")).unwrap();
        fs::write(repo.join("file"), "x\n").unwrap();

        // A missing parent is legitimate: a revert recreates it.
        assert!(check_parent_chain(repo, "missing/dir/file.txt").is_ok());
        // A symlinked or non-directory parent is not.
        assert!(check_parent_chain(repo, "link/file.txt").is_err());
        assert!(check_parent_chain(repo, "file/file.txt").is_err());
        // Path components are validated too.
        assert!(validate_revert_path(repo, "../escape.txt").is_err());
        assert!(validate_revert_path(repo, "/abs.txt").is_err());
        assert!(validate_revert_path(repo, ".git/config").is_err());
        assert!(validate_revert_path(repo, "a//b.txt").is_err());
    }

    /// A well-formed raw-diff header (`M`odified, full 40-hex object ids).
    fn raw_header() -> String {
        format!(":100644 100644 {} {} M", "a".repeat(40), "b".repeat(40))
    }

    #[test]
    fn raw_diff_parser_accepts_valid_empty_output() {
        // No changes between the checkpoints is a legitimate, empty plan.
        assert!(parse_raw_diff(b"").unwrap().is_empty());
    }

    #[test]
    fn raw_diff_parser_requires_every_record_to_be_nul_terminated() {
        let header = raw_header();
        // The path field lost its terminator: the output was cut off.
        let unterminated = format!("{header}\0only/path.txt");
        let err = parse_raw_diff(unterminated.as_bytes()).unwrap_err();
        assert!(err.contains("truncated"), "{err}");

        // A header with no path field at all.
        let header_only = format!("{header}\0");
        assert!(parse_raw_diff(header_only.as_bytes()).is_err());

        // A complete first record must not hide a cut-off second one.
        let mut second_cut = format!("{header}\0one.txt\0").into_bytes();
        second_cut.extend_from_slice(format!("{header}\0two.txt").as_bytes());
        assert!(parse_raw_diff(&second_cut).is_err());

        // Stray NULs are an empty record, not something to skip.
        assert!(parse_raw_diff(b"\0").is_err());
        let mut stray = format!("{header}\0one.txt\0").into_bytes();
        stray.push(0);
        assert!(parse_raw_diff(&stray).is_err());

        // The same two records, complete, parse in order.
        let mut complete = format!("{header}\0one.txt\0").into_bytes();
        complete.extend_from_slice(format!("{header}\0two.txt\0").as_bytes());
        let entries = parse_raw_diff(&complete).unwrap();
        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["one.txt", "two.txt"]);
    }

    #[test]
    fn raw_diff_parser_preserves_whitespace_and_crlf_in_paths() {
        let header = raw_header();
        let odd = " lead and trail \r\nline two\t \r\n";
        let raw = format!("{header}\0{odd}\0");
        let entries = parse_raw_diff(raw.as_bytes()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, odd);
    }

    #[test]
    fn revert_rejects_nested_dot_and_dot_git_components() {
        let dir = tempdir().unwrap();
        let repo = dir.path();
        for bad in [
            ".git",
            "sub/.git",
            "sub/.git/hooks/pre-commit",
            "a/.GIT/config",
            "./a.txt",
            "a/./b.txt",
            "a/b/.",
        ] {
            let err = validate_revert_path(repo, bad).unwrap_err();
            assert!(err.contains("unsafe"), "{bad}: {err}");
        }
        // Names that merely start with `.git` or contain a dot are ordinary.
        for ok in [
            ".gitignore",
            "sub/.github/workflows/ci.yml",
            "a.b/.gitkeep",
            "dir/file.git",
            "dir/..hidden",
        ] {
            assert!(validate_revert_path(repo, ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn revert_plan_refuses_raw_record_naming_a_nested_dot_git_path() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        let header = raw_header();
        let raw = format!("{header}\0sub/.git/config\0");
        let entries = parse_raw_diff(raw.as_bytes()).unwrap();
        let err = validate_revert_path(repo, &entries[0].path).unwrap_err();
        assert!(err.contains("unsafe"), "{err}");
        // Nothing was created under the repository by the refusal.
        assert!(!repo.join("sub").exists());
        assert!(ctx.run(repo, None, &["status", "--porcelain"]).is_ok());
    }

    #[test]
    fn auto_commit_reports_a_failing_commit_as_an_error_not_a_no_op() {
        let Some((dir, ctx)) = revert_repo() else {
            return;
        };
        let repo = dir.path();
        // Unchanged paths are the clean no-op: Ok(None).
        let clean = auto_commit_changes(&ctx, repo, "mesa: noop", &["edit.txt".to_owned()]);
        assert_eq!(clean, Ok(None));

        // A signing program that cannot run makes `git commit` fail.
        ctx.run(repo, None, &["config", "commit.gpgsign", "true"])
            .unwrap();
        ctx.run(
            repo,
            None,
            &["config", "gpg.program", "/nonexistent/mesa-gpg"],
        )
        .unwrap();
        fs::write(repo.join("edit.txt"), "two\n").unwrap();
        let failed = auto_commit_changes(&ctx, repo, "mesa: fail", &["edit.txt".to_owned()]);
        assert!(failed.is_err(), "{failed:?}");
        // The edit itself is untouched by the failed commit.
        assert_eq!(read(repo, "edit.txt").as_deref(), Some("two\n"));
    }
}
