//! Local GGUF inference in a signed Android worker, with private pipes for
//! requests and streaming results. Model files remain in app-private storage.
//!
//! Non-secret settings (selected model file, ctx, threads) live in the
//! existing `app_meta` store; the `local-gguf` provider row is synthesized
//! in snapshots from the scanned models so the provider is offered in
//! Chat, Orchestrator role pickers and Table seats exactly when a model is
//! installed. Generations are reported as "Local" (no metered cost).

pub mod models;
pub mod native;
pub mod server;

pub use models::PRESETS;
pub use native::{EnsureRequest, LocalLlmEnsure, LocalLlmService, ProviderStream};
pub use server::{
    default_threads, default_threads_batch, install_script, normalize_cache_reuse, normalize_ctx,
    normalize_idle_minutes, normalize_threads, normalize_threads_batch, server_args,
    server_args_opts, should_idle_stop, ServerLaunchOpts, DEFAULT_CACHE_REUSE,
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
    /// Prompt/batch prefill threads (`-tb`, 0 = auto).
    pub threads_batch: u32,
    /// Flash Attention + Q8 KV cache (`-fa -ctk q8_0 -ctv q8_0`).
    pub flash_attn: bool,
    pub cpu_only: bool,
    /// Prefix KV cache reuse chunk size (`--cache-reuse`, 0 = off).
    pub cache_reuse: u32,
    /// Idle shutdown timeout in minutes (0 = never stop on idle).
    pub idle_minutes: u32,
    /// Local Chat tool-calling policy: `"auto"` (>=8K ctx), `"on"`, `"off"`.
    pub tool_calling: String,
    /// Optional speculative decoding draft `.gguf` file name (empty = off).
    pub draft_model: String,
}

impl Default for LocalLlmSettings {
    fn default() -> Self {
        Self {
            model: String::new(),
            ctx: 4096,
            threads: 0,
            threads_batch: 0,
            flash_attn: true,
            cpu_only: false,
            cache_reuse: DEFAULT_CACHE_REUSE,
            idle_minutes: DEFAULT_IDLE_MINUTES as u32,
            tool_calling: "auto".to_owned(),
            draft_model: String::new(),
        }
    }
}

/// Normalize local Chat tool-calling policy.
pub fn normalize_tool_calling(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "enabled" => "on".to_owned(),
        "off" | "false" | "disabled" => "off".to_owned(),
        _ => "auto".to_owned(),
    }
}

/// Whether Chat tool calling is enabled for the local GGUF provider.
///
/// `"auto"` enables tools automatically at `ctx >= 8192` and keeps them off
/// at `4096` so small-context local models stay fast and never overflow `n_ctx`.
pub fn local_tools_enabled(settings: &LocalLlmSettings) -> bool {
    match settings.tool_calling.as_str() {
        "on" => true,
        "off" => false,
        _ => normalize_ctx(settings.ctx) >= 8192,
    }
}

impl LocalLlmSettings {
    /// Clamp/normalize in-memory values before persisting or launching.
    pub fn normalized(mut self) -> Self {
        self.ctx = normalize_ctx(self.ctx);
        self.threads = normalize_threads(self.threads);
        self.threads_batch = normalize_threads_batch(self.threads_batch);
        self.cache_reuse = normalize_cache_reuse(self.cache_reuse);
        self.idle_minutes = normalize_idle_minutes(self.idle_minutes);
        self.tool_calling = normalize_tool_calling(&self.tool_calling);
        self.model = models::sanitize_model_name(&self.model).unwrap_or_default();
        self.draft_model = models::sanitize_model_name(&self.draft_model)
            .filter(|name| !mesa_proto::is_vision_projector(name) && *name != self.model)
            .unwrap_or_default();
        self
    }

    /// Threads value to persist (0 = "auto" becomes the concrete default
    /// so restarts stay stable across CPU-count changes).
    pub fn with_defaults(mut self) -> Self {
        if self.threads == 0 {
            self.threads = default_threads();
        }
        if self.threads_batch == 0 {
            self.threads_batch = default_threads_batch();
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
        "threads_batch": settings.threads_batch,
        "flash_attn": settings.flash_attn,
        "cpu_only": settings.cpu_only,
        "cache_reuse": settings.cache_reuse,
        "idle_minutes": settings.idle_minutes,
        "tool_calling": settings.tool_calling,
        "draft_model": settings.draft_model,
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
        threads_batch: value
            .get("threads_batch")
            .and_then(|entry| entry.as_u64())
            .unwrap_or(0) as u32,
        flash_attn: value
            .get("flash_attn")
            .and_then(|entry| entry.as_bool())
            .unwrap_or(true),
        cpu_only: value["cpu_only"].as_bool().unwrap_or(false),
        cache_reuse: value
            .get("cache_reuse")
            .and_then(|entry| entry.as_u64())
            .unwrap_or(u64::from(DEFAULT_CACHE_REUSE)) as u32,
        idle_minutes: value
            .get("idle_minutes")
            .and_then(|entry| entry.as_u64())
            .unwrap_or(DEFAULT_IDLE_MINUTES) as u32,
        tool_calling: value
            .get("tool_calling")
            .and_then(|entry| entry.as_str())
            .unwrap_or("auto")
            .to_owned(),
        draft_model: value
            .get("draft_model")
            .and_then(|entry| entry.as_str())
            .unwrap_or_default()
            .to_owned(),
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

static WORKER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn set_native_dir(path: &Path) {
    let _ = WORKER.set(path.join("libmesa_compute.so"));
}

pub fn binary_installed(_launcher: Option<&ShellLauncher>, _data_dir: &Path) -> bool {
    WORKER.get().is_some_and(|file| file.is_file())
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
    let mut selectable = models
        .iter()
        .filter(|entry| !mesa_proto::is_vision_projector(&entry.name));
    let model = if !running_model.is_empty() {
        running_model
    } else if selectable.clone().any(|entry| entry.name == settings.model) {
        settings.model.clone()
    } else {
        selectable
            .next()
            .map(|entry| entry.name.clone())
            .unwrap_or_default()
    };
    LocalLlmStatus {
        installed: binary_installed(launcher, data_dir),
        running: service.is_running(),
        model,
        ctx: normalize_ctx(settings.ctx),
        threads: normalize_threads(settings.threads),
        threads_batch: normalize_threads_batch(settings.threads_batch),
        flash_attn: settings.flash_attn,
        cache_reuse: normalize_cache_reuse(settings.cache_reuse),
        idle_minutes: normalize_idle_minutes(settings.idle_minutes),
        tool_calling: normalize_tool_calling(&settings.tool_calling),
        cpu_only: settings.cpu_only,
        backend: service.backend(),
        draft_model: settings.draft_model.clone(),
        rss_mb: service.rss_mb(),
        models,
        downloading: service.download.try_lock().is_err(),
        progress: progress.min(100),
        message: message.to_owned(),
        last_error: service.last_error(),
    }
}

#[cfg(test)]
mod tests {
    use super::{decode_settings, encode_settings, LocalLlmSettings};

    #[test]
    fn settings_round_trip_through_json() {
        let settings = LocalLlmSettings {
            model: "m.gguf".to_owned(),
            draft_model: "draft.gguf".to_owned(),
            cpu_only: true,
            ctx: 8192,
            threads: 4,
            ..LocalLlmSettings::default().normalized()
        };
        let decoded = decode_settings(&encode_settings(&settings));
        assert_eq!(decoded, settings);
    }

    #[test]
    fn settings_decode_falls_back_to_defaults() {
        let decoded = decode_settings("not json");
        assert_eq!(decoded.model, "");
        assert_eq!(decoded.draft_model, "");
        assert_eq!(decoded.ctx, 4096);
        assert!(decoded.flash_attn);
        assert!(decoded.threads >= 1 && decoded.threads <= 4);
        assert_eq!(decode_settings("{}").ctx, 4096);
        assert!(decode_settings("{}").flash_attn);
        assert_eq!(decode_settings("{\"ctx\":\"x\"}").ctx, 4096);
    }

    #[test]
    fn settings_normalize_sanitizes_the_model_name() {
        let settings = LocalLlmSettings {
            model: "../evil.bin".to_owned(),
            draft_model: "mmproj-SmolVLM-500M-Q8_0.gguf".to_owned(),
            ctx: 1000,
            threads: 0,
            ..LocalLlmSettings::default()
        }
        .normalized();
        assert_eq!(settings.model, "");
        assert_eq!(settings.draft_model, "");
        assert_eq!(settings.ctx, 4096);
        assert!((1..=4).contains(&settings.threads));

        let same = LocalLlmSettings {
            model: "qwen.gguf".to_owned(),
            draft_model: "qwen.gguf".to_owned(),
            ..LocalLlmSettings::default()
        }
        .normalized();
        assert_eq!(same.draft_model, "");
    }
}
