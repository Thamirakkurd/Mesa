//! Deterministic 750 ms mtime watcher with 300 ms debounce for Draft UI.
//!
//! Catches edits from both direct-API tools and CLI harnesses, then classifies
//! changed paths via `mesa_core::ui_draft::classify_changes`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use mesa_core::ui_draft::{classify_changes, DraftAction};
use mesa_proto::UiFramework;
use tokio::sync::mpsc;

use super::{is_skipped_dir, DRAFT_META_FILES};

/// Polling cadence (750 ms) and debounce window (300 ms) from the Phase 5 plan.
pub const POLL_INTERVAL: Duration = Duration::from_millis(750);
pub const DEBOUNCE_WINDOW: Duration = Duration::from_millis(300);

/// Event emitted when settled file edits require a Draft UI action.
#[derive(Debug, Clone)]
pub struct WatchEvent {
    pub action: DraftAction,
    pub changed_paths: Vec<String>,
}

/// Spawn a background mtime watcher task for `draft_dir`.
///
/// The task exits cleanly when `tx` is dropped or the returned `JoinHandle` is
/// aborted.
pub fn spawn_watcher(
    draft_dir: PathBuf,
    framework: UiFramework,
    tx: mpsc::Sender<WatchEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Directory walks are blocking syscalls: keep them off the async
        // worker threads.
        let mut prev = scan_mtimes_blocking(draft_dir.clone()).await;
        loop {
            tokio::time::sleep(POLL_INTERVAL).await;
            let next = scan_mtimes_blocking(draft_dir.clone()).await;
            let changed = diff_mtimes(&prev, &next);
            if changed.is_empty() {
                continue;
            }
            tokio::time::sleep(DEBOUNCE_WINDOW).await;
            let settled = scan_mtimes_blocking(draft_dir.clone()).await;
            let all_changed = diff_mtimes(&prev, &settled);
            prev = settled;
            let refs: Vec<&str> = all_changed.iter().map(String::as_str).collect();
            let action = classify_changes(framework, &refs);
            if action != DraftAction::Noop {
                let ev = WatchEvent {
                    action,
                    changed_paths: all_changed,
                };
                if tx.send(ev).await.is_err() {
                    break;
                }
            }
        }
    })
}

/// Run one directory walk on the blocking pool.
async fn scan_mtimes_blocking(root: PathBuf) -> HashMap<String, SystemTime> {
    tokio::task::spawn_blocking(move || scan_mtimes(&root))
        .await
        .unwrap_or_default()
}

/// Snapshot relative path → mtime for all regular files under `root`.
pub fn scan_mtimes(root: &Path) -> HashMap<String, SystemTime> {
    let mut out = HashMap::new();
    walk_mtimes(root, root, &mut out, 0);
    out
}

/// Recursion cap: a symlink loop or a pathological tree must never hang the
/// watcher.
const MAX_SCAN_DEPTH: usize = 64;

fn walk_mtimes(root: &Path, dir: &Path, out: &mut HashMap<String, SystemTime>, depth: usize) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        // `symlink_metadata` never follows a link: a symlinked directory
        // could point outside the draft dir (or loop back into it).
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !is_skipped_dir(&name_str) {
                walk_mtimes(root, &path, out, depth + 1);
            }
        } else if meta.is_file() && !DRAFT_META_FILES.contains(&name_str.as_ref()) {
            if let Ok(mtime) = meta.modified() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.insert(rel.to_string_lossy().replace('\\', "/"), mtime);
                }
            }
        }
    }
}

fn diff_mtimes(
    prev: &HashMap<String, SystemTime>,
    next: &HashMap<String, SystemTime>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (k, v) in next {
        if prev.get(k) != Some(v) {
            changed.push(k.clone());
        }
    }
    for k in prev.keys() {
        if !next.contains_key(k) {
            changed.push(k.clone());
        }
    }
    changed.sort();
    changed
}

#[cfg(test)]
mod tests {
    use super::scan_mtimes;
    use std::fs;

    #[test]
    fn mesa_revision_snapshots_and_status_never_trigger_the_watcher() {
        let root = std::env::temp_dir().join(format!("mesa-watch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let rev = root.join(".mesa-revs").join("rev-1");
        fs::create_dir_all(&rev).unwrap();
        fs::write(root.join("build.gradle.kts"), "plugins {}\n").unwrap();
        fs::write(rev.join("build.gradle.kts"), "plugins {}\n").unwrap();
        fs::write(root.join(".mesa-draft-status.json"), "{}").unwrap();
        fs::write(root.join(".mesa-harness.json"), "{}").unwrap();

        let seen = scan_mtimes(&root);
        let mut keys: Vec<&String> = seen.keys().collect();
        keys.sort();
        assert_eq!(keys, vec!["build.gradle.kts"]);
        let _ = fs::remove_dir_all(&root);
    }
}
