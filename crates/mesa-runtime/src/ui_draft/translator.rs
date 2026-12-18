//! Runtime runner for the pure-Rust Kotlin translator (`mesa-core`).
//!
//! Reads `.kt` and `res/**/*.xml` files from the draft folder, runs
//! `mesa_core::ui_draft::translate_project`, updates the loopback preview
//! host's in-memory `/translator/*` files, and bumps the revision counter.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use mesa_core::ui_draft::{translate_project, TranslatedBundle};

use super::host::DraftHostContent;
use super::is_skipped_dir;

const MAX_FILES: usize = 250;
const MAX_FILE_BYTES: u64 = 128 * 1024;

/// Translate `draft_dir` and publish the result into `host_content`.
pub fn refresh_translator(
    draft_dir: &Path,
    host_content: &Arc<Mutex<DraftHostContent>>,
) -> TranslatedBundle {
    let owned = collect_kotlin_sources(draft_dir);
    let refs: Vec<(&str, &str)> = owned
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let bundle = translate_project(&refs);
    if let Ok(mut state) = host_content.lock() {
        state.translator_files = bundle.files.clone();
        state.rev = state.rev.saturating_add(1);
    }
    bundle
}

fn collect_kotlin_sources(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    walk_sources(root, root, &mut out, 0);
    out
}

/// Recursion cap for the source walk (symlink loops are skipped anyway).
const MAX_WALK_DEPTH: usize = 64;

fn walk_sources(root: &Path, dir: &Path, out: &mut Vec<(String, String)>, depth: usize) {
    if out.len() >= MAX_FILES || depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_FILES {
            break;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        // Never follow symlinks: they may escape the draft dir or loop.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if !is_skipped_dir(&name_str) {
                walk_sources(root, &path, out, depth + 1);
            }
        } else if meta.is_file() && meta.len() <= MAX_FILE_BYTES {
            let is_relevant = name_str.ends_with(".kt") || name_str.ends_with(".xml");
            if is_relevant {
                if let (Ok(rel), Ok(text)) = (path.strip_prefix(root), fs::read_to_string(&path)) {
                    out.push((rel.to_string_lossy().replace('\\', "/"), text));
                }
            }
        }
    }
}
