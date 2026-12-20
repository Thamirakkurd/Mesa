//! Local GGUF commands: pinned `llama-server` install, model import /
//! resumable download / delete, start/stop, picker gating and the idle
//! shutdown checked on the session tick.
//!
//! The binary and models live in the Ubuntu PRoot guest; the only persisted
//! selections are the non-secret model file name, ctx and threads under the
//! `local_llm_settings` meta key. The `local-gguf` provider row is
//! synthesized in every snapshot from the scanned models, so the provider
//! is offered in Chat, the Orchestrator role pickers (including
//! Quota-Fallback) and Table seats exactly when a model is installed —
//! reported as "Local" at $0 cost, never needing an API key.

use std::path::PathBuf;
use std::time::Duration;

use mesa_core::{new_id, now_ms, ProviderConfig};
use mesa_proto::{
    ClientBody, DaemonBody, LocalLlmStatus, ProviderInfo, LOCAL_GGUF_PROVIDER_ID,
    LOCAL_LLM_BASE_URL,
};
use tokio::sync::oneshot;

use super::tools_ops::guest_output_full;
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::local_llm::{
    self, models as llm_models, server as llm_server, EnsureRequest, LocalLlmEnsure,
    LocalLlmService, LocalLlmSettings,
};

const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const DISPLAY_NAME: &str = "Local GGUF (llama.cpp)";

impl Session {
    /// Dispatch local-LLM control bodies; other commands are ignored.
    pub(super) async fn on_local_llm_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::LocalLlmInstall => self.install_llama_server().await,
            ClientBody::LocalLlmStart {
                model,
                ctx,
                threads,
            } => self.start_local_llm(model, ctx, threads).await,
            ClientBody::LocalLlmStop => self.stop_local_llm().await,
            ClientBody::LocalLlmImport => self.request_gguf_import().await,
            ClientBody::LocalLlmDownload { url } => self.download_local_model(&url).await,
            ClientBody::LocalLlmDelete { name } => self.delete_local_model(&name).await,
            ClientBody::LocalLlmRefresh => {
                self.emit_local_llm_status(100, "").await;
            }
            ClientBody::SetLocalLlmSettings {
                ctx,
                threads,
                threads_batch,
                flash_attn,
                cache_reuse,
                idle_minutes,
                tool_calling,
            } => {
                self.local_llm_settings.ctx = ctx;
                self.local_llm_settings.threads = threads;
                self.local_llm_settings.threads_batch = threads_batch;
                self.local_llm_settings.flash_attn = flash_attn;
                self.local_llm_settings.cache_reuse = cache_reuse;
                self.local_llm_settings.idle_minutes = idle_minutes;
                self.local_llm_settings.tool_calling = tool_calling;
                self.persist_local_llm_settings();
                self.emit_local_llm_status(100, "").await;
            }
            _ => {}
        }
    }

    /// Fresh status built from the guest scan + live service state.
    pub(super) fn local_llm_status(&self, progress: u8, message: &str) -> LocalLlmStatus {
        let launcher = self.shared.launcher();
        local_llm::build_status(
            launcher.as_ref(),
            self.shared.data_dir(),
            &self.shared.local_llm(),
            &self.local_llm_settings,
            progress,
            message,
        )
    }

    /// Emit one status frame without a full snapshot (progress ticks).
    pub(super) async fn emit_local_llm_status(&self, progress: u8, message: &str) {
        let status = self.local_llm_status(progress, message);
        self.emit(DaemonBody::LocalLlmStatus(status)).await;
    }

    /// Synthesized provider entry: enabled (and keyed-ready) only while at
    /// least one model is installed; the catalog is the installed files.
    pub(super) fn local_provider_info(&self, status: &LocalLlmStatus) -> ProviderInfo {
        let ready = !status.models.is_empty();
        ProviderInfo {
            catalog_models: status
                .models
                .iter()
                .map(|model| model.name.clone())
                .collect(),
            // Readiness flag only: the local runtime has no API key at all.
            has_api_key: ready,
            config: ProviderConfig {
                provider_id: LOCAL_GGUF_PROVIDER_ID.to_owned(),
                display_name: DISPLAY_NAME.to_owned(),
                base_url: LOCAL_LLM_BASE_URL.to_owned(),
                enabled: ready,
                default_model: status.model.clone(),
                custom_models: Vec::new(),
            },
        }
    }

    /// Persist the non-secret selections under the meta key.
    pub(super) fn persist_local_llm_settings(&mut self) {
        self.local_llm_settings = self.local_llm_settings.clone().normalized();
        self.conv(ConvCmd::SetMeta {
            key: local_llm::SETTINGS_META_KEY.to_owned(),
            value: Some(local_llm::encode_settings(&self.local_llm_settings)),
        });
    }

    /// Load the persisted selections once on cold start.
    pub(super) async fn load_local_llm_settings(&mut self) {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: local_llm::SETTINGS_META_KEY.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(value))) => {
                self.local_llm_settings = local_llm::decode_settings(&value);
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => log::error!("local LLM settings load failed: {err}"),
            Err(_) => log::error!("local LLM settings receiver was dropped"),
        }
    }

    /// Resolve the model file a local turn should load: the requested file
    /// when installed, else the persisted selection, else the first model.
    pub(super) fn resolve_local_model(&self, model_id: &str) -> Option<String> {
        let status = self.local_llm_status(100, "");
        let installed = |name: &str| status.models.iter().any(|model| model.name == name);
        if let Some(name) = llm_models::sanitize_model_name(model_id) {
            if installed(&name) {
                return Some(name);
            }
        }
        if !self.local_llm_settings.model.is_empty() && installed(&self.local_llm_settings.model) {
            return Some(self.local_llm_settings.model.clone());
        }
        status.models.first().map(|model| model.name.clone())
    }

    /// Auto-start handle for one generation job (`None` without a launcher
    /// or an installed model, leaving the turn to fail with a clear error).
    pub(super) fn local_llm_ensure(&self, model_file: String) -> Option<LocalLlmEnsure> {
        let launcher = self.shared.launcher()?;
        Some(LocalLlmEnsure {
            service: self.shared.local_llm(),
            request: EnsureRequest {
                launcher,
                model_file,
                ctx: self.local_llm_settings.ctx,
                threads: self.local_llm_settings.threads,
                threads_batch: self.local_llm_settings.threads_batch,
                flash_attn: self.local_llm_settings.flash_attn,
                cache_reuse: self.local_llm_settings.cache_reuse,
            },
        })
    }

    /// Record local-provider use so the idle timer restarts.
    pub(super) fn touch_local_llm(&self) {
        self.shared.local_llm().touch();
    }

    /// Session-tick idle shutdown: stop an unused server (never while a
    /// local generation is live) after the configured idle window.
    pub(super) async fn on_local_llm_tick(&mut self) {
        // Also idle-stop persistent `whisper-server` when voice is quiet.
        let whisper_srv = self.shared.whisper_server();
        if whisper_srv.is_running()
            && !self.assistant.is_running()
            && !self.voice.listening
            && llm_server::should_idle_stop(
                whisper_srv.last_used_ms(),
                now_ms(),
                crate::voice_server::WHISPER_IDLE_MINUTES,
            )
        {
            tokio::spawn(async move {
                whisper_srv.stop().await;
            });
        }
        if self.local_llm_stopping {
            return;
        }
        let service = self.shared.local_llm();
        if !service.is_running() {
            return;
        }
        let busy = self
            .gens
            .values()
            .any(|gen| gen.provider_id == LOCAL_GGUF_PROVIDER_ID)
            || self.assistant.is_running();
        if busy {
            service.touch();
            return;
        }
        if !llm_server::should_idle_stop(
            service.last_used_ms(),
            now_ms(),
            u64::from(self.local_llm_settings.idle_minutes),
        ) {
            return;
        }
        self.local_llm_stopping = true;
        let tx = self.aux_tx.clone();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        let settings = self.local_llm_settings.clone();
        tokio::spawn(async move {
            service.stop().await;
            let status = local_llm::build_status(
                launcher.as_ref(),
                &data_dir,
                &service,
                &settings,
                100,
                "Stopped after idle timeout",
            );
            let _ = tx.send(AuxEvent::LocalLlmUpdated(status));
        });
    }

    /// Apply a finished background local-LLM task: frame + snapshot so the
    /// picker gating (enabled only with models) is always current.
    pub(super) async fn on_local_llm_updated(&mut self, status: LocalLlmStatus) {
        self.local_llm_stopping = false;
        self.emit(DaemonBody::LocalLlmStatus(status)).await;
        self.send_app_snapshot().await;
    }

    /// Forward one download progress tick as a status frame.
    pub(super) async fn on_local_llm_progress(&mut self, done: u64, total: u64) {
        let percent = crate::ubuntu::percent(done, total);
        let message = if total > 0 {
            format!("Downloading model… {percent}%")
        } else {
            "Downloading model…".to_owned()
        };
        self.emit_local_llm_status(percent, &message).await;
    }

    /// Install `llama-server` in the guest behind the serialized guest jobs.
    async fn install_llama_server(&mut self) {
        let Some(launcher) = self.shared.launcher() else {
            self.emit_local_llm_status(0, "Ubuntu guest is not ready")
                .await;
            return;
        };
        self.emit_local_llm_status(0, "Installing llama-server…")
            .await;
        let tx = self.aux_tx.clone();
        let jobs = self.shared.guest_jobs();
        let service = self.shared.local_llm();
        let data_dir = self.shared.data_dir().to_path_buf();
        let settings = self.local_llm_settings.clone();
        let script = llm_server::install_script();
        tokio::spawn(async move {
            let _guard = jobs.lock().await;
            let (stdout, stderr) = guest_output_full(&launcher, &script, INSTALL_TIMEOUT, None)
                .await
                .unwrap_or_default();
            let ok = String::from_utf8_lossy(&stdout).contains(llm_server::INSTALL_SENTINEL);
            let message = if ok {
                "llama-server installed".to_owned()
            } else {
                // apt/curl diagnostics land on stderr; surface a bounded
                // tail of whichever stream said something instead of
                // sending the user to hunt through a Terminal.
                let tail = install_tail(&stdout, &stderr);
                format!("llama-server install failed: {tail}")
            };
            let status = local_llm::build_status(
                Some(&launcher),
                &data_dir,
                &service,
                &settings,
                if ok { 100 } else { 0 },
                &message,
            );
            let _ = tx.send(AuxEvent::LocalLlmUpdated(status));
        });
    }

    /// Persist selections and start (or restart) the server in the background.
    async fn start_local_llm(&mut self, model: String, ctx: u32, threads: u32) {
        let Some(model_file) = self.resolve_local_model(&model) else {
            self.emit_local_llm_status(0, "No GGUF model installed")
                .await;
            self.emit_notice("local_llm", false, "Import or download a .gguf model first")
                .await;
            return;
        };
        self.local_llm_settings = LocalLlmSettings {
            model: model_file.clone(),
            ctx: local_llm::normalize_ctx(ctx),
            threads: local_llm::normalize_threads(threads),
            ..self.local_llm_settings.clone()
        };
        self.persist_local_llm_settings();
        let Some(ensure) = self.local_llm_ensure(model_file) else {
            self.emit_local_llm_status(0, "Ubuntu guest is not ready")
                .await;
            return;
        };
        if !self.local_llm_status(100, "").installed {
            self.emit_local_llm_status(0, "Install llama-server first")
                .await;
            self.emit_notice("local_llm", false, "Install llama-server first")
                .await;
            return;
        }
        self.emit_local_llm_status(0, "Starting local model…").await;
        let tx = self.aux_tx.clone();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        let settings = self.local_llm_settings.clone();
        let service = self.shared.local_llm();
        tokio::spawn(async move {
            let message = match ensure.ensure().await {
                Ok(()) => String::new(),
                Err(err) => format!("Local model failed to start: {err}"),
            };
            let status = local_llm::build_status(
                launcher.as_ref(),
                &data_dir,
                &service,
                &settings,
                100,
                &message,
            );
            let _ = tx.send(AuxEvent::LocalLlmUpdated(status));
        });
    }

    /// Stop the server in the background and republish the status.
    async fn stop_local_llm(&mut self) {
        let service = self.shared.local_llm();
        let tx = self.aux_tx.clone();
        let launcher = self.shared.launcher();
        let data_dir = self.shared.data_dir().to_path_buf();
        let settings = self.local_llm_settings.clone();
        tokio::spawn(async move {
            service.stop().await;
            let status =
                local_llm::build_status(launcher.as_ref(), &data_dir, &service, &settings, 100, "");
            let _ = tx.send(AuxEvent::LocalLlmUpdated(status));
        });
    }

    /// Ask the host SAF for a `.gguf` through the existing `pick_file` flow.
    async fn request_gguf_import(&mut self) {
        let id = format!("gguf-{}", new_id("pick"));
        self.pending_pick = Some((id.clone(), "gguf".to_owned()));
        let _ = self.shared.transport.host_request("pick_file", &id);
        self.emit_notice("local_llm", true, "Waiting for the .gguf picker")
            .await;
    }

    /// Stage a picked `.gguf` into the guest models directory.
    pub(super) async fn on_gguf_picked(&mut self, path: &str, name: &str) {
        let launcher = self.shared.launcher();
        let dir = local_llm::host_models_dir(launcher.as_ref(), self.shared.data_dir());
        let source = PathBuf::from(path);
        let picked = name.to_owned();
        let result =
            tokio::task::spawn_blocking(move || llm_models::import_model(&source, &picked, &dir))
                .await;
        match result {
            Ok(Ok(imported)) => {
                if self.local_llm_settings.model.is_empty() {
                    self.local_llm_settings.model = imported.clone();
                    self.persist_local_llm_settings();
                }
                self.emit_local_llm_status(100, "").await;
                self.emit_notice("local_llm", true, format!("Imported {imported}"))
                    .await;
                self.send_app_snapshot().await;
            }
            Ok(Err(err)) => {
                self.emit_notice("local_llm", false, format!("GGUF import failed: {err}"))
                    .await;
            }
            Err(_) => {
                self.emit_notice("local_llm", false, "GGUF import task failed")
                    .await;
            }
        }
    }

    /// Download a validated Hugging Face model with Range resume + progress.
    async fn download_local_model(&mut self, url: &str) {
        if !llm_models::valid_hf_model_url(url) {
            let message =
                "Only https://huggingface.co/<repo>/resolve/<rev>/[<subdir>/]<file>.gguf URLs work";
            self.emit_local_llm_status(0, message).await;
            self.emit_notice("local_llm", false, message).await;
            return;
        }
        let launcher = self.shared.launcher();
        let dir = local_llm::host_models_dir(launcher.as_ref(), self.shared.data_dir());
        let url_owned = url.trim().to_owned();
        let tx = self.aux_tx.clone();
        let service: std::sync::Arc<LocalLlmService> = self.shared.local_llm();
        let data_dir = self.shared.data_dir().to_path_buf();
        let settings = self.local_llm_settings.clone();
        self.emit_local_llm_status(0, "Downloading model…").await;
        tokio::spawn(async move {
            let client = crate::generation::build_client();
            let progress_tx = tx.clone();
            let mut last_percent = 0_u8;
            let result = llm_models::download_model(&client, &url_owned, &dir, |done, total| {
                let percent = crate::ubuntu::percent(done, total);
                if percent != last_percent {
                    last_percent = percent;
                    let _ = progress_tx.send(AuxEvent::LocalLlmProgress { done, total });
                }
            })
            .await;
            let (progress, message) = match &result {
                Ok(name) => (100, format!("Downloaded {name}")),
                Err(err) => (0, format!("Model download failed: {err}")),
            };
            let status = local_llm::build_status(
                launcher.as_ref(),
                &data_dir,
                &service,
                &settings,
                progress,
                &message,
            );
            let _ = tx.send(AuxEvent::LocalLlmUpdated(status));
        });
    }

    /// Delete one model file, stopping the server first if it is loaded.
    async fn delete_local_model(&mut self, name: &str) {
        let Some(file_name) = llm_models::sanitize_model_name(name) else {
            self.emit_notice("local_llm", false, "Invalid model name")
                .await;
            return;
        };
        if self.local_llm_settings.model == file_name {
            self.local_llm_settings.model.clear();
            self.persist_local_llm_settings();
        }
        let launcher = self.shared.launcher();
        let dir = local_llm::host_models_dir(launcher.as_ref(), self.shared.data_dir());
        let service = self.shared.local_llm();
        let tx = self.aux_tx.clone();
        let data_dir = self.shared.data_dir().to_path_buf();
        let settings = self.local_llm_settings.clone();
        tokio::spawn(async move {
            if service.running_model() == file_name {
                service.stop().await;
            }
            let path = dir.join(&file_name);
            let message = match std::fs::remove_file(&path) {
                Ok(()) => format!("Deleted {file_name}"),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    format!("{file_name} was already gone")
                }
                Err(err) => format!("Delete failed: {err}"),
            };
            let status = local_llm::build_status(
                launcher.as_ref(),
                &data_dir,
                &service,
                &settings,
                100,
                &message,
            );
            let _ = tx.send(AuxEvent::LocalLlmUpdated(status));
        });
    }
}

/// Bounded tail of an install's output for the failure message: stderr when
/// it said anything, else stdout, trimmed on a char boundary. Falls back to
/// a fixed phrase so the message never ends in a bare colon.
fn install_tail(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr_text = String::from_utf8_lossy(stderr);
    let source = if stderr_text.trim().is_empty() {
        String::from_utf8_lossy(stdout).into_owned()
    } else {
        stderr_text.into_owned()
    };
    let mut tail = source.trim().to_owned();
    llm_server::trim_tail(&mut tail, 512);
    let tail = tail.trim().to_owned();
    if tail.is_empty() {
        "no output captured".to_owned()
    } else {
        tail
    }
}
