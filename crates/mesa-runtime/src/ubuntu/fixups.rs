//! Ubuntu Base fixups and guest-side toolchain installation.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

/// Official cdimage mirror; TLS only, no cleartext fallback.
pub(super) const UBUNTU_BASE_URL: &str = concat!(
    "https://cdimage.ubuntu.com/ubuntu-base/releases/",
    "26.04/release"
);
pub(super) const UBUNTU_VERSION: &str = "26.04";

/// Idempotent, non-interactive guest toolchain bootstrap.
pub const TOOLCHAIN_SCRIPT: &str = "set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get -o DPkg::Lock::Timeout=60 update
if apt-cache show coreutils-from-gnu > /dev/null 2>&1; then
  apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends --allow-remove-essential \
    coreutils-from-gnu coreutils-from-uutils-
fi
apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends git ca-certificates
echo MESA_GIT_OK
apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends \
  curl ripgrep nodejs npm ffmpeg || echo MESA_TOOLCHAIN_PARTIAL
rm -rf /var/lib/apt/lists/*
echo MESA_TOOLCHAIN_OK
";

/// Compose `/etc/group` lines for GIDs the guest cannot resolve by name.
///
/// Android supplementary GIDs have no names inside the Ubuntu tree, which makes
/// shell init print `groups: cannot find name for group ID ...`. Field 3 is the
/// numeric GID identity, so an existing entry for the same id is left alone.
/// GID 0 (`root`) is always skipped, as are duplicates.
pub fn missing_group_lines(existing: &str, gids: &[u32]) -> String {
    let present: HashSet<u32> = existing
        .lines()
        .filter_map(|line| line.split(':').nth(2))
        .filter_map(|value| value.trim().parse::<u32>().ok())
        .collect();
    let mut seen = HashSet::new();
    let mut out = String::new();
    for &gid in gids {
        if gid == 0 || present.contains(&gid) || !seen.insert(gid) {
            continue;
        }
        out.push_str(&format!("mesa_{gid}:x:{gid}:root\n"));
    }
    out
}

/// Add the host's primary and supplementary GIDs to the guest group database.
///
/// Best-effort by design: a failure must never prevent a shell from launching.
/// Existing entries make the operation idempotent, so repeated activations add
/// nothing. An empty `/root/.hushlogin` suppresses unrelated login banners.
pub fn ensure_guest_groups(rootfs: &Path) -> io::Result<()> {
    // SAFETY: getgid() takes no arguments and cannot fail.
    let mut gids = vec![unsafe { libc::getgid() }];
    // SAFETY: `getgroups(0, null)` only reports the required buffer length and
    // never dereferences the pointer. The second call writes at most `capacity`
    // u32 ids into the buffer we own, so `count` is a valid slice length.
    let capacity = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if capacity > 0 {
        let mut buffer = vec![0_u32; capacity as usize];
        let count = unsafe { libc::getgroups(capacity, buffer.as_mut_ptr()) };
        if count > 0 {
            gids.extend(buffer[..count as usize].iter().copied());
        }
    }

    let group_path = rootfs.join("etc/group");
    if let Some(parent) = group_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = fs::read_to_string(&group_path).unwrap_or_default();
    let additions = missing_group_lines(&existing, &gids);
    if !additions.is_empty() {
        append_lines(&group_path, &additions)?;
    }

    let gshadow_path = rootfs.join("etc/gshadow");
    if gshadow_path.exists() {
        let existing = fs::read_to_string(&gshadow_path).unwrap_or_default();
        let mut shadow = String::new();
        for line in additions.lines().filter_map(|line| line.split(':').nth(2)) {
            let name = format!("mesa_{line}");
            let known = existing
                .lines()
                .any(|entry| entry.split(':').next() == Some(name.as_str()));
            if !known {
                shadow.push_str(&format!("{name}:!::\n"));
            }
        }
        if !shadow.is_empty() {
            append_lines(&gshadow_path, &shadow)?;
        }
    }

    let hush = rootfs.join("root/.hushlogin");
    if let Some(parent) = hush.parent() {
        fs::create_dir_all(parent)?;
    }
    if !hush.exists() {
        fs::write(hush, b"")?;
    }
    Ok(())
}

/// Append a generated fragment to a guest text file.
fn append_lines(path: &Path, text: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(text.as_bytes())
}

/// Reject an Alpine tree or a truncated extraction before it can be activated.
pub fn validate_ubuntu_rootfs(root: &Path) -> io::Result<()> {
    for relative in [
        "bin/sh",
        "usr/bin/bash",
        "etc/os-release",
        "usr/bin/apt-get",
    ] {
        let path = root.join(relative);
        if !path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Ubuntu rootfs missing {relative}"),
            ));
        }
    }
    let release = fs::read_to_string(root.join("etc/os-release")).unwrap_or_default();
    if !release.lines().any(|line| line.trim() == "ID=ubuntu") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "rootfs is not Ubuntu",
        ));
    }
    Ok(())
}

/// Convert a built proot argv into host `Command` arguments.
pub fn cstrings_to_args(argv: &[CString]) -> Vec<String> {
    argv.iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect()
}

/// Run a shell script through an already-built guest/proot argv.
///
/// The caller supplies the launcher argv (ending in a login shell); `-c` and
/// the script are appended so no host shell ever interprets the script. The
/// launcher environment (`PROOT_LOADER`, `PROOT_TMP_DIR`, `PATH`, ...) is passed
/// through so PRoot can start the guest interpreter.
pub fn run_guest_script(
    program: &Path,
    args: &[String],
    envp: &[CString],
    script: &str,
) -> Result<(i32, String), String> {
    let mut command = Command::new(program);
    command.args(args).arg("-c").arg(script).env_clear();
    for entry in envp {
        let text = entry.to_string_lossy();
        if let Some((key, value)) = text.split_once('=') {
            command.env(key, value);
        }
    }
    let output = command.output().map_err(|err| err.to_string())?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let code = output.status.code().unwrap_or(-1);
    Ok((code, shorten(&text)))
}

/// Keep diagnostics readable and avoid echoing megabytes of apt output.
fn shorten(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 400 {
        return collapsed;
    }
    let cut = collapsed
        .char_indices()
        .nth(400)
        .map(|(index, _)| index)
        .unwrap_or(collapsed.len());
    format!("{}…", &collapsed[..cut])
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::ErrorKind;

    use super::{
        ensure_guest_groups, missing_group_lines, shorten, validate_ubuntu_rootfs, TOOLCHAIN_SCRIPT,
    };

    #[test]
    fn ubuntu_validation_requires_a_real_ubuntu_tree() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let err = validate_ubuntu_rootfs(root).expect_err("empty tree");
        assert_eq!(err.kind(), ErrorKind::InvalidData);
        for relative in [
            "bin/sh",
            "usr/bin/bash",
            "etc/os-release",
            "usr/bin/apt-get",
        ] {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"x").unwrap();
        }
        assert!(validate_ubuntu_rootfs(root).is_err());
        fs::write(root.join("etc/os-release"), b"ID=ubuntu\n").unwrap();
        assert!(validate_ubuntu_rootfs(root).is_ok());
    }

    #[test]
    fn guest_groups_are_deduplicated_and_idempotent() {
        let lines = missing_group_lines(
            "root:x:0:root\nmesa_1001:x:1001:root\n",
            &[0, 1000, 1000, 1001, 1002],
        );
        assert_eq!(lines, "mesa_1000:x:1000:root\nmesa_1002:x:1002:root\n");
        assert!(missing_group_lines("root:x:0:root\n", &[0]).is_empty());

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::create_dir_all(root.join("root")).unwrap();
        fs::write(root.join("etc/group"), b"root:x:0:root\n").unwrap();
        fs::write(root.join("etc/gshadow"), b"root:!::\n").unwrap();
        ensure_guest_groups(root).unwrap();
        let group = fs::read_to_string(root.join("etc/group")).unwrap();
        let shadow = fs::read_to_string(root.join("etc/gshadow")).unwrap();
        ensure_guest_groups(root).unwrap();
        assert_eq!(group, fs::read_to_string(root.join("etc/group")).unwrap());
        assert_eq!(
            shadow,
            fs::read_to_string(root.join("etc/gshadow")).unwrap()
        );
        assert!(root.join("root/.hushlogin").exists());
    }

    #[test]
    fn toolchain_script_waits_for_the_dpkg_lock() {
        assert!(TOOLCHAIN_SCRIPT.contains("DPkg::Lock::Timeout=60"));
        assert!(TOOLCHAIN_SCRIPT.contains("apt-get -o DPkg::Lock::Timeout=60 update"));
        assert!(TOOLCHAIN_SCRIPT.contains("apt-get -o DPkg::Lock::Timeout=60 install"));
    }

    #[test]
    fn guest_output_is_bounded() {
        let text = shorten(&"x".repeat(1000));
        assert!(text.chars().count() <= 401);
        assert_eq!(shorten("  a  b\n c "), "a b c");
    }
}
