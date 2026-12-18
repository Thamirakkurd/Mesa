//! On-device local GGUF provider: a managed `llama-server` (loopback
//! `127.0.0.1:9931`, OpenAI-compatible `/v1`) running inside the Ubuntu
//! PRoot guest. The binary and models live in app-private storage / the
//! rootfs only — never in the APK `jniLibs`.
//!
//! Non-secret settings (selected model file, ctx, threads) live in the
//! existing `app_meta` store; the `local-gguf` provider row is synthesized
//! in snapshots from the scanned models so the provider is offered in
//! Chat, Orchestrator role pickers and Table seats exactly when a model is
//! installed. Generations are reported as "Local" (no metered cost).

pub mod models;
pub mod server;

pub use models::PRESETS;
pub use server::{
    default_threads, install_script, normalize_ctx, normalize_threads, server_args,
    should_idle_stop, EnsureRequest, LocalHold, LocalLlmEnsure, LocalLlmService,
    DEFAULT_IDLE_MINUTES, HEALTH_TIMEOUT, HEALTH_URL, INSTALL_SENTINEL,
};

use std::path::{Path, PathBuf};

use mesa_proto::{LocalLlmStatus, LOCAL_LLM_BASE_URL};

use crate::shell::ShellLauncher;

/// Guest directory holding every imported/downloaded `.gguf` file.
pub const MODELS_GUEST_DIR: &str = "/root/.mesa/models";

/// `app_meta` key holding the JSON-encoded [`LocalLlmSettings`].
pub const SETTINGS_META_KEY: &str = "local_llm_settings";

/// Non-secret persisted selections for the local provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalLlmSettings {
    /// Selected model file name (empty = first installed model).
    pub model: String,
    pub ctx: u32,
    pub threads: u32,
}

impl Default for LocalLlmSettings {
    fn default() -> Self {
        Self {
            model: String::new(),
            ctx: 4096,
            threads: 0,
        }
    }
}

impl LocalLlmSettings {
    /// Clamp/normalize in-memory values before persisting or launching.
    pub fn normalized(mut self) -> Self {
        self.ctx = normalize_ctx(self.ctx);
        self.threads = normalize_threads(self.threads);
        self.model = models::sanitize_model_name(&self.model).unwrap_or_default();
        self
    }

    /// Threads value to persist (0 = "auto" becomes the concrete default
    /// so restarts stay stable across CPU-count changes).
    pub fn with_defaults(mut self) -> Self {
        if self.threads == 0 {
            self.threads = default_threads();
        }
        self.normalized()
    }
}

/// Encode settings as the JSON blob stored under [`SETTINGS_META_KEY`].
pub fn encode_settings(settings: &LocalLlmSettings) -> String {
    serde_json::json!({
        "model": settings.model,
        "ctx": settings.ctx,
        "threads": settings.threads,
    })
    .to_string()
}

/// Decode settings from the `app_meta` blob (defaults on any mismatch).
pub fn decode_settings(raw: &str) -> LocalLlmSettings {
    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(_) => return LocalLlmSettings::default().normalized(),
    };
    LocalLlmSettings {
        model: value
            .get("model")
            .and_then(|entry| entry.as_str())
            .unwrap_or_default()
            .to_owned(),
        ctx: value
            .get("ctx")
            .and_then(|entry| entry.as_u64())
            .unwrap_or(4096) as u32,
        threads: value
            .get("threads")
            .and_then(|entry| entry.as_u64())
            .unwrap_or(0) as u32,
    }
    .normalized()
}

/// Rootfs directory of the live guest (`None` for host-direct launches).
pub fn rootfs_dir(launcher: &ShellLauncher) -> Option<PathBuf> {
    match launcher {
        ShellLauncher::Proot { rootfs, .. } => Some(rootfs.clone()),
        ShellLauncher::Direct { .. } => None,
    }
}

/// Host models directory for `launcher` + `data_dir` (Direct launches fall
/// back to the canonical `<data_dir>/ubuntu` tree used in tests).
pub fn host_models_dir(launcher: Option<&ShellLauncher>, data_dir: &Path) -> PathBuf {
    let rootfs = launcher
        .and_then(rootfs_dir)
        .unwrap_or_else(|| data_dir.join("ubuntu"));
    models::models_host_dir(&rootfs)
}

/// Whether `llama-server` exists inside the guest rootfs tree.
pub fn binary_installed(launcher: Option<&ShellLauncher>, data_dir: &Path) -> bool {
    let rootfs = launcher
        .and_then(rootfs_dir)
        .unwrap_or_else(|| data_dir.join("ubuntu"));
    server::BINARY_GUEST_PATHS
        .iter()
        .any(|guest| rootfs.join(guest.trim_start_matches('/')).is_file())
}

/// Base URL handed to the OpenAI adapter for local generations.
pub fn base_url() -> &'static str {
    LOCAL_LLM_BASE_URL
}

/// Build one status snapshot from guest scans + live service state.
///
/// `progress`/`message` describe an in-flight install/download/start; pass
/// `100` and an empty message for the idle state.
pub fn build_status(
    launcher: Option<&ShellLauncher>,
    data_dir: &Path,
    service: &LocalLlmService,
    settings: &LocalLlmSettings,
    progress: u8,
    message: &str,
) -> LocalLlmStatus {
    let models = models::scan_models(&host_models_dir(launcher, data_dir));
    let running_model = service.running_model();
    let model = if !running_model.is_empty() {
        running_model
    } else if models.iter().any(|entry| entry.name == settings.model) {
        settings.model.clone()
    } else {
        models
            .first()
            .map(|entry| entry.name.clone())
            .unwrap_or_default()
    };
    LocalLlmStatus {
        installed: binary_installed(launcher, data_dir),
        running: service.is_running(),
        model,
        ctx: normalize_ctx(settings.ctx),
        threads: normalize_threads(settings.threads),
        rss_mb: service.rss_mb(),
        models,
        progress: progress.min(100),
        message: message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_settings, encode_settings, LocalLlmSettings};

    #[test]
    fn settings_round_trip_through_json() {
        let settings = LocalLlmSettings {
            model: "m.gguf".to_owned(),
            ctx: 8192,
            threads: 4,
        };
        let decoded = decode_settings(&encode_settings(&settings));
        assert_eq!(decoded, settings);
    }

    #[test]
    fn settings_decode_falls_back_to_defaults() {
        let decoded = decode_settings("not json");
        assert_eq!(decoded.model, "");
        assert_eq!(decoded.ctx, 4096);
        assert!(decoded.threads >= 1 && decoded.threads <= 4);
        assert_eq!(decode_settings("{}").ctx, 4096);
        assert_eq!(decode_settings("{\"ctx\":\"x\"}").ctx, 4096);
    }

    #[test]
    fn settings_normalize_sanitizes_the_model_name() {
        let settings = LocalLlmSettings {
            model: "../evil.bin".to_owned(),
            ctx: 1000,
            threads: 0,
        }
        .normalized();
        assert_eq!(settings.model, "");
        assert_eq!(settings.ctx, 4096);
        assert!((1..=4).contains(&settings.threads));
    }
}
