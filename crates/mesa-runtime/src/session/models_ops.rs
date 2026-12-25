//! Background model refresh for providers with a `/models` endpoint.
//!
//! Network work runs in a spawned task; only the parsed, non-secret id list is
//! returned to the actor through [`AuxEvent`].

use std::collections::HashMap;

use mesa_core::now_ms;
use mesa_proto::DaemonBody;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::generation::build_client;
use crate::provider::{current_model, opencode_base, opencode_session_uuid};

/// Upper bound on model ids kept from one refresh response.
const MAX_MODELS: usize = 200;
/// Providers add and end models all the time, so look once a day.
const FRESH_MS: u64 = 24 * 60 * 60 * 1000;
/// Pause after a failed look, for example without a network.
const RETRY_MS: u64 = 60 * 60 * 1000;
/// Where the lists are kept between starts.
const MODELS_META_KEY: &str = "provider_models";

/// The answer of a provider that was asked for its models.
#[derive(Debug, Default)]
pub(crate) struct Listed {
    ids: Vec<String>,
    /// `(id, name)`, if it names them.
    names: Vec<(String, String)>,
}

/// What a provider offered when it was asked last.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RemoteModels {
    pub ids: Vec<String>,
    #[serde(default)]
    pub names: Vec<(String, String)>,
    /// When it answered.
    at_ms: u64,
    /// When it was asked last, answered or not.
    #[serde(skip)]
    asked_ms: u64,
}

impl RemoteModels {
    fn is_due(&self, now: u64) -> bool {
        now.saturating_sub(self.at_ms) >= FRESH_MS && now.saturating_sub(self.asked_ms) >= RETRY_MS
    }
}

impl Session {
    /// Load the lists of the last start, and leave models that no longer exist.
    pub(super) async fn load_provider_models(&mut self) {
        let (reply, receiver) = oneshot::channel();
        let key = MODELS_META_KEY.to_owned();
        self.conv(ConvCmd::GetMeta { key, reply });
        if let Ok(Ok(Some(raw))) = receiver.await {
            self.remote_models = serde_json::from_str(&raw).unwrap_or_default();
        }
        let Some(data) = self.load_app_data().await else {
            return;
        };
        for mut config in data.providers {
            let current = current_model(&config.provider_id, &config.default_model).to_owned();
            if current != config.default_model {
                log::info!("{} is gone; using {current}", config.default_model);
                config.default_model = current;
                self.conv(ConvCmd::SaveProviderConfig(config));
            }
        }
    }

    /// Ask every provider in use for its models, at most once a day.
    pub(super) async fn refresh_stale_models(&mut self) {
        let Some(data) = self.load_app_data().await else {
            return;
        };
        let now = now_ms();
        for config in data.providers {
            let id = config.provider_id;
            let reachable = id == "custom" || self.shared.has_provider_key(&id);
            let ready = config.enabled && reachable && !config.base_url.trim().is_empty();
            let known = self.remote_models.entry(id.clone()).or_default();
            if ready && known.is_due(now) {
                known.asked_ms = now;
                self.fetch_provider_models(id, true).await;
            }
        }
    }

    /// Fetch a provider's model list because the user asked for it.
    pub(super) async fn refresh_models(&self, provider_id: String) {
        self.fetch_provider_models(provider_id, false).await;
    }

    /// Fetch a provider's model list off the actor thread. A `quiet` one says nothing.
    async fn fetch_provider_models(&self, provider_id: String, quiet: bool) {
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
                quiet,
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
                quiet,
            } => self.on_models_refreshed(provider_id, result, quiet).await,
            AuxEvent::RootfsProgress(progress) => {
                self.on_rootfs_progress(progress).await;
            }
            AuxEvent::ToolchainDone { ok, text } => {
                self.emit_notice("toolchain", ok, text).await;
                // Ubuntu has other basic commands now, which may be what was missing.
                if ok && !self.fast_ubuntu.active {
                    self.try_fast_ubuntu(false).await;
                }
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
            AuxEvent::Show(body) => self.emit(*body).await,
            AuxEvent::GitMarks(marks, folder) => self.on_git_marks(marks, *folder).await,
            AuxEvent::StorageCounted(report) => self.on_storage_counted(report).await,
            AuxEvent::Programs(told) => self.on_programs_told(told).await,
            AuxEvent::PageRead {
                id,
                site,
                address,
                read,
            } => self.on_page_read(&id, &site, &address, read).await,
            AuxEvent::FastUbuntuTried(outcome) => self.on_fast_ubuntu_tried(outcome).await,
            AuxEvent::InstallResult { scope, ok, text } => {
                self.on_host_notice(scope, ok, text).await;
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
            AuxEvent::VoiceLate(stop) => self.on_voice_late(stop).await,
            AuxEvent::DictationQuiet { id, news } => self.on_dictation_quiet(id, news).await,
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
            AuxEvent::Draft(number, view) => self.on_draft_drawn(number, view).await,
            AuxEvent::TestApp(number, news) => self.on_build_news(number, news).await,
            AuxEvent::LiveScreen(number, opened) => self.on_live_screen(number, opened).await,
            AuxEvent::CodeIsNewer(number) => self.on_newer_code(number).await,
            AuxEvent::CanDraw(number) => self.on_can_draw(number).await,
            AuxEvent::Site(number, news) => self.on_site_news(number, news).await,
            AuxEvent::SiteIdle(number) => self.on_site_idle(number).await,
            AuxEvent::OwnTasksGoOn => self.on_own_tasks_tick().await,
            AuxEvent::OwnTaskWakes(id) => self.on_own_task_wakes(&id).await,
            AuxEvent::OwnCheck { id, printed } => self.on_own_check(id, printed).await,
            event @ (AuxEvent::HarnessLoginUrl { .. }
            | AuxEvent::HarnessAsks { .. }
            | AuxEvent::HarnessLog(_)
            | AuxEvent::HarnessInstallFinished { .. }
            | AuxEvent::HarnessLoginFinished { .. }
            | AuxEvent::HarnessProbed { .. }
            | AuxEvent::HarnessModelsDiscovered { .. }
            | AuxEvent::HarnessPlan { .. }
            | AuxEvent::HarnessUpdateAvailable { .. }) => {
                self.on_harness_aux(event).await;
            }
        }
    }

    /// Apply one live model-discovery result (notice plus provider patch).
    async fn on_models_refreshed(
        &mut self,
        provider_id: String,
        result: Result<Listed, String>,
        quiet: bool,
    ) {
        match result {
            // An empty list would leave nothing to choose.
            Ok(listed) if listed.ids.is_empty() => log::warn!("{provider_id} lists no models"),
            Ok(Listed { ids, names }) => {
                let text = format!("{} models available", ids.len());
                let now = now_ms();
                let list = RemoteModels {
                    ids,
                    names,
                    at_ms: now,
                    asked_ms: now,
                };
                self.remote_models.insert(provider_id.clone(), list);
                self.conv(ConvCmd::SetMeta {
                    key: MODELS_META_KEY.to_owned(),
                    value: serde_json::to_string(&self.remote_models).ok(),
                });
                if !quiet {
                    self.emit_notice("models", true, text).await;
                }
                self.emit_provider_patch(&provider_id).await;
            }
            Err(err) if quiet => log::info!("models of {provider_id}: {err}"),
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
) -> Result<Listed, String> {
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
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let reason = crate::provider::extract_error_message(&body).map(|reason| {
            if key.is_empty() {
                reason
            } else {
                reason.replace(key, "***")
            }
        });
        return Err(reason.unwrap_or_else(|| format!("HTTP {}", status.as_u16())));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|err| err.without_url().to_string())?;
    let mut models = parse_model_ids(&value);
    match provider_id {
        // Anthropic lists the newest first.
        "anthropic" => {}
        "openai" => sort_by_age(&mut models, &value),
        "gemini" => models.sort_by(|a, b| b.cmp(a)),
        _ => models.sort(),
    }
    let all: Vec<String> = models.clone();
    models.retain(|id| can_chat(provider_id, id) && !is_dated_copy(id, &all));
    let mut seen = std::collections::HashSet::new();
    models.retain(|id| seen.insert(id.clone()));
    models.truncate(MAX_MODELS);
    let mut names = parse_model_names(&value);
    names.retain(|(id, _)| seen.contains(id));
    Ok(Listed { ids: models, names })
}

/// The names that Google and Anthropic give their models, by id.
fn parse_model_names(value: &Value) -> Vec<(String, String)> {
    let entries = value["models"].as_array().or(value["data"].as_array());
    let named = entries.into_iter().flatten().filter_map(|entry| {
        let id = entry["name"].as_str().or(entry["id"].as_str())?;
        let name = entry["displayName"]
            .as_str()
            .or(entry["display_name"].as_str())?;
        let id = id.strip_prefix("models/").unwrap_or(id);
        Some((id.to_owned(), name.trim().to_owned()))
    });
    named.collect()
}

/// Newest first, by the time each entry was made.
fn sort_by_age(models: &mut [String], value: &Value) {
    let made: HashMap<&str, i64> = value["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| Some((entry["id"].as_str()?, entry["created"].as_i64()?)))
        .collect();
    let age = |id: &String| std::cmp::Reverse(made.get(id.as_str()).copied().unwrap_or(0));
    models.sort_by_key(age);
}

/// Whether this is a model to chat with. OpenAI and Google list everything they have,
/// from picture makers to voices.
fn can_chat(provider_id: &str, id: &str) -> bool {
    const OTHER: [&str; 23] = [
        "image",
        "audio",
        "realtime",
        "live",
        "transcribe",
        "translate",
        "tts",
        "whisper",
        "embed",
        "moderation",
        "dall-e",
        "sora",
        "instruct",
        "search",
        "cyber",
        "rosalind",
        "babbage",
        "davinci",
        "omni",
        "robotics",
        "banana",
        "veo",
        "lyria",
    ];
    if !matches!(provider_id, "openai" | "gemini") {
        return true;
    }
    let made_for_chat = match provider_id {
        "openai" => ["gpt-", "o1", "o3", "o4", "chatgpt-"].as_slice(),
        _ => ["gemini-", "gemma-"].as_slice(),
    };
    made_for_chat.iter().any(|start| id.starts_with(start))
        && !OTHER.iter().any(|word| id.contains(word))
        && current_model(provider_id, id) == id
}

/// Whether `id` is `gpt-x-2026-05-07` while the list also has `gpt-x`.
fn is_dated_copy(id: &str, all: &[String]) -> bool {
    let Some((name, date)) = id
        .len()
        .checked_sub(11)
        .and_then(|at| id.split_at_checked(at))
    else {
        return false;
    };
    let is_date = date.bytes().enumerate().all(|(at, b)| {
        if matches!(at, 0 | 5 | 8) {
            b == b'-'
        } else {
            b.is_ascii_digit()
        }
    });
    is_date && all.iter().any(|other| other == name)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let named = serde_json::json!({"models": [
            {"name": "models/gemini-3.8-flash", "displayName": "Gemini 3.8 Flash"},
        ]});
        let flash = ("gemini-3.8-flash".to_owned(), "Gemini 3.8 Flash".to_owned());
        assert_eq!(parse_model_names(&named), vec![flash]);
        let named = serde_json::json!({"data": [
            {"id": "claude-opus-5-6", "display_name": "Claude Opus 5.6"},
            {"id": "no-name"},
        ]});
        let opus = ("claude-opus-5-6".to_owned(), "Claude Opus 5.6".to_owned());
        assert_eq!(parse_model_names(&named), vec![opus]);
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
    fn only_models_to_chat_with_are_listed_newest_first() {
        let entry = |id: &str, created: i64| serde_json::json!({"id": id, "created": created});
        let value = serde_json::json!({"data": [
            entry("gpt-6-luna", 10), entry("gpt-6-luna-2026-09-01", 10),
            entry("gpt-6.3-astra", 30), entry("gpt-realtime-2.1", 20),
            entry("text-embedding-3-small", 1), entry("gpt-image-2.6-flare", 25),
            entry("gpt-5", 5), entry("gpt-6-only-dated-2026-09-01", 9),
        ]});
        let mut models = parse_model_ids(&value);
        sort_by_age(&mut models, &value);
        let all = models.clone();
        models.retain(|id| can_chat("openai", id) && !is_dated_copy(id, &all));
        assert_eq!(
            models,
            ["gpt-6.3-astra", "gpt-6-luna", "gpt-6-only-dated-2026-09-01"]
        );
        for id in ["gemini-4-neon", "gemini-helium"] {
            assert!(can_chat("gemini", id), "{id}");
        }
        for id in [
            "gemini-live-1",
            "gemini-nano-banana-3",
            "gemini-2.5-pro",
            "veo-3",
        ] {
            assert!(!can_chat("gemini", id), "{id}");
        }
        assert!(
            can_chat("custom", "whatever-image"),
            "another service knows best"
        );
        assert!(!is_dated_copy("", &[]));
        assert!(!is_dated_copy("ێێێێێێ", &[]));
    }

    #[test]
    fn a_list_is_asked_for_once_a_day_and_not_again_right_after_a_failure() {
        let day = FRESH_MS;
        let mut list = RemoteModels::default();
        assert!(list.is_due(day));
        list.asked_ms = day;
        assert!(!list.is_due(day + RETRY_MS - 1));
        assert!(list.is_due(day + RETRY_MS));
        list.at_ms = day;
        assert!(!list.is_due(day + RETRY_MS));
        assert!(list.is_due(2 * day));
    }
}
