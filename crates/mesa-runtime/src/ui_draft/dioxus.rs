//! Dioxus live preview engine (`dx serve`) inside Mesa's Ubuntu PRoot.
//!
//! Plain sentinel-terminated setup scripts, Cargo.toml web-feature injection
//! (recorded in `.mesa-harness.json` so Apply never copies it), and `dx serve`
//! argument builders.

use std::fs;
use std::io;
use std::path::Path;

use mesa_proto::UiDraftStage;

use super::workspace::record_harness_file;

/// Sentinel printed at the end of Dioxus toolchain setup.
pub const DIOXUS_SETUP_DONE: &str = "__MESA_DIOXUS_SETUP_DONE__";

/// Build the Ubuntu PRoot script that installs `wasm32-unknown-unknown` and
/// `dioxus-cli` matching `version_hint` (falling back to latest `0.7`).
pub fn build_setup_script(version_hint: Option<&str>) -> String {
    let ver = version_hint
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("0.7");
    format!(
        r#"set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v rustup >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
rustup target add wasm32-unknown-unknown
if command -v cargo-binstall >/dev/null 2>&1; then
  cargo binstall -y "dioxus-cli@{ver}" || cargo install --locked dioxus-cli --version "^{ver}"
else
  cargo install --locked dioxus-cli --version "^{ver}"
fi
dx serve --help >/dev/null
printf '%s\n' '{DIOXUS_SETUP_DONE}'
"#
    )
}

/// Build the `dx serve` command arguments for a draft running on `port`.
pub fn build_serve_args(port: u16) -> Vec<String> {
    vec![
        "serve".to_owned(),
        "--platform".to_owned(),
        "web".to_owned(),
        "--addr".to_owned(),
        "127.0.0.1".to_owned(),
        "--port".to_owned(),
        port.to_string(),
        "--hot-reload".to_owned(),
        "true".to_owned(),
        "--open".to_owned(),
        "false".to_owned(),
    ]
}

/// Map a `dx serve` log line to a [`UiDraftStage`] when it signals a phase change.
pub fn parse_dx_stage(line: &str) -> Option<UiDraftStage> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("compiling") || lower.contains("building") {
        Some(UiDraftStage::Building)
    } else if lower.contains("serving at") || lower.contains("listening on") {
        Some(UiDraftStage::Ready)
    } else if lower.contains("error[e") || lower.contains("error:") {
        Some(UiDraftStage::Error)
    } else {
        None
    }
}

/// Ensure the draft's `Cargo.toml` enables the Dioxus `web` feature, recording
/// `Cargo.toml` in `.mesa-harness.json` only if modified.
pub fn ensure_web_feature(draft_dir: &Path) -> io::Result<bool> {
    let cargo_path = draft_dir.join("Cargo.toml");
    let text = fs::read_to_string(&cargo_path)?;
    if text.contains("\"web\"") || text.contains("'web'") {
        return Ok(false);
    }
    let updated = format!("{text}\n[features]\nweb = [\"dioxus/web\"]\n");
    fs::write(&cargo_path, updated)?;
    record_harness_file(draft_dir, "Cargo.toml")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{build_serve_args, build_setup_script, parse_dx_stage, DIOXUS_SETUP_DONE};
    use mesa_proto::UiDraftStage;

    #[test]
    fn setup_script_targets_project_version_and_ends_with_sentinel() {
        let script = build_setup_script(Some("0.7.1"));
        assert!(script.contains("wasm32-unknown-unknown"));
        assert!(script.contains("dioxus-cli@0.7.1"));
        assert!(script.contains(DIOXUS_SETUP_DONE));
    }

    #[test]
    fn serve_args_bind_loopback_and_disable_browser_open() {
        let args = build_serve_args(8123);
        assert!(args.contains(&"127.0.0.1".to_owned()));
        assert!(args.contains(&"8123".to_owned()));
        assert!(args.contains(&"--open".to_owned()));
        assert!(args.contains(&"false".to_owned()));
    }

    #[test]
    fn parses_dx_progress_stages() {
        assert_eq!(
            parse_dx_stage("Compiling demo v0.1.0"),
            Some(UiDraftStage::Building)
        );
        assert_eq!(
            parse_dx_stage("Serving at http://127.0.0.1:8123"),
            Some(UiDraftStage::Ready)
        );
        assert_eq!(
            parse_dx_stage("error[E0425]: cannot find value"),
            Some(UiDraftStage::Error)
        );
    }
}
