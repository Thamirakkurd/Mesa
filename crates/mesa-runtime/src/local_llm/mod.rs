//! Local GGUF inference in a signed Android worker, with private pipes for
//! requests and streaming results. Model files remain in app-private storage.
//!
//! Non-secret settings (selected model file, ctx, threads) live in the
//! existing `app_meta` store; the `local-gguf` provider row is synthesized
//! in snapshots from the scanned models so the provider is offered in
//! Chat, Orchestrator role pickers and Table seats exactly when a model is
//! installed. Generations are reported as "Local" (no metered cost).

pub mod models;
mod service;
mod speed_test;
mod tuning;
mod worker;

pub use service::{LocalLlmEnsure, LocalLlmService, NativeStream, ProviderStream};
pub use speed_test::measure;
pub use tuning::{booster_for, should_idle_stop, LocalLlmSettings, Plan};
pub use worker::{Draft, EnsureRequest};

use std::path::{Path, PathBuf};

use mesa_proto::LocalLlmStatus;

use crate::shell::ShellLauncher;

/// Why a reply ends early when the engine is gone, mostly because Android needed its memory.
pub const STOPPED: &str = "Local engine stopped";
/// `app_meta` key holding the JSON-encoded [`LocalLlmSettings`].
pub const SETTINGS_META_KEY: &str = "local_llm_settings";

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
        .unwrap_or_else(|| crate::ubuntu::ubuntu_rootfs_dir(data_dir));
    models::models_host_dir(&rootfs)
}

static WORKER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn set_native_dir(path: &Path) {
    let _ = WORKER.set(path.join("libmesa_compute.so"));
}

/// Where Android has put the app itself: its package and its native programs.
pub fn app_dir() -> Option<PathBuf> {
    // <app>/lib/arm64/libmesa_compute.so
    WORKER.get()?.ancestors().nth(3).map(Path::to_path_buf)
}

pub fn binary_installed(_launcher: Option<&ShellLauncher>, _data_dir: &Path) -> bool {
    WORKER.get().is_some_and(|file| file.is_file())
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
        .filter(|entry| mesa_proto::is_chat_model(&entry.name));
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
    let settings = settings.clone().normalized();
    LocalLlmStatus {
        installed: binary_installed(launcher, data_dir),
        running: service.is_running(),
        model,
        tuning: settings.tuning,
        speeds: settings.speeds,
        testing: false,
        backend: service.backend(),
        boosted: service.is_boosted(),
        rss_mb: service.rss_mb(),
        models,
        downloading: service.download.try_lock().is_err(),
        progress: progress.min(100),
        message: match message {
            "" => service.load_note(),
            message => message.to_owned(),
        },
        last_error: service.last_error(),
    }
}
