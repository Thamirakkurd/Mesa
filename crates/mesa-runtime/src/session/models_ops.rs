//! Background model refresh for providers with a `/models` endpoint.
//!
//! Network work runs in a spawned task; only the parsed, non-secret id list is
//! returned to the actor through [`AuxEvent`].
//!
//! Four lists stay apart:
//! - the bundled defaults (`provider::catalog_models`), used when no remote
//!   catalog applies to the provider's current endpoint;
//! - the remote catalog: the last successful refresh of one provider, stored
//!   in `app_meta` under [`REMOTE_CATALOG_META_KEY`] with a fingerprint of the
//!   endpoint it came from (never the URL or the key);
//! - manual ids in `provider_configs.custom_models`, which a refresh never
//!   writes, so a removed remote id can never turn into a manual one;
//! - saved selections (default and session models), which a refresh never
//!   rewrites.
//!
//! A refresh replaces only the remote catalog, and only after a successful,
//! non-empty response to the request that is still current. Errors, rate
//! limits, invalid and empty responses keep the last good catalog.
//!
//! The save is decided on the writer thread ([`commit_refresh`]): it reads the
//! stored catalogs, folds one result and writes the row, and answers with a
//! [`RefreshOutcome`]. The actor reports success only after that answer, so an
//! unreadable or rejected write is never announced as saved, and an unreadable
//! stored value is never overwritten.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use mesa_core::{ConversationStore, StoreError};
use mesa_proto::DaemonBody;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::{AuxEvent, Session};
use crate::conv_writer::{ConvCmd, RefreshOutcome};
use crate::generation::build_client;
use crate::provider::{opencode_base, opencode_session_uuid};

/// Upper bound on model ids kept from one refresh response.
const MAX_MODELS: usize = 200;

/// `app_meta` key holding every provider's remote catalog as one JSON object.
pub(super) const REMOTE_CATALOG_META_KEY: &str = "remote_model_catalogs";

/// Notice when the writer did not answer a refresh save.
const UNAVAILABLE_TEXT: &str = "Model list not saved: writer unavailable; the last list is kept";

/// Notice when SQLite refused the catalog write.
const REJECTED_TEXT: &str =
    "Model list not saved: the database rejected the write; the last list is kept";

/// The last successful refresh of one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RemoteCatalog {
    /// [`endpoint_key`] of the endpoint the ids came from.
    pub(super) endpoint: String,
    pub(super) models: Vec<String>,
}

/// Remote catalogs by provider id.
pub(super) type RemoteCatalogs = BTreeMap<String, RemoteCatalog>;

/// Why the stored catalogs could not be used. Absent data is not an error: it
/// reads as no catalogs. The variants carry no stored content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatalogLoadError {
    /// The metadata read itself failed.
    Read,
    /// The stored value is not a catalog document.
    Decode,
}

impl fmt::Display for CatalogLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read => f.write_str("could not be read"),
            Self::Decode => f.write_str("are unreadable"),
        }
    }
}

/// The one `app_meta` read and write the catalog needs. The real store
/// implements it; a test store can fail either call on purpose.
pub(crate) trait CatalogMeta {
    fn read_meta(&self, key: &str) -> Result<Option<String>, StoreError>;
    fn write_meta(&mut self, key: &str, value: Option<&str>) -> Result<(), StoreError>;
}

impl<S: ConversationStore> CatalogMeta for S {
    fn read_meta(&self, key: &str) -> Result<Option<String>, StoreError> {
        self.get_meta(key)
    }

    fn write_meta(&mut self, key: &str, value: Option<&str>) -> Result<(), StoreError> {
        self.set_meta(key, value)
    }
}

/// Which refresh request is current for each provider. A response to any
/// other request is obsolete: a newer refresh, or a configuration change,
/// superseded it.
#[derive(Debug, Default)]
pub(super) struct RefreshGuard {
    current: HashMap<String, u64>,
}

impl RefreshGuard {
    /// Start a request for `provider_id`, superseding any still in flight.
    pub(super) fn begin(&mut self, provider_id: &str) -> u64 {
        let next = self.current.get(provider_id).copied().unwrap_or(0) + 1;
        self.current.insert(provider_id.to_owned(), next);
        next
    }

    /// Make every in-flight request for `provider_id` obsolete, as a
    /// configuration change does.
    pub(super) fn supersede(&mut self, provider_id: &str) {
        self.begin(provider_id);
    }

    pub(super) fn is_current(&self, provider_id: &str, request: u64) -> bool {
        self.current.get(provider_id) == Some(&request)
    }
}

impl Session {
    /// Fetch a provider's model list off the actor thread.
    pub(super) async fn refresh_models(&mut self, provider_id: String) {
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
        let endpoint = endpoint_key(&provider_id, &config.base_url);
        let key = self.shared.provider_key(&provider_id).unwrap_or_default();
        let request = self.refresh_guard.begin(&provider_id);
        let tx = self.aux_tx.clone();
        let provider = provider_id.clone();
        tokio::spawn(async move {
            let client = build_client();
            let result = fetch_models(&client, &url, &provider, &key).await;
            let _ = tx.send(AuxEvent::ModelsRefreshed {
                provider_id: provider,
                request,
                endpoint,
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
                request,
                endpoint,
                result,
            } => {
                self.on_models_refreshed(provider_id, request, endpoint, result)
                    .await;
            }
            AuxEvent::RootfsProgress(progress) => {
                self.on_rootfs_progress(progress).await;
            }
            AuxEvent::ToolchainDone { ok, text } => {
                self.emit_notice("toolchain", ok, text).await;
            }
            AuxEvent::GitResult(result) => {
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
            AuxEvent::SpeechProbed { probe, outcome } => {
                self.on_speech_probed(probe, *outcome).await;
            }
            AuxEvent::SpeechProgress { job, done, total } => {
                self.on_speech_progress(job, done, total).await;
            }
            AuxEvent::SpeechInstalled { job, result } => {
                self.on_speech_installed(job, result).await;
            }
            AuxEvent::VoiceTranscribed(result) => {
                self.on_voice_transcribed(result).await;
            }
            AuxEvent::LocalLlmUpdated(status) => {
                self.on_local_llm_updated(status).await;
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
            AuxEvent::PilotReturned { hold, result } => {
                self.on_pilot_returned(hold, result).await;
            }
            AuxEvent::PilotLiveFinished { run_id, outcome } => {
                self.on_pilot_live_finished(run_id, outcome).await;
            }
            AuxEvent::PilotSessionView { run_id, view } => {
                self.on_pilot_session_view(run_id, view).await;
            }
            AuxEvent::PilotSessionEnded { run_id, end } => {
                self.on_pilot_session_ended(run_id, end).await;
            }
            AuxEvent::PilotUtterance {
                run_id,
                id,
                generation,
                result,
            } => {
                self.on_pilot_utterance(run_id, id, generation, result)
                    .await;
            }
            AuxEvent::AssistantDeadline { invocation, token } => {
                self.on_assistant_deadline(&invocation, token);
            }
            AuxEvent::AssistantHeard {
                invocation,
                capture,
                result,
            } => {
                self.on_assistant_heard(&invocation, capture, result).await;
            }
            AuxEvent::Agent { run, event } => self.on_agent_event(run, event).await,
            AuxEvent::VoiceTestUtterance { id, capped, result } => {
                self.on_voice_test_utterance(id, capped, result).await;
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

    /// Fold one live model-discovery result into the stored remote catalog.
    /// A response superseded by a newer request or a configuration change,
    /// or for an endpoint the provider no longer uses, is dropped silently.
    async fn on_models_refreshed(
        &mut self,
        provider_id: String,
        request: u64,
        endpoint: String,
        result: Result<Vec<String>, String>,
    ) {
        if !self.refresh_guard.is_current(&provider_id, request) {
            return;
        }
        let Some(config) = self.load_provider_config(&provider_id).await else {
            return;
        };
        if endpoint_key(&provider_id, &config.base_url) != endpoint {
            return;
        }
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::CommitModelRefresh {
            provider_id: provider_id.clone(),
            endpoint,
            result,
            reply,
        });
        // Only the writer's answer decides the notice. A saved list is
        // reported after its write returned, never before.
        let outcome = receiver.await.unwrap_or_else(|_| RefreshOutcome::Unsaved {
            text: UNAVAILABLE_TEXT.to_owned(),
        });
        match outcome {
            RefreshOutcome::Saved { text } => {
                self.emit_notice("models", true, text).await;
                self.emit_provider_patch(&provider_id).await;
            }
            RefreshOutcome::Kept { text } | RefreshOutcome::Unsaved { text } => {
                self.emit_notice("models", false, text).await;
            }
        }
    }

    /// The remote catalogs for display. An absent value reads as none. An
    /// unreadable one is logged and also reads as none, so the bundled
    /// defaults are shown. Saving never uses this path.
    pub(super) async fn load_remote_catalogs(&self) -> RemoteCatalogs {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetMeta {
            key: REMOTE_CATALOG_META_KEY.to_owned(),
            reply,
        });
        match receiver.await {
            Ok(Ok(raw)) => parse_remote_catalogs(raw.as_deref()).unwrap_or_else(|err| {
                log::warn!("remote model catalogs {err}; the bundled list is shown");
                RemoteCatalogs::new()
            }),
            Ok(Err(err)) => {
                log::error!("remote model catalog read failed: {err}");
                RemoteCatalogs::new()
            }
            Err(_) => RemoteCatalogs::new(),
        }
    }
}

/// Fingerprint of the models endpoint a catalog came from. It is a hash, so
/// neither the base URL (which may carry credentials) nor its path is stored.
pub(super) fn endpoint_key(provider_id: &str, base_url: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(models_url(provider_id, base_url).as_bytes());
    let digest = hasher.finalize();
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The remote ids for a provider, when they came from the endpoint the
/// provider is configured with now. `None` means the bundled defaults apply.
pub(super) fn live_remote_models(
    catalogs: &RemoteCatalogs,
    provider_id: &str,
    base_url: &str,
) -> Option<Vec<String>> {
    let catalog = catalogs.get(provider_id)?;
    (catalog.endpoint == endpoint_key(provider_id, base_url) && !catalog.models.is_empty())
        .then(|| catalog.models.clone())
}

/// The stored catalogs after one refresh, with the notice that reports it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Folded {
    pub(super) catalogs: RemoteCatalogs,
    pub(super) ok: bool,
    pub(super) text: String,
}

/// Fold one refresh result into the catalogs. Only a successful, non-empty
/// response replaces this provider's remote list. Anything else keeps the
/// last good list, and other providers' entries are never touched.
pub(super) fn fold_refresh(
    mut catalogs: RemoteCatalogs,
    provider_id: &str,
    endpoint: &str,
    result: Result<Vec<String>, String>,
) -> Folded {
    match result {
        Ok(models) if !models.is_empty() => {
            let text = format!("{} models available", models.len());
            catalogs.insert(
                provider_id.to_owned(),
                RemoteCatalog {
                    endpoint: endpoint.to_owned(),
                    models,
                },
            );
            Folded {
                catalogs,
                ok: true,
                text,
            }
        }
        Ok(_) => Folded {
            catalogs,
            ok: false,
            text: "Model refresh failed: the response listed no models; the last list is kept"
                .to_owned(),
        },
        Err(err) => Folded {
            catalogs,
            ok: false,
            text: format!("Model refresh failed: {err}; the last list is kept"),
        },
    }
}

/// JSON for the `app_meta` value. It holds only ids and endpoint fingerprints.
pub(super) fn encode_remote_catalogs(catalogs: &RemoteCatalogs) -> String {
    serde_json::to_string(catalogs).unwrap_or_else(|_| "{}".to_owned())
}

/// Decode the stored value. Absent data is an empty map; a value that is not
/// a catalog document is an error, never an empty map.
pub(super) fn parse_remote_catalogs(raw: Option<&str>) -> Result<RemoteCatalogs, CatalogLoadError> {
    let Some(raw) = raw else {
        return Ok(RemoteCatalogs::new());
    };
    // The decoder's message carries positions, never the stored text.
    serde_json::from_str(raw).map_err(|_| CatalogLoadError::Decode)
}

/// Read the stored catalogs on the writer. A failed read and an undecodable
/// value are both errors, so the caller can tell them from absent data.
pub(super) fn read_remote_catalogs<M: CatalogMeta>(
    meta: &M,
) -> Result<RemoteCatalogs, CatalogLoadError> {
    match meta.read_meta(REMOTE_CATALOG_META_KEY) {
        Ok(raw) => parse_remote_catalogs(raw.as_deref()),
        Err(err) => {
            log::error!("remote model catalog read failed: {err}");
            Err(CatalogLoadError::Read)
        }
    }
}

/// Decide one refresh and save it, on the writer thread. Only a successful,
/// non-empty response is saved, and it replaces this provider's list only.
/// The stored catalogs are read first; when that fails, nothing is written, so
/// a value that cannot be read is never overwritten.
pub(crate) fn commit_refresh<M: CatalogMeta>(
    meta: &mut M,
    provider_id: &str,
    endpoint: &str,
    result: Result<Vec<String>, String>,
) -> RefreshOutcome {
    let succeeded = matches!(&result, Ok(models) if !models.is_empty());
    if !succeeded {
        let folded = fold_refresh(RemoteCatalogs::new(), provider_id, endpoint, result);
        return RefreshOutcome::Kept { text: folded.text };
    }
    let prior = match read_remote_catalogs(meta) {
        Ok(prior) => prior,
        Err(err) => {
            let text = format!("Model list not saved: the stored catalogs {err}");
            return RefreshOutcome::Unsaved { text };
        }
    };
    let folded = fold_refresh(prior, provider_id, endpoint, result);
    let raw = encode_remote_catalogs(&folded.catalogs);
    match meta.write_meta(REMOTE_CATALOG_META_KEY, Some(&raw)) {
        Ok(()) => RefreshOutcome::Saved { text: folded.text },
        Err(err) => {
            log::error!("remote model catalog write rejected: {err}");
            RefreshOutcome::Unsaved {
                text: REJECTED_TEXT.to_owned(),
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
        let code = response.status().as_u16();
        return Err(if code == 429 {
            "HTTP 429 (rate limited)".to_owned()
        } else {
            format!("HTTP {code}")
        });
    }
    let value: Value = response
        .json()
        .await
        .map_err(|err| err.without_url().to_string())?;
    Ok(normalize_ids(parse_model_ids(&value)))
}

/// Trimmed, non-empty, sorted and deduplicated ids, bounded to [`MAX_MODELS`].
pub(super) fn normalize_ids(ids: Vec<String>) -> Vec<String> {
    let mut models: Vec<String> = ids
        .into_iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect();
    models.sort();
    models.dedup();
    models.truncate(MAX_MODELS);
    models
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
    use mesa_core::{ConversationStore, SqliteStore, StoreError};

    use super::{
        commit_refresh, encode_remote_catalogs, endpoint_key, fold_refresh, live_remote_models,
        models_url, normalize_ids, opencode_base, parse_model_ids, parse_remote_catalogs,
        read_remote_catalogs, CatalogLoadError, CatalogMeta, RefreshGuard, RemoteCatalogs,
        REMOTE_CATALOG_META_KEY,
    };
    use crate::conv_writer::RefreshOutcome;

    const OPENCODE: &str = "https://opencode.ai/zen/go";
    const ANTHROPIC: &str = "https://api.anthropic.com";

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn saved(outcome: &RefreshOutcome) -> bool {
        matches!(outcome, RefreshOutcome::Saved { .. })
    }

    /// Make SQLite refuse every write to the catalog row, as a full or locked
    /// database would, or lift that refusal. The store under test is not
    /// changed; only the trigger on `app_meta` is.
    fn reject_catalog_writes(path: &std::path::Path, reject: bool) {
        let conn = rusqlite::Connection::open(path).expect("open the database directly");
        let sql = if reject {
            "CREATE TRIGGER IF NOT EXISTS reject_catalog_insert BEFORE INSERT ON app_meta \
             WHEN NEW.key = 'remote_model_catalogs' BEGIN SELECT RAISE(ABORT, 'rejected'); END; \
             CREATE TRIGGER IF NOT EXISTS reject_catalog_update BEFORE UPDATE ON app_meta \
             WHEN NEW.key = 'remote_model_catalogs' BEGIN SELECT RAISE(ABORT, 'rejected'); END;"
        } else {
            "DROP TRIGGER IF EXISTS reject_catalog_insert; \
             DROP TRIGGER IF EXISTS reject_catalog_update;"
        };
        conn.execute_batch(sql).expect("change the write trigger");
    }

    /// A metadata store whose reads fail. Writes are counted, so a test can
    /// show that an unreadable load never reached the write.
    #[derive(Default)]
    struct FailingReads {
        writes: usize,
    }

    impl CatalogMeta for FailingReads {
        fn read_meta(&self, _key: &str) -> Result<Option<String>, StoreError> {
            Err(StoreError::Corrupt("injected read failure".to_owned()))
        }

        fn write_meta(&mut self, _key: &str, _value: Option<&str>) -> Result<(), StoreError> {
            self.writes += 1;
            Ok(())
        }
    }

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
    fn two_refreshes_replace_the_remote_list_and_drop_removed_ids() {
        let endpoint = endpoint_key("opencode", OPENCODE);
        let first = fold_refresh(
            RemoteCatalogs::new(),
            "opencode",
            &endpoint,
            Ok(ids(&["a", "b", "c"])),
        );
        assert!(first.ok);
        let second = fold_refresh(first.catalogs, "opencode", &endpoint, Ok(ids(&["b", "d"])));
        assert!(second.ok);
        // `a` and `c` were removed upstream: they are gone, not kept as manual ids.
        assert_eq!(
            live_remote_models(&second.catalogs, "opencode", OPENCODE),
            Some(ids(&["b", "d"]))
        );
    }

    #[test]
    fn duplicates_and_blank_ids_are_dropped_before_storing() {
        assert_eq!(
            normalize_ids(ids(&[" b ", "a", "b", "", "  ", "a"])),
            ids(&["a", "b"])
        );
        let document = serde_json::json!({"data": [{"id": "x"}, {"id": "x"}, {"id": "y"}]});
        assert_eq!(normalize_ids(parse_model_ids(&document)), ids(&["x", "y"]));
    }

    #[test]
    fn errors_rate_limits_and_empty_responses_keep_the_last_good_list() {
        let endpoint = endpoint_key("opencode", OPENCODE);
        let good = fold_refresh(
            RemoteCatalogs::new(),
            "opencode",
            &endpoint,
            Ok(ids(&["a"])),
        )
        .catalogs;
        for result in [
            Err("HTTP 429 (rate limited)".to_owned()),
            Err("HTTP 500".to_owned()),
            Err("connection reset".to_owned()),
            Ok(Vec::new()),
        ] {
            let folded = fold_refresh(good.clone(), "opencode", &endpoint, result);
            assert!(!folded.ok);
            assert_eq!(folded.catalogs, good);
            assert!(
                folded.text.contains("the last list is kept"),
                "{}",
                folded.text
            );
        }
    }

    #[test]
    fn an_invalid_response_shape_reads_as_empty_and_keeps_the_list() {
        let endpoint = endpoint_key("opencode", OPENCODE);
        let error_body = serde_json::json!({"error": {"message": "unauthorized"}});
        let parsed = normalize_ids(parse_model_ids(&error_body));
        assert!(parsed.is_empty());
        let good = fold_refresh(
            RemoteCatalogs::new(),
            "opencode",
            &endpoint,
            Ok(ids(&["a"])),
        )
        .catalogs;
        let folded = fold_refresh(good.clone(), "opencode", &endpoint, Ok(parsed));
        assert!(!folded.ok);
        assert_eq!(folded.catalogs, good);
    }

    #[test]
    fn obsolete_requests_are_superseded_by_newer_ones_and_config_changes() {
        let mut guard = RefreshGuard::default();
        let first = guard.begin("opencode");
        let second = guard.begin("opencode");
        assert!(!guard.is_current("opencode", first));
        assert!(guard.is_current("opencode", second));
        guard.supersede("opencode");
        assert!(!guard.is_current("opencode", second));
        // Providers are independent: another provider's request is unaffected.
        let other = guard.begin("anthropic");
        assert!(guard.is_current("anthropic", other));
    }

    #[test]
    fn restart_keeps_the_catalog_without_the_url_and_a_new_endpoint_falls_back() {
        let endpoint = endpoint_key("opencode", OPENCODE);
        let catalogs = fold_refresh(
            RemoteCatalogs::new(),
            "opencode",
            &endpoint,
            Ok(ids(&["a", "b"])),
        )
        .catalogs;
        let raw = encode_remote_catalogs(&catalogs);
        assert!(!raw.contains("opencode.ai"), "{raw}");
        let restored = parse_remote_catalogs(Some(raw.as_str())).expect("stored catalog decodes");
        assert_eq!(restored, catalogs);
        assert_eq!(
            live_remote_models(&restored, "opencode", OPENCODE),
            Some(ids(&["a", "b"]))
        );
        // A different base URL is a different endpoint: no remote list applies.
        assert_eq!(
            live_remote_models(&restored, "opencode", "https://example.test/zen/go"),
            None
        );
        assert_eq!(
            parse_remote_catalogs(Some("not json")),
            Err(CatalogLoadError::Decode)
        );
        assert_eq!(parse_remote_catalogs(None), Ok(RemoteCatalogs::new()));
    }

    #[test]
    fn a_catalog_never_leaks_into_another_provider() {
        let endpoint = endpoint_key("opencode", OPENCODE);
        let catalogs = fold_refresh(
            RemoteCatalogs::new(),
            "opencode",
            &endpoint,
            Ok(ids(&["a"])),
        )
        .catalogs;
        assert_eq!(
            live_remote_models(&catalogs, "anthropic", "https://api.anthropic.com"),
            None
        );
    }

    /// A file-backed store, opened the way the daemon opens it.
    fn open_at(path: &std::path::Path) -> SqliteStore {
        SqliteStore::open(path).expect("open the store")
    }

    #[test]
    fn two_providers_persist_separately_and_survive_a_reopen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mesa.db");
        let mut store = open_at(&path);
        let oc = endpoint_key("opencode", OPENCODE);
        let an = endpoint_key("anthropic", ANTHROPIC);
        let first = commit_refresh(&mut store, "opencode", &oc, Ok(ids(&["oc-a", "oc-b"])));
        assert!(saved(&first));
        let second = commit_refresh(&mut store, "anthropic", &an, Ok(ids(&["claude-x"])));
        assert!(saved(&second));
        drop(store);

        let reopened = open_at(&path);
        let catalogs = read_remote_catalogs(&reopened).expect("the saved catalogs read back");
        assert_eq!(
            live_remote_models(&catalogs, "opencode", OPENCODE),
            Some(ids(&["oc-a", "oc-b"]))
        );
        assert_eq!(
            live_remote_models(&catalogs, "anthropic", ANTHROPIC),
            Some(ids(&["claude-x"]))
        );
    }

    #[test]
    fn a_rejected_write_is_reported_unsaved_and_a_retry_saves() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mesa.db");
        let mut store = open_at(&path);
        let oc = endpoint_key("opencode", OPENCODE);
        let an = endpoint_key("anthropic", ANTHROPIC);
        assert!(saved(&commit_refresh(
            &mut store,
            "opencode",
            &oc,
            Ok(ids(&["oc-a"]))
        )));

        reject_catalog_writes(&path, true);
        let rejected = commit_refresh(&mut store, "anthropic", &an, Ok(ids(&["claude-x"])));
        let RefreshOutcome::Unsaved { text } = &rejected else {
            panic!("a rejected write must not report saved: {rejected:?}");
        };
        assert!(text.contains("rejected"), "{text}");
        reject_catalog_writes(&path, false);

        // The rejected save left the stored row as it was.
        let catalogs = read_remote_catalogs(&store).expect("still readable");
        assert!(live_remote_models(&catalogs, "anthropic", ANTHROPIC).is_none());
        assert_eq!(
            live_remote_models(&catalogs, "opencode", OPENCODE),
            Some(ids(&["oc-a"]))
        );

        // The retry saves, and the other provider is still there.
        let retry = commit_refresh(&mut store, "anthropic", &an, Ok(ids(&["claude-x"])));
        assert!(saved(&retry));
        let catalogs = read_remote_catalogs(&store).expect("readable after the retry");
        assert_eq!(
            live_remote_models(&catalogs, "opencode", OPENCODE),
            Some(ids(&["oc-a"]))
        );
        assert_eq!(
            live_remote_models(&catalogs, "anthropic", ANTHROPIC),
            Some(ids(&["claude-x"]))
        );
    }

    #[test]
    fn an_undecodable_catalog_is_never_overwritten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mesa.db");
        let mut store = open_at(&path);
        let oc = endpoint_key("opencode", OPENCODE);
        let an = endpoint_key("anthropic", ANTHROPIC);
        assert!(saved(&commit_refresh(
            &mut store,
            "opencode",
            &oc,
            Ok(ids(&["oc-a"]))
        )));
        store
            .set_meta(REMOTE_CATALOG_META_KEY, Some("{not a catalog"))
            .expect("write the corrupt value");

        let outcome = commit_refresh(&mut store, "anthropic", &an, Ok(ids(&["claude-x"])));
        let RefreshOutcome::Unsaved { text } = &outcome else {
            panic!("an undecodable catalog must not report saved: {outcome:?}");
        };
        assert!(text.contains("are unreadable"), "{text}");
        let raw = store.get_meta(REMOTE_CATALOG_META_KEY).expect("read");
        assert_eq!(raw, Some("{not a catalog".to_owned()));
    }

    #[test]
    fn a_failed_read_writes_nothing() {
        let mut meta = FailingReads::default();
        let an = endpoint_key("anthropic", ANTHROPIC);
        let outcome = commit_refresh(&mut meta, "anthropic", &an, Ok(ids(&["claude-x"])));
        let RefreshOutcome::Unsaved { text } = &outcome else {
            panic!("an unreadable load must not report saved: {outcome:?}");
        };
        assert!(text.contains("could not be read"), "{text}");
        assert_eq!(
            meta.writes, 0,
            "an unreadable load must not reach the write"
        );
    }

    #[test]
    fn a_failed_response_leaves_the_stored_row_untouched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mesa.db");
        let mut store = open_at(&path);
        let oc = endpoint_key("opencode", OPENCODE);
        assert!(saved(&commit_refresh(
            &mut store,
            "opencode",
            &oc,
            Ok(ids(&["oc-a"]))
        )));
        let before = store.get_meta(REMOTE_CATALOG_META_KEY).expect("read");
        let outcome = commit_refresh(
            &mut store,
            "opencode",
            &oc,
            Err("HTTP 429 (rate limited)".to_owned()),
        );
        assert!(
            matches!(outcome, RefreshOutcome::Kept { .. }),
            "{outcome:?}"
        );
        assert_eq!(
            store.get_meta(REMOTE_CATALOG_META_KEY).expect("read"),
            before
        );
    }
}
