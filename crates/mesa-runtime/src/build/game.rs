//! A game made with Godot, which becomes an app in its own way.

use std::fs;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

use super::plan::Plan;
use super::FOLDER_OF_GAMES;

const PROJECT: &str = "project.godot";
/// An icon that is larger than this is not shown.
const LARGEST: u64 = 2_000_000;
/// What Godot takes with all that it needs, and its part for Android.
const GODOT_MB: u32 = 884;
const TEMPLATE_MB: u32 = 103;

/// The folder of the game: the project itself, or one in it.
pub(super) fn find(root: &Path) -> Option<PathBuf> {
    if root.join(PROJECT).is_file() {
        return Some(root.to_owned());
    }
    let mut folders: Vec<PathBuf> = fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders
        .into_iter()
        .find(|folder| folder.join(PROJECT).is_file())
}

/// `key="value"` in the project's settings.
fn setting(text: &str, key: &str) -> Option<String> {
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))?;
    let value = value.trim().trim_start_matches('&').trim_matches('"');
    (!value.is_empty()).then(|| value.to_owned())
}

/// The picture as an address that holds all of it.
fn icon(home: &Path, address: &str) -> Option<String> {
    let path = home.join(address.strip_prefix("res://")?);
    let kind = match path.extension()?.to_str()? {
        "png" => "png",
        "svg" => "svg+xml",
        "webp" => "webp",
        _ => return None,
    };
    if fs::metadata(&path).ok()?.len() > LARGEST {
        return None;
    }
    let picture = STANDARD.encode(fs::read(&path).ok()?);
    Some(format!("data:image/{kind};base64,{picture}"))
}

pub fn read(root: &Path, usual_name: String) -> Option<Plan> {
    let home = find(root)?;
    let text = fs::read_to_string(home.join(PROJECT)).ok()?;
    let relative = home.strip_prefix(root).unwrap_or(Path::new(""));
    let picture = setting(&text, "config/icon").and_then(|address| icon(&home, &address));
    Some(Plan {
        is_game: true,
        home: relative.to_string_lossy().into_owned(),
        name: setting(&text, "config/name").unwrap_or(usual_name),
        icon: picture.unwrap_or_default(),
        ..Plan::default()
    })
}

/// So many megabytes are still missing for it. The Linux with Godot stands beside Ubuntu.
pub fn missing_mb(rootfs: &Path) -> u32 {
    let has_godot = rootfs
        .parent()
        .is_some_and(|data| crate::programs::is_there(data, "godot"));
    let templates = rootfs.join("root/.local/share/godot/export_templates");
    let has_template = fs::read_dir(templates)
        .into_iter()
        .flatten()
        .flatten()
        .any(|version| version.path().join("android_release.apk").is_file());
    let godot = if has_godot { 0 } else { GODOT_MB };
    godot + if has_template { 0 } else { TEMPLATE_MB }
}

/// Where the copy of a game stays, from which its app is made.
pub fn work_folder(rootfs: &Path, project: &str) -> PathBuf {
    rootfs.join(FOLDER_OF_GAMES).join(project)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_is_found_and_read() {
        let dir = tempfile::tempdir().expect("a folder");
        assert!(read(dir.path(), "Akre".to_owned()).is_none());
        let game = dir.path().join("game");
        fs::create_dir_all(&game).expect("folders");
        let text = "config_version=5\n\n[application]\n\nconfig/name=\"Smith of Akre\"\n\
                    config/icon=\"res://icon.svg\"\n";
        fs::write(game.join(PROJECT), text).expect("a project");
        fs::write(game.join("icon.svg"), "<svg/>").expect("an icon");
        let plan = read(dir.path(), "Akre".to_owned()).expect("a game");
        assert_eq!(
            (plan.home.as_str(), plan.name.as_str()),
            ("game", "Smith of Akre")
        );
        assert_eq!(plan.icon, "data:image/svg+xml;base64,PHN2Zy8+");
        assert!(plan.is_game);
        // A game without a name is called like its folder.
        fs::write(game.join(PROJECT), "config_version=5\n").expect("a project");
        let plan = read(dir.path(), "Akre".to_owned()).expect("a game");
        assert_eq!((plan.name.as_str(), plan.icon.as_str()), ("Akre", ""));
    }

    #[test]
    fn what_is_still_missing() {
        let dir = tempfile::tempdir().expect("a folder");
        let ubuntu = dir.path().join("ubuntu");
        assert_eq!(missing_mb(&ubuntu), GODOT_MB + TEMPLATE_MB);
        let version = ubuntu.join("root/.local/share/godot/export_templates/4.8.stable");
        let godot = dir.path().join("programs/usr/bin");
        for folder in [&version, &godot] {
            fs::create_dir_all(folder).expect("folders");
        }
        fs::write(godot.join("godot"), "").expect("a file");
        assert_eq!(missing_mb(&ubuntu), TEMPLATE_MB);
        fs::write(version.join("android_release.apk"), "").expect("a file");
        assert_eq!(missing_mb(&ubuntu), 0);
    }
}
