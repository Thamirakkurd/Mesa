//! Dioxus live preview engine (`dx serve`) inside Mesa's Ubuntu PRoot.
//!
//! Plain sentinel-terminated setup scripts, toolchain probe scripts, safe
//! Cargo.toml web-feature injection (recorded in `.mesa-harness.json` so Apply
//! never copies it), and `dx serve` argument builders.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mesa_proto::UiDraftStage;

use super::workspace::record_harness_file;

/// Sentinel printed at the end of Dioxus toolchain setup.
pub const DIOXUS_SETUP_DONE: &str = "__MESA_DIOXUS_SETUP_DONE__";

/// Fast probe script checking whether `rustup`, `wasm32-unknown-unknown`,
/// and `dx` are installed in Ubuntu PRoot.
pub fn build_probe_script() -> &'static str {
    r#"export PATH="$HOME/.cargo/bin:$PATH"
missing=""
if ! command -v rustup >/dev/null 2>&1; then missing="$missing rustup"; fi
if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed 2>/dev/null | grep -q '^wasm32-unknown-unknown$'; then
    missing="$missing wasm32-unknown-unknown"
  fi
fi
dx_ver=""
if command -v dx >/dev/null 2>&1; then
  dx_ver="$(dx --version 2>/dev/null | head -n1)"
else
  missing="$missing dx"
fi
if [ -z "$missing" ]; then
  printf 'INSTALLED|%s · wasm32 ready\n' "${dx_ver:-dx}"
else
  printf 'MISSING|Missing:%s\n' "$missing"
fi
"#
}

/// Build the Ubuntu PRoot script that installs `wasm32-unknown-unknown` and
/// `dioxus-cli` matching `version_hint` (falling back to latest `0.7`).
pub fn build_setup_script(version_hint: Option<&str>) -> String {
    let ver = version_hint
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .filter(|v| {
            v.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '^' | '~'))
        })
        .unwrap_or("0.7");
    format!(
        r#"set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
echo '[mesa-step 20] Checking rustup toolchain'
if ! command -v rustup >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
echo '[mesa-step 45] Adding wasm32-unknown-unknown target'
rustup target add wasm32-unknown-unknown
echo '[mesa-step 65] Installing dioxus-cli {ver}'
if ! command -v dx >/dev/null 2>&1; then
  if command -v cargo-binstall >/dev/null 2>&1; then
    cargo binstall -y "dioxus-cli@{ver}" || cargo install --locked dioxus-cli --version "^{ver}"
  else
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq && apt-get install -y -qq build-essential pkg-config libssl-dev >/dev/null 2>&1 || true
    cargo install --locked dioxus-cli --version "^{ver}"
  fi
fi
echo '[mesa-step 95] Verifying dx serve'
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
    } else if lower.contains("serving at")
        || lower.contains("listening on")
        || lower.contains("http://127.0.0.1:")
    {
        Some(UiDraftStage::Ready)
    } else if lower.contains("error[e") || lower.contains("error:") {
        Some(UiDraftStage::Error)
    } else {
        None
    }
}

/// Locate the crate directory inside `draft_dir` whose `Cargo.toml` depends on
/// `dioxus` (supporting both single-crate repos and Cargo workspaces).
pub fn find_dioxus_crate_dir(draft_dir: &Path) -> PathBuf {
    let root_cargo = draft_dir.join("Cargo.toml");
    if let Ok(text) = fs::read_to_string(&root_cargo) {
        if !text.contains("[workspace]") && text.contains("dioxus") {
            return draft_dir.to_path_buf();
        }
    }
    for sub in ["crates", "."] {
        let dir = if sub == "." {
            draft_dir.to_path_buf()
        } else {
            draft_dir.join(sub)
        };
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let manifest = p.join("Cargo.toml");
            if let Ok(text) = fs::read_to_string(&manifest) {
                if text.contains("dioxus") && text.contains("[package]") {
                    return p;
                }
            }
        }
    }
    draft_dir.to_path_buf()
}

/// Ensure the Dioxus crate's `Cargo.toml` enables the `web` feature without
/// corrupting `[workspace]` manifests or duplicating an existing `[features]`
/// table. Records the relative `Cargo.toml` in `.mesa-harness.json` only if modified.
pub fn ensure_web_feature(draft_dir: &Path, crate_dir: &Path) -> io::Result<bool> {
    let cargo_path = crate_dir.join("Cargo.toml");
    let text = fs::read_to_string(&cargo_path)?;
    if !text.contains("[package]") || text.contains("\"web\"") || text.contains("'web'") {
        return Ok(false);
    }
    let updated = if let Some(idx) = text.find("[features]") {
        let after = idx + "[features]".len();
        format!(
            "{}\nweb = [\"dioxus/web\"]{}",
            &text[..after],
            &text[after..]
        )
    } else {
        format!("{text}\n[features]\nweb = [\"dioxus/web\"]\n")
    };
    fs::write(&cargo_path, updated)?;
    let rel = cargo_path
        .strip_prefix(draft_dir)
        .unwrap_or(&cargo_path)
        .to_string_lossy()
        .replace('\\', "/");
    record_harness_file(draft_dir, &rel)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{
        build_probe_script, build_serve_args, build_setup_script, ensure_web_feature,
        parse_dx_stage, DIOXUS_SETUP_DONE,
    };
    use mesa_proto::UiDraftStage;
    use std::fs;

    #[test]
    fn setup_script_targets_project_version_and_ends_with_sentinel() {
        let script = build_setup_script(Some("0.7.1"));
        assert!(script.contains("wasm32-unknown-unknown"));
        assert!(script.contains("dioxus-cli@0.7.1"));
        assert!(script.contains(DIOXUS_SETUP_DONE));
        assert!(build_probe_script().contains("INSTALLED|"));
    }

    #[test]
    fn setup_script_rejects_hostile_version_hint() {
        let script = build_setup_script(Some("1; rm -rf /"));
        assert!(script.contains("dioxus-cli@0.7\""));
        assert!(!script.contains("rm -rf"));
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

    #[test]
    fn ensure_web_feature_skips_workspace_and_avoids_duplicate_features_table() {
        let root = std::env::temp_dir().join(format!("mesa-dx-feat-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        assert!(!ensure_web_feature(&root, &root).unwrap());

        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"app\"\n[features]\ndefault = []\n",
        )
        .unwrap();
        assert!(ensure_web_feature(&root, &root).unwrap());
        let out = fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert_eq!(out.matches("[features]").count(), 1);
        assert!(out.contains("web = [\"dioxus/web\"]"));
        let _ = fs::remove_dir_all(&root);
    }
}
