//! Guest-root-aware path checks for managed CLI binaries.
//!
//! `agy` and `claude` link their LAUNCHER into `~/.local/bin` with absolute
//! guest targets (`/root/...`). Resolving those with host semantics would
//! escape the vroot rootfs, so every hop is normalised in the guest namespace
//! before being mapped under `rootfs`.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const MAX_SYMLINK_HOPS: usize = 16;
const CLI_LINK_DIR: &str = "usr/local/bin";

/// True when a guest-absolute path resolves to a regular file.
///
/// Links are followed as in the guest, also those in the middle of the way: an absolute target
/// starts at the guest's root again, and nothing climbs above it. Loops and dangling links
/// resolve to false after at most 16 hops.
pub fn guest_is_file(rootfs: &Path, guest: &str) -> bool {
    let mut current = normalize_guest(guest);
    for _ in 0..MAX_SYMLINK_HOPS {
        let ends = current.match_indices('/').skip(1).map(|(at, _)| at);
        let ends: Vec<usize> = ends.chain([current.len()]).collect();
        let link = ends.into_iter().find_map(|end| {
            let host = rootfs.join(current[..end].trim_start_matches('/'));
            Some((end, fs::read_link(host).ok()?))
        });
        let Some((end, target)) = link else {
            let host = rootfs.join(current.trim_start_matches('/'));
            return fs::symlink_metadata(host).is_ok_and(|about| about.is_file());
        };
        let rest = current[end..].to_owned();
        current = normalize_guest(&(resolve_target(&current[..end], &target) + &rest));
    }
    false
}

/// Point `<rootfs>/usr/local/bin/<bin>` at the literal guest path
/// `/root/.local/bin/<bin>`. Returns true when the link was created or fixed.
/// A regular file or directory already at that path is never clobbered.
pub fn ensure_cli_symlink(rootfs: &Path, bin: &str) -> io::Result<bool> {
    let dir = rootfs.join(CLI_LINK_DIR);
    fs::create_dir_all(&dir)?;
    let link = dir.join(bin);
    let target = PathBuf::from(format!("/root/.local/bin/{bin}"));
    match fs::symlink_metadata(&link) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if fs::read_link(&link)? == target {
                Ok(false)
            } else {
                fs::remove_file(&link)?;
                symlink(target.as_path(), link.as_path())?;
                Ok(true)
            }
        }
        Ok(_) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            symlink(target.as_path(), link.as_path())?;
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

fn resolve_target(current: &str, target: &Path) -> String {
    if target.is_absolute() {
        normalize_guest(&target.to_string_lossy())
    } else {
        let joined = guest_parent(current).join(target);
        normalize_guest(&joined.to_string_lossy())
    }
}

fn guest_parent(path: &str) -> PathBuf {
    let normalized = normalize_guest(path);
    match normalized.rfind('/') {
        Some(0) => PathBuf::from("/"),
        Some(index) => PathBuf::from(&normalized[..index]),
        None => PathBuf::from("/"),
    }
}

fn normalize_guest(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            segment => parts.push(segment),
        }
    }
    format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use super::{ensure_cli_symlink, guest_is_file};

    fn write_guest_file(rootfs: &Path, relative: &str) {
        let path = rootfs.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"binary").unwrap();
    }

    #[test]
    fn absolute_symlink_chain_resolves_to_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let rootfs = dir.path();
        write_guest_file(rootfs, "root/.local/share/claude/versions/1.0.0");
        let local = rootfs.join("root/.local/bin");
        fs::create_dir_all(&local).unwrap();
        let guest = "/root/.local/share/claude/versions/1.0.0";
        symlink(guest, local.join("claude")).unwrap();
        let usr = rootfs.join("usr/local/bin");
        fs::create_dir_all(&usr).unwrap();
        symlink("/root/.local/bin/claude", usr.join("claude")).unwrap();

        assert!(guest_is_file(rootfs, "/usr/local/bin/claude"));
        assert!(guest_is_file(rootfs, "/root/.local/bin/claude"));
    }

    #[test]
    fn relative_symlink_resolves_to_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let rootfs = dir.path();
        write_guest_file(rootfs, "root/.local/share/claude/versions/1.0.0");
        let local = rootfs.join("root/.local/bin");
        fs::create_dir_all(&local).unwrap();
        symlink("../share/claude/versions/1.0.0", local.join("claude")).unwrap();

        assert!(guest_is_file(rootfs, "/root/.local/bin/claude"));
    }

    #[test]
    fn dangling_and_looping_links_are_not_files() {
        let dir = tempfile::tempdir().unwrap();
        let rootfs = dir.path();
        let local = rootfs.join("root/.local/bin");
        fs::create_dir_all(&local).unwrap();
        symlink("/root/.local/share/missing", local.join("dangling")).unwrap();
        symlink("loop", local.join("loop")).unwrap();

        assert!(!guest_is_file(rootfs, "/root/.local/bin/dangling"));
        assert!(!guest_is_file(rootfs, "/root/.local/bin/loop"));
        assert!(!guest_is_file(rootfs, "/root/.local/bin/absent"));
    }

    #[test]
    fn ensure_cli_symlink_creates_replaces_and_preserves_files() {
        let dir = tempfile::tempdir().unwrap();
        let rootfs = dir.path();
        let link = rootfs.join("usr/local/bin/claude");
        let expected = PathBuf::from("/root/.local/bin/claude");

        assert!(ensure_cli_symlink(rootfs, "claude").unwrap());
        assert_eq!(fs::read_link(&link).unwrap(), expected);
        assert!(!ensure_cli_symlink(rootfs, "claude").unwrap());

        fs::remove_file(&link).unwrap();
        symlink("/wrong/target", &link).unwrap();
        assert!(ensure_cli_symlink(rootfs, "claude").unwrap());
        assert_eq!(fs::read_link(&link).unwrap(), expected);

        fs::remove_file(&link).unwrap();
        fs::write(&link, b"real binary").unwrap();
        assert!(!ensure_cli_symlink(rootfs, "claude").unwrap());
        assert_eq!(fs::read(&link).unwrap(), b"real binary");
    }
}
