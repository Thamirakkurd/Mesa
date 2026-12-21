//! Native Android GGUF loading and the model library. Downloaded weights
//! stay in the existing model directory across app upgrades.

use std::path::PathBuf;

use mesa_core::{new_id, now_ms, ProviderConfig};
use mesa_proto::{
    ClientBody, DaemonBody, LocalLlmStatus, ProviderInfo, LOCAL_GGUF_PROVIDER_ID,
    LOCAL_LLM_BASE_URL,
};
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::local_llm::{
    self, models as llm_models, server as llm_server, EnsureRequest, LocalLlmEnsure,
    LocalLlmService, LocalLlmSettings,
};

const DISPLAY_NAME: &str = "Local GGUF (llama.cpp)";

fn download_label(progress: u8) -> String {
    match progress {
        0 => "Downloading model…".to_owned(),
        100 => "Verifying model…".to_owned(),
        _ => format!("Downloading model… {progress}%"),
    }
}

impl Session {
    /// Dispatch local-LLM control bodies; other commands are ignored.
    pub(super) async fn on_local_llm_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::LocalLlmInstall => self.emit_local_llm_status(100, "").await,
            ClientBody::SetLocalCpuOnly { enabled } => {
                self.local_llm_settings.cpu_only = enabled;
                self.persist_local_llm_settings();
                self.emit_local_llm_status(100, "").await;
            }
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
                draft_model,
            } => {
                self.local_llm_settings.ctx = ctx;
                self.local_llm_settings.threads = threads;
                self.local_llm_settings.threads_batch = threads_batch;
                self.local_llm_settings.flash_attn = flash_attn;
                self.local_llm_settings.cache_reuse = cache_reuse;
                self.local_llm_settings.idle_minutes = idle_minutes;
                self.local_llm_settings.tool_calling = tool_calling;
                self.local_llm_settings.draft_model = draft_model;
                self.persist_local_llm_settings();
                self.emit_local_llm_status(100, "").await;
            }
            _ => {}
        }
    }

    /// Fresh status built from the guest scan + live service state.
    pub(super) fn local_llm_status(&self, progress: u8, message: &str) -> LocalLlmStatus {
        let launcher = self.shared.launcher();
        let mut status = local_llm::build_status(
            launcher.as_ref(),
            self.shared.data_dir(),
            &self.shared.local_llm(),
            &self.local_llm_settings,
            progress,
            message,
        );
        if status.downloading && message.is_empty() {
            status.progress = self.local_download_progress;
            status.message = download_label(status.progress);
        }
        status
    }

    /// Emit one status frame without a full snapshot (progress ticks).
    pub(super) async fn emit_local_llm_status(&self, progress: u8, message: &str) {
        let status = self.local_llm_status(progress, message);
        self.emit(DaemonBody::LocalLlmStatus(status)).await;
    }

    /// Synthesized provider entry: enabled (and keyed-ready) only while at
    /// least one model is installed; the catalog is the installed files.
    pub(super) fn local_provider_info(&self, status: &LocalLlmStatus) -> ProviderInfo {
        let catalog_models: Vec<_> = status
            .models
            .iter()
            .filter(|model| !mesa_proto::is_vision_projector(&model.name))
            .map(|model| model.name.clone())
            .collect();
        let ready = !catalog_models.is_empty();
        ProviderInfo {
            catalog_models,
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
        let mut status = self.local_llm_status(100, "");
        status
            .models
            .retain(|model| !mesa_proto::is_vision_projector(&model.name));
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

    /// Resolve the host file directly. No shell or Ubuntu process is required.
    pub(super) fn local_llm_ensure(&self, model_file: String) -> Option<LocalLlmEnsure> {
        if llm_models::sanitize_model_name(&model_file).as_deref() != Some(model_file.as_str()) {
            return None;
        }
        let launcher = self.shared.launcher();
        let folder = local_llm::host_models_dir(launcher.as_ref(), self.shared.data_dir());
        let draft_path = llm_models::sanitize_model_name(&self.local_llm_settings.draft_model)
            .filter(|draft| {
                !draft.is_empty()
                    && !mesa_proto::is_vision_projector(draft)
                    && *draft != model_file
            })
            .map(|draft| folder.join(draft))
            .filter(|path| path.is_file());
        Some(LocalLlmEnsure {
            service: self.shared.local_llm(),
            preempt: false,
            request: EnsureRequest {
                path: folder.join(&model_file),
                projector: None,
                draft_path,
                cache_dir: Some(self.shared.data_dir().join("cache").join("opencl-v1")),
                cpu_only: self.local_llm_settings.cpu_only,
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
        // Publish the completion message last. A blank snapshot used to
        // immediately erase download failures and stale settings from a
        // background task could undo a user's more recent tuning changes.
        self.send_app_snapshot().await;
        if !status.message.is_empty() {
            self.emit_local_llm_status(status.progress, &status.message)
                .await;
        }
    }

    /// Forward one download progress tick as a status frame.
    pub(super) async fn on_local_llm_progress(&mut self, done: u64, total: u64) {
        let percent = crate::ubuntu::percent(done, total);
        self.local_download_progress = percent;
        self.emit_local_llm_status(percent, &download_label(percent))
            .await;
    }

    /// Persist selections and warm the model outside the actor.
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
        let Some(mut ensure) = self.local_llm_ensure(model_file) else {
            self.emit_local_llm_status(0, "Select a valid GGUF file")
                .await;
            return;
        };
        if !self.local_llm_status(100, "").installed {
            self.emit_local_llm_status(0, "The native engine is missing from this build")
                .await;
            self.emit_notice(
                "local_llm",
                false,
                "The native engine is missing from this build",
            )
            .await;
            return;
        }
        for gen in self
            .gens
            .values()
            .filter(|gen| gen.provider_id == LOCAL_GGUF_PROVIDER_ID)
        {
            gen.token.cancel();
        }
        ensure.preempt = true;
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

    /// Stop the worker in the background and republish the status.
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
                if self.local_llm_settings.model.is_empty()
                    && !mesa_proto::is_vision_projector(&imported)
                {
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
        let Ok(download) = service.download.clone().try_lock_owned() else {
            self.emit_notice("local_llm", false, "A model is already downloading")
                .await;
            return;
        };
        self.local_download_progress = 0;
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
            drop(download);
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

    /// Delete one model file, stopping the worker first if it is loaded.
    async fn delete_local_model(&mut self, name: &str) {
        let Some(file_name) = llm_models::sanitize_model_name(name) else {
            self.emit_notice("local_llm", false, "Invalid model name")
                .await;
            return;
        };
        let mut settings_changed = false;
        if self.local_llm_settings.model == file_name {
            self.local_llm_settings.model.clear();
            settings_changed = true;
        }
        if self.local_llm_settings.draft_model == file_name {
            self.local_llm_settings.draft_model.clear();
            settings_changed = true;
        }
        if settings_changed {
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
