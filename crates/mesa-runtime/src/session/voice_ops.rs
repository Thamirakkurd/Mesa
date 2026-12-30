//! Voice-to-prompt commands: Android `SpeechRecognizer` relay and the
//! optional local Whisper (`whisper-cli` in vroot) recording path.
//!
//! The Kotlin shim is strings-only: partial/final/error callbacks cross JNI
//! as (`kind`, `text`) and are relayed verbatim (bounded) as
//! [`DaemonBody::VoiceTranscript`]. The UI applies a final transcript to
//! the composer draft with [`mesa_proto::append_transcript`], which never
//! clears existing text. Whisper mode records a 16 kHz WAV on the host
//! (`record_audio` host request), stages it at guest `/tmp/mesa-voice.wav`
//! and transcribes it in vroot; the default engine is always the instant
//! `SpeechRecognizer` shim.

use std::path::{Path, PathBuf};
use std::time::Duration;

use mesa_core::now_ms;
use mesa_proto::{
    normalize_voice_engine, ClientBody, DaemonBody, VOICE_ENGINE_PHONE, VOICE_ENGINE_TINYASR,
    VOICE_ENGINE_WHISPER,
};
use tokio::sync::oneshot;

use super::dictation::{Purpose, LAST_WORDS};
use super::tools_ops::{guest_output, guest_output_full};
use super::{AuxEvent, Session};
use crate::assistant::packs;
use crate::conv_writer::ConvCmd;
use crate::devtools;
use crate::resources::storage::{check_room, labelled_mb};
use crate::shell::ShellLauncher;

/// Characters kept per relayed transcript fragment.
const MAX_TRANSCRIPT_CHARS: usize = 4096;

/// Where the choice is stored. The older one was for the chat only.
const VOICE_ENGINE_KEY: &str = "voice_engine_for_all";
const CHAT_VOICE_ENGINE_KEY: &str = "voice_engine";

const DETECT_TIMEOUT: Duration = Duration::from_secs(20);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(180);

/// Map one shim `kind` (`partial` | `final` | `error`) to the wire triple
/// `(partial, text, error)`; unknown kinds are ignored (`None`).
fn voice_event(kind: &str, text: &str) -> Option<(bool, String, String)> {
    let bounded: String = text.chars().take(MAX_TRANSCRIPT_CHARS).collect();
    match kind {
        "partial" => Some((true, bounded, String::new())),
        "final" => Some((false, bounded, String::new())),
        "error" => {
            let error = if bounded.trim().is_empty() {
                "Voice recognition failed".to_owned()
            } else {
                bounded
            };
            Some((false, String::new(), error))
        }
        _ => None,
    }
}

impl Session {
    /// Dispatch voice control bodies; other commands are ignored.
    pub(super) async fn on_voice_command(&mut self, body: ClientBody) {
        match body {
            ClientBody::StartVoice { lang } => self.start_voice(lang).await,
            ClientBody::StopVoice => self.stop_voice().await,
            ClientBody::SetVoiceEngine { engine } => self.set_voice_engine(engine).await,
            ClientBody::InstallWhisper => self.install_whisper("base".to_owned()).await,
            ClientBody::SetWhisperModel { model } => self.set_whisper_model(model).await,
            ClientBody::InstallWhisperModel { model } => self.install_whisper(model).await,
            ClientBody::InstallWhisperCustomUrl { url } => self.install_whisper_custom(url).await,
            ClientBody::DeleteWhisperModel { model } => self.delete_whisper_model(model).await,
            ClientBody::SetTinyAsrModel { model } => self.set_tinyasr_model(model).await,
            ClientBody::SetTinyAsrLang { lang } => self.set_tinyasr_lang(lang).await,
            ClientBody::InstallTinyAsrModel { model } => self.install_tinyasr_model(model).await,
            ClientBody::InstallTinyAsrCustomUrl { url } => self.install_tinyasr_custom(url).await,
            ClientBody::DeleteTinyAsrModel { model } => self.delete_tinyasr_model(model).await,
            ClientBody::ImportTinyAsrModel => self.request_tinyasr_import().await,
            ClientBody::SetTtsEngine { engine } => self.set_tts_engine(engine).await,
            ClientBody::SetTtsVoice { voice } => self.set_tts_voice(voice).await,
            ClientBody::InstallTtsVoice { voice } => self.install_tts_voice(voice).await,
            ClientBody::InstallTtsCustomUrl { url } => self.install_tts_custom(url).await,
            ClientBody::DeleteTtsVoice { voice } => self.delete_tts_voice(voice).await,
            ClientBody::PreviewTtsVoice { voice } => self.preview_tts_voice(voice).await,
            _ => {}
        }
    }

    /// Load the persisted voice engine once on cold start (default speech).
    pub(super) async fn load_voice_engine(&mut self) {
        let on_phone = packs::installed(self.shared.data_dir(), false);
        let choice = match self.stored(VOICE_ENGINE_KEY).await {
            Some(choice) => Some(choice),
            // Nobody has chosen since the assistant and the chat share one setting. Whoever
            // has the model for the assistant gets it for the chat, too.
            None if on_phone => Some(VOICE_ENGINE_PHONE.to_owned()),
            None => self.stored(CHAT_VOICE_ENGINE_KEY).await,
        };
        if let Some(choice) = choice {
            self.voice.engine = normalize_voice_engine(&choice);
        }
        if let Some(value) = self.stored("voice_whisper_model").await {
            let trimmed = value.trim();
            if devtools::WHISPER_MODELS
                .iter()
                .any(|spec| spec.id.eq_ignore_ascii_case(trimmed))
            {
                self.voice.whisper_model = devtools::whisper_model_spec(trimmed).id.to_owned();
            } else if let Some(file) = devtools::sanitize_whisper_filename(trimmed) {
                self.voice.whisper_model = file;
            }
        }
        if let Some(value) = self.stored("voice_tinyasr_model").await {
            if let Some(file) = crate::tinyasr::sanitize_model_filename(&value) {
                self.voice.tinyasr_model = file;
            }
        }
        if let Some(value) = self.stored("voice_tinyasr_lang").await {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                self.voice.tinyasr_lang = trimmed.to_owned();
            }
        }
        if let Some(value) = self.stored("tts_engine").await {
            self.voice.tts_engine = crate::tts::normalize_tts_engine(&value);
        }
        if let Some(value) = self.stored("tts_voice").await {
            if let Some(clean) = crate::tts::sanitize_voice_id(&value) {
                self.voice.tts_voice = clean;
            }
        }
    }

    pub(super) async fn stored(&self, key: &str) -> Option<String> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: key.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(value)) => value,
            Ok(Err(err)) => {
                log::error!("{key} load failed: {err}");
                None
            }
            Err(_) => None,
        }
    }

    /// Persist and republish the selected local Whisper model id or custom `.bin`.
    async fn set_whisper_model(&mut self, model: String) {
        let resolved = if devtools::WHISPER_MODELS
            .iter()
            .any(|spec| spec.id.eq_ignore_ascii_case(model.trim()))
        {
            devtools::whisper_model_spec(&model).id.to_owned()
        } else if let Some(file) = devtools::sanitize_whisper_filename(&model) {
            file
        } else {
            devtools::whisper_model_spec(&model).id.to_owned()
        };
        self.voice.whisper_model = resolved;
        self.conv(ConvCmd::SetMeta {
            key: "voice_whisper_model".to_owned(),
            value: Some(self.voice.whisper_model.clone()),
        });
        let value_json = serde_json::to_string(&self.voice.whisper_model).unwrap_or_default();
        self.emit_setting_patch("voice_whisper_model", value_json)
            .await;
        self.refresh_whisper_detection();
    }

    /// Normalize, persist and republish the voice engine selection. Picking
    /// Whisper re-runs guest detection so the snapshot flag is fresh.
    pub(super) async fn set_voice_engine(&mut self, engine: String) {
        self.voice.engine = normalize_voice_engine(&engine);
        self.conv(ConvCmd::SetMeta {
            key: VOICE_ENGINE_KEY.to_owned(),
            value: Some(self.voice.engine.clone()),
        });
        let value_json = serde_json::to_string(&self.voice.engine).unwrap_or_default();
        self.emit_setting_patch("voice_engine", value_json).await;
        if self.voice.engine == VOICE_ENGINE_WHISPER {
            self.refresh_whisper_detection();
        } else if self.voice.engine == VOICE_ENGINE_TINYASR {
            self.refresh_tinyasr_detection();
        }
    }

    /// Replay all TinyASR settings to the UI via targeted setting patches.
    pub(super) async fn emit_tinyasr_settings(&self) {
        self.emit_setting_patch(
            "voice_tinyasr_available",
            self.voice.tinyasr_available.to_string(),
        )
        .await;
        self.emit_setting_patch(
            "voice_tinyasr_installing",
            self.voice.tinyasr_installing.to_string(),
        )
        .await;
        let note_json = serde_json::to_string(&self.voice.tinyasr_note).unwrap_or_default();
        self.emit_setting_patch("voice_tinyasr_note", note_json)
            .await;
        let model_json = serde_json::to_string(&self.voice.tinyasr_model).unwrap_or_default();
        self.emit_setting_patch("voice_tinyasr_model", model_json)
            .await;
        let lang_json = serde_json::to_string(&self.voice.tinyasr_lang).unwrap_or_default();
        self.emit_setting_patch("voice_tinyasr_lang", lang_json)
            .await;
        let installed_json =
            serde_json::to_string(&self.voice.tinyasr_installed_models).unwrap_or_default();
        self.emit_setting_patch("voice_tinyasr_installed_models", installed_json)
            .await;
    }

    /// Scan installed TinyASR `.tzf` models off the actor thread.
    pub(super) fn refresh_tinyasr_detection(&self) {
        let data_dir = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let (available, installed_models) =
                tokio::task::spawn_blocking(move || crate::tinyasr::scan_installed(&data_dir))
                    .await
                    .unwrap_or((false, Vec::new()));
            let _ = tx.send(AuxEvent::VoiceTinyAsrProbed {
                available,
                installed_models,
            });
        });
    }

    /// Apply a TinyASR disk scan result and republish settings.
    pub(super) async fn on_tinyasr_probed(
        &mut self,
        available: bool,
        installed_models: Vec<(String, Vec<String>)>,
    ) {
        self.voice.tinyasr_available = available;
        self.voice.tinyasr_installed_models = installed_models;
        if !self.voice.tinyasr_installed_models.is_empty()
            && !self
                .voice
                .tinyasr_installed_models
                .iter()
                .any(|(name, _)| name == &self.voice.tinyasr_model)
        {
            self.voice.tinyasr_model = self.voice.tinyasr_installed_models[0].0.clone();
            self.conv(ConvCmd::SetMeta {
                key: "voice_tinyasr_model".to_owned(),
                value: Some(self.voice.tinyasr_model.clone()),
            });
        }
        self.reconcile_tinyasr_lang();
        self.emit_tinyasr_settings().await;
    }

    /// Ensure `tinyasr_lang` is valid for the currently selected model pack.
    fn reconcile_tinyasr_lang(&mut self) {
        let Some((_, langs)) = self
            .voice
            .tinyasr_installed_models
            .iter()
            .find(|(name, _)| name == &self.voice.tinyasr_model)
        else {
            return;
        };
        if langs.is_empty() {
            return;
        }
        let current = self.voice.tinyasr_lang.trim();
        let valid = (current.eq_ignore_ascii_case("auto") && langs.len() > 1)
            || langs.iter().any(|c| c.eq_ignore_ascii_case(current));
        if !valid {
            self.voice.tinyasr_lang = if langs.len() > 1 {
                "auto".to_owned()
            } else {
                langs[0].clone()
            };
            self.conv(ConvCmd::SetMeta {
                key: "voice_tinyasr_lang".to_owned(),
                value: Some(self.voice.tinyasr_lang.clone()),
            });
        }
    }

    /// Select an installed TinyASR `.tzf` model file.
    async fn set_tinyasr_model(&mut self, model: String) {
        let Some(clean) = crate::tinyasr::sanitize_model_filename(&model) else {
            return;
        };
        self.voice.tinyasr_model = clean;
        self.conv(ConvCmd::SetMeta {
            key: "voice_tinyasr_model".to_owned(),
            value: Some(self.voice.tinyasr_model.clone()),
        });
        self.reconcile_tinyasr_lang();
        self.emit_tinyasr_settings().await;
    }

    /// Select the active language/script code (or `"auto"`) for TinyASR.
    async fn set_tinyasr_lang(&mut self, lang: String) {
        let trimmed = lang.trim();
        if trimmed.is_empty() {
            return;
        }
        self.voice.tinyasr_lang = trimmed.to_owned();
        self.conv(ConvCmd::SetMeta {
            key: "voice_tinyasr_lang".to_owned(),
            value: Some(self.voice.tinyasr_lang.clone()),
        });
        self.emit_tinyasr_settings().await;
    }

    /// Download and install a curated TinyASR preset pack.
    async fn install_tinyasr_model(&mut self, model: String) {
        if self.voice.tinyasr_installing {
            return;
        }
        let Some(preset) = crate::tinyasr::preset_by_id(&model) else {
            self.emit_notice("voice", false, format!("Unknown TinyASR pack: {model}"))
                .await;
            return;
        };
        self.voice.tinyasr_installing = true;
        self.voice.tinyasr_note = format!("Downloading {} ({})…", preset.label, preset.size_label);
        self.emit_tinyasr_settings().await;
        self.emit_notice(
            "voice",
            true,
            format!("Downloading TinyASR {}…", preset.label),
        )
        .await;
        let data_dir = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        let progress_tx = tx.clone();
        let id = preset.id.to_owned();
        tokio::spawn(async move {
            let result = crate::tinyasr::install_preset(data_dir, &id, move |note| {
                let _ = progress_tx.send(AuxEvent::VoiceTinyAsrProgress(note));
            })
            .await;
            let _ = tx.send(AuxEvent::VoiceTinyAsrInstalled(result));
        });
    }

    /// Download and install a custom TinyASR `.tzf.gz` or `.tzf` model URL.
    async fn install_tinyasr_custom(&mut self, url: String) {
        if self.voice.tinyasr_installing {
            return;
        }
        let filename = match crate::tinyasr::parse_custom_url(&url) {
            Ok((name, _)) => name,
            Err(err) => {
                self.emit_notice("voice", false, err).await;
                return;
            }
        };
        self.voice.tinyasr_installing = true;
        self.voice.tinyasr_note = format!("Downloading {filename}…");
        self.emit_tinyasr_settings().await;
        self.emit_notice("voice", true, format!("Downloading TinyASR {filename}…"))
            .await;
        let data_dir = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        let progress_tx = tx.clone();
        tokio::spawn(async move {
            let result = crate::tinyasr::install_custom_url(data_dir, &url, move |note| {
                let _ = progress_tx.send(AuxEvent::VoiceTinyAsrProgress(note));
            })
            .await;
            let _ = tx.send(AuxEvent::VoiceTinyAsrInstalled(result));
        });
    }

    /// Open the Android file picker to import a local `.tzf` or `.tzf.gz` TinyASR model.
    async fn request_tinyasr_import(&mut self) {
        if self.voice.tinyasr_installing {
            return;
        }
        let id = format!("tinyasr-{}", mesa_core::new_id("pick"));
        self.pending_pick = Some((id.clone(), "tinyasr".to_owned()));
        let _ = self.shared.transport.host_request("pick_file", &id);
        self.emit_notice("voice", true, "Waiting for the .tzf / .tzf.gz picker")
            .await;
    }

    /// Install a locally picked `.tzf` or `.tzf.gz` TinyASR model file.
    pub(super) async fn on_tinyasr_file_picked(&mut self, path: &str, name: &str) {
        let source = PathBuf::from(path);
        if self.voice.tinyasr_installing {
            let _ = tokio::fs::remove_file(&source).await;
            return;
        }
        let picked = name.to_owned();
        let label = if picked.trim().is_empty() {
            "TinyASR model".to_owned()
        } else {
            picked.clone()
        };
        self.voice.tinyasr_installing = true;
        self.voice.tinyasr_note = format!("Importing {label}…");
        self.emit_tinyasr_settings().await;
        self.emit_notice("voice", true, format!("Importing TinyASR {label}…"))
            .await;
        let data_dir = self.shared.data_dir().to_path_buf();
        let tx = self.aux_tx.clone();
        let progress_tx = tx.clone();
        tokio::spawn(async move {
            let result =
                crate::tinyasr::install_local_file(data_dir, source, picked, move |note| {
                    let _ = progress_tx.send(AuxEvent::VoiceTinyAsrProgress(note));
                })
                .await;
            let _ = tx.send(AuxEvent::VoiceTinyAsrInstalled(result));
        });
    }

    pub(super) async fn on_tinyasr_progress(&mut self, note: String) {
        if !self.voice.tinyasr_installing {
            return;
        }
        self.voice.tinyasr_note = note;
        let note_json = serde_json::to_string(&self.voice.tinyasr_note).unwrap_or_default();
        self.emit_setting_patch("voice_tinyasr_note", note_json)
            .await;
    }

    pub(super) async fn on_tinyasr_installed(
        &mut self,
        result: Result<(String, Vec<String>), String>,
    ) {
        self.voice.tinyasr_installing = false;
        self.voice.tinyasr_note.clear();
        match result {
            Ok((filename, langs)) => {
                self.voice.tinyasr_available = true;
                self.voice.tinyasr_model = filename.clone();
                if let Some(entry) = self
                    .voice
                    .tinyasr_installed_models
                    .iter_mut()
                    .find(|(name, _)| name == &filename)
                {
                    entry.1 = langs.clone();
                } else {
                    self.voice
                        .tinyasr_installed_models
                        .push((filename.clone(), langs.clone()));
                    self.voice
                        .tinyasr_installed_models
                        .sort_by(|a, b| a.0.cmp(&b.0));
                }
                self.voice.tinyasr_lang = if langs.len() > 1 {
                    "auto".to_owned()
                } else {
                    langs.first().cloned().unwrap_or_else(|| "auto".to_owned())
                };
                self.conv(ConvCmd::SetMeta {
                    key: "voice_tinyasr_model".to_owned(),
                    value: Some(self.voice.tinyasr_model.clone()),
                });
                self.conv(ConvCmd::SetMeta {
                    key: "voice_tinyasr_lang".to_owned(),
                    value: Some(self.voice.tinyasr_lang.clone()),
                });
                if self.voice.engine != VOICE_ENGINE_TINYASR {
                    self.set_voice_engine(VOICE_ENGINE_TINYASR.to_owned()).await;
                }
                self.emit_tinyasr_settings().await;
                let lang_summary = if langs.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", langs.join(", "))
                };
                self.emit_notice(
                    "voice",
                    true,
                    format!("TinyASR {filename}{lang_summary} ready"),
                )
                .await;
                self.refresh_tinyasr_detection();
            }
            Err(err) => {
                self.emit_tinyasr_settings().await;
                self.emit_notice("voice", false, format!("TinyASR install failed: {err}"))
                    .await;
            }
        }
    }

    /// Delete one installed TinyASR `.tzf` model file.
    async fn delete_tinyasr_model(&mut self, model: String) {
        if self.voice.tinyasr_installing {
            return;
        }
        let data_dir = self.shared.data_dir().to_path_buf();
        let tinyasr = self.shared.tinyasr();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                tinyasr.evict_model(&data_dir, &model);
                crate::tinyasr::delete_model(&data_dir, &model)
            })
            .await
            .unwrap_or_else(|e| Err(format!("Delete failed: {e}")));
            let _ = tx.send(AuxEvent::VoiceTinyAsrDeleted(result));
        });
    }

    pub(super) async fn on_tinyasr_deleted(&mut self, result: Result<String, String>) {
        match result {
            Ok(filename) => {
                self.voice
                    .tinyasr_installed_models
                    .retain(|(name, _)| name != &filename);
                if self.voice.tinyasr_model == filename {
                    self.voice.tinyasr_model = self
                        .voice
                        .tinyasr_installed_models
                        .first()
                        .map(|(name, _)| name.clone())
                        .unwrap_or_default();
                    self.conv(ConvCmd::SetMeta {
                        key: "voice_tinyasr_model".to_owned(),
                        value: Some(self.voice.tinyasr_model.clone()),
                    });
                }
                self.voice.tinyasr_available = !self.voice.tinyasr_installed_models.is_empty();
                self.reconcile_tinyasr_lang();
                self.emit_tinyasr_settings().await;
                self.emit_notice("voice", true, format!("Removed TinyASR model {filename}"))
                    .await;
                self.refresh_tinyasr_detection();
            }
            Err(err) => {
                self.emit_notice("voice", false, err).await;
            }
        }
    }

    /// Probe `command -v whisper-cli` in the guest off the actor thread.
    pub(super) fn refresh_whisper_detection(&self) {
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let raw = guest_output(
                &launcher,
                &devtools::whisper_detect_models_script(),
                DETECT_TIMEOUT,
                None,
            )
            .await;
            let (available, installed_models) = raw
                .map(|bytes| {
                    devtools::parse_whisper_models_detection(&String::from_utf8_lossy(&bytes))
                })
                .unwrap_or((false, Vec::new()));
            let _ = tx.send(AuxEvent::VoiceWhisperProbed {
                available,
                installed_models,
            });
        });
    }

    /// Apply a detection result and republish the snapshot flag.
    pub(super) async fn on_whisper_probed(
        &mut self,
        available: bool,
        installed_models: Vec<String>,
    ) {
        self.voice.whisper_available = available;
        self.voice.whisper_installed_models = installed_models;
        self.emit_setting_patch("voice_whisper_available", available.to_string())
            .await;
        let installed_json =
            serde_json::to_string(&self.voice.whisper_installed_models).unwrap_or_default();
        self.emit_setting_patch("voice_whisper_installed_models", installed_json)
            .await;
    }

    /// Build `whisper-cli` (if missing) and download the chosen Whisper model
    /// in the guest behind the serialized guest job mutex.
    async fn install_whisper(&mut self, model: String) {
        if self.voice.whisper_installing {
            return;
        }
        let spec = devtools::whisper_model_spec(&model);
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("voice", false, "Ubuntu guest is not ready")
                .await;
            return;
        };
        if !self
            .has_storage(200 + labelled_mb(spec.size_label), "voice")
            .await
        {
            return;
        }
        self.voice.whisper_installing = true;
        self.voice.whisper_model = spec.id.to_owned();
        self.emit_setting_patch("voice_whisper_installing", "true".to_owned())
            .await;
        let model_json = serde_json::to_string(&self.voice.whisper_model).unwrap_or_default();
        self.emit_setting_patch("voice_whisper_model", model_json)
            .await;
        self.emit_notice(
            "voice",
            true,
            format!(
                "Installing whisper-cli and {} ({})…",
                spec.label, spec.size_label
            ),
        )
        .await;
        let jobs = self.shared.guest_jobs();
        let tx = self.aux_tx.clone();
        let model_id = spec.id.to_owned();
        let script = devtools::whisper_install_model_script(&model_id);
        tokio::spawn(async move {
            let _guard = jobs.lock_for_install().await;
            let result = match guest_output_full(&launcher, &script, INSTALL_TIMEOUT, None).await {
                Some((stdout, stderr)) => {
                    if String::from_utf8_lossy(&stdout).contains(devtools::WHISPER_INSTALL_SENTINEL)
                    {
                        Ok(model_id)
                    } else {
                        Err(whisper_install_tail(&stdout, &stderr))
                    }
                }
                None => Err("Install timed out or failed to launch".to_owned()),
            };
            let _ = tx.send(AuxEvent::VoiceWhisperInstalled(result));
        });
    }

    /// Download a custom GGML `.bin` Whisper model from an HTTPS URL.
    async fn install_whisper_custom(&mut self, url: String) {
        if self.voice.whisper_installing {
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("voice", false, "Ubuntu guest is not ready")
                .await;
            return;
        };
        let (file, script) = match devtools::whisper_install_custom_url_script(&url) {
            Ok(pair) => pair,
            Err(err) => {
                self.emit_notice("voice", false, err).await;
                return;
            }
        };
        self.voice.whisper_installing = true;
        self.emit_setting_patch("voice_whisper_installing", "true".to_owned())
            .await;
        self.emit_notice("voice", true, format!("Downloading {file}…"))
            .await;
        let jobs = self.shared.guest_jobs();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let _guard = jobs.lock_for_install().await;
            let result = match guest_output_full(&launcher, &script, INSTALL_TIMEOUT, None).await {
                Some((stdout, stderr)) => {
                    if String::from_utf8_lossy(&stdout).contains(devtools::WHISPER_INSTALL_SENTINEL)
                    {
                        Ok(file)
                    } else {
                        Err(whisper_install_tail(&stdout, &stderr))
                    }
                }
                None => Err("Download timed out or failed to launch".to_owned()),
            };
            let _ = tx.send(AuxEvent::VoiceWhisperInstalled(result));
        });
    }

    /// Delete one installed local Whisper model file inside the guest.
    async fn delete_whisper_model(&mut self, model: String) {
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("voice", false, "Ubuntu guest is not ready")
                .await;
            return;
        };
        let script = match devtools::whisper_delete_model_script(&model) {
            Ok(s) => s,
            Err(err) => {
                self.emit_notice("voice", false, err).await;
                return;
            }
        };
        let tx = self.aux_tx.clone();
        let whisper_srv = self.shared.whisper_server();
        tokio::spawn(async move {
            whisper_srv.stop().await;
            let ok = guest_output_full(&launcher, &script, DETECT_TIMEOUT, None)
                .await
                .is_some_and(|(stdout, _)| {
                    String::from_utf8_lossy(&stdout).contains("MESA_WHISPER_DELETED")
                });
            let result = if ok {
                Ok(model)
            } else {
                Err("Failed to delete model".to_owned())
            };
            let _ = tx.send(AuxEvent::VoiceWhisperDeleted(result));
        });
    }

    pub(super) async fn on_whisper_deleted(&mut self, result: Result<String, String>) {
        match result {
            Ok(model) => {
                self.voice
                    .whisper_installed_models
                    .retain(|item| item != &model);
                let json =
                    serde_json::to_string(&self.voice.whisper_installed_models).unwrap_or_default();
                self.emit_setting_patch("voice_whisper_installed_models", json)
                    .await;
                self.emit_notice("voice", true, format!("Removed Whisper model {model}"))
                    .await;
                self.refresh_whisper_detection();
            }
            Err(err) => {
                self.emit_notice("voice", false, err).await;
            }
        }
    }

    /// Select TTS engine (`"android"` or `"neural"`).
    async fn set_tts_engine(&mut self, engine: String) {
        self.voice.tts_engine = crate::tts::normalize_tts_engine(&engine);
        self.conv(ConvCmd::SetMeta {
            key: "tts_engine".to_owned(),
            value: Some(self.voice.tts_engine.clone()),
        });
        let json = serde_json::to_string(&self.voice.tts_engine).unwrap_or_default();
        self.emit_setting_patch("tts_engine", json).await;
        if self.voice.tts_engine == "neural" {
            self.refresh_tts_detection();
        }
    }

    /// Select active Neural TTS voice id.
    async fn set_tts_voice(&mut self, voice: String) {
        let Some(clean) = crate::tts::sanitize_voice_id(&voice) else {
            return;
        };
        self.voice.tts_voice = clean;
        self.conv(ConvCmd::SetMeta {
            key: "tts_voice".to_owned(),
            value: Some(self.voice.tts_voice.clone()),
        });
        let json = serde_json::to_string(&self.voice.tts_voice).unwrap_or_default();
        self.emit_setting_patch("tts_voice", json).await;
        if self.voice.tts_neural_available && self.voice.tts_engine != "neural" {
            self.voice.tts_engine = "neural".to_owned();
            self.conv(ConvCmd::SetMeta {
                key: "tts_engine".to_owned(),
                value: Some(self.voice.tts_engine.clone()),
            });
            let engine_json = serde_json::to_string(&self.voice.tts_engine).unwrap_or_default();
            self.emit_setting_patch("tts_engine", engine_json).await;
        }
    }

    /// Probe installed `sherpa-onnx` binary and voices off-actor.
    pub(super) fn refresh_tts_detection(&self) {
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let raw = guest_output(
                &launcher,
                &crate::tts::tts_detect_script(),
                DETECT_TIMEOUT,
                None,
            )
            .await;
            let (available, installed_voices) = raw
                .map(|bytes| crate::tts::parse_tts_detection(&String::from_utf8_lossy(&bytes)))
                .unwrap_or((false, Vec::new()));
            let _ = tx.send(AuxEvent::TtsProbed {
                available,
                installed_voices,
            });
        });
    }

    pub(super) async fn on_tts_probed(&mut self, available: bool, installed_voices: Vec<String>) {
        self.voice.tts_neural_available = available;
        self.voice.tts_installed_voices = installed_voices;
        self.emit_setting_patch("tts_neural_available", available.to_string())
            .await;
        let json = serde_json::to_string(&self.voice.tts_installed_voices).unwrap_or_default();
        self.emit_setting_patch("tts_installed_voices", json).await;
    }

    /// Install `sherpa-onnx` (if missing) and one curated voice archive.
    async fn install_tts_voice(&mut self, voice: String) {
        let spec = crate::tts::tts_voice_spec(&voice);
        self.spawn_tts_install(
            spec.id.to_owned(),
            crate::tts::tts_install_voice_script(spec.id),
        )
        .await;
    }

    /// Install `sherpa-onnx` (if missing) and a custom HTTPS voice archive URL.
    async fn install_tts_custom(&mut self, url: String) {
        match crate::tts::tts_install_custom_url_script(&url) {
            Ok((voice_id, script)) => self.spawn_tts_install(voice_id, script).await,
            Err(err) => self.emit_notice("voice", false, err).await,
        }
    }

    pub(super) async fn emit_tts_download(&self) {
        let state = (&self.voice.tts_download, &self.voice.tts_error);
        let json = serde_json::to_string(&state).unwrap_or_default();
        self.emit_setting_patch("tts_download", json).await;
    }

    async fn spawn_tts_install(&mut self, voice_id: String, script: String) {
        if self.voice.tts_neural_installing {
            return;
        }
        self.voice.tts_download.clone_from(&voice_id);
        self.voice.tts_error.clear();
        let Some(launcher) = self.shared.launcher() else {
            self.voice.tts_error =
                "Open Terminal and finish setting up Ubuntu, then retry.".to_owned();
            self.emit_tts_download().await;
            return;
        };
        // The archive and what comes out of it are there at the same time.
        let voice = crate::tts::TTS_VOICES
            .iter()
            .find(|spec| spec.id == voice_id);
        let megabytes = 3 * voice.map_or(100, |spec| labelled_mb(spec.size_label));
        if let Err(problem) = check_room(self.shared.data_dir(), megabytes * 1_000_000) {
            self.voice.tts_error = problem;
            self.emit_tts_download().await;
            return;
        }
        self.voice.tts_neural_installing = true;
        self.emit_tts_download().await;
        self.emit_setting_patch("tts_neural_installing", "true".to_owned())
            .await;
        self.emit_notice("voice", true, format!("Installing voice {voice_id}…"))
            .await;
        let jobs = self.shared.guest_jobs();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            let _guard = jobs.lock_for_install().await;
            let result = match guest_output_full(&launcher, &script, INSTALL_TIMEOUT, None).await {
                Some((stdout, stderr)) => {
                    if String::from_utf8_lossy(&stdout).contains(crate::tts::TTS_INSTALL_SENTINEL) {
                        Ok(voice_id)
                    } else {
                        Err(whisper_install_tail(&stdout, &stderr))
                    }
                }
                None => Err("Voice install timed out or failed to launch".to_owned()),
            };
            let _ = tx.send(AuxEvent::TtsInstalled(result));
        });
    }

    pub(super) async fn on_tts_installed(&mut self, result: Result<String, String>) {
        self.voice.tts_neural_installing = false;
        self.emit_setting_patch("tts_neural_installing", "false".to_owned())
            .await;
        match result {
            Ok(voice_id) => {
                self.voice.tts_download.clear();
                self.emit_tts_download().await;
                self.voice.tts_neural_available = true;
                self.voice.tts_engine = "neural".to_owned();
                self.voice.tts_voice = voice_id.clone();
                if !self
                    .voice
                    .tts_installed_voices
                    .iter()
                    .any(|item| item == &voice_id)
                {
                    self.voice.tts_installed_voices.push(voice_id.clone());
                }
                self.conv(ConvCmd::SetMeta {
                    key: "tts_engine".to_owned(),
                    value: Some(self.voice.tts_engine.clone()),
                });
                self.conv(ConvCmd::SetMeta {
                    key: "tts_voice".to_owned(),
                    value: Some(self.voice.tts_voice.clone()),
                });
                self.emit_setting_patch("tts_neural_available", "true".to_owned())
                    .await;
                let e_json = serde_json::to_string(&self.voice.tts_engine).unwrap_or_default();
                self.emit_setting_patch("tts_engine", e_json).await;
                let v_json = serde_json::to_string(&self.voice.tts_voice).unwrap_or_default();
                self.emit_setting_patch("tts_voice", v_json).await;
                let list_json =
                    serde_json::to_string(&self.voice.tts_installed_voices).unwrap_or_default();
                self.emit_setting_patch("tts_installed_voices", list_json)
                    .await;
                self.emit_notice("voice", true, format!("Installed voice {voice_id}"))
                    .await;
                self.refresh_tts_detection();
            }
            Err(err) => {
                log::warn!("neural TTS install failed: {err}");
                self.voice.tts_error = voice_install_hint(&err).to_owned();
                self.emit_tts_download().await;
                self.emit_notice("voice", false, self.voice.tts_error.clone())
                    .await;
            }
        }
    }

    /// Delete one installed Neural TTS voice folder.
    async fn delete_tts_voice(&mut self, voice: String) {
        let Some(launcher) = self.shared.launcher() else {
            self.emit_notice("voice", false, "Ubuntu guest is not ready")
                .await;
            return;
        };
        let script = match crate::tts::tts_delete_voice_script(&voice) {
            Ok(s) => s,
            Err(err) => {
                self.emit_notice("voice", false, err).await;
                return;
            }
        };
        let tx = self.aux_tx.clone();
        let vekol_srv = self.shared.vekol_server();
        let stop_vekol = voice == crate::tts::VEKOL_VOICE_ID;
        tokio::spawn(async move {
            if stop_vekol {
                vekol_srv.stop().await;
            }
            let ok = guest_output_full(&launcher, &script, DETECT_TIMEOUT, None)
                .await
                .is_some_and(|(stdout, _)| {
                    String::from_utf8_lossy(&stdout).contains(crate::tts::TTS_DELETE_SENTINEL)
                });
            let result = if ok {
                Ok(voice)
            } else {
                Err("Failed to delete voice".to_owned())
            };
            let _ = tx.send(AuxEvent::TtsDeleted(result));
        });
    }

    pub(super) async fn on_tts_deleted(&mut self, result: Result<String, String>) {
        match result {
            Ok(voice) => {
                self.voice.tts_installed_voices.retain(|v| v != &voice);
                let json =
                    serde_json::to_string(&self.voice.tts_installed_voices).unwrap_or_default();
                self.emit_setting_patch("tts_installed_voices", json).await;
                self.emit_notice("voice", true, format!("Removed voice {voice}"))
                    .await;
                self.refresh_tts_detection();
            }
            Err(err) => {
                self.emit_notice("voice", false, err).await;
            }
        }
    }

    /// Speak a short preview sentence with a chosen Neural TTS voice.
    async fn preview_tts_voice(&mut self, voice: String) {
        let text = if voice == "piper-ar-kareem" {
            "مرحباً، أنا ميسا. كيف يمكنني مساعدتك اليوم؟"
        } else if voice == crate::tts::VEKOL_VOICE_ID {
            "سڵاو، من مێزەم. چۆن دەتوانم ئەمڕۆ یارمەتیت بدەم؟"
        } else {
            "Hello! I am Mesa, ready to help you hands-free."
        }
        .to_owned();
        self.spawn_neural_tts_speak(0, voice, text);
    }

    /// Pre-warm the persistent Vekol Kurdish TTS worker ahead of the first spoken reply.
    pub(super) fn prewarm_vekol_tts(&self) {
        if self.voice.tts_engine != "neural"
            || !self.voice.tts_neural_available
            || self.voice.tts_voice != crate::tts::VEKOL_VOICE_ID
        {
            return;
        }
        let Some(launcher) = self.shared.launcher() else {
            return;
        };
        let vekol_srv = self.shared.vekol_server();
        tokio::spawn(async move {
            vekol_srv.prewarm(&launcher).await;
        });
    }

    /// Synthesize text via Neural TTS (warm Vekol worker or `sherpa-onnx` in vroot)
    /// and deliver the WAV path to `AssistantTtsShim.playWavFile`. Falls back to Android TTS on error.
    pub(super) fn spawn_neural_tts_speak(&self, request_id: u64, voice_id: String, text: String) {
        let Some(launcher) = self.shared.launcher() else {
            let _ = self
                .shared
                .transport
                .host_request("assistant_tts_speak", &format!("{request_id}\t{text}"));
            return;
        };
        static NEXT_TTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT_TTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let guest_wav = format!("/tmp/mesa-tts-{seq}.wav");
        let host_dest = self
            .shared
            .data_dir()
            .join("voice")
            .join(format!("tts-{}-{seq}.wav", now_ms()));
        let tx = self.aux_tx.clone();
        let fallback_text = text.clone();
        let vekol_srv = self.shared.vekol_server();
        tokio::spawn(async move {
            // Fast path for Vekol Sorani Kurdish: keep ONNX Runtime warm in RAM (~0.4s per reply).
            if voice_id == crate::tts::VEKOL_VOICE_ID {
                match vekol_srv.synthesize_wav(&launcher, &text).await {
                    Ok(wav_bytes) => {
                        let fast_dest = host_dest.clone();
                        let written = tokio::task::spawn_blocking(move || {
                            if let Some(parent) = fast_dest.parent() {
                                std::fs::create_dir_all(parent).ok()?;
                            }
                            std::fs::write(&fast_dest, wav_bytes).ok()?;
                            Some(fast_dest)
                        })
                        .await
                        .ok()
                        .flatten();
                        if let Some(path) = written {
                            let _ = tx.send(AuxEvent::TtsWavReady {
                                request_id,
                                result: Ok(path),
                                fallback_text,
                            });
                            return;
                        }
                    }
                    Err(err) => {
                        log::debug!("vekol-server unavailable ({err}); falling back to CLI");
                    }
                }
            }
            let script = match crate::tts::tts_synthesize_script(&voice_id, &text, &guest_wav) {
                Ok(s) => s,
                Err(err) => {
                    let _ = tx.send(AuxEvent::TtsWavReady {
                        request_id,
                        result: Err(err),
                        fallback_text,
                    });
                    return;
                }
            };
            let ok = guest_output_full(&launcher, &script, Duration::from_secs(30), None)
                .await
                .is_some_and(|(stdout, _)| {
                    String::from_utf8_lossy(&stdout).contains("MESA_TTS_OK")
                });
            if !ok {
                let _ = tx.send(AuxEvent::TtsWavReady {
                    request_id,
                    result: Err("Neural TTS synthesis failed".to_owned()),
                    fallback_text,
                });
                return;
            }
            let copied = tokio::task::spawn_blocking(move || {
                let rootfs = crate::local_llm::rootfs_dir(&launcher)?;
                let src = rootfs.join(guest_wav.trim_start_matches('/'));
                if let Some(parent) = host_dest.parent() {
                    std::fs::create_dir_all(parent).ok()?;
                }
                std::fs::rename(&src, &host_dest)
                    .or_else(|_| {
                        std::fs::copy(&src, &host_dest)?;
                        let _ = std::fs::remove_file(&src);
                        Ok::<_, std::io::Error>(())
                    })
                    .ok()?;
                Some(host_dest)
            })
            .await
            .ok()
            .flatten();
            let result = copied.ok_or_else(|| "Could not stage Neural TTS WAV".to_owned());
            let _ = tx.send(AuxEvent::TtsWavReady {
                request_id,
                result,
                fallback_text,
            });
        });
    }

    pub(super) async fn on_tts_wav_ready(
        &mut self,
        request_id: u64,
        result: Result<std::path::PathBuf, String>,
        fallback_text: String,
    ) {
        let current = if request_id == 0 {
            // A settings preview must not interrupt an Assistant reply.
            !self.assistant.tts_speaking
        } else {
            self.assistant.tts_speaking && request_id == self.assistant.tts_request
        };
        if !current {
            // Synthesis finished after the user interrupted or another reply began.
            if let Ok(path) = result {
                let _ = std::fs::remove_file(path);
            }
            return;
        }
        match result {
            Ok(path) => {
                let _ = self.shared.transport.host_request(
                    "assistant_tts_play_wav",
                    &format!("{request_id}\t{}", path.display()),
                );
            }
            Err(err) => {
                log::warn!("neural TTS fallback to Android TTS: {err}");
                let _ = self.shared.transport.host_request(
                    "assistant_tts_speak",
                    &format!("{request_id}\t{fallback_text}"),
                );
            }
        }
    }

    /// Apply a finished Whisper install result on the actor thread.
    pub(super) async fn on_whisper_installed(&mut self, result: Result<String, String>) {
        self.voice.whisper_installing = false;
        self.emit_setting_patch("voice_whisper_installing", "false".to_owned())
            .await;
        match result {
            Ok(model_id) => {
                let is_preset = devtools::WHISPER_MODELS
                    .iter()
                    .any(|spec| spec.id.eq_ignore_ascii_case(&model_id));
                let stored = if is_preset {
                    devtools::whisper_model_spec(&model_id).id.to_owned()
                } else {
                    model_id.clone()
                };
                let display_label = if is_preset {
                    devtools::whisper_model_spec(&model_id).label.to_owned()
                } else {
                    model_id.clone()
                };
                self.voice.whisper_available = true;
                self.voice.whisper_model = stored.clone();
                if !self
                    .voice
                    .whisper_installed_models
                    .iter()
                    .any(|item| item == &stored)
                {
                    self.voice.whisper_installed_models.push(stored);
                }
                self.conv(ConvCmd::SetMeta {
                    key: "voice_whisper_model".to_owned(),
                    value: Some(self.voice.whisper_model.clone()),
                });
                self.emit_setting_patch("voice_whisper_available", "true".to_owned())
                    .await;
                let model_json =
                    serde_json::to_string(&self.voice.whisper_model).unwrap_or_default();
                self.emit_setting_patch("voice_whisper_model", model_json)
                    .await;
                let installed_json =
                    serde_json::to_string(&self.voice.whisper_installed_models).unwrap_or_default();
                self.emit_setting_patch("voice_whisper_installed_models", installed_json)
                    .await;
                self.emit_notice(
                    "voice",
                    true,
                    format!("Local Whisper {display_label} installed"),
                )
                .await;
                self.refresh_whisper_detection();
            }
            Err(err) => {
                self.emit_notice("voice", false, format!("Whisper install failed: {err}"))
                    .await;
            }
        }
    }

    /// Whether the Whisper recording path serves this start: selected in
    /// Settings and detected in the guest. Anything else is the shim.
    pub(super) fn whisper_active(&self) -> bool {
        self.voice.engine == VOICE_ENGINE_WHISPER && self.voice.whisper_available
    }

    /// Whether the on-device TinyASR engine serves this start: selected in
    /// Settings, Silero VAD present, and the active `.tzf` file installed.
    pub(super) fn tinyasr_active(&self) -> bool {
        self.voice.engine == VOICE_ENGINE_TINYASR
            && self.voice.tinyasr_available
            && !self.voice.tinyasr_model.is_empty()
            && crate::tinyasr::is_model_ready(self.shared.data_dir(), &self.voice.tinyasr_model)
    }

    /// Start listening. Whisper mode asks the host shim to record WAV;
    /// TinyASR and on-phone Nemotron open live PCM dictation; otherwise the
    /// Android `SpeechRecognizer` shim starts.
    async fn start_voice(&mut self, lang: Option<String>) {
        if self.voice.listening {
            return;
        }
        if self.whisper_active() {
            let path = self.voice_wav_path();
            if let Some(parent) = path.parent() {
                if std::fs::create_dir_all(parent).is_err() {
                    self.emit_voice(false, "", "Could not start recording")
                        .await;
                    return;
                }
            }
            self.voice.recording = Some(path.clone());
            self.voice.listening = true;
            let _ = self
                .shared
                .transport
                .host_request("record_audio", &path.to_string_lossy());
            return;
        }
        if self.voice.engine == VOICE_ENGINE_TINYASR {
            if self.tinyasr_active() {
                self.voice.listening = true;
                self.open_dictation(Purpose::Chat).await;
            } else {
                self.emit_voice(
                    false,
                    "",
                    "Install a TinyASR model in Settings, under Voice input.",
                )
                .await;
            }
            return;
        }
        if self.hears_on_phone() {
            self.voice.listening = true;
            self.open_dictation(Purpose::Chat).await;
            return;
        }
        self.voice.listening = true;
        self.voice.heard.clear();
        self.voice.closing = false;
        let lang = lang.unwrap_or_default().trim().to_owned();
        let _ = self.shared.transport.host_request("start_voice", &lang);
    }

    /// Stop listening. Whisper mode stops the recorder; transcription
    /// starts only when the shim reports `recorded` (its record thread
    /// patches the WAV header off the main thread, so reading the file
    /// here could race a half-written recording). Shim mode stops the
    /// recognizer. Its final words may never come, and then the last partial counts.
    async fn stop_voice(&mut self) {
        if self.voice.dictation.is_some() {
            self.stop_dictation().await;
            return;
        }
        if self.voice.recording.is_some() {
            self.voice.listening = false;
            let _ = self.shared.transport.host_request("stop_record_audio", "");
            return;
        }
        if self.voice.listening {
            self.voice.listening = false;
            self.voice.closing = true;
            self.voice.stops += 1;
            let _ = self.shared.transport.host_request("stop_voice", "");
            let (tx, stop) = (self.aux_tx.clone(), self.voice.stops);
            tokio::spawn(async move {
                tokio::time::sleep(LAST_WORDS).await;
                let _ = tx.send(AuxEvent::VoiceLate(stop));
            });
        } else if !self.voice.closing {
            // The page believes that somebody listens.
            self.emit_voice(false, "", "").await;
        }
    }

    /// The recognizer had its time to say the last words.
    pub(super) async fn on_voice_late(&mut self, stop: u64) {
        if stop == self.voice.stops && std::mem::take(&mut self.voice.closing) {
            let heard = std::mem::take(&mut self.voice.heard);
            self.emit_voice(false, &heard, "").await;
        }
    }

    /// Relay one shim callback (`partial` | `final` | `error`) from JNI.
    /// Partials only flow while listening; finals/errors always land and
    /// end the listening state.
    pub(super) async fn on_speech_event(&mut self, kind: String, text: String) {
        // The host's string-event channel also carries the newest-media
        // list for the long-press photo pop-up.
        if kind == "recent_media" {
            self.on_recent_media(&text).await;
            return;
        }
        if kind == "login_code" {
            self.on_login_code(&text).await;
            return;
        }
        if kind == "left" {
            self.leave_dictation().await;
            return;
        }
        // `recorded` is the Whisper shim's "WAV finished" signal, not a
        // transcript: consume the staging slot and transcribe off-actor.
        if kind == "recorded" {
            if let Some(path) = self.voice.recording.take() {
                self.spawn_whisper_transcription(path);
            }
            return;
        }
        // `cancelled` is the shim's "recognition torn down" signal (mic
        // release, destroy). It is no error, and what was understood is kept.
        if kind == "cancelled" {
            self.voice.listening = false;
            self.voice.closing = false;
            self.voice.recording = None;
            let heard = std::mem::take(&mut self.voice.heard);
            self.emit_voice(false, &heard, "").await;
            return;
        }
        let Some((partial, text, error)) = voice_event(&kind, &text) else {
            return;
        };
        if partial {
            if !self.voice.listening && !self.voice.closing {
                return;
            }
            if !text.trim().is_empty() {
                self.voice.heard.clone_from(&text);
            }
        }
        let (mut text, mut error) = (text, error);
        if !partial {
            // After its time was over, nobody waits for these words any more.
            let waits = self.voice.listening || self.voice.closing;
            if !waits && self.voice.recording.is_none() {
                return;
            }
            self.voice.closing = false;
            let heard = std::mem::take(&mut self.voice.heard);
            // What was already on the screen is not lost because of what came after it.
            if text.trim().is_empty() && !heard.is_empty() {
                (text, error) = (heard, String::new());
            }
            // A shim error mid-recording abandons the Whisper capture:
            // reset drops the staging slot so StopVoice cannot transcribe it.
            if self.voice.reset() {
                let _ = self.shared.transport.host_request("stop_record_audio", "");
            }
        }
        self.emit_voice(partial, &text, &error).await;
    }

    /// Apply a finished Whisper transcription as a final transcript (or a
    /// voice error the composer surfaces inline).
    pub(super) async fn on_voice_transcribed(&mut self, result: Result<String, String>) {
        match result {
            Ok(text) => self.emit_voice(false, &text, "").await,
            Err(error) => self.emit_voice(false, "", &error).await,
        }
    }

    /// Emit one bounded `VoiceTranscript` frame.
    pub(super) async fn emit_voice(&self, partial: bool, text: &str, error: &str) {
        let bounded: String = text.chars().take(MAX_TRANSCRIPT_CHARS).collect();
        let error: String = error.chars().take(MAX_TRANSCRIPT_CHARS).collect();
        self.emit(DaemonBody::VoiceTranscript {
            partial,
            text: bounded,
            error,
        })
        .await;
    }

    /// Host WAV path for one Whisper recording (app-private `voice/` dir).
    /// Unique per recording via a monotonic counter as well as the clock:
    /// two recordings inside the same millisecond must never share a file,
    /// or the second one would append onto the first one's bytes.
    pub(super) fn voice_wav_path(&self) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.shared
            .data_dir()
            .join("voice")
            .join(format!("voice-{}-{}.wav", now_ms(), seq))
    }

    /// Stage the host WAV at guest `/tmp/mesa-voice.wav` and transcribe it
    /// in vroot (`whisper-cli -m <model> -f /tmp/mesa-voice.wav -nt`).
    fn spawn_whisper_transcription(&self, host_wav: PathBuf) {
        let Some(launcher) = self.shared.launcher() else {
            let tx = self.aux_tx.clone();
            tokio::spawn(async move {
                let _ = std::fs::remove_file(&host_wav);
                let _ = tx.send(AuxEvent::VoiceTranscribed(Err(
                    "Whisper needs the Ubuntu guest".to_owned(),
                )));
            });
            return;
        };
        let data_dir = self.shared.data_dir().to_path_buf();
        let model_path = devtools::whisper_model_guest_path(&self.voice.whisper_model);
        let whisper_srv = self.shared.whisper_server();
        let tx = self.aux_tx.clone();
        tokio::spawn(async move {
            // Fast path: persistent loopback `whisper-server` (model warm in RAM).
            let wav_bytes = tokio::fs::read(&host_wav).await.ok();
            let result = if let Some(bytes) = wav_bytes {
                match whisper_srv
                    .transcribe_wav(&launcher, &model_path, bytes)
                    .await
                {
                    Ok(text) => {
                        let _ = tokio::fs::remove_file(&host_wav).await;
                        if text.is_empty() {
                            Err("No speech recognized".to_owned())
                        } else {
                            Ok(text)
                        }
                    }
                    Err(srv_err) => {
                        log::debug!(
                            "whisper-server unavailable ({srv_err}); falling back to whisper-cli"
                        );
                        transcribe_recording(&launcher, &data_dir, &host_wav, &model_path).await
                    }
                }
            } else {
                transcribe_recording(&launcher, &data_dir, &host_wav, &model_path).await
            };
            let _ = tx.send(AuxEvent::VoiceTranscribed(result));
        });
    }
}

/// Copy the recorded WAV into the guest rootfs `/tmp`, run `whisper-cli`
/// there and return the trimmed transcript. Runs off the actor thread.
pub(super) async fn transcribe_recording(
    launcher: &ShellLauncher,
    data_dir: &Path,
    host_wav: &Path,
    model_path: &str,
) -> Result<String, String> {
    let staged = tokio::task::spawn_blocking({
        let launcher = launcher.clone();
        let data_dir = data_dir.to_path_buf();
        let host_wav = host_wav.to_path_buf();
        move || stage_guest_wav(&launcher, &data_dir, &host_wav)
    })
    .await
    .unwrap_or(false);
    if !staged {
        return Err("Could not stage the recording for transcription".to_owned());
    }
    let script = devtools::whisper_transcribe_script(model_path, devtools::WHISPER_GUEST_WAV_PATH);
    // Keep stderr: `whisper-cli` explains a failed run there (missing model,
    // corrupt WAV, bad flag), and reporting "No speech recognized" for those
    // sent the user hunting for a microphone problem that did not exist.
    let run = guest_output_full(launcher, &script, TRANSCRIBE_TIMEOUT, None).await;
    // The staged copy is scratch: drop it whether the run worked or not so
    // the next recording never transcribes the old audio.
    remove_guest_wav(launcher, data_dir);
    let Some((stdout, stderr)) = run else {
        return Err("Whisper did not finish in time".to_owned());
    };
    let text = String::from_utf8_lossy(&stdout).trim().to_owned();
    if text.is_empty() {
        let detail = String::from_utf8_lossy(&stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            "No speech recognized".to_owned()
        } else {
            format!("Whisper could not transcribe: {}", first_line(&detail))
        });
    }
    Ok(text)
}

/// First non-empty line of a diagnostic, capped for a toast.
fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    line.chars().take(200).collect()
}

fn voice_install_hint(error: &str) -> &'static str {
    let lower = error.to_ascii_lowercase();
    if lower.contains("no space") {
        "Free up storage, then retry the voice download."
    } else if lower.contains("404") {
        "The voice package is unavailable. Choose another voice or retry later."
    } else if lower.contains("checksum") || lower.contains("failed open or read") {
        "The speech engine download could not be verified. Retry to download it again."
    } else if lower.contains("curl:") || lower.contains("timed out") {
        "Download interrupted. Check your connection and retry."
    } else {
        "Speech setup failed. Check that Ubuntu is ready in Terminal and retry."
    }
}

/// Bounded tail of Whisper installer output (stderr first, else stdout).
fn whisper_install_tail(stdout: &[u8], stderr: &[u8]) -> String {
    let stderr_text = String::from_utf8_lossy(stderr);
    let source = if stderr_text.trim().is_empty() {
        String::from_utf8_lossy(stdout).into_owned()
    } else {
        stderr_text.into_owned()
    };
    let tail = mesa_core::tail_on_char_boundary(source.trim(), 512)
        .trim()
        .to_owned();
    if tail.is_empty() {
        "no output captured".to_owned()
    } else {
        tail
    }
}

/// Guest `/tmp` on the host (the rootfs's own `tmp` directory).
fn guest_tmp_dir(launcher: &ShellLauncher, data_dir: &Path) -> PathBuf {
    match launcher {
        ShellLauncher::Vroot { rootfs, .. } => rootfs.join("tmp"),
        ShellLauncher::Direct { .. } => crate::ubuntu::ubuntu_rootfs_dir(data_dir).join("tmp"),
    }
}

/// Delete the staged guest copy of the recording, ignoring failures.
fn remove_guest_wav(launcher: &ShellLauncher, data_dir: &Path) {
    let Some(file_name) = Path::new(devtools::WHISPER_GUEST_WAV_PATH).file_name() else {
        return;
    };
    let _ = std::fs::remove_file(guest_tmp_dir(launcher, data_dir).join(file_name));
}

/// Copy the host recording to `<rootfs>/tmp/mesa-voice.wav` (guest `/tmp`)
/// and remove the host original. False when either step fails.
fn stage_guest_wav(launcher: &ShellLauncher, data_dir: &Path, host_wav: &Path) -> bool {
    let file_name = Path::new(devtools::WHISPER_GUEST_WAV_PATH)
        .file_name()
        .unwrap_or_default()
        .to_owned();
    let tmp_dir = guest_tmp_dir(launcher, data_dir);
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return false;
    }
    let copied = std::fs::copy(host_wav, tmp_dir.join(file_name)).is_ok();
    if copied {
        let _ = std::fs::remove_file(host_wav);
    }
    copied
}

#[cfg(test)]
mod tests {
    use mesa_proto::append_transcript;

    use super::voice_event;

    #[test]
    fn append_transcript_contract_holds_in_the_runtime() {
        assert_eq!(append_transcript("", "hello"), "hello");
        assert_eq!(append_transcript("hello ", "world"), "hello world");
        assert_eq!(append_transcript("hello", "world"), "hello world");
        assert_eq!(append_transcript("سڵاو", "چۆنیت"), "سڵاو چۆنیت");
    }

    #[test]
    fn shim_kinds_map_to_partial_final_and_error_frames() {
        assert_eq!(
            voice_event("partial", "hel"),
            Some((true, "hel".to_owned(), String::new()))
        );
        assert_eq!(
            voice_event("final", "hello"),
            Some((false, "hello".to_owned(), String::new()))
        );
        assert_eq!(
            voice_event("error", "Microphone permission denied"),
            Some((
                false,
                String::new(),
                "Microphone permission denied".to_owned()
            ))
        );
        assert_eq!(
            voice_event("error", "  "),
            Some((false, String::new(), "Voice recognition failed".to_owned()))
        );
        assert_eq!(voice_event("ready", "ignored"), None);
        // `cancelled` is handled before this mapping (silent teardown).
        assert_eq!(voice_event("cancelled", ""), None);
        // `recorded` is handled before this mapping (WAV-finished signal).
        assert_eq!(voice_event("recorded", "/data/user/0/x/voice.wav"), None);
    }

    #[test]
    fn relayed_text_is_bounded() {
        let long = "x".repeat(5000);
        let (_, text, _) = voice_event("final", &long).expect("final maps");
        assert_eq!(text.chars().count(), 4096);
    }
}
