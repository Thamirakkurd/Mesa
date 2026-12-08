//! UI-side conversation model rebuilt from daemon snapshots and live deltas.
//!
//! This crate never opens SQLite itself: `mesa-runtime` owns the store and sends
//! authoritative snapshots plus deltas over the control lane. Every method here
//! is synchronous and cheap enough to run inside the 30 Hz coalescing loop.

use mesa_proto::{
    AppSnapshot, ChatMessage, MessagePage, MessageStatus, ProviderInfo, SessionSummary,
    StreamDelta, StreamFinished, ThinkingLevel,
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
        if let Some(level) = bridge::pref(THINKING_PREF_KEY)
            .and_then(|value| ThinkingLevel::parse(&value))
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
        if !changed {
            self.ensure_selection();
        } else if let Some(session) = self.active_session() {
            let provider_id = session.provider_id.clone();
            let model_id = session.model_id.clone();
            let thinking = session.thinking_level;
            self.selection = ModelSelection {
                provider_id,
                model_id,
            };
            self.thinking = thinking;
        }
        self.ready = true;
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

    /// Enabled providers with their deduplicated, non-empty model choices.
    pub fn model_options(&self) -> Vec<(ProviderInfo, Vec<String>)> {
        self.providers
            .iter()
            .filter(|provider| provider.config.enabled)
            .filter_map(|provider| {
                let mut models: Vec<String> = Vec::new();
                let choices = std::iter::once(&provider.config.default_model)
                    .chain(provider.catalog_models.iter())
                    .chain(provider.config.custom_models.iter());
                for model in choices {
                    if !model.is_empty() && !models.iter().any(|existing| existing == model) {
                        models.push(model.clone());
                    }
                }
                if models.is_empty() {
                    None
                } else {
                    Some((provider.clone(), models))
                }
            })
            .collect()
    }

    /// Persist a model preference and adopt it immediately.
    pub fn select_model(&mut self, provider_id: &str, model_id: &str) {
        self.selection = ModelSelection {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        };
        bridge::set_pref(MODEL_PREF_KEY, &format!("{provider_id}/{model_id}"));
    }

    /// Persist a thinking preference and adopt it immediately.
    pub fn set_thinking(&mut self, level: ThinkingLevel) {
        self.thinking = level;
        bridge::set_pref(THINKING_PREF_KEY, level.as_str());
    }

    /// Keep a still-valid preference, else pick the first keyed provider with a
    /// default model, else fall back to Anthropic's curated default.
    fn ensure_selection(&mut self) {
        let valid = self.model_options().iter().any(|(provider, models)| {
            provider.config.provider_id == self.selection.provider_id
                && models.iter().any(|model| *model == self.selection.model_id)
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
