//! Ubuntu Base 24.04 fixups and guest-side toolchain installation.

use std::ffi::CString;
use std::fs;
use std::io;
use std::path::Path;
use std::process::Command;

/// Official cdimage mirror; TLS only, no cleartext fallback.
pub(super) const UBUNTU_BASE_URL: &str = concat!(
    "https://cdimage.ubuntu.com/ubuntu-base/releases/",
    "24.04/release"
);
pub(super) const UBUNTU_VERSION: &str = "24.04";

/// Idempotent, non-interactive guest toolchain bootstrap.
pub const TOOLCHAIN_SCRIPT: &str = "set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends \
  git curl ca-certificates ripgrep nodejs npm
rm -rf /var/lib/apt/lists/*
echo MESA_TOOLCHAIN_OK
";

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

    use super::{shorten, validate_ubuntu_rootfs};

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
    fn guest_output_is_bounded() {
        let text = shorten(&"x".repeat(1000));
        assert!(text.chars().count() <= 401);
        assert_eq!(shorten("  a  b\n c "), "a b c");
    }
}
