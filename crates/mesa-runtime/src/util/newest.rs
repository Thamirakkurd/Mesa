//! When something in a project was changed last.

use std::fs;
use std::path::Path;
use std::time::SystemTime;

/// Folders that tools fill, and not people.
const MADE: [&str; 9] = [
    "node_modules",
    "target",
    "build",
    "dist",
    "out",
    "vendor",
    "__pycache__",
    "tmp",
    "storage",
];
/// Files that change while a site is only looked at.
const KEPT_BY_TOOLS: [&str; 5] = ["sqlite3", "sqlite", "db", "log", "pyc"];
const DEEPEST: usize = 12;

/// Whether a folder with this name holds what tools make.
pub fn is_made(name: &str) -> bool {
    MADE.contains(&name)
}

/// The time of the newest file below `root`, without what tools make.
pub fn newest_change(root: &Path) -> Option<SystemTime> {
    look(root, 0)
}

fn look(dir: &Path, deep: usize) -> Option<SystemTime> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let times = entries.filter_map(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let kind = entry.file_type().ok()?;
        if kind.is_dir() {
            let is_own = !name.starts_with('.') && !is_made(&name) && deep < DEEPEST;
            return is_own.then(|| look(&entry.path(), deep + 1)).flatten();
        }
        let end = name.rsplit('.').next().unwrap_or("");
        let is_own = kind.is_file() && !KEPT_BY_TOOLS.contains(&end);
        is_own
            .then(|| entry.metadata().ok()?.modified().ok())
            .flatten()
    });
    times.max()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn only_what_people_write_counts() {
        let dir = tempfile::tempdir().expect("a folder");
        let hour = |number: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(number * 3600);
        for (path, at) in [
            ("src/page.py", 5),
            ("readme", 3),
            ("node_modules/x/index.js", 9),
            (".git/index", 8),
            ("db.sqlite3", 7),
        ] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
            let file = fs::File::create(path).expect("a file");
            file.set_modified(hour(at)).expect("a time");
        }
        assert_eq!(newest_change(dir.path()), Some(hour(5)));
        assert_eq!(newest_change(&dir.path().join("nothing")), None);
    }
}
