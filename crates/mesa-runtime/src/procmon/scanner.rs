//! Reusable `/proc` directory scanner.
//!
//! `comm` is already part of each `stat` line (field 2), so this module never
//! opens the separate `/proc/<pid>/comm` file. The `path`, `line` and `stats`
//! scratch buffers live on the scanner and are cleared between passes so the
//! 3-second PPK scan stays allocation-light.

use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;

use super::stat::{parse_stat, ProcStat};

/// Reads every numeric `/proc/<pid>/stat` visible to the current UID.
pub struct ProcScanner {
    root: PathBuf,
    path: PathBuf,
    line: String,
    stats: Vec<ProcStat>,
}

impl ProcScanner {
    /// Build a scanner rooted at an arbitrary directory (also used by tests).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            path: PathBuf::new(),
            line: String::new(),
            stats: Vec::new(),
        }
    }

    /// Scanner for the host's `/proc` mount.
    pub fn system() -> Self {
        Self::new("/proc")
    }

    /// Rescan the directory, reusing all scratch buffers.
    ///
    /// Entries that vanish mid-scan (a process exiting) are skipped silently.
    pub fn scan(&mut self) -> &[ProcStat] {
        self.path.clear();
        self.line.clear();
        self.stats.clear();

        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(_) => return &self.stats,
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }

            self.path.clear();
            self.path.push(&self.root);
            self.path.push(&file_name);
            self.path.push("stat");

            self.line.clear();
            let read = File::open(&self.path).and_then(|mut f| f.read_to_string(&mut self.line));
            if read.is_err() {
                continue;
            }
            if let Some(stat) = parse_stat(&self.line) {
                self.stats.push(stat);
            }
        }
        &self.stats
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::ProcScanner;

    fn write_stat(root: &Path, pid: u32, comm: &str) {
        let dir = root.join(pid.to_string());
        fs::create_dir_all(&dir).expect("pid dir");
        fs::write(
            dir.join("stat"),
            format!("{pid} ({comm}) S 1 {pid} {pid} 0 -1 4194560 1 2 3 4 5 6 7 8 9 10 11 12"),
        )
        .expect("stat file");
    }

    #[test]
    fn scans_fake_proc_and_skips_non_numeric_entries() {
        let tmp = tempfile::tempdir().expect("tempdir");
        write_stat(tmp.path(), 11, "sh");
        write_stat(tmp.path(), 22, "my (weird) name");
        write_stat(tmp.path(), 33, "libproot.so");
        fs::create_dir_all(tmp.path().join("self")).expect("non-numeric entry");

        let mut scanner = ProcScanner::new(tmp.path());
        let mut pids: Vec<u32> = scanner.scan().iter().map(|s| s.pid).collect();
        pids.sort_unstable();
        assert_eq!(pids, vec![11, 22, 33]);
        let weird = scanner.scan().iter().find(|s| s.pid == 22).expect("pid 22");
        assert_eq!(weird.comm, "my (weird) name");

        write_stat(tmp.path(), 44, "sleep");
        let mut pids: Vec<u32> = scanner.scan().iter().map(|s| s.pid).collect();
        pids.sort_unstable();
        assert_eq!(pids, vec![11, 22, 33, 44]);
    }

    #[test]
    fn missing_root_yields_an_empty_snapshot() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut scanner = ProcScanner::new(tmp.path().join("absent"));
        assert!(scanner.scan().is_empty());
    }
}
