//! Isolated `.mesa-drafts/<project_root>/` workspace lifecycle:
//! copy, private git history (rev 0..N), revert, per-file merge Apply, Discard.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::files::safe_join;

/// Hidden directory under `<workspace_root>` holding all UI drafts.
pub const DRAFTS_DIR_NAME: &str = ".mesa-drafts";

/// Manifest listing files Mesa added to make the preview build; Apply never
/// copies these into the user's real repository.
pub const HARNESS_MANIFEST: &str = ".mesa-harness.json";

/// Directories always skipped when copying a project into a draft.
const SKIP_DIRS: &[&str] = &[".git", "target", "build", ".gradle", "node_modules"];

/// Manifest of Mesa-owned preview harness files inside a draft.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HarnessManifest {
    pub files: Vec<String>,
}

/// Result of applying a draft back to the user's real project.
#[derive(Debug, Clone, Default)]
pub struct ApplyReport {
    pub applied_files: Vec<String>,
    pub conflict_files: Vec<String>,
}

/// Resolve `<workspace_root>/.mesa-drafts/<project_root>`.
pub fn draft_root(workspace_root: &Path, project_root: &str) -> io::Result<PathBuf> {
    let base = workspace_root.join(DRAFTS_DIR_NAME);
    fs::create_dir_all(&base)?;
    safe_join(&base, project_root).map_err(io::Error::other)
}

/// Copy `src_dir` into `dst_dir`, skipping build artifacts and `.git`.
pub fn copy_to_draft(src_dir: &Path, dst_dir: &Path) -> io::Result<usize> {
    if dst_dir.exists() {
        fs::remove_dir_all(dst_dir)?;
    }
    fs::create_dir_all(dst_dir)?;
    let mut copied = 0usize;
    copy_dir_recursive(src_dir, src_dir, dst_dir, &mut copied)?;
    Ok(copied)
}

fn copy_dir_recursive(
    root: &Path,
    current: &Path,
    dst_root: &Path,
    copied: &mut usize,
) -> io::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let meta = entry.metadata()?;
        if meta.is_dir() {
            if SKIP_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let target =
                safe_join(dst_root, &rel.to_string_lossy()).map_err(io::Error::other)?;
            fs::create_dir_all(&target)?;
            copy_dir_recursive(root, &path, dst_root, copied)?;
        } else if meta.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let target =
                safe_join(dst_root, &rel.to_string_lossy()).map_err(io::Error::other)?;
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&path, &target)?;
            *copied += 1;
        }
    }
    Ok(())
}

/// Load `.mesa-harness.json` from a draft directory (empty when absent).
pub fn load_harness_manifest(draft_dir: &Path) -> HarnessManifest {
    let path = draft_dir.join(HARNESS_MANIFEST);
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Record a Mesa-owned preview file in `.mesa-harness.json`.
pub fn record_harness_file(draft_dir: &Path, rel_path: &str) -> io::Result<()> {
    let mut manifest = load_harness_manifest(draft_dir);
    let norm = rel_path.replace('\\', "/");
    if !manifest.files.iter().any(|f| f == &norm) {
        manifest.files.push(norm);
    }
    let body = serde_json::to_string_pretty(&manifest)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    fs::write(draft_dir.join(HARNESS_MANIFEST), body)
}

/// Initialize the private `.git` repository inside `draft_dir` and save rev 0.
pub fn init_draft_git(draft_dir: &Path) -> io::Result<()> {
    run_git(draft_dir, &["init", "-q"])?;
    run_git(draft_dir, &["config", "user.name", "Mesa Draft"])?;
    run_git(draft_dir, &["config", "user.email", "draft@mesa.local"])?;
    run_git(draft_dir, &["add", "-A"])?;
    run_git(draft_dir, &["commit", "-q", "--allow-empty", "-m", "rev-0"])?;
    run_git(draft_dir, &["tag", "-f", "rev-0"])?;
    Ok(())
}

/// Save a new draft revision commit and tag `rev-<rev>`.
pub fn commit_draft_revision(
    draft_dir: &Path,
    rev: u32,
    summary: &str,
) -> io::Result<(u32, u32, u32)> {
    run_git(draft_dir, &["add", "-A"])?;
    let msg = if summary.trim().is_empty() {
        format!("rev-{rev}")
    } else {
        format!("rev-{rev}: {}", summary.trim())
    };
    run_git(draft_dir, &["commit", "-q", "--allow-empty", "-m", &msg])?;
    run_git(draft_dir, &["tag", "-f", &format!("rev-{rev}")])?;
    let stat =
        run_git_stdout(draft_dir, &["diff", "--numstat", "HEAD~1", "HEAD"]).unwrap_or_default();
    Ok(parse_numstat(&stat))
}

/// Revert the draft working tree to tagged revision `rev`.
pub fn revert_draft_revision(draft_dir: &Path, rev: u32) -> io::Result<()> {
    let tag = format!("rev-{rev}");
    run_git(draft_dir, &["checkout", "-q", "--force", &tag, "--", "."])?;
    Ok(())
}

/// Apply draft changes since `rev-0` into `project_dir`, excluding harness files.
pub fn apply_draft_to_project(draft_dir: &Path, project_dir: &Path) -> io::Result<ApplyReport> {
    let manifest = load_harness_manifest(draft_dir);
    let excluded: HashSet<&str> = manifest.files.iter().map(String::as_str).collect();
    let changed = run_git_stdout(draft_dir, &["diff", "--name-only", "rev-0", "HEAD"])?;
    let mut report = ApplyReport::default();

    for rel in changed.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if rel == HARNESS_MANIFEST || excluded.contains(rel) {
            continue;
        }
        let draft_file = safe_join(draft_dir, rel).map_err(io::Error::other)?;
        let real_file = safe_join(project_dir, rel).map_err(io::Error::other)?;
        if !draft_file.exists() {
            if real_file.exists() {
                let _ = fs::remove_file(&real_file);
            }
            report.applied_files.push(rel.to_owned());
            continue;
        }
        if let Some(parent) = real_file.parent() {
            fs::create_dir_all(parent)?;
        }
        if !real_file.exists() {
            fs::copy(&draft_file, &real_file)?;
            report.applied_files.push(rel.to_owned());
            continue;
        }
        if merge_file_with_base(draft_dir, rel, &draft_file, &real_file)? {
            report.applied_files.push(rel.to_owned());
        } else {
            report.conflict_files.push(rel.to_owned());
        }
    }
    Ok(report)
}

fn merge_file_with_base(
    draft_dir: &Path,
    rel: &str,
    draft_file: &Path,
    real_file: &Path,
) -> io::Result<bool> {
    let base_bytes = Command::new("git")
        .current_dir(draft_dir)
        .args(["show", &format!("rev-0:{rel}")])
        .output()?;
    if !base_bytes.status.success() {
        fs::copy(draft_file, real_file)?;
        return Ok(true);
    }
    let tmp_base = draft_dir.join(".git").join("mesa-merge-base.tmp");
    fs::write(&tmp_base, &base_bytes.stdout)?;
    let status = Command::new("git")
        .args([
            "merge-file",
            &real_file.to_string_lossy(),
            &tmp_base.to_string_lossy(),
            &draft_file.to_string_lossy(),
        ])
        .status()?;
    let _ = fs::remove_file(&tmp_base);
    Ok(status.success())
}

/// Permanently remove a draft folder.
pub fn discard_draft(draft_dir: &Path) -> io::Result<()> {
    if draft_dir.exists() {
        fs::remove_dir_all(draft_dir)?;
    }
    Ok(())
}

fn run_git(dir: &Path, args: &[&str]) -> io::Result<()> {
    let out = Command::new("git").current_dir(dir).args(args).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Other,
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ))
    }
}

fn run_git_stdout(dir: &Path, args: &[&str]) -> io::Result<String> {
    let out = Command::new("git").current_dir(dir).args(args).output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Other,
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ))
    }
}

fn parse_numstat(out: &str) -> (u32, u32, u32) {
    let (mut files, mut ins, mut del) = (0u32, 0u32, 0u32);
    for line in out.lines() {
        let mut parts = line.split('\t');
        let a = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let b = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        if parts.next().is_some() {
            files += 1;
            ins += a;
            del += b;
        }
    }
    (files, ins, del)
}
