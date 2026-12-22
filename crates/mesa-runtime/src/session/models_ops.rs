//! Background model refresh for providers with a `/models` endpoint.
//!
//! Network work runs in a spawned task; only the parsed, non-secret id list is
//! returned to the actor through [`AuxEvent`].

use mesa_proto::DaemonBody;
use serde_json::Value;

use super::{AuxEvent, Session};
use crate::config::MAX_CUSTOM_MODELS;
use crate::conv_writer::ConvCmd;
use crate::generation::build_client;
use crate::provider::{opencode_base, opencode_session_uuid};

/// Upper bound on model ids kept from one refresh response.
const MAX_MODELS: usize = 200;

impl Session {
    /// Fetch a provider's model list off the actor thread.
    pub(super) async fn refresh_models(&self, provider_id: String) {
        if !mesa_proto::is_known_provider(&provider_id) {
            return;
        }
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let Some(config) = data
            .providers
            .into_iter()
            .find(|config| config.provider_id == provider_id)
        else {
            return;
        };
        if !config.enabled || config.base_url.trim().is_empty() {
            self.emit_notice("models", false, "Base URL is not set")
                .await;
            return;
        }
        let url = models_url(&provider_id, &config.base_url);
        let key = self.shared.provider_key(&provider_id).unwrap_or_default();
        let tx = self.aux_tx.clone();
        let provider = provider_id.clone();
        tokio::spawn(async move {
            let client = build_client();
            let result = fetch_models(&client, &url, &provider, &key).await;
            let _ = tx.send(AuxEvent::ModelsRefreshed {
                provider_id: provider,
                result,
            });
        });
    }

    /// Route one background result to its handler; each handler publishes
    /// its own targeted frame, so no trailing full snapshot is sent.
    pub(super) async fn on_aux_event(&mut self, event: AuxEvent) {
        match event {
            AuxEvent::ModelsRefreshed {
                provider_id,
                result,
            } => self.on_models_refreshed(provider_id, result).await,
            AuxEvent::RootfsProgress(progress) => {
                self.on_rootfs_progress(progress).await;
            }
            AuxEvent::ToolchainDone { ok, text } => {
                self.emit_notice("toolchain", ok, text).await;
            }
            AuxEvent::GitResult(result) => {
                if result.op == "clone" {
                    if result.ok {
                        self.emit_notice("git", true, "Repository cloned").await;
                    } else {
                        let detail = result.output.trim();
                        let message = if detail.is_empty() {
                            "Clone failed".to_owned()
                        } else {
                            format!("Clone failed: {detail}")
                        };
                        self.emit_notice("git", false, message).await;
                    }
                }
                self.emit(DaemonBody::GitResult(result)).await;
            }
            AuxEvent::GitHubDeviceFlow(flow) => {
                self.emit(DaemonBody::GitHubDeviceFlow(flow)).await;
            }
            AuxEvent::GitHubReposFetched { username, result } => {
                self.on_github_repos_fetched(username, result).await;
            }
            AuxEvent::Notice { scope, ok, text } => {
                self.emit_notice(&scope, ok, text).await;
            }
            AuxEvent::Update(status) => {
                self.update = status.clone();
                self.emit(DaemonBody::UpdateStatus(status)).await;
            }
            AuxEvent::UpdateRelease(release) => {
                self.latest_release = release;
            }
            AuxEvent::ShizukuStatus(status) => {
                self.on_shizuku_status(status).await;
            }
            AuxEvent::McpTestResult(result) => {
                self.emit(DaemonBody::McpTestResult(result)).await;
            }
            AuxEvent::DevToolsProbed(tools) => {
                self.on_devtool_result(tools).await;
            }
            AuxEvent::DevToolInstalled { id, ok } => {
                self.on_devtool_installed(&id, ok).await;
            }
            AuxEvent::VideoPrepared { id, name, frames } => {
                let index = self.attachments.iter().position(|row| row.id == id);
                if let Some(index) = index {
                    let no_frames = frames.is_empty();
                    self.attachments[index].name = name;
                    for (offset, frame) in frames.into_iter().enumerate() {
                        self.attachments.insert(index + 1 + offset, frame);
                    }
                    self.emit_attachments().await;
                    if no_frames {
                        // Never fail silently: without frames, models other
                        // than native-video Gemini see only a path.
                        self.emit_notice(
                            "files",
                            false,
                            "No video frames extracted — only Gemini can see this video",
                        )
                        .await;
                    }
                }
            }
            AuxEvent::CiFetched {
                result,
                previous_failures,
            } => {
                self.on_ci_fetched(result, previous_failures).await;
            }
            AuxEvent::VoiceWhisperProbed {
                available,
                installed_models,
            } => {
                self.on_whisper_probed(available, installed_models).await;
            }
            AuxEvent::VoiceWhisperInstalled(result) => {
                self.on_whisper_installed(result).await;
            }
            AuxEvent::VoiceWhisperDeleted(result) => {
                self.on_whisper_deleted(result).await;
            }
            AuxEvent::TtsProbed {
                available,
                installed_voices,
            } => {
                self.on_tts_probed(available, installed_voices).await;
            }
            AuxEvent::TtsInstalled(result) => {
                self.on_tts_installed(result).await;
            }
            AuxEvent::TtsDeleted(result) => {
                self.on_tts_deleted(result).await;
            }
            AuxEvent::TtsWavReady {
                result,
                fallback_text,
            } => {
                self.on_tts_wav_ready(result, fallback_text).await;
            }
            AuxEvent::VoiceTranscribed(result) => {
                self.on_voice_transcribed(result).await;
            }
            AuxEvent::LocalSpeedTest(event) => self.on_local_speed_test(event).await,
            AuxEvent::LocalLlmUpdated { progress, message } => {
                self.on_local_llm_updated(progress, message).await;
            }
            AuxEvent::LocalLlmProgress { done, total } => {
                self.on_local_llm_progress(done, total).await;
            }
            AuxEvent::PilotSelfTest(report) => {
                self.on_pilot_selftest(report).await;
            }
            AuxEvent::DeviceSelfTestStep(step) => {
                self.on_device_selftest_step(step).await;
            }
            AuxEvent::DeviceSelfTestComplete => {
                self.on_device_selftest_complete().await;
            }
            AuxEvent::LocalPorts(ports) => {
                self.emit(DaemonBody::LocalPorts(ports)).await;
            }
            event @ (AuxEvent::UiDraftWatch { .. }
            | AuxEvent::UiDraftProgress { .. }
            | AuxEvent::UiDraftDioxusReady { .. }
            | AuxEvent::UiDraftBuildDone { .. }
            | AuxEvent::UiDraftToolchainProbed { .. }) => {
                self.on_ui_draft_aux(event).await;
            }
            event @ (AuxEvent::HarnessLoginUrl { .. }
            | AuxEvent::HarnessLog(_)
            | AuxEvent::HarnessInstallFinished { .. }
            | AuxEvent::HarnessLoginFinished { .. }
            | AuxEvent::HarnessModelsDiscovered { .. }
            | AuxEvent::HarnessUpdateAvailable { .. }) => {
                self.on_harness_aux(event).await;
            }
        }
    }

    /// Apply one live model-discovery result (notice plus provider patch).
    async fn on_models_refreshed(
        &mut self,
        provider_id: String,
        result: Result<Vec<String>, String>,
    ) {
        match result {
            Ok(models) => {
                let text = format!("{} models available", models.len());
                // Persist the refreshed catalog into `custom_models` so the
                // full list survives a restart instead of falling back to
                // the curated catalog until the next manual refresh.
                // Merge (refreshed order first, then any manually added
                // models not in the refresh), deduped and bounded.
                if let Some(mut config) = self.load_app_data().await.and_then(|data| {
                    data.providers
                        .into_iter()
                        .find(|config| config.provider_id == provider_id)
                }) {
                    config.custom_models = merge_refreshed_models(&models, &config.custom_models);
                    self.conv(ConvCmd::SaveProviderConfig(config));
                }
                self.remote_models.insert(provider_id.clone(), models);
                self.emit_notice("models", true, text).await;
                self.emit_provider_patch(&provider_id).await;
            }
            Err(err) => {
                let text = format!("Model refresh failed: {err}");
                self.emit_notice("models", false, text).await;
            }
        }
    }
}

/// Endpoint used for live model discovery by provider id.
fn models_url(provider_id: &str, base_url: &str) -> String {
    if provider_id == "opencode" {
        format!("{}/v1/models", opencode_base(base_url))
    } else {
        let base = base_url.trim_end_matches('/');
        match provider_id {
            "anthropic" if !base.ends_with("/v1") => format!("{base}/v1/models?limit=100"),
            "anthropic" => format!("{base}/models?limit=100"),
            "gemini" if !base.contains("/v1") => format!("{base}/v1beta/models?pageSize=200"),
            "gemini" => format!("{base}/models?pageSize=200"),
            _ => format!("{base}/models"),
        }
    }
}

/// GET a `/models` document, returning sorted, deduplicated ids.
async fn fetch_models(
    client: &reqwest::Client,
    url: &str,
    provider_id: &str,
    key: &str,
) -> Result<Vec<String>, String> {
    let mut request = client.get(url);
    if !key.is_empty() {
        request = match provider_id {
            "anthropic" => request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01"),
            "gemini" => request.header("x-goog-api-key", key),
            _ => request.header("authorization", format!("Bearer {key}")),
        };
    }
    if provider_id == "opencode" {
        request = request
            .header("x-opencode-session", opencode_session_uuid("models"))
            .header("user-agent", "mesa-android/0.1");
    }
    let response = request
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let mut models = parse_model_ids(&value);
    models.sort();
    models.dedup();
    models.truncate(MAX_MODELS);
    Ok(models)
}

/// Whether a Gemini model entry supports `generateContent` (or omits the list).
fn can_generate(entry: &Value) -> bool {
    let Some(methods) = entry
        .get("supportedGenerationMethods")
        .and_then(Value::as_array)
    else {
        return true;
    };
    methods
        .iter()
        .any(|m| m.as_str() == Some("generateContent"))
}

/// Extract model ids from an OpenAI-style (`data[].id`), Anthropic
/// (`data[].id`) or Gemini (`models[].name` = `models/<id>`) document.
fn parse_model_ids(value: &Value) -> Vec<String> {
    if let Some(data) = value.get("data").and_then(Value::as_array) {
        return data
            .iter()
            .filter_map(|entry| entry.get("id").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();
    }
    value
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| can_generate(entry))
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .map(|name| name.strip_prefix("models/").unwrap_or(name).to_owned())
        .collect()
}

/// Merge a refreshed provider catalog with previously persisted custom
/// models: refreshed order first, manual extras appended, deduped and
/// bounded so a refresh never drops a hand-added model.
fn merge_refreshed_models(refreshed: &[String], existing: &[String]) -> Vec<String> {
    let mut merged: Vec<String> = Vec::with_capacity(refreshed.len());
    for model in refreshed {
        if !merged.contains(model) {
            merged.push(model.clone());
        }
    }
    let mut extras: Vec<String> = Vec::new();
    for model in existing {
        if !merged.contains(model) && !extras.contains(model) {
            extras.push(model.clone());
        }
    }
    // The bound trims the refreshed catalog first; hand-added models only
    // give way when they alone exceed it.
    extras.truncate(MAX_CUSTOM_MODELS);
    merged.truncate(MAX_CUSTOM_MODELS - extras.len());
    merged.extend(extras);
    merged
}

#[cfg(test)]
mod tests {
    use super::{
        merge_refreshed_models, models_url, opencode_base, parse_model_ids, MAX_CUSTOM_MODELS,
    };

    #[test]
    fn native_providers_use_their_own_catalog_paths_and_shapes() {
        assert_eq!(
            models_url("anthropic", "https://api.anthropic.com"),
            "https://api.anthropic.com/v1/models?limit=100"
        );
        assert_eq!(
            models_url("gemini", "https://generativelanguage.googleapis.com/"),
            "https://generativelanguage.googleapis.com/v1beta/models?pageSize=200"
        );
        let gemini = serde_json::json!({"models": [
            {"name": "models/gemini-2.5-pro", "supportedGenerationMethods": ["generateContent"]},
            {"name": "models/embedding-001", "supportedGenerationMethods": ["embedContent"]},
        ]});
        assert_eq!(parse_model_ids(&gemini), vec!["gemini-2.5-pro".to_owned()]);
        let anthropic = serde_json::json!({"data": [{"id": "claude-x"}]});
        assert_eq!(parse_model_ids(&anthropic), vec!["claude-x".to_owned()]);
    }

    #[test]
    fn builds_endpoint_per_provider() {
        for base in [
            "https://opencode.ai/zen/go",
            "https://opencode.ai/zen/go/v1",
            "https://opencode.ai/inference/go/openai",
            "https://opencode.ai/inference/go/openai/v1/",
        ] {
            assert_eq!(
                models_url("opencode", base),
                format!("{}/v1/models", opencode_base(base))
            );
            assert!(!models_url("opencode", base).contains("/v1/v1"));
        }
        assert_eq!(
            models_url("custom", "https://api.example.test/v1"),
            "https://api.example.test/v1/models"
        );
    }

    #[test]
    fn refreshed_merge_keeps_manual_models_dedupes_and_bounds() {
        assert_eq!(
            merge_refreshed_models(&["a".into(), "b".into()], &["b".into(), "manual".into()]),
            vec!["a".to_owned(), "b".to_owned(), "manual".to_owned()]
        );
        let many: Vec<String> = (0..MAX_CUSTOM_MODELS + 10)
            .map(|i| format!("m{i}"))
            .collect();
        assert_eq!(merge_refreshed_models(&many, &[]).len(), MAX_CUSTOM_MODELS);
        // A large refresh never evicts hand-added models.
        let merged = merge_refreshed_models(&many, &["mine-1".into(), "mine-2".into()]);
        assert_eq!(merged.len(), MAX_CUSTOM_MODELS);
        assert!(merged.ends_with(&["mine-1".to_owned(), "mine-2".to_owned()]));
        // A full-size (200 id) refresh fits alongside custom models untruncated.
        let full: Vec<String> = (0..200).map(|i| format!("r{i}")).collect();
        let merged = merge_refreshed_models(&full, &["mine".into()]);
        assert_eq!(merged.len(), 201);
        assert_eq!(merged[0], "r0");
    }
}
