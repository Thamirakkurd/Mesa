//! Isolated `.mesa-drafts/<project_root>/` workspace lifecycle:
//! pure-Rust copy, snapshot revisions (`.mesa-revs/rev-0..N`), revert,
//! 3-way merge Apply (excluding harness files), Discard, and status JSON.
//!
//! Never spawns host `git` (Android has no `/system/bin/git`).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::files::safe_join;

use super::{DraftStatusSnapshot, DRAFT_META_FILES, DRAFT_SKIP_DIRS};

/// Hidden directory under `<workspace_root>` holding all UI drafts.
pub const DRAFTS_DIR_NAME: &str = ".mesa-drafts";

/// Hidden directory inside a draft holding pure-Rust revision snapshots.
pub const REVS_DIR_NAME: &str = ".mesa-revs";

/// Manifest listing files Mesa added to make the preview build; Apply never
/// copies these into the user's real repository.
pub const HARNESS_MANIFEST: &str = ".mesa-harness.json";

/// Status snapshot file read by the `draft_status` builtin tool.
pub const DRAFT_STATUS_FILE: &str = ".mesa-draft-status.json";

/// Directories always skipped when copying/snapshotting a project.
const SKIP_DIRS: &[&str] = DRAFT_SKIP_DIRS;

/// Internal Mesa metadata files excluded from snapshots and Apply.
const META_FILES: &[&str] = DRAFT_META_FILES;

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
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if SKIP_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let target = safe_join(dst_root, &rel.to_string_lossy()).map_err(io::Error::other)?;
            fs::create_dir_all(&target)?;
            copy_dir_recursive(root, &path, dst_root, copied)?;
        } else if meta.is_file() {
            if META_FILES.contains(&name_str.as_ref()) {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let target = safe_join(dst_root, &rel.to_string_lossy()).map_err(io::Error::other)?;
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
    let body = serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?;
    fs::write(draft_dir.join(HARNESS_MANIFEST), body)
}

/// Write `.mesa-draft-status.json` so the `draft_status` tool reads fresh state.
pub fn write_draft_status(draft_dir: &Path, snapshot: &DraftStatusSnapshot) -> io::Result<()> {
    let body = serde_json::to_string_pretty(snapshot).map_err(io::Error::other)?;
    fs::write(draft_dir.join(DRAFT_STATUS_FILE), body)
}

/// Snapshot initial baseline (`rev-0`) inside `<draft_dir>/.mesa-revs/rev-0`.
pub fn init_draft_git(draft_dir: &Path) -> io::Result<()> {
    snapshot_revision(draft_dir, 0)
}

/// Snapshot revision `rev` and return `(files_changed, insertions, deletions)`
/// compared to the previous revision, or `None` (and no snapshot) when the
/// draft's user files are unchanged.
pub fn commit_draft_revision(
    draft_dir: &Path,
    rev: u32,
    _summary: &str,
) -> io::Result<Option<(u32, u32, u32)>> {
    let prev_map = collect_file_bytes(&rev_dir(draft_dir, rev.saturating_sub(1)));
    let curr_map = collect_file_bytes(draft_dir);
    let stats = diff_stats(&prev_map, &curr_map);
    if stats.0 == 0 {
        return Ok(None);
    }
    snapshot_revision(draft_dir, rev)?;
    Ok(Some(stats))
}

/// Restore the draft working tree to saved snapshot `rev`.
pub fn revert_draft_revision(draft_dir: &Path, rev: u32) -> io::Result<()> {
    let snap = rev_dir(draft_dir, rev);
    if !snap.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Draft revision rev-{rev} not found"),
        ));
    }
    let current = collect_rel_paths(draft_dir);
    let target = collect_rel_paths(&snap);
    for rel in current.difference(&target) {
        if let Ok(p) = safe_join(draft_dir, rel) {
            let _ = fs::remove_file(p);
        }
    }
    let mut restored = 0usize;
    copy_dir_recursive(&snap, &snap, draft_dir, &mut restored)?;
    Ok(())
}

/// Apply draft changes since `rev-0` into `project_dir`, excluding harness files.
pub fn apply_draft_to_project(draft_dir: &Path, project_dir: &Path) -> io::Result<ApplyReport> {
    let manifest = load_harness_manifest(draft_dir);
    let excluded: HashSet<&str> = manifest.files.iter().map(String::as_str).collect();
    let base_map = collect_file_bytes(&rev_dir(draft_dir, 0));
    let draft_map = collect_file_bytes(draft_dir);

    let mut all_paths: HashSet<&String> = HashSet::new();
    all_paths.extend(base_map.keys());
    all_paths.extend(draft_map.keys());
    let mut sorted: Vec<&String> = all_paths.into_iter().collect();
    sorted.sort();

    let mut report = ApplyReport::default();
    for rel in sorted {
        if META_FILES.contains(&rel.as_str()) || excluded.contains(rel.as_str()) {
            continue;
        }
        let base = base_map.get(rel);
        let curr = draft_map.get(rel);
        if base == curr {
            continue;
        }
        apply_one_file(project_dir, rel, base, curr, &mut report)?;
    }
    Ok(report)
}

fn apply_one_file(
    project_dir: &Path,
    rel: &str,
    base: Option<&Vec<u8>>,
    curr: Option<&Vec<u8>>,
    report: &mut ApplyReport,
) -> io::Result<()> {
    let real_file = safe_join(project_dir, rel).map_err(io::Error::other)?;
    let Some(curr_bytes) = curr else {
        if real_file.exists() {
            let _ = fs::remove_file(&real_file);
        }
        report.applied_files.push(rel.to_owned());
        return Ok(());
    };
    if let Some(parent) = real_file.parent() {
        fs::create_dir_all(parent)?;
    }
    let real_bytes = fs::read(&real_file).ok();
    let unchanged_in_real = match (base, &real_bytes) {
        (Some(b), Some(r)) => b == r,
        (None, None) => true,
        (_, Some(r)) if r == curr_bytes => true,
        _ => false,
    };
    if unchanged_in_real {
        fs::write(&real_file, curr_bytes)?;
        report.applied_files.push(rel.to_owned());
    } else {
        let ours = real_bytes
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let theirs = String::from_utf8_lossy(curr_bytes);
        let merged = format!("<<<<<<< project\n{ours}\n=======\n{theirs}\n>>>>>>> ui-draft\n");
        fs::write(&real_file, merged)?;
        report.conflict_files.push(rel.to_owned());
    }
    Ok(())
}

/// Permanently remove a draft folder.
pub fn discard_draft(draft_dir: &Path) -> io::Result<()> {
    if draft_dir.exists() {
        fs::remove_dir_all(draft_dir)?;
    }
    Ok(())
}

fn rev_dir(draft_dir: &Path, rev: u32) -> PathBuf {
    draft_dir.join(REVS_DIR_NAME).join(format!("rev-{rev}"))
}

fn snapshot_revision(draft_dir: &Path, rev: u32) -> io::Result<()> {
    let dst = rev_dir(draft_dir, rev);
    if dst.exists() {
        fs::remove_dir_all(&dst)?;
    }
    fs::create_dir_all(&dst)?;
    let mut copied = 0usize;
    copy_dir_recursive(draft_dir, draft_dir, &dst, &mut copied)?;
    Ok(())
}

fn collect_rel_paths(root: &Path) -> HashSet<String> {
    collect_file_bytes(root).into_keys().collect()
}

fn collect_file_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    if root.is_dir() {
        walk_bytes(root, root, &mut out);
    }
    out
}

fn walk_bytes(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !SKIP_DIRS.contains(&name_str.as_ref()) {
                walk_bytes(root, &path, out);
            }
        } else if meta.is_file() && !META_FILES.contains(&name_str.as_ref()) {
            if let (Ok(rel), Ok(bytes)) = (path.strip_prefix(root), fs::read(&path)) {
                out.insert(rel.to_string_lossy().replace('\\', "/"), bytes);
            }
        }
    }
}

fn diff_stats(
    prev: &BTreeMap<String, Vec<u8>>,
    curr: &BTreeMap<String, Vec<u8>>,
) -> (u32, u32, u32) {
    let mut keys: HashSet<&String> = HashSet::new();
    keys.extend(prev.keys());
    keys.extend(curr.keys());
    let (mut files, mut ins, mut del) = (0u32, 0u32, 0u32);
    for k in keys {
        let a = prev.get(k);
        let b = curr.get(k);
        if a == b {
            continue;
        }
        files += 1;
        let la = a.map(|v| count_lines(v)).unwrap_or(0);
        let lb = b.map(|v| count_lines(v)).unwrap_or(0);
        if lb >= la {
            ins += (lb - la) as u32;
        } else {
            del += (la - lb) as u32;
        }
    }
    (files, ins, del)
}

fn count_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|&&b| b == b'\n').count() + 1
}

#[cfg(test)]
mod tests {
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
        assert_eq!(files, 2);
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
}
