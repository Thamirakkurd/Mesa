//! Native Android GGUF loading and the model library. Downloaded weights
//! stay in the existing model directory across app upgrades.

use std::path::PathBuf;

use mesa_core::{new_id, now_ms, ProviderConfig};
use mesa_proto::{
    fastest, ClientBody, DaemonBody, LocalLlmStatus, LocalSpeed, LocalTuning, ProviderInfo,
    LOCAL_GGUF_PROVIDER_ID, LOCAL_LLM_BASE_URL,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::local_llm::{
    self, models as llm_models, Draft, EnsureRequest, LocalLlmEnsure, LocalLlmSettings,
};

const DISPLAY_NAME: &str = "Local GGUF (llama.cpp)";
/// How long an unused model stays loaded once the user has left Mesa.
const IDLE_MINUTES_AWAY: u64 = 2;

/// A model that is being loaded before anyone asked it something.
pub(super) struct Preparation {
    request: EnsureRequest,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

/// News from a running speed test.
pub(crate) enum SpeedTestEvent {
    /// What is being measured now.
    Next(String),
    Measured(LocalSpeed),
    Finished {
        model: String,
    },
}

fn download_label(progress: u8) -> String {
    match progress {
        0 => "Downloading model…".to_owned(),
        100 => "Verifying model…".to_owned(),
        _ => format!("Downloading model… {progress}%"),
    }
}

/// "NPU with booster", as shown to the user.
fn way_label(speed: &LocalSpeed) -> String {
    let booster = if speed.boosted { " with booster" } else { "" };
    format!("{}{booster}", speed.processor.label())
}

impl Session {
    /// Dispatch local-LLM control bodies; other commands are ignored.
    pub(super) async fn on_local_llm_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::LocalLlmInstall | ClientBody::LocalLlmRefresh => {
                self.emit_local_llm_status(100, "").await;
            }
            ClientBody::LocalLlmStart {
                model,
                ctx,
                threads,
            } => self.start_local_llm(model, ctx, threads).await,
            ClientBody::LocalLlmStop => self.stop_local_llm(),
            ClientBody::LocalLlmImport => self.request_gguf_import().await,
            ClientBody::LocalLlmDownload { url } => self.download_local_model(&url).await,
            ClientBody::LocalLlmDelete { name } => self.delete_local_model(&name).await,
            ClientBody::SetLocalTuning(tuning) => self.set_local_tuning(tuning).await,
            ClientBody::TestLocalSpeed { cancel } => self.test_local_speed(cancel).await,
            ClientBody::PrepareModel { model_id, maybe } => {
                self.prepare_local_model(&model_id, maybe);
            }
            _ => {}
        }
    }

    /// Load a model before the first message needs it. Someone who is waiting for an
    /// answer or a measurement goes first.
    fn prepare_local_model(&mut self, model_id: &str, maybe: bool) {
        if self.local_speed_test.is_some() || self.is_local_llm_busy() {
            return;
        }
        let Some(file) = self.resolve_local_model(model_id) else {
            return;
        };
        let Some(engine) = self.local_llm_ensure(file) else {
            return;
        };
        if maybe && !crate::resources::memory::fits_beside_other_apps(&engine.request.path) {
            return;
        }
        self.prepare_engine(engine);
    }

    /// Load the model of `engine` in the background, unless that is happening already.
    pub(super) fn prepare_engine(&mut self, engine: LocalLlmEnsure) {
        self.drop_other_preparation(&engine.request);
        let loading = |work: &Preparation| !work.task.is_finished();
        if self.local_prepare.as_ref().is_some_and(loading) {
            return;
        }
        let request = engine.request.clone();
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let tx = self.aux_tx.clone();
        let task = tokio::spawn(async move {
            if engine.prepare(&stop).await {
                let _ = tx.send(AuxEvent::LocalLlmUpdated {
                    progress: 100,
                    message: engine.service.load_note(),
                });
            }
        });
        self.local_prepare = Some(Preparation {
            request,
            cancel,
            task,
        });
    }

    /// Stop loading a model that is no longer the one the user wants.
    pub(super) fn drop_other_preparation(&mut self, wanted: &EnsureRequest) {
        if let Some(work) = self.local_prepare.take_if(|work| work.request != *wanted) {
            work.cancel.cancel();
        }
    }

    async fn set_local_tuning(&mut self, tuning: LocalTuning) {
        self.local_llm_settings.tuning = tuning;
        self.persist_local_llm_settings();
        self.emit_local_llm_status(100, "").await;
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
        status.testing = self.local_speed_test.is_some();
        if status.testing && status.message.is_empty() {
            status.message.clone_from(&self.local_speed_note);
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
            .filter(|model| mesa_proto::is_chat_model(&model.name))
            .map(|model| model.name.clone())
            .collect();
        let ready = !catalog_models.is_empty();
        ProviderInfo {
            catalog_models,
            model_names: Vec::new(),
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
        self.local_llm_settings = std::mem::take(&mut self.local_llm_settings).normalized();
        self.conv(ConvCmd::SetMeta {
            key: local_llm::SETTINGS_META_KEY.to_owned(),
            value: Some(self.local_llm_settings.encode()),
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
            Ok(Ok(Some(value))) => self.local_llm_settings = LocalLlmSettings::decode(&value),
            Ok(Ok(None)) => {}
            Ok(Err(err)) => log::error!("local LLM settings load failed: {err}"),
            Err(_) => log::error!("local LLM settings receiver was dropped"),
        }
    }

    /// Resolve the model file a local turn should load: the requested file
    /// when installed, else the persisted selection, else the first model.
    pub(super) fn resolve_local_model(&self, model_id: &str) -> Option<String> {
        let names: Vec<String> = self
            .local_llm_status(100, "")
            .models
            .into_iter()
            .map(|model| model.name)
            .filter(|name| mesa_proto::is_chat_model(name))
            .collect();
        let selected = &self.local_llm_settings.model;
        llm_models::sanitize_model_name(model_id)
            .filter(|name| names.contains(name))
            .or_else(|| names.contains(selected).then(|| selected.clone()))
            .or_else(|| names.first().cloned())
    }

    fn models_folder(&self) -> PathBuf {
        let launcher = self.shared.launcher();
        local_llm::host_models_dir(launcher.as_ref(), self.shared.data_dir())
    }

    /// Resolve the host file directly. No shell or Ubuntu process is required.
    pub(super) fn local_llm_ensure(&self, model_file: String) -> Option<LocalLlmEnsure> {
        if llm_models::sanitize_model_name(&model_file).as_deref() != Some(model_file.as_str()) {
            return None;
        }
        // Someone needs a model now. The speed test can be repeated later.
        if let Some(test) = &self.local_speed_test {
            test.cancel();
        }
        let folder = self.models_folder();
        let installed: Vec<String> = llm_models::scan_models(&folder)
            .into_iter()
            .map(|model| model.name)
            .collect();
        let settings = self.local_llm_settings.clone().normalized();
        let plan = settings.plan(&model_file, &installed);
        let tuning = settings.tuning;
        let service = self.shared.local_llm();
        let measured = |speed: &&LocalSpeed| speed.model == model_file && speed.works();
        for speed in settings.speeds.iter().filter(measured) {
            service.remember_check(&model_file, speed.processor, true);
        }
        Some(LocalLlmEnsure {
            service,
            preempt: false,
            request: EnsureRequest {
                path: folder.join(&model_file),
                projector: None,
                draft: plan.draft.map(|file| Draft {
                    booster: !mesa_proto::is_chat_model(&file),
                    path: folder.join(file),
                }),
                cache_dir: Some(self.shared.data_dir().join("cache").join("engine-v2")),
                model_file,
                ctx: tuning.ctx,
                threads: tuning.threads,
                threads_batch: tuning.threads_batch,
                flash_attn: tuning.flash_attn,
                cache_reuse: tuning.cache_reuse,
                processors: plan.processors,
            },
        })
    }

    /// Record local-provider use so the idle timer restarts.
    pub(super) fn touch_local_llm(&self) {
        self.shared.local_llm().touch();
    }

    /// Session-tick idle shutdown: stop an unused engine (never while a
    /// local generation is live) after the configured idle window.
    pub(super) async fn on_local_llm_tick(&mut self) {
        // Also idle-stop persistent `whisper-server` when voice is quiet.
        let whisper = self.shared.whisper_server();
        if whisper.is_running()
            && !self.assistant.is_running()
            && !self.voice.listening
            && local_llm::should_idle_stop(
                whisper.last_used_ms(),
                now_ms(),
                crate::voice_server::WHISPER_IDLE_MINUTES,
            )
        {
            tokio::spawn(async move { whisper.stop().await });
        }
        if self.open_cli.is_some() && crate::resources::memory::is_tight() {
            self.open_cli = None;
        }
        if self.local_llm_stopping {
            return;
        }
        let service = self.shared.local_llm();
        if !service.is_running() {
            return;
        }
        if self.is_local_llm_busy() {
            service.touch();
            return;
        }
        let chosen = u64::from(self.local_llm_settings.tuning.idle_minutes);
        // Behind other apps, a model that nobody uses only takes their memory.
        let away = !self.shared.host_status().ui_foreground;
        let idle_minutes = if away {
            chosen.min(IDLE_MINUTES_AWAY)
        } else {
            chosen
        };
        let last_used = service.last_used_ms();
        let needed = self.needs_the_models_memory(last_used);
        if !needed && !local_llm::should_idle_stop(last_used, now_ms(), idle_minutes) {
            return;
        }
        let message = match needed {
            true => "Stopped, because the phone is running out of memory",
            false => "Stopped after idle timeout",
        };
        self.local_llm_stopping = true;
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            service.stop().await;
            let _ = tx.send(AuxEvent::LocalLlmUpdated {
                progress: 100,
                message: message.to_owned(),
            });
        });
    }

    pub(super) fn is_local_llm_busy(&self) -> bool {
        self.assistant.is_running()
            || self
                .gens
                .values()
                .any(|gen| gen.provider_id == LOCAL_GGUF_PROVIDER_ID)
    }

    /// Apply a finished background local-LLM task: frame + snapshot so the
    /// picker gating (enabled only with models) is always current.
    pub(super) async fn on_local_llm_updated(&mut self, progress: u8, message: String) {
        self.local_llm_stopping = false;
        self.send_app_snapshot().await;
        // Publish the message last: the snapshot carries none and would erase it.
        if !message.is_empty() {
            self.emit_local_llm_status(progress, &message).await;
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
        self.local_llm_settings.model.clone_from(&model_file);
        self.local_llm_settings.tuning.ctx = ctx;
        self.local_llm_settings.tuning.threads = threads;
        self.persist_local_llm_settings();
        let Some(mut ensure) = self.local_llm_ensure(model_file) else {
            self.emit_local_llm_status(0, "Select a valid GGUF file")
                .await;
            return;
        };
        if !self.engine_is_installed().await {
            return;
        }
        self.cancel_local_turns();
        ensure.preempt = true;
        self.emit_local_llm_status(0, "Starting local model…").await;
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let message = match ensure.ensure().await {
                Ok(()) => String::new(),
                Err(err) => format!("Local model failed to start: {err}"),
            };
            let _ = tx.send(AuxEvent::LocalLlmUpdated {
                progress: 100,
                message,
            });
        });
    }

    async fn engine_is_installed(&self) -> bool {
        let installed = self.local_llm_status(100, "").installed;
        if !installed {
            let problem = "The native engine is missing from this build";
            self.emit_local_llm_status(0, problem).await;
            self.emit_notice("local_llm", false, problem).await;
        }
        installed
    }

    fn cancel_local_turns(&self) {
        for gen in self.gens.values() {
            if gen.provider_id == LOCAL_GGUF_PROVIDER_ID {
                gen.token.cancel();
            }
        }
    }

    /// Stop the worker in the background and republish the status.
    pub(super) fn stop_local_llm(&mut self) {
        if let Some(test) = &self.local_speed_test {
            test.cancel();
        }
        let service = self.shared.local_llm();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            service.stop().await;
            let _ = tx.send(AuxEvent::LocalLlmUpdated {
                progress: 100,
                message: String::new(),
            });
        });
    }

    /// Measure the selected model on every processor, and use the fastest from then on.
    async fn test_local_speed(&mut self, cancel: bool) {
        if let Some(test) = &self.local_speed_test {
            if cancel {
                test.cancel();
            }
            return;
        }
        if cancel {
            return;
        }
        if self.is_local_llm_busy() {
            let problem = "Stop the assistant and local chats first";
            self.emit_notice("local_llm", false, problem).await;
            return;
        }
        let Some(model) = self.resolve_local_model(&self.local_llm_status(100, "").model) else {
            self.emit_notice("local_llm", false, "Import or download a .gguf model first")
                .await;
            return;
        };
        if !self.engine_is_installed().await {
            return;
        }
        let Some(ensure) = self.local_llm_ensure(model.clone()) else {
            return;
        };
        let mut request = ensure.request;
        // Measure the booster even when it is switched off or lost an earlier test.
        let folder = self.models_folder();
        let installed: Vec<String> = llm_models::scan_models(&folder)
            .into_iter()
            .map(|model| model.name)
            .collect();
        if let Some(booster) = local_llm::booster_for(&model, &installed) {
            request.draft = Some(Draft {
                path: folder.join(booster),
                booster: true,
            });
        }
        let stop = CancellationToken::new();
        self.local_speed_test = Some(stop.clone());
        self.local_speed_note = "Preparing the speed test…".to_owned();
        self.emit_local_llm_status(100, "").await;
        let (service, tx) = (ensure.service, self.aux_tx.clone());
        tokio::spawn(async move {
            local_llm::measure(
                &service,
                &request,
                &stop,
                |step, steps, processor, boosted| {
                    let booster = if boosted { " with booster" } else { "" };
                    let _ = tx.send(AuxEvent::LocalSpeedTest(SpeedTestEvent::Next(format!(
                        "Measuring {}{booster} ({step} of {steps})…",
                        processor.label()
                    ))));
                },
                |speed| {
                    let _ = tx.send(AuxEvent::LocalSpeedTest(SpeedTestEvent::Measured(speed)));
                },
            )
            .await;
            let _ = tx.send(AuxEvent::LocalSpeedTest(SpeedTestEvent::Finished { model }));
        });
    }

    pub(super) async fn on_local_speed_test(&mut self, event: SpeedTestEvent) {
        match event {
            SpeedTestEvent::Next(note) => {
                self.local_speed_note = note;
                self.emit_local_llm_status(100, "").await;
            }
            SpeedTestEvent::Measured(speed) => {
                self.local_llm_settings.remember(speed);
                self.persist_local_llm_settings();
                self.emit_local_llm_status(100, "").await;
            }
            SpeedTestEvent::Finished { model } => {
                let stopped = self
                    .local_speed_test
                    .take()
                    .is_some_and(|test| test.is_cancelled());
                self.local_speed_note.clear();
                let message = match fastest(&self.local_llm_settings.speeds, &model) {
                    _ if stopped => "Speed test stopped".to_owned(),
                    Some(best) => format!("Fastest on this phone: {}", way_label(best)),
                    None => "This model did not run correctly in any way".to_owned(),
                };
                self.emit_local_llm_status(100, &message).await;
            }
        }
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
                if self.local_llm_settings.model.is_empty() && mesa_proto::is_chat_model(&imported)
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
        let dir = self.models_folder();
        let url = url.trim().to_owned();
        let tx = self.aux_tx.clone();
        let service = self.shared.local_llm();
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
            let result = llm_models::download_model(&client, &url, &dir, |done, total| {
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
            let _ = tx.send(AuxEvent::LocalLlmUpdated { progress, message });
        });
    }

    /// Delete one model file, stopping the worker first if it is loaded.
    async fn delete_local_model(&mut self, name: &str) {
        let Some(file_name) = llm_models::sanitize_model_name(name) else {
            self.emit_notice("local_llm", false, "Invalid model name")
                .await;
            return;
        };
        let settings = &mut self.local_llm_settings;
        if settings.model == file_name {
            settings.model.clear();
        }
        if settings.tuning.draft_model == file_name {
            settings.tuning.draft_model.clear();
        }
        settings.speeds.retain(|speed| speed.model != file_name);
        self.persist_local_llm_settings();
        let path = self.models_folder().join(&file_name);
        let service = self.shared.local_llm();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            // A booster is in use as long as its model is.
            let in_use = service.running_model();
            if in_use == file_name || mesa_proto::boosts(&file_name, &in_use) {
                service.stop().await;
            }
            let message = match tokio::fs::remove_file(&path).await {
                Ok(()) => format!("Deleted {file_name}"),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    format!("{file_name} was already gone")
                }
                Err(err) => format!("Delete failed: {err}"),
            };
            let _ = tx.send(AuxEvent::LocalLlmUpdated {
                progress: 100,
                message,
            });
        });
    }
}
