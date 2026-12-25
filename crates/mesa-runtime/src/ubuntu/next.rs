//! The next release of Ubuntu: it is set up beside the one in use, gets all that the user had,
//! and is used only when everything works in it. The one before stays for the way back.
//!
//! Each Ubuntu keeps the folder that it was made in. Files with more than one name lead to a
//! place in it by the whole path, so renaming the folder would break them. A small file says
//! which one is in use.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use mesa_proto::UbuntuState;

use super::{fixups, prepare, ubuntu_rootfs_dir};
use crate::build::TOOLS;
use crate::programs::{run_work, News, Work};
use crate::resources::storage;
use crate::shell::ShellLauncher;

/// Which folder is in use, and which one was before.
const ACTIVE: &str = "ubuntu.active";
const BEFORE: &str = "ubuntu.before";
const FIRST: &str = "ubuntu";
const SCRIPT: &str = include_str!("guest_move.sh");
/// Where the old one sees the new one.
const NEXT: &str = "/mnt/next";
/// These are large, and only Mesa uses them. They go over to the new one, and back again.
const MODELS: &str = "root/.mesa/models";
/// What a fresh Ubuntu with its tools takes, besides what is copied.
const FRESH: u64 = 1_800_000_000;

fn named(data: &Path, file: &str) -> Option<String> {
    let name = fs::read_to_string(data.join(file)).ok()?;
    let name = name.trim();
    let is_version = |rest: &str| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
    };
    let is_ours = name == FIRST || name.strip_prefix("ubuntu-").is_some_and(is_version);
    is_ours.then(|| name.to_owned())
}

/// The folder of the Ubuntu that is in use.
pub(super) fn active(data: &Path) -> PathBuf {
    data.join(named(data, ACTIVE).unwrap_or_else(|| FIRST.to_owned()))
}

/// The folder of the one that stays for the way back.
pub fn before(data: &Path) -> Option<PathBuf> {
    let folder = data.join(named(data, BEFORE)?);
    (folder.is_dir() && folder != active(data)).then_some(folder)
}

/// `24.04.3`, as it says itself.
fn release(rootfs: &Path) -> String {
    let about = fs::read_to_string(rootfs.join("etc/os-release")).unwrap_or_default();
    let version = about.lines().find_map(|line| line.strip_prefix("VERSION="));
    let version = version.unwrap_or_default().trim_matches('"');
    version.split(' ').next().unwrap_or_default().to_owned()
}

/// "26.4" for 26.04.1, to compare them.
fn order(version: &str) -> Vec<u32> {
    let parts = version.split('.').take(2);
    parts.filter_map(|part| part.parse().ok()).collect()
}

fn next_folder(data: &Path) -> PathBuf {
    data.join(format!("ubuntu-{}", fixups::UBUNTU_VERSION))
}

/// How it is now, without the size of the one before.
pub fn state(data: &Path) -> UbuntuState {
    let version = release(&ubuntu_rootfs_dir(data));
    let newest = fixups::UBUNTU_VERSION;
    let is_there = before(data).is_some_and(|folder| folder == next_folder(data));
    let is_old = !version.is_empty() && order(&version) < order(newest);
    // Nothing in one that is half deleted says which it was.
    let before = before(data).map(|folder| match release(&folder) {
        version if version.is_empty() => "before".to_owned(),
        version => version,
    });
    UbuntuState {
        next: if is_old && !is_there { newest } else { "" }.to_owned(),
        before: before.unwrap_or_default(),
        version,
        ..UbuntuState::default()
    }
}

/// Set up the next Ubuntu and go over to it. `tell` hears what is done now and how far it is,
/// of 100. Returns the names of small tools that do not start in it.
///
/// Nothing may work in the old one meanwhile: what it writes would stay behind.
pub async fn move_on(
    data: &Path,
    launcher: &ShellLauncher,
    mut tell: impl FnMut(&str, u8),
) -> Result<Vec<String>, String> {
    let old = ubuntu_rootfs_dir(data);
    let new = next_folder(data);
    if new == old || before(data).as_ref() == Some(&new) {
        return Err("The newest Ubuntu is there already".to_owned());
    }
    // The tools for building apps can be downloaded again, all else cannot.
    let sizes = ["root", "opt", "usr/local", "home"].map(|part| storage::size(&old.join(part)));
    let models = storage::size(&old.join(MODELS));
    let needed = sizes.iter().sum::<u64>().saturating_sub(models) + FRESH;
    let tools = storage::size(&old.join(&TOOLS[1..]));
    let with_tools = storage::check_room(data, needed).is_ok();
    if !with_tools {
        storage::check_room(data, needed.saturating_sub(tools))?;
    }

    // One that was not finished last time. The AI models may have been in it already.
    if !old.join(MODELS).exists() {
        hand_over(&new, &old).map_err(|err| err.to_string())?;
    }
    remove(&new)?;
    prepare(data, &new, |percent| tell("Downloading", percent / 5)).await?;
    for home in [&old, &new] {
        furnish(home).map_err(|err| err.to_string())?;
    }
    let work = |rootfs: &Path, args: &[&str], binds: Vec<String>| Work {
        launcher: other_linux(launcher, rootfs),
        script: "move.sh",
        args: args.iter().map(|&arg| arg.to_owned()).collect(),
        binds,
    };
    tell("Copying your things", 22);
    let args: &[&str] = if with_tools {
        &["pack", "tools"]
    } else {
        &["pack"]
    };
    let bind = vec![format!("{}:{NEXT}", new.display())];
    let packed = run_work(work(&old, args, bind), |news| {
        if matches!(news, News::Part(_)) {
            tell("Copying your things", 40);
        }
    });
    packed.await?;

    tell("Setting up", 50);
    let mut broken = Vec::new();
    let settled = run_work(work(&new, &["settle"], Vec::new()), |news| match news {
        News::Part(part) => tell("Setting up", 50 + part.min(4) * 12),
        News::Says(name) => broken.push(name),
        _ => {}
    });
    settled.await?;

    tell("Going over", 98);
    hand_over(&old, &new).map_err(|err| format!("The AI models could not go over: {err}"))?;
    let name = |folder: &Path| folder.file_name().map(|name| name.to_owned());
    let switch = || -> io::Result<()> {
        write_name(data, BEFORE, name(&old))?;
        write_name(data, ACTIVE, name(&new))
    };
    switch().map_err(|err| err.to_string())?;
    Ok(broken)
}

/// Change over to the other Ubuntu. This one stays, so it goes both ways.
pub fn move_back(data: &Path) -> Result<(), String> {
    let new = ubuntu_rootfs_dir(data);
    let old = before(data).ok_or("There is no other Ubuntu to go back to")?;
    let name = |folder: &Path| folder.file_name().map(|name| name.to_owned());
    let switch = || -> io::Result<()> {
        hand_over(&new, &old)?;
        write_name(data, ACTIVE, name(&old))?;
        write_name(data, BEFORE, name(&new))
    };
    switch().map_err(|err| err.to_string())
}

/// Delete the Ubuntu that is not in use.
pub fn remove_before(data: &Path) -> Result<(), String> {
    if let Some(folder) = before(data) {
        remove(&folder)?;
    }
    fs::remove_file(data.join(BEFORE)).map_err(|err| err.to_string())
}

fn remove(folder: &Path) -> Result<(), String> {
    if !folder.exists() {
        return Ok(());
    }
    // Some programs lock their folders, even for the one who owns them.
    let removed = fs::remove_dir_all(folder).or_else(|_| {
        unlock(folder)?;
        fs::remove_dir_all(folder)
    });
    removed.map_err(|err| format!("{} could not be deleted: {err}", folder.display()))
}

fn unlock(folder: &Path) -> io::Result<()> {
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            unlock(&entry.path())?;
        }
    }
    Ok(())
}

fn write_name(data: &Path, file: &str, name: Option<std::ffi::OsString>) -> io::Result<()> {
    let name = name.ok_or_else(|| io::Error::other("the folder has no name"))?;
    let new = data.join(format!("{file}.new"));
    fs::write(&new, name.as_encoded_bytes())?;
    fs::rename(&new, data.join(file))
}

/// The AI models move without being copied.
fn hand_over(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (from.join(MODELS), to.join(MODELS));
    if !from.is_dir() {
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    // An empty one may stand there already.
    let _ = fs::remove_dir(&to);
    fs::rename(&from, &to)
}

fn furnish(rootfs: &Path) -> io::Result<()> {
    let share = rootfs.join(crate::shell::SHARE);
    fs::create_dir_all(&share)?;
    fs::create_dir_all(rootfs.join(&NEXT[1..]))?;
    fs::write(share.join("tools.sh"), crate::build::TOOLS_SCRIPT)?;
    fs::write(share.join("move.sh"), SCRIPT)
}

/// The same layer with another Linux in it. Always PRoot: installing, updating and moving
/// stay there.
pub fn other_linux(launcher: &ShellLauncher, other: &Path) -> ShellLauncher {
    other_linux_with_layer(launcher, other, false)
}

/// The same layer with another Linux in it, using the faster layer (vroot) when `fast` is true.
pub fn other_linux_with_layer(
    launcher: &ShellLauncher,
    other: &Path,
    fast: bool,
) -> ShellLauncher {
    let mut launcher = launcher.clone().with_fast_layer(fast);
    if let ShellLauncher::Proot { rootfs, .. } = &mut launcher {
        *rootfs = other.to_owned();
    }
    launcher
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ubuntu(data: &Path, name: &str, version: &str) -> PathBuf {
        let folder = data.join(name);
        fs::create_dir_all(folder.join("etc")).unwrap();
        fs::create_dir_all(folder.join("root")).unwrap();
        let about = format!("NAME=\"Ubuntu\"\nVERSION=\"{version} LTS (A B)\"\nID=ubuntu\n");
        fs::write(folder.join("etc/os-release"), about).unwrap();
        folder
    }

    #[test]
    fn it_goes_over_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert_eq!(ubuntu_rootfs_dir(data), data.join("ubuntu"));
        let old = ubuntu(data, "ubuntu", "24.04.3");
        fs::create_dir_all(old.join(MODELS)).unwrap();
        fs::write(old.join(MODELS).join("a.gguf"), "model").unwrap();
        let now = state(data);
        assert_eq!(
            (now.version.as_str(), now.next.as_str()),
            ("24.04.3", "26.04")
        );

        let new = ubuntu(data, "ubuntu-26.04", "26.04.1");
        hand_over(&old, &new).unwrap();
        write_name(data, BEFORE, Some("ubuntu".into())).unwrap();
        write_name(data, ACTIVE, Some("ubuntu-26.04".into())).unwrap();
        assert_eq!(ubuntu_rootfs_dir(data), new);
        let now = state(data);
        assert_eq!((now.next.as_str(), now.before.as_str()), ("", "24.04.3"));
        assert!(new.join(MODELS).join("a.gguf").is_file());

        move_back(data).unwrap();
        assert_eq!(ubuntu_rootfs_dir(data), old);
        assert!(old.join(MODELS).join("a.gguf").is_file());
        let now = state(data);
        // It is there already, so it is not offered again.
        assert_eq!((now.next.as_str(), now.before.as_str()), ("", "26.04.1"));
        // Go keeps what it has downloaded in locked folders.
        let locked = new.join("root/go/pkg");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("a"), "").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        remove_before(data).unwrap();
        assert!(!new.exists() && old.exists());
        let now = state(data);
        assert_eq!((now.next.as_str(), now.before.as_str()), ("26.04", ""));
    }

    #[test]
    fn only_folders_of_ubuntu_are_used() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["../secret", "workspace", "ubuntu-", "ubuntu-26/04", ""] {
            fs::write(dir.path().join(ACTIVE), name).unwrap();
            assert_eq!(active(dir.path()), dir.path().join("ubuntu"), "{name}");
        }
    }
}
