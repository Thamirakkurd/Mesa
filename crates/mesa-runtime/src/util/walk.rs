//! Goes through all files of a folder.

use std::collections::VecDeque;
use std::fs::{self, DirEntry};
use std::path::Path;

use super::newest::is_made;

/// Shows each file below `root` to `look`, with its path from there, until that says "false" or
/// `most` files and folders were seen. Tells whether that was all of them. What tools make and
/// hidden folders are left out.
pub fn each_file(root: &Path, most: usize, mut look: impl FnMut(String, DirEntry) -> bool) -> bool {
    let mut seen = 0;
    // Nearest folders first: what lies deep comes from others more often.
    let mut folders = VecDeque::from([(root.to_owned(), String::new())]);
    while let Some((folder, rel)) = folders.pop_front() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            seen += 1;
            if seen > most {
                return false;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.starts_with('.') || (kind.is_dir() && is_made(&name)) {
                continue;
            }
            let path = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if kind.is_dir() {
                folders.push_back((entry.path(), path));
            } else if kind.is_file() && !look(path, entry) {
                return false;
            }
        }
    }
    true
}
