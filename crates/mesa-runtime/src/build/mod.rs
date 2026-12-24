//! Builds the Android app of a project on the phone itself, as a test app with a name of its
//! own that stands beside the real one.
//!
//! [`Plan`] reads what the project needs. A plain app is built by `guest/build.sh` inside of
//! Ubuntu. For all others [`recipe`] does what the project does on GitHub. [`build`] runs one of
//! them and tells how far it is.

mod plan;
mod recipe;
mod run;

use std::path::{Component, Path, PathBuf};

use crate::ubuntu::links::remove_tree;

pub use plan::{hands, heap_mb, Buildable, Plan};
pub use recipe::Recipe;
pub use run::{build, Build, News, Place};

/// Where everything for building lies in Ubuntu.
pub const TOOLS: &str = "/opt/mesa-android";

/// What building a project makes, as a folder of Ubuntu.
fn work_folder(project: &str) -> String {
    format!("{TOOLS}/work/{project}")
}

/// The file that remembers how long the last build of a project took.
fn time_file(rootfs: &Path, project: &str) -> PathBuf {
    let work = rootfs.join(work_folder(project).trim_start_matches('/'));
    work.join("minutes")
}

/// How many minutes the last build took, or 0 when there was none.
pub fn last_minutes(rootfs: &Path, project: &str) -> u32 {
    let text = std::fs::read_to_string(time_file(rootfs, project));
    text.ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

pub fn note_minutes(rootfs: &Path, project: &str, minutes: u32) {
    let noted = std::fs::write(time_file(rootfs, project), minutes.to_string());
    if let Err(err) = noted {
        log::warn!("the time of a build could not be noted: {err}");
    }
}

/// Delete what building a project made. The project itself is gone already.
pub fn forget(rootfs: &Path, project: &str) {
    let mut parts = Path::new(project).components();
    let is_name = matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none();
    let work = rootfs.join(work_folder(project).trim_start_matches('/'));
    if is_name && work.is_dir() {
        if let Err(err) = remove_tree(rootfs, &work) {
            log::warn!("what was built from {project} could not be deleted: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_belongs_to_the_project_is_forgotten() {
        let dir = tempfile::tempdir().expect("a folder");
        let work = dir.path().join("opt/mesa-android/work");
        for name in ["star", "moon"] {
            std::fs::create_dir_all(work.join(name).join("build")).expect("folders");
        }
        for odd in ["", ".", "..", "../work", "/", "sun"] {
            forget(dir.path(), odd);
        }
        assert!(work.join("star").is_dir() && work.join("moon").is_dir());
        assert_eq!(last_minutes(dir.path(), "star"), 0);
        note_minutes(dir.path(), "star", 12);
        assert_eq!(last_minutes(dir.path(), "star"), 12);
        forget(dir.path(), "star");
        assert!(!work.join("star").exists() && work.join("moon").is_dir());
    }
}
