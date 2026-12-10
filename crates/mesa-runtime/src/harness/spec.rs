//! Static, non-secret descriptions of the two hosted CLI harnesses.
//!
//! On-disk credential detection lives in [`super::auth`]; nothing here reads
//! credential contents.

use mesa_proto::HarnessId;

pub const SENTINEL: &str = "MESA_HARNESS_OK";
pub const AGY_BIN: &str = "agy";
pub const CLAUDE_BIN: &str = "claude";

/// Absolute guest path holding the managed CLI binaries. The login, probe and
/// model-discovery scripts must not rely on `PATH`, which the guest shell may
/// not have set.
pub(crate) const GUEST_BIN_DIR: &str = "/root/.local/bin";

/// `agy` 1.5.27 flags verified on device. Inside PRoot (no unprivileged user
/// namespaces) `--mode=auto` silently falls back to the default, so Mesa's
/// `auto` maps to `--dangerously-skip-permissions`. Blank or unknown modes
/// pass no flag (CLI default). The Read-only-aware equivalent spanning every
/// harness is [`super::permissions::permission_args`]; keep the tables in
/// sync.
pub fn agy_mode_flag(mode: &str) -> Option<&'static str> {
    match mode.trim() {
        "plan" => Some("--mode=plan"),
        "accept-edits" => Some("--mode=accept-edits"),
        "auto" => Some("--dangerously-skip-permissions"),
        _ => None,
    }
}

/// Follow-up turns resume the same agy conversation.
pub const AGY_RESUME_FLAG: &str = "--conversation";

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
    use super::{
        agy_mode_flag, install_script, login_script, login_url_prefixes, version_script, SENTINEL,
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
        assert_eq!(agy_mode_flag("plan"), Some("--mode=plan"));
        assert_eq!(agy_mode_flag("accept-edits"), Some("--mode=accept-edits"));
        assert_eq!(
            agy_mode_flag("auto"),
            Some("--dangerously-skip-permissions")
        );
        assert_eq!(agy_mode_flag(""), None);
        assert_eq!(agy_mode_flag(" --verbose "), None);
        assert_eq!(agy_mode_flag("--approval-mode"), None);
        assert_eq!(super::AGY_RESUME_FLAG, "--conversation");
        assert!(login_url_prefixes(HarnessId::Agy)[0].starts_with("https://accounts.google.com/"));
        let claude = login_url_prefixes(HarnessId::Claude);
        assert!(claude[0].starts_with("https://claude.ai/"));
        assert!(claude[1].starts_with("https://console.anthropic.com/"));
    }
}
