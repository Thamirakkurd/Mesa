//! Builds the Android app of a project on the phone itself, as a test app with a name of its
//! own that stands beside the real one.
//!
//! [`Plan`] reads what the project needs. `guest/build.sh` does the work inside of Ubuntu, and
//! [`build`] runs it and tells how far it is.

mod plan;
mod run;

use std::path::{Component, Path};

use crate::ubuntu::links::remove_tree;

pub use plan::{heap_mb, Buildable, Plan};
pub use run::{build, Build, News, Place};

/// Where everything for building lies in Ubuntu.
pub const TOOLS: &str = "/opt/mesa-android";

/// What building a project makes, as a folder of Ubuntu.
fn work_folder(project: &str) -> String {
    format!("{TOOLS}/work/{project}")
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
        forget(dir.path(), "star");
        assert!(!work.join("star").exists() && work.join("moon").is_dir());
    }
}
