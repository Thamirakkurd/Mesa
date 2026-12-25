//! Builds the Android app of a project on the phone itself, as a test app with a name of its
//! own that stands beside the real one.
//!
//! [`Plan`] reads what the project needs. A plain app is built by `guest/build.sh` inside of
//! Ubuntu. For all others [`recipe`] does what the project does on GitHub. [`build`] runs one of
//! them and tells how far it is.

mod game;
mod plan;
mod recipe;
mod run;
mod tune;

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::ubuntu::links::remove_tree;

pub use plan::{hands, heap_mb, Buildable, Plan};
pub use recipe::Recipe;
pub use run::{build, write_scripts, Build, Log, News, Place, TOOLS_SCRIPT};
pub use tune::keep as keep_numbers;

/// Where everything for building lies in Ubuntu.
pub const TOOLS: &str = "/opt/mesa-android";

/// Games are made by a program in the other Linux, which sees the home folder only.
const FOLDER_OF_GAMES: &str = "root/.cache/mesa-game";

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

fn installed_file(rootfs: &Path, project: &str) -> PathBuf {
    let work = rootfs.join(work_folder(project).trim_start_matches('/'));
    work.join("installed")
}

/// What Android calls the test app that was installed last, and when its build began.
pub fn installed(rootfs: &Path, project: &str) -> Option<(String, SystemTime)> {
    let text = std::fs::read_to_string(installed_file(rootfs, project)).ok()?;
    let (id, began_ms) = text.trim().split_once('\n')?;
    let began = Duration::from_millis(began_ms.parse().ok()?);
    Some((id.to_owned(), SystemTime::UNIX_EPOCH + began))
}

pub fn note_installed(rootfs: &Path, project: &str, id: &str, began: SystemTime) {
    let began = began.duration_since(SystemTime::UNIX_EPOCH);
    let text = format!("{id}\n{}", began.unwrap_or_default().as_millis());
    if let Err(err) = std::fs::write(installed_file(rootfs, project), text) {
        log::warn!("the test app could not be noted: {err}");
    }
}

/// The user has removed the test app.
pub fn forget_installed(rootfs: &Path, project: &str) {
    let _ = std::fs::remove_file(installed_file(rootfs, project));
}

/// Whether this is the name of one folder, and no way to somewhere else.
pub fn is_name(project: &str) -> bool {
    let mut parts = Path::new(project).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

/// Delete what building a project made. The project itself is gone already.
pub fn forget(rootfs: &Path, project: &str) {
    if !is_name(project) {
        return;
    }
    let work = rootfs.join(work_folder(project).trim_start_matches('/'));
    for work in [work, game::work_folder(rootfs, project)] {
        if work.is_dir() {
            if let Err(err) = remove_tree(rootfs, &work) {
                log::warn!("what was built from {project} could not be deleted: {err}");
            }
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
        let game = dir.path().join("root/.cache/mesa-game/star");
        std::fs::create_dir_all(game.join("copy")).expect("folders");
        for odd in ["", ".", "..", "../work", "/", "sun"] {
            forget(dir.path(), odd);
        }
        assert!(work.join("star").is_dir() && work.join("moon").is_dir());
        assert_eq!(last_minutes(dir.path(), "star"), 0);
        note_minutes(dir.path(), "star", 12);
        assert_eq!(last_minutes(dir.path(), "star"), 12);
        assert_eq!(installed(dir.path(), "star"), None);
        let began = SystemTime::UNIX_EPOCH + Duration::from_millis(1_766_000_000_123);
        note_installed(dir.path(), "star", "com.star.mesatest", began);
        let known = Some(("com.star.mesatest".to_owned(), began));
        assert_eq!(installed(dir.path(), "star"), known);
        forget_installed(dir.path(), "star");
        assert_eq!(installed(dir.path(), "star"), None);
        forget(dir.path(), "star");
        assert!(!work.join("star").exists() && work.join("moon").is_dir());
        assert!(!game.exists());
    }
}
