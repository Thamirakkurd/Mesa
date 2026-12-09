//! Static, non-secret descriptions of the two hosted CLI harnesses.
//!
//! Credential files are probed by existence only — their contents are never
//! read, logged or sent through a frame.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mesa_proto::HarnessId;

pub const SENTINEL: &str = "MESA_HARNESS_OK";
pub const AGY_BIN: &str = "agy";
pub const CLAUDE_BIN: &str = "claude";

/// Absolute guest path holding the managed CLI binaries. The login and probe
/// scripts must not rely on `PATH`, which the guest shell may not have set.
const GUEST_BIN_DIR: &str = "/root/.local/bin";

/// Confirm with `agy --help` on device; isolated here so it is easy to swap.
pub const AGY_PERMISSION_FLAG: &str = "--approval-mode";

/// Agy credential locations are not documented; verify on device. The Mesa
/// marker is authoritative for our own sign-in flow regardless.
pub const AGY_CREDENTIAL_CANDIDATES: [&str; 3] = [
    "root/.config/antigravity/credentials.json",
    "root/.antigravity/credentials.json",
    "root/.config/agy/credentials.json",
];

const CLAUDE_CREDENTIAL: &str = "root/.claude/.credentials.json";

/// Install script for one harness. All output is merged into stdout and the
/// final sentinel is the success signal (the Android reaper can steal exit codes).
pub fn install_script(id: HarnessId) -> String {
    let (packages, url, bin) = match id {
        HarnessId::Agy => (
            "curl ca-certificates dbus-x11",
            "https://antigravity.google/cli/install.sh",
            AGY_BIN,
        ),
        HarnessId::Claude => (
            "curl ca-certificates",
            "https://claude.ai/install.sh",
            CLAUDE_BIN,
        ),
    };
    format!(
        "set -euo pipefail\nexec 2>&1\n\
         missing=\"\"\n\
         for pkg in {packages}; do\n\
           if ! dpkg-query -W -f='${{Status}}' \"$pkg\" 2>/dev/null | \
           grep -q 'install ok installed'; then\n\
             missing=\"$missing $pkg\"\n\
           fi\n\
         done\n\
         if [ -n \"$missing\" ]; then\n\
           export DEBIAN_FRONTEND=noninteractive\n\
           apt-get -o DPkg::Lock::Timeout=60 update\n\
           apt-get -o DPkg::Lock::Timeout=60 install -y --no-install-recommends $missing\n\
         fi\n\
         curl -fsSL {url} | bash\n\
         mkdir -p \"$HOME/.local/bin\"\n\
         export PATH=\"$HOME/.local/bin:$PATH\"\n\
         if ! grep -q '.local/bin' \"$HOME/.profile\" 2>/dev/null; then\n\
           printf '%s\\n' 'export PATH=\"$HOME/.local/bin:$PATH\"' >> \"$HOME/.profile\"\n\
         fi\n\
         \"$HOME/.local/bin/{bin}\" --version\n\
         mkdir -p /usr/local/bin\n\
         ln -sfn \"$HOME/.local/bin/{bin}\" /usr/local/bin/{bin} || \
         echo 'warning: could not link /usr/local/bin/{bin}'\n\
         echo {SENTINEL}\n"
    )
}

/// Login script: a wide PTY (no URL wrapping) with the right auth defaults.
/// Both binaries are launched by absolute path so a missing `PATH` entry can
/// never be mistaken for an authentication failure.
pub fn login_script(id: HarnessId) -> String {
    let bin = match id {
        HarnessId::Agy => AGY_BIN,
        HarnessId::Claude => CLAUDE_BIN,
    };
    let preamble = if id == HarnessId::Agy {
        concat!(
            "export SSH_CONNECTION=1\n",
            "if command -v dbus-launch >/dev/null 2>&1 && ",
            "[ -z \"${DBUS_SESSION_BUS_ADDRESS:-}\" ]; then\n",
            "  eval \"$(dbus-launch --sh-syntax)\"\n",
            "fi\n",
        )
    } else {
        "unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN\n"
    };
    format!(
        "{preamble}\
         if [ ! -x {GUEST_BIN_DIR}/{bin} ]; then \
         echo '{bin} is not installed'; exit 127; fi\n\
         exec {GUEST_BIN_DIR}/{bin}\n"
    )
}

/// Allowed URL prefixes for the one-tap browser button.
pub fn login_url_prefixes(id: HarnessId) -> &'static [&'static str] {
    match id {
        HarnessId::Agy => &["https://accounts.google.com/"],
        HarnessId::Claude => &["https://claude.ai/", "https://console.anthropic.com/"],
    }
}

/// Mesa's own marker for an agy sign-in (inside the daemon data directory).
pub fn agy_marker(data_dir: &Path) -> PathBuf {
    data_dir.join("harness").join("agy.signed_in")
}

/// Candidate credential paths, by existence only.
pub fn credential_paths(id: HarnessId, rootfs: &Path, data_dir: &Path) -> Vec<PathBuf> {
    match id {
        HarnessId::Claude => vec![rootfs.join(CLAUDE_CREDENTIAL)],
        HarnessId::Agy => {
            let mut paths: Vec<PathBuf> = AGY_CREDENTIAL_CANDIDATES
                .iter()
                .map(|relative| rootfs.join(relative))
                .collect();
            paths.push(agy_marker(data_dir));
            paths
        }
    }
}

/// True when a credential probe or the agy marker is present.
pub fn is_signed_in(id: HarnessId, rootfs: &Path, data_dir: &Path) -> bool {
    credential_paths(id, rootfs, data_dir)
        .iter()
        .any(|path| path.exists())
}

/// Delete local credential state for a harness. Net revocation is performed by
/// the CLI's own sign-out command, not by Mesa.
pub fn sign_out(id: HarnessId, rootfs: &Path, data_dir: &Path) -> io::Result<()> {
    for path in credential_paths(id, rootfs, data_dir) {
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Version probe script; the sentinel is authoritative, not the exit code.
/// A missing binary exits before the probe command, so no version line is
/// emitted and `probe_version` reports no version at all.
pub fn version_script(bin: &str) -> String {
    format!(
        "set +e\n\
         if [ ! -x {GUEST_BIN_DIR}/{bin} ]; then \
         echo '{bin} is not installed'; exit 127; fi\n\
         \"{GUEST_BIN_DIR}/{bin}\" --version 2>&1\n\
         echo {SENTINEL}\n"
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        install_script, is_signed_in, login_script, login_url_prefixes, sign_out, version_script,
        AGY_PERMISSION_FLAG, SENTINEL,
    };
    use mesa_proto::HarnessId;

    #[test]
    fn install_scripts_are_sentinel_terminated() {
        for id in [HarnessId::Agy, HarnessId::Claude] {
            let script = install_script(id);
            assert!(script.starts_with("set -euo pipefail\nexec 2>&1"));
            assert!(script.ends_with(&format!("echo {SENTINEL}\n")));
            assert!(script.contains("curl -fsSL"));
            assert!(script.contains("$HOME/.local/bin"));
            assert!(script.contains("ln -sfn"));
            assert!(script.contains("/usr/local/bin/"));
            assert!(script.contains("DPkg::Lock::Timeout=60"));
            assert!(script.contains("apt-get -o DPkg::Lock::Timeout=60 update"));
            assert!(script.contains("apt-get -o DPkg::Lock::Timeout=60 install"));
        }
        assert!(install_script(HarnessId::Agy).contains("dbus-x11"));
        assert!(!install_script(HarnessId::Claude).contains("dbus-x11"));
    }

    #[test]
    fn login_scripts_use_the_right_auth_defaults() {
        let agy = login_script(HarnessId::Agy);
        assert!(agy.contains("SSH_CONNECTION=1"));
        assert!(agy.contains("dbus-launch"));
        assert!(agy.contains("/root/.local/bin/agy"));
        assert!(agy.contains("exec /root/.local/bin/agy"));
        let claude = login_script(HarnessId::Claude);
        assert!(claude.contains("unset ANTHROPIC_API_KEY"));
        assert!(claude.contains("exec /root/.local/bin/claude"));
        assert!(version_script("claude").contains(SENTINEL));
        assert!(version_script("claude").contains("\"/root/.local/bin/claude\" --version"));
        assert_eq!(AGY_PERMISSION_FLAG, "--approval-mode");
        assert!(login_url_prefixes(HarnessId::Agy)[0].starts_with("https://accounts.google.com/"));
        let claude = login_url_prefixes(HarnessId::Claude);
        assert!(claude[0].starts_with("https://claude.ai/"));
        assert!(claude[1].starts_with("https://console.anthropic.com/"));
    }

    #[test]
    fn credential_probes_use_existence_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("rootfs");
        let data = dir.path().join("data");
        std::fs::create_dir_all(root.join("root/.claude")).unwrap();
        assert!(!is_signed_in(HarnessId::Claude, &root, &data));
        std::fs::write(root.join("root/.claude/.credentials.json"), "x").unwrap();
        assert!(is_signed_in(HarnessId::Claude, &root, &data));
        sign_out(HarnessId::Claude, &root, &data).unwrap();
        assert!(!is_signed_in(HarnessId::Claude, &root, &data));
        assert_eq!(Path::new("/unused").to_str(), Some("/unused"));
    }
}
