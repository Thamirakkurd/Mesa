//! The pictures, 3D models, sounds and videos of a project, wherever they are in it.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;

use mesa_proto::{made_kind, Asset};

use crate::util::newest::is_made;

/// So many are shown.
const MOST: usize = 400;
/// So many files and folders are looked at. Enough for a large game.
const MOST_LOOKED: usize = 30_000;

/// Those below `root`, with whole paths from there, and whether there are more. What tools make
/// and hidden folders are left out.
pub fn find(root: &Path) -> (Vec<Asset>, bool) {
    let mut found = Vec::new();
    let mut looked = 0;
    // Nearest folders first: what lies deep comes from others more often.
    let mut folders = VecDeque::from([(root.to_owned(), String::new())]);
    while let Some((folder, rel)) = folders.pop_front() {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            looked += 1;
            if looked > MOST_LOOKED || found.len() > MOST {
                found.truncate(MOST);
                sort(&mut found);
                return (found, true);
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
            } else if kind.is_file() && made_kind(&path).is_some() {
                let size_bytes = entry.metadata().map_or(0, |about| about.len());
                found.push(Asset { path, size_bytes });
            }
        }
    }
    sort(&mut found);
    (found, false)
}

fn sort(found: &mut [Asset]) {
    found.sort_by_cached_key(|asset| asset.path.to_lowercase());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_finds_what_can_be_seen_and_heard() {
        let dir = tempfile::tempdir().expect("a folder");
        for path in [
            "models/smith.glb",
            "icon.png",
            "sounds/Jump.wav",
            "main.gd",
            "icon.png.import",
            ".godot/imported/icon.png",
            "node_modules/x/logo.svg",
        ] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
            fs::write(path, "12345").expect("a file");
        }
        let (found, more) = find(dir.path());
        let names: Vec<&str> = found.iter().map(|asset| asset.path.as_str()).collect();
        assert_eq!(names, ["icon.png", "models/smith.glb", "sounds/Jump.wav"]);
        assert_eq!(found[0].size_bytes, 5);
        assert!(!more);
        assert_eq!(find(&dir.path().join("nothing")), (Vec::new(), false));
    }
}
