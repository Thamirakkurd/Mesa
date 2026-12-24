//! Static, non-secret descriptions of the hosted CLI harnesses.
//!
//! On-disk credential detection lives in [`super::auth`]; nothing here reads
//! credential contents, and no script built here ever embeds an API key.

use mesa_proto::{HarnessId, DEEPSEEK_DEFAULT_BASE_URL};

pub const SENTINEL: &str = "MESA_HARNESS_OK";
pub const AGY_BIN: &str = "agy";
pub const CLAUDE_BIN: &str = "claude";
pub const DSH_BIN: &str = "dsh";
pub const CODEX_BIN: &str = "codex";
/// OpenAI's installer: one archive, checked against its checksum. A later run gets the newest.
const CODEX_INSTALLER: &str = "https://chatgpt.com/codex/install.sh";
/// Its installer keeps the version before, too. That is another 500 MB.
const CODEX_ONLY_NEWEST: &str = "\
    codex_at=\"$HOME/.codex/packages/standalone\"\n\
    newest=$(readlink \"$codex_at/current\" || true)\n\
    newest=${newest##*/}\n\
    if [ -n \"$newest\" ] && [ -d \"$codex_at/releases/$newest\" ]; then\n\
      find \"$codex_at/releases\" -mindepth 1 -maxdepth 1 ! -name \"$newest\" -exec rm -rf {} +\n\
    fi\n";

/// Full guest `PATH` every managed install/update runs with (`HOME=/root`).
const FULL_PATH: &str = concat!(
    "/root/.local/bin:/root/.cargo/bin:",
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
);

/// How a harness binary was installed, selecting its update command.
///
/// Only Claude's update differs by kind (`claude update` for the native
/// installer, npm for a global npm install); `agy` and `dsh` ignore it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InstallKind {
    /// Official native installer (versioned launcher under `~/.local/share`).
    Native,
    /// Global npm install (`npm install -g …`).
    Npm,
    /// Undetected; the update script detects Claude's kind itself at runtime.
    #[default]
    Unknown,
}

/// Global npm package owning a harness binary, if it is npm-managed.
pub fn npm_package(id: HarnessId) -> Option<&'static str> {
    match id {
        HarnessId::Agy => None,
        HarnessId::Claude => Some("@anthropic-ai/claude-code"),
        HarnessId::Deepseek => Some("@deepseek-ai/dsh"),
        HarnessId::Codex => Some("@openai/codex"),
    }
}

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
    match id {
        HarnessId::Deepseek => dsh_install_script(),
        HarnessId::Agy => curl_install_script(
            "curl ca-certificates dbus-x11",
            "https://antigravity.google/cli/install.sh",
            "bash",
            AGY_BIN,
        ),
        HarnessId::Claude => curl_install_script(
            "curl ca-certificates",
            "https://claude.ai/install.sh",
            "bash",
            CLAUDE_BIN,
        ),
        HarnessId::Codex => curl_install_script(
            "curl ca-certificates",
            CODEX_INSTALLER,
            "CODEX_NON_INTERACTIVE=1 sh",
            CODEX_BIN,
        ),
    }
}

fn curl_install_script(packages: &str, url: &str, shell: &str, bin: &str) -> String {
    format!(
        "set -euo pipefail\nexec 2>&1\n\
         {preamble}\
         curl -fsSL {url} | {shell}\n\
         mkdir -p \"$HOME/.local/bin\"\n\
         export PATH=\"$HOME/.local/bin:$PATH\"\n\
         if ! grep -q '.local/bin' \"$HOME/.profile\" 2>/dev/null; then\n\
           printf '%s\\n' 'export PATH=\"$HOME/.local/bin:$PATH\"' >> \"$HOME/.profile\"\n\
         fi\n\
         \"$HOME/.local/bin/{bin}\" --version\n\
         mkdir -p /usr/local/bin\n\
         ln -sfn \"$HOME/.local/bin/{bin}\" /usr/local/bin/{bin} || \
         echo 'warning: could not link /usr/local/bin/{bin}'\n\
         echo {SENTINEL}\n",
        preamble = apt_missing_preamble(packages),
    )
}

/// Debian packages a guest needs before a curl installer can run.
const DOWNLOAD_PACKAGES: &str = "curl ca-certificates gnupg";

/// The missing-package apt preamble shared by the curl-based installers.
fn apt_missing_preamble(packages: &str) -> String {
    format!(
        "missing=\"\"\n\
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
         fi\n"
    )
}

/// Point `~/.local/bin/<bin>` at the real file behind the npm-global shim.
///
/// The npm prefix is resolved first so a stale `~/.local/bin` link can never
/// shadow the freshly installed binary; `readlink -f` then follows the shim
/// to the versioned entry file, so the later `/usr/local/bin` link cannot
/// loop back through `~/.local/bin`.
fn npm_bin_link(bin: &str) -> String {
    format!(
        "prefix=$(npm prefix -g 2>/dev/null || true)\n\
         if [ -n \"$prefix\" ] && [ -e \"$prefix/bin/{bin}\" ]; then\n\
           target=$(readlink -f \"$prefix/bin/{bin}\" 2>/dev/null || \
             printf '%s' \"$prefix/bin/{bin}\")\n\
           mkdir -p \"$HOME/.local/bin\"\n\
           ln -sfn \"$target\" \"$HOME/.local/bin/{bin}\"\n\
         elif command -v {bin} >/dev/null 2>&1; then\n\
           target=$(readlink -f \"$(command -v {bin})\" 2>/dev/null || \
             command -v {bin})\n\
           mkdir -p \"$HOME/.local/bin\"\n\
           if [ \"$target\" != \"$HOME/.local/bin/{bin}\" ]; then\n\
             ln -sfn \"$target\" \"$HOME/.local/bin/{bin}\"\n\
           fi\n\
         fi\n"
    )
}

/// `dsh` install: Node ≥ 22.19 via NodeSource (serialized behind the guest
/// job mutex by the caller), then the global npm install and symlink refresh.
fn dsh_install_script() -> String {
    format!(
        "set -euo pipefail\nexec 2>&1\n\
         export HOME=/root\n\
         export PATH=\"{FULL_PATH}:$PATH\"\n\
         {preamble}\
         need_node=1\n\
         if command -v node >/dev/null 2>&1; then\n\
           nodever=$(node -v 2>/dev/null | sed 's/^v//')\n\
           major=$(printf '%s' \"$nodever\" | cut -d. -f1)\n\
           minor=$(printf '%s' \"$nodever\" | cut -d. -f2)\n\
           case \"$major\" in ''|*[!0-9]*) major=0 ;; esac\n\
           case \"$minor\" in ''|*[!0-9]*) minor=0 ;; esac\n\
           if [ \"$major\" -gt 22 ] || \
             {{ [ \"$major\" -eq 22 ] && [ \"$minor\" -ge 19 ]; }}; then\n\
             need_node=0\n\
           fi\n\
         fi\n\
         if [ \"$need_node\" = \"1\" ]; then\n\
           curl -fsSL https://deb.nodesource.com/setup_24.x | bash -\n\
           export DEBIAN_FRONTEND=noninteractive\n\
           apt-get -o DPkg::Lock::Timeout=60 install -y nodejs\n\
         fi\n\
         node --version\n\
         npm install -g @deepseek-ai/dsh@latest\n\
         {link}\
         mkdir -p \"$HOME/.local/bin\" /root/.dsh\n\
         export PATH=\"$HOME/.local/bin:$PATH\"\n\
         \"$HOME/.local/bin/{bin}\" --version\n\
         mkdir -p /usr/local/bin\n\
         ln -sfn \"$HOME/.local/bin/{bin}\" /usr/local/bin/{bin} || \
         echo 'warning: could not link /usr/local/bin/{bin}'\n\
         echo {SENTINEL}\n",
        preamble = apt_missing_preamble(DOWNLOAD_PACKAGES),
        link = npm_bin_link(DSH_BIN),
        bin = DSH_BIN,
    )
}

/// Shared tail of every update script: refresh the `/usr/local/bin` symlink,
/// prove the binary runs with `--version`, then emit the sentinel. The model
/// cache refresh (`agy models` / `settings.yaml`) is the caller's next step.
fn update_tail(bin: &str) -> String {
    format!(
        "mkdir -p \"$HOME/.local/bin\" /usr/local/bin\n\
         if [ -x \"$HOME/.local/bin/{bin}\" ]; then\n\
           ln -sfn \"$HOME/.local/bin/{bin}\" /usr/local/bin/{bin} || \
           echo 'warning: could not link /usr/local/bin/{bin}'\n\
           \"$HOME/.local/bin/{bin}\" --version\n\
         else\n\
           {bin} --version\n\
         fi\n\
         echo {SENTINEL}\n"
    )
}

/// Claude update body for one detected install kind. `Unknown` defers to a
/// runtime probe of the `~/.local/bin/claude` link target so a stale host-side
/// detection can never pick the wrong updater.
fn claude_update_body(kind: InstallKind) -> String {
    let npm = format!(
        "npm install -g @anthropic-ai/claude-code@latest\n{}",
        npm_bin_link(CLAUDE_BIN)
    );
    match kind {
        InstallKind::Native => "claude update\n".to_owned(),
        InstallKind::Npm => npm,
        InstallKind::Unknown => format!(
            "link_target=\"\"\n\
             if [ -L \"$HOME/.local/bin/{bin}\" ]; then\n\
               link_target=$(readlink \"$HOME/.local/bin/{bin}\" || true)\n\
             fi\n\
             case \"$link_target\" in\n\
               *'.local/share/claude'*|*'claude/versions'*)\n\
                 claude update ;;\n\
               *)\n\
                 {npm}                 ;;\n\
             esac\n",
            bin = CLAUDE_BIN,
            npm = npm.replace('\n', "\n                 "),
        ),
    }
}

/// Update script for one installed harness, selected purely by id + kind.
///
/// Runs with `HOME=/root` and the full guest `PATH`, refreshes the
/// `/usr/local/bin` symlink, then runs `--version`; the sentinel is the
/// success signal and the caller refreshes the model list afterwards.
/// `agy` falls back to a clean reinstall when `agy update` itself fails.
pub fn update_script(id: HarnessId, kind: InstallKind) -> String {
    let (bin, body) = match id {
        HarnessId::Agy => (
            AGY_BIN,
            "echo \"Updating agy...\"\n\
             if ! agy update; then\n\
               echo \"agy update failed; reinstalling via the official installer\"\n\
               curl -fsSL https://antigravity.google/cli/install.sh | bash\n\
             fi\n"
                .to_owned(),
        ),
        HarnessId::Claude => (CLAUDE_BIN, claude_update_body(kind)),
        HarnessId::Deepseek => (
            DSH_BIN,
            format!(
                "echo \"Updating dsh...\"\n\
                 npm install -g @deepseek-ai/dsh@latest\n{}",
                npm_bin_link(DSH_BIN)
            ),
        ),
        HarnessId::Codex => (
            CODEX_BIN,
            format!(
                "echo \"Updating codex...\"\n\
                 curl -fsSL {CODEX_INSTALLER} | CODEX_NON_INTERACTIVE=1 sh\n{CODEX_ONLY_NEWEST}"
            ),
        ),
    };
    format!(
        "set -euo pipefail\nexec 2>&1\n\
         export HOME=/root\n\
         export PATH=\"{FULL_PATH}:$PATH\"\n\
         {body}{}",
        update_tail(bin),
    )
}

/// Login script: a wide PTY (no URL wrapping) with the right auth defaults.
/// Both binaries are launched by absolute path so a missing `PATH` entry can
/// never be mistaken for an authentication failure.
pub fn login_script(id: HarnessId) -> String {
    let (bin, preamble) = match id {
        HarnessId::Agy => (
            AGY_BIN,
            concat!(
                "export SSH_CONNECTION=1\n",
                "if command -v dbus-launch >/dev/null 2>&1 && ",
                "[ -z \"${DBUS_SESSION_BUS_ADDRESS:-}\" ]; then\n",
                "  eval \"$(dbus-launch --sh-syntax)\"\n",
                "fi\n",
            )
            .to_owned(),
        ),
        HarnessId::Claude => (
            CLAUDE_BIN,
            "unset ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN\n".to_owned(),
        ),
        // The DeepSeek key itself arrives via `.credentials.yaml`, never here.
        HarnessId::Deepseek => (
            DSH_BIN,
            format!(
                "export DSH_HOME=/root/.dsh\n\
                 export DSH_TELEMETRY_DISABLED=1\n\
                 export DEEPSEEK_BASE_URL={DEEPSEEK_DEFAULT_BASE_URL}\n"
            ),
        ),
        // It waits for the browser on the phone itself, so no code has to be brought back.
        HarnessId::Codex => (
            "codex login",
            "unset OPENAI_API_KEY CODEX_API_KEY\n".to_owned(),
        ),
    };
    let program = bin.split(' ').next().unwrap_or(bin);
    format!(
        "{preamble}\
         if [ ! -x {GUEST_BIN_DIR}/{program} ]; then \
         echo '{program} is not installed'; exit 127; fi\n\
         exec {GUEST_BIN_DIR}/{bin}\n"
    )
}

/// Allowed URL prefixes for the one-tap browser button.
pub fn login_url_prefixes(id: HarnessId) -> &'static [&'static str] {
    match id {
        HarnessId::Agy => &["https://accounts.google.com/"],
        HarnessId::Claude => &["https://claude.ai/", "https://console.anthropic.com/"],
        // DeepSeek auth is a vault API key, not a browser OAuth hand-off.
        HarnessId::Deepseek => &[],
        HarnessId::Codex => &["https://auth.openai.com/"],
    }
}

/// Registry probe behind the non-blocking "update available" check: print
/// the latest published npm version for one package, sentinel-terminated.
pub fn npm_latest_script(package: &str) -> String {
    format!(
        "set +e\n\
         export HOME=/root\n\
         export PATH=\"{FULL_PATH}:$PATH\"\n\
         if command -v timeout >/dev/null 2>&1; then\n\
           timeout -k 2 20 npm view {package} version 2>/dev/null\n\
         else\n\
           npm view {package} version 2>/dev/null\n\
         fi\n\
         echo {SENTINEL}\n"
    )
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
        agy_mode_flag, install_script, login_script, login_url_prefixes, npm_package,
        update_script, version_script, InstallKind, CODEX_ONLY_NEWEST, SENTINEL,
    };
    use mesa_proto::HarnessId;

    #[test]
    fn install_scripts_are_sentinel_terminated() {
        for id in HarnessId::ALL {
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
        let dsh = install_script(HarnessId::Deepseek);
        assert!(
            dsh.contains("https://deb.nodesource.com/setup_24.x"),
            "{dsh}"
        );
        assert!(
            dsh.contains("npm install -g @deepseek-ai/dsh@latest"),
            "{dsh}"
        );
        assert!(
            dsh.contains("mkdir -p \"$HOME/.local/bin\" /root/.dsh"),
            "{dsh}"
        );
        assert!(dsh.contains("-ge 19"), "Node >= 22.19 gate missing: {dsh}");
        let codex = install_script(HarnessId::Codex);
        let installer =
            "curl -fsSL https://chatgpt.com/codex/install.sh | CODEX_NON_INTERACTIVE=1 sh\n";
        assert!(codex.contains(installer), "{codex}");
        let update = update_script(HarnessId::Codex, InstallKind::Unknown);
        assert!(update.contains(installer), "{update}");
    }

    #[test]
    fn an_update_of_codex_leaves_only_the_newest() {
        let home = tempfile::tempdir().expect("tempdir");
        let at = home.path().join(".codex/packages/standalone");
        for version in ["0.1-arm", "0.2-arm", ".staging.x"] {
            std::fs::create_dir_all(at.join("releases").join(version)).expect("release");
        }
        let left = || {
            let all = std::fs::read_dir(at.join("releases")).expect("releases");
            all.map(|one| one.expect("release").file_name()).count()
        };
        let clean = || {
            let script = format!("set -euo pipefail\n{CODEX_ONLY_NEWEST}");
            let ran = std::process::Command::new("bash")
                .args(["-c", &script])
                .env("HOME", home.path())
                .status();
            assert!(ran.expect("bash").success());
        };
        // Without a chosen version nothing goes.
        clean();
        assert_eq!(left(), 3);
        std::os::unix::fs::symlink(at.join("releases/0.2-arm"), at.join("current")).expect("link");
        clean();
        assert_eq!(left(), 1);
        assert!(at.join("current").is_dir());
    }

    #[test]
    fn update_scripts_select_the_right_updater_per_kind() {
        for id in HarnessId::ALL {
            for kind in [InstallKind::Native, InstallKind::Npm, InstallKind::Unknown] {
                let script = update_script(id, kind);
                // `-e` makes a failed updater exit before the sentinel.
                assert!(
                    script.starts_with("set -euo pipefail\nexec 2>&1\n"),
                    "{id:?}"
                );
                assert!(script.contains("export HOME=/root\n"), "{id:?}");
                assert!(script.contains("export PATH=\"/root/.local/bin:"), "{id:?}");
                assert!(
                    script.contains("ln -sfn"),
                    "{id:?} must refresh the symlink"
                );
                assert!(script.contains("/usr/local/bin/"), "{id:?}");
                assert!(script.contains("--version"), "{id:?} must prove the binary");
                assert!(script.ends_with(&format!("echo {SENTINEL}\n")), "{id:?}");
            }
        }
        let agy = update_script(HarnessId::Agy, InstallKind::Unknown);
        assert!(agy.contains("agy update"), "{agy}");
        assert!(
            agy.contains("curl -fsSL https://antigravity.google/cli/install.sh | bash"),
            "{agy}"
        );
        let native = update_script(HarnessId::Claude, InstallKind::Native);
        assert!(native.contains("\nclaude update\n"), "{native}");
        assert!(
            !native.contains("npm install -g @anthropic-ai/claude-code"),
            "{native}"
        );
        let npm = update_script(HarnessId::Claude, InstallKind::Npm);
        assert!(
            npm.contains("npm install -g @anthropic-ai/claude-code@latest"),
            "{npm}"
        );
        assert!(!npm.contains("\nclaude update\n"), "{npm}");
        let unknown = update_script(HarnessId::Claude, InstallKind::Unknown);
        assert!(unknown.contains("claude update"), "{unknown}");
        assert!(
            unknown.contains("npm install -g @anthropic-ai/claude-code@latest"),
            "{unknown}"
        );
        assert!(unknown.contains(".local/share/claude"), "{unknown}");
        let dsh = update_script(HarnessId::Deepseek, InstallKind::Unknown);
        assert!(
            dsh.contains("npm install -g @deepseek-ai/dsh@latest"),
            "{dsh}"
        );
        assert_eq!(npm_package(HarnessId::Agy), None);
        assert_eq!(
            npm_package(HarnessId::Claude),
            Some("@anthropic-ai/claude-code")
        );
        assert_eq!(npm_package(HarnessId::Deepseek), Some("@deepseek-ai/dsh"));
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
        let dsh = login_script(HarnessId::Deepseek);
        assert!(dsh.contains("export DSH_HOME=/root/.dsh"));
        assert!(dsh.contains("DSH_TELEMETRY_DISABLED=1"));
        assert!(dsh.contains("DEEPSEEK_BASE_URL=https://api.deepseek.com"));
        assert!(dsh.contains("exec /root/.local/bin/dsh"));
        assert!(login_url_prefixes(HarnessId::Deepseek).is_empty());
        let codex = login_script(HarnessId::Codex);
        assert!(codex.contains("unset OPENAI_API_KEY"), "{codex}");
        assert!(codex.contains("[ ! -x /root/.local/bin/codex ]"), "{codex}");
        assert!(
            codex.ends_with("exec /root/.local/bin/codex login\n"),
            "{codex}"
        );
        assert!(version_script("dsh").contains("\"/root/.local/bin/dsh\" --version"));
    }
}
