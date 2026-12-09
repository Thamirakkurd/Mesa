//! UI-side conversation model rebuilt from daemon snapshots and live deltas.
//!
//! This crate never opens SQLite itself: `mesa-runtime` owns the store and sends
//! authoritative snapshots plus deltas over the control lane. Every method here
//! is synchronous and cheap enough to run inside the 30 Hz coalescing loop.

use std::collections::HashMap;

use mesa_proto::{
    is_harness_provider, AppSnapshot, ChatMessage, ClientBody, GitResult, HarnessId, HarnessInfo,
    HarnessLog, HarnessState, MessagePage, MessageStatus, Notice, ProjectSummary, ProviderInfo,
    RootfsProgress, SessionSummary, StreamDelta, StreamFinished, ThinkingLevel, UpdateStatus,
};

use crate::bridge;
use crate::chat::StreamingDoc;

/// localStorage keys; only non-secret preferences live here.
pub const MODEL_PREF_KEY: &str = "mesa.model";
pub const THINKING_PREF_KEY: &str = "mesa.thinking";

const DEFAULT_PROVIDER: &str = "anthropic";
const DEFAULT_MODEL: &str = "claude-sonnet-5-5";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageView {
    pub msg: ChatMessage,
    pub doc: StreamingDoc,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSelection {
    pub provider_id: String,
    pub model_id: String,
}

/// One titled group in the top model/harness picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelGroup {
    pub provider_id: String,
    pub label: String,
    pub models: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AppModel {
    pub sessions: Vec<SessionSummary>,
    pub active_session_id: Option<String>,
    pub messages: Vec<MessageView>,
    pub has_more: bool,
    pub providers: Vec<ProviderInfo>,
    pub daemon_sha: String,
    pub selection: ModelSelection,
    pub thinking: ThinkingLevel,
    /// Latest transient non-secret notice (models, rootfs, git).
    pub notice: Option<Notice>,
    pub projects: Vec<ProjectSummary>,
    pub active_project_id: Option<String>,
    pub rootfs: RootfsProgress,
    pub has_git_pat: bool,
    pub git: Option<GitResult>,
    /// Non-secret updater state; never contains a path, URL or token.
    pub update: UpdateStatus,
    /// Non-secret harness status keyed by CLI id.
    pub harnesses: HashMap<HarnessId, HarnessInfo>,
    /// Bounded tail of sanitised harness console lines.
    pub harness_log: Vec<HarnessLog>,
    pub ready: bool,
}

impl AppModel {
    /// Restore the local, non-secret UI preferences before the first snapshot.
    pub fn from_prefs() -> Self {
        let mut model = Self::default();
        let pref = bridge::pref(MODEL_PREF_KEY);
        // Model ids may contain '/', so split on the first one only.
        let saved = pref
            .as_deref()
            .and_then(|value| value.split_once('/'))
            .filter(|(provider, model)| !provider.is_empty() && !model.is_empty());
        if let Some((provider_id, model_id)) = saved {
            model.selection = ModelSelection {
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
            };
        }
        if let Some(level) =
            bridge::pref(THINKING_PREF_KEY).and_then(|value| ThinkingLevel::parse(&value))
        {
            model.thinking = level;
        }
        model
    }

    /// Replace all state from an authoritative snapshot (attach or reattach).
    pub fn apply_snapshot(&mut self, snapshot: AppSnapshot) {
        let changed = self.active_session_id != snapshot.active_session_id;
        self.sessions = snapshot.sessions;
        self.active_session_id = snapshot.active_session_id;
        self.messages = snapshot.messages.into_iter().map(message_view).collect();
        self.has_more = snapshot.has_more_messages;
        self.providers = snapshot.providers;
        self.daemon_sha = snapshot.daemon_sha;
        self.projects = snapshot.projects;
        self.active_project_id = snapshot.active_project_id;
        self.rootfs = snapshot.rootfs;
        self.has_git_pat = snapshot.has_git_pat;
        self.update = snapshot.update;
        self.harnesses = snapshot
            .harnesses
            .into_iter()
            .map(|info| (info.id, info))
            .collect();
        if changed {
            if let Some(session) = self.active_session() {
                let provider_id = session.provider_id.clone();
                let model_id = session.model_id.clone();
                let thinking = session.thinking_level;
                self.selection = ModelSelection {
                    provider_id,
                    model_id,
                };
                self.thinking = thinking;
            }
        }
        // Keep a still-valid local selection on an unchanged session; on a
        // switch we adopt the session row first, then validate the choice.
        self.ensure_selection();
        self.ready = true;
    }

    /// Append a bounded, sanitised harness console line (last 200 lines).
    pub fn push_harness_log(&mut self, log: HarnessLog) {
        self.harness_log.push(log);
        if self.harness_log.len() > 200 {
            let excess = self.harness_log.len() - 200;
            self.harness_log.drain(..excess);
        }
    }

    /// Sessions belonging to the active project, or general chats when none.
    pub fn visible_sessions(&self) -> Vec<SessionSummary> {
        self.sessions
            .iter()
            .filter(|session| session.project_id.as_deref() == self.active_project_id.as_deref())
            .cloned()
            .collect()
    }

    /// Display name of the selected project, or "General".
    pub fn active_project_name(&self) -> String {
        self.projects
            .iter()
            .find(|project| Some(project.id.as_str()) == self.active_project_id.as_deref())
            .map(|project| project.name.clone())
            .unwrap_or_else(|| "General".to_owned())
    }

    /// Add a freshly persisted turn, ignoring duplicates and inactive sessions.
    pub fn apply_created(&mut self, msg: ChatMessage) {
        if self.active_session_id.as_deref() != Some(msg.session_id.as_str()) {
            return;
        }
        if self.messages.iter().any(|view| view.msg.id == msg.id) {
            return;
        }
        self.messages.push(message_view(msg));
    }

    /// Append one coalesced delta to the matching in-flight assistant turn.
    pub fn apply_delta(&mut self, delta: StreamDelta) {
        for view in &mut self.messages {
            if view.msg.id == delta.message_id && view.msg.session_id == delta.session_id {
                view.doc.push(&delta.text_delta);
                view.msg.content.push_str(&delta.text_delta);
                view.msg.thinking.push_str(&delta.thinking_delta);
                return;
            }
        }
    }

    /// Apply the final lifecycle event and flush any partial markdown tail.
    pub fn apply_finished(&mut self, finished: StreamFinished) {
        for view in &mut self.messages {
            if view.msg.id == finished.message_id && view.msg.session_id == finished.session_id {
                view.msg.status = finished.status;
                view.msg.error_text = finished.error_text;
                view.msg.input_tokens = finished.input_tokens;
                view.msg.output_tokens = finished.output_tokens;
                view.doc.finish();
                return;
            }
        }
    }

    /// Prepend a page of older messages for replay in the active session.
    pub fn apply_page(&mut self, page: MessagePage) {
        if self.active_session_id.as_deref() != Some(page.session_id.as_str()) {
            return;
        }
        self.has_more = page.has_more;
        let mut older: Vec<MessageView> = page
            .messages
            .into_iter()
            .filter(|msg| !self.messages.iter().any(|view| view.msg.id == msg.id))
            .map(message_view)
            .collect();
        if older.is_empty() {
            return;
        }
        older.extend(std::mem::take(&mut self.messages));
        self.messages = older;
    }

    /// Whether any visible turn is still streaming.
    pub fn is_generating(&self) -> bool {
        self.messages
            .iter()
            .any(|view| view.msg.status == MessageStatus::Streaming)
    }

    pub fn active_session(&self) -> Option<&SessionSummary> {
        let id = self.active_session_id.as_deref()?;
        self.sessions.iter().find(|session| session.id == id)
    }

    /// API providers first, then every ready hosted CLI harness.
    pub fn model_options(&self) -> Vec<ModelGroup> {
        let mut groups: Vec<ModelGroup> = self
            .providers
            .iter()
            .filter(|provider| provider.config.enabled)
            .filter_map(|provider| {
                let mut models: Vec<String> = Vec::new();
                let choices = std::iter::once(&provider.config.default_model)
                    .chain(provider.catalog_models.iter())
                    .chain(provider.config.custom_models.iter());
                for model in choices {
                    let model = model.trim();
                    if !model.is_empty() && !models.iter().any(|existing| existing == model) {
                        models.push(model.to_owned());
                    }
                }
                if models.is_empty() {
                    None
                } else {
                    Some(ModelGroup {
                        provider_id: provider.config.provider_id.clone(),
                        label: provider.config.display_name.clone(),
                        models,
                    })
                }
            })
            .collect();
        for id in [HarnessId::Agy, HarnessId::Claude] {
            let Some(info) = self.harnesses.get(&id) else {
                continue;
            };
            if info.state != HarnessState::Ready {
                continue;
            }
            let label = if info.id == HarnessId::Agy {
                "Antigravity CLI (agy)"
            } else {
                "Claude Code"
            };
            let mut models = if info.id == HarnessId::Claude {
                vec!["default", "sonnet", "opus", "haiku"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            } else {
                vec!["default".to_owned()]
            };
            let override_model = info.model_override.trim();
            if !override_model.is_empty() && !models.iter().any(|m| m == override_model) {
                models.push(override_model.to_owned());
            }
            groups.push(ModelGroup {
                provider_id: info.id.provider_id().to_owned(),
                label: label.to_owned(),
                models,
            });
        }
        groups
    }

    /// Whether a hosted harness owns the selected model id.
    pub fn is_harness_selected(&self) -> bool {
        is_harness_provider(&self.selection.provider_id)
    }

    /// Persist a model preference, adopt it immediately and update the active
    /// session row so the header and the provider invoked by the daemon agree.
    pub fn select_model(&mut self, provider_id: &str, model_id: &str) {
        self.selection = ModelSelection {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        };
        bridge::set_pref(MODEL_PREF_KEY, &format!("{provider_id}/{model_id}"));
        if let Some(session_id) = self.active_session_id.clone() {
            bridge::send_body(ClientBody::SetSessionModel {
                session_id,
                provider_id: provider_id.to_owned(),
                model_id: model_id.to_owned(),
                thinking_level: self.thinking,
            });
        }
    }

    /// Persist a thinking preference and mirror it onto the active session.
    pub fn set_thinking(&mut self, level: ThinkingLevel) {
        self.thinking = level;
        bridge::set_pref(THINKING_PREF_KEY, level.as_str());
        if let Some(session_id) = self.active_session_id.clone() {
            bridge::send_body(ClientBody::SetSessionModel {
                session_id,
                provider_id: self.selection.provider_id.clone(),
                model_id: self.selection.model_id.clone(),
                thinking_level: level,
            });
        }
    }

    /// Keep a still-valid preference, else pick the first keyed provider with a
    /// default model, else fall back to Anthropic's curated default.
    fn ensure_selection(&mut self) {
        let valid = self.model_options().iter().any(|group| {
            group.provider_id == self.selection.provider_id
                && group.models.contains(&self.selection.model_id)
        });
        if valid {
            return;
        }
        let keyed = self.providers.iter().find(|provider| {
            provider.config.enabled
                && provider.has_api_key
                && !provider.config.default_model.is_empty()
        });
        let (provider_id, model_id) = match keyed {
            Some(provider) => (
                provider.config.provider_id.clone(),
                provider.config.default_model.clone(),
            ),
            None => (DEFAULT_PROVIDER.to_owned(), DEFAULT_MODEL.to_owned()),
        };
        self.selection = ModelSelection {
            provider_id,
            model_id,
        };
    }
}

/// Completed turns render once; streaming turns keep a live markdown tail.
fn message_view(msg: ChatMessage) -> MessageView {
    let mut doc = StreamingDoc::default();
    doc.push(&msg.content);
    if msg.status != MessageStatus::Streaming {
        doc.finish();
    }
    MessageView { msg, doc }
}
