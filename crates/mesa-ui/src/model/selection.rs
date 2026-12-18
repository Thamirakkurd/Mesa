//! Providers, harnesses, model options and selection labels.

use super::*;

/// Whether a model id names a non-chat model: an embedding, a reranker, a
/// moderation, speech-to-text or image-generation model. Matched on the bare
/// id, so `vendor/...` prefixes count.
pub fn is_non_chat_model(id: &str) -> bool {
    let lowered = id.trim().to_ascii_lowercase();
    let name = lowered.rsplit('/').next().unwrap_or("");
    name.contains("embedding")
        || name.contains("rerank")
        || name.contains("moderation")
        || name.contains("whisper")
        || name.contains("dall-e")
}

/// Effort variants offered for Claude Code Orchestrator roles.
const CLAUDE_ROLE_EFFORTS: [(&str, &str); 4] = [
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "XHigh"),
];

impl AppModel {
    /// API providers first, then every installed hosted CLI harness.
    pub fn model_options(&self) -> Vec<ModelGroup> {
        let mut groups: Vec<ModelGroup> = self
            .providers
            .iter()
            .filter(|provider| provider.config.enabled)
            // Only offer providers the user can actually call: a provider
            // needing a key that has none must never appear as a selectable
            // (or auto-selected) model — that was the Table/Orchestrator
            // "No API key set for Anthropic" dead end. Local-GGUF and
            // custom endpoints need no key.
            .filter(|provider| {
                !mesa_proto::provider_needs_api_key(&provider.config.provider_id)
                    || provider.has_api_key
            })
            .filter_map(|provider| {
                let mut models: Vec<String> = Vec::new();
                // Non-chat ids never reach the chat choices. That covers the
                // saved default too: it is still stored and editable in the
                // provider settings, but it is not offered for chat, roles or
                // automatic fallback. Nothing is deleted.
                let choices = std::iter::once(&provider.config.default_model)
                    .chain(provider.catalog_models.iter())
                    .chain(provider.config.custom_models.iter())
                    .filter(|id| !is_non_chat_model(id.as_str()));
                for model in choices {
                    let model = model.trim();
                    if !model.is_empty() && !models.iter().any(|existing| existing == model) {
                        models.push(model.to_owned());
                    }
                }
                if models.is_empty() {
                    None
                } else {
                    // The local GGUF runtime is metered at exactly $0 and
                    // always available offline; say so in the picker.
                    let tag = (provider.config.provider_id == mesa_proto::LOCAL_GGUF_PROVIDER_ID)
                        .then(|| "Local · $0".to_owned());
                    Some(ModelGroup {
                        provider_id: provider.config.provider_id.clone(),
                        label: provider.config.display_name.clone(),
                        models,
                        tag,
                    })
                }
            })
            .collect();
        for id in [HarnessId::Agy, HarnessId::Claude, HarnessId::Deepseek] {
            let Some(info) = self.harnesses.get(&id) else {
                continue;
            };
            if !info.in_model_picker() {
                continue;
            }
            groups.push(ModelGroup {
                provider_id: info.id.provider_id().to_owned(),
                label: info.id.picker_label().to_owned(),
                models: info.picker_models(),
                tag: info.picker_tag().map(str::to_owned),
            });
        }
        groups
    }

    /// Flat `(value, label)` options for the Orchestrator role pickers.
    ///
    /// Sourced from [`Self::model_options`] — the same list the header model
    /// picker shows — so every enabled API provider model and every model of
    /// an installed, picker-visible harness (grouped `agy` slugs included)
    /// is routable, instead of the pickers collapsing to just the Default
    /// row. Values encode `<provider_id>::<model_id>` so a role can route
    /// across providers; the empty value is the Default row.
    pub fn role_model_options(&self) -> Vec<(String, String)> {
        let mut options: Vec<(String, String)> =
            vec![(String::new(), "Default (active chat model)".to_owned())];
        for group in self.model_options() {
            let discovered: &[mesa_proto::HarnessModelEntry] = HarnessId::parse(&group.provider_id)
                .and_then(|id| self.harnesses.get(&id))
                .map(|info| info.discovered_models.as_slice())
                .unwrap_or(&[]);
            for model in &group.models {
                let label = if discovered.is_empty() {
                    model.clone()
                } else {
                    format_harness_model_label(discovered, model)
                };
                let value = format!("{}::{model}", group.provider_id);
                if !options.iter().any(|(existing, _)| existing == &value) {
                    options.push((value.clone(), format!("{} · {label}", group.label)));
                }
                // Claude Code takes effort as a flag, not a model variant:
                // offer `<model>@<level>` slugs the runtime splits into
                // `--effort <level>`.
                if HarnessId::parse(&group.provider_id) == Some(HarnessId::Claude) {
                    for (level, name) in CLAUDE_ROLE_EFFORTS {
                        options.push((
                            format!("{value}@{level}"),
                            format!("{} · {label} · {name}", group.label),
                        ));
                    }
                }
            }
        }
        options
    }

    /// Map a stored role slug to the picker option value that displays it.
    ///
    /// An encoded `<provider_id>::<model_id>` value passes through. A bare
    /// legacy slug (rows written before encoding existed) resolves exactly
    /// like the runtime resolves it: against the active chat provider first,
    /// then against any provider offering that model. Unmatched slugs pass
    /// through so the picker can show them verbatim instead of silently
    /// falling back to Default.
    pub fn resolve_role_value(&self, stored: &str) -> String {
        let stored = stored.trim();
        if stored.is_empty() || stored.contains("::") {
            return stored.to_owned();
        }
        let options = self.role_model_options();
        let own = format!("{}::{stored}", self.selection.provider_id);
        if options.iter().any(|(value, _)| value == &own) {
            return own;
        }
        let suffix = format!("::{stored}");
        for (value, _) in &options {
            if value.ends_with(&suffix) {
                return value.clone();
            }
        }
        stored.to_owned()
    }

    /// Grouped models discovered for one harness, in the CLI's own order.
    pub fn grouped_harness_models(&self, id: HarnessId) -> Vec<GroupedHarnessModel> {
        self.harnesses
            .get(&id)
            .map(|info| group_harness_models(&info.discovered_models))
            .unwrap_or_default()
    }

    /// The grouped entry that owns the current selection, if any.
    pub fn selected_grouped_model(&self) -> Option<GroupedHarnessModel> {
        let id = HarnessId::parse(&self.selection.provider_id)?;
        let slug = self.selection.model_id.as_str();
        self.grouped_harness_models(id)
            .into_iter()
            .find(|group| group.variants.iter().any(|variant| variant.slug == slug))
    }

    /// Friendly header label; the exact slug stays in `selection.model_id`.
    pub fn selection_label(&self) -> String {
        let model_id = self.selection.model_id.trim();
        if model_id.is_empty() {
            return "Choose model".to_owned();
        }
        let Some(id) = HarnessId::parse(&self.selection.provider_id) else {
            return model_id.to_owned();
        };
        match self.harnesses.get(&id) {
            Some(info) if !info.discovered_models.is_empty() => {
                format_harness_model_label(&info.discovered_models, model_id)
            }
            _ => model_id.to_owned(),
        }
    }

    /// Clamp, adopt and persist the Quota Saver controls.
    pub fn set_quota_settings(&mut self, settings: QuotaSettings) {
        let normalized = settings.normalized();
        self.quota_settings = normalized.clone();
        bridge::send_body(ClientBody::SetQuotaSettings {
            settings: normalized,
        });
    }

    /// Persist and apply the palette, and mirror it onto the host system bars.
    pub fn set_appearance(&mut self, mode: AppearanceMode) {
        self.appearance = mode;
        bridge::set_pref(APPEARANCE_PREF_KEY, mode.as_str());
        bridge::apply_appearance(mode);
        bridge::send_body(ClientBody::SetAppearance { mode });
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
        self.mirror_assistant_selection();
    }

    /// Tell the daemon which model the chat has selected, so the voice assistant
    /// answers with the same provider, model and effort. It is sent only when it
    /// changes, and a selection that is not set yet is never sent.
    pub fn mirror_assistant_selection(&mut self) {
        let Some(key) = self.assistant_selection_key() else {
            return;
        };
        if self.assistant_mirrored == key {
            return;
        }
        self.assistant_mirrored = key;
        bridge::send_body(ClientBody::AssistantSelection {
            provider_id: self.selection.provider_id.clone(),
            model_id: self.selection.model_id.clone(),
            effort: self.thinking.as_str().to_owned(),
        });
    }

    /// What the voice assistant should answer with, as one comparable text, or
    /// `None` while the selection is not set yet.
    pub(crate) fn assistant_selection_key(&self) -> Option<String> {
        if self.selection.provider_id.is_empty() || self.selection.model_id.is_empty() {
            return None;
        }
        Some(format!(
            "{}\t{}\t{}",
            self.selection.provider_id,
            self.selection.model_id,
            self.thinking.as_str()
        ))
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
        self.mirror_assistant_selection();
    }

    /// Keep a still-valid preference, else pick the first selectable option:
    /// a keyed API provider, the keyless Local GGUF provider, or a ready CLI
    /// harness (all of which [`Self::model_options`] already lists). An explicit
    /// API choice is kept even when its model left the catalog or its provider
    /// lost access, because only a fresh chat may be moved to another route. When
    /// nothing is selectable yet (snapshot still loading, `has_api_key` not
    /// yet true) a selection naming a known provider or a harness is left
    /// alone instead of snapping back to the Anthropic default.
    pub(super) fn ensure_selection(&mut self) {
        let groups = self.model_options();
        let valid = groups.iter().any(|group| {
            group.provider_id == self.selection.provider_id
                && group.models.contains(&self.selection.model_id)
        });
        if valid {
            return;
        }
        // An explicit API choice is never replaced by the automatic fallback:
        // a model that left the catalog, or a provider without a key, stays
        // selected and the picker and the send guard explain it.
        if self.keeps_explicit_api_selection() {
            return;
        }
        let picked = groups.iter().find_map(|group| {
            let default = self.providers.iter().find_map(|provider| {
                (provider.config.provider_id == group.provider_id)
                    .then(|| provider.config.default_model.clone())
            });
            let model = default
                .filter(|model| group.models.contains(model))
                .or_else(|| group.models.first().cloned())?;
            Some((group.provider_id.clone(), model))
        });
        let (provider_id, model_id) = match picked {
            Some(pair) => pair,
            None => {
                let current = &self.selection.provider_id;
                let known = HarnessId::parse(current).is_some()
                    || self
                        .providers
                        .iter()
                        .any(|provider| &provider.config.provider_id == current);
                if known && !self.selection.model_id.is_empty() {
                    return;
                }
                (DEFAULT_PROVIDER.to_owned(), DEFAULT_MODEL.to_owned())
            }
        };
        self.selection = ModelSelection {
            provider_id,
            model_id,
        };
    }

    /// Whether the current selection is an explicit API choice that the
    /// automatic fallback must leave alone. A known API provider keeps its
    /// choice, and so does any API route on an open chat. An empty selection
    /// gets the initial fallback, and CLI harnesses keep their own rule.
    fn keeps_explicit_api_selection(&self) -> bool {
        let provider = self.selection.provider_id.trim();
        if provider.is_empty()
            || self.selection.model_id.trim().is_empty()
            || HarnessId::parse(provider).is_some()
        {
            return false;
        }
        let known = self
            .providers
            .iter()
            .any(|row| row.config.provider_id == provider);
        known || self.active_session_id.is_some()
    }

    /// Whether the selected provider and model are in the current picker list.
    pub fn selection_listed(&self) -> bool {
        self.model_options().iter().any(|group| {
            group.provider_id == self.selection.provider_id
                && group.models.contains(&self.selection.model_id)
        })
    }

    /// The display name of an API provider, or its id when it is not loaded.
    fn provider_label(&self, provider_id: &str) -> String {
        self.providers
            .iter()
            .find(|row| row.config.provider_id.as_str() == provider_id)
            .map(|row| row.config.display_name.clone())
            .unwrap_or_else(|| provider_id.to_owned())
    }

    /// Why the current API selection must not take a turn, as the notice shown
    /// to the user. `None` means it may be sent. A CLI harness selection is
    /// never blocked here, so the harness path is unchanged.
    pub fn send_block_notice(&self) -> Option<String> {
        let provider = self.selection.provider_id.trim();
        let model = self.selection.model_id.trim();
        if provider.is_empty() || model.is_empty() || HarnessId::parse(provider).is_some() {
            return None;
        }
        if is_non_chat_model(model) {
            return Some(format!(
                "{model} is not a chat model, so it cannot take a message. \
                 Choose a chat model in the model picker."
            ));
        }
        let usable = self
            .model_options()
            .iter()
            .any(|group| group.provider_id == provider);
        if !usable {
            return Some(format!(
                "{} has no usable model. Add its API key or turn it on in Providers & Models, \
                 or choose another model.",
                self.provider_label(provider)
            ));
        }
        // A model that only left the catalog is still sent: unknown-model
        // routing stays intact, and the picker says it is no longer listed.
        None
    }

    /// Lines the picker shows for an API selection: why it cannot be sent, that
    /// it is no longer listed, and the tool and image support state.
    pub fn selection_notes(&self) -> Vec<String> {
        let provider = self.selection.provider_id.trim();
        let model = self.selection.model_id.trim();
        if provider.is_empty() || model.is_empty() || HarnessId::parse(provider).is_some() {
            return Vec::new();
        }
        let mut notes = Vec::new();
        match self.send_block_notice() {
            Some(message) => notes.push(message),
            None if !self.selection_listed() => notes.push(format!(
                "{model} is no longer listed by {}. It stays selected until you choose another \
                 model.",
                self.provider_label(provider)
            )),
            None => {}
        }
        let capabilities = model_capabilities(provider, model);
        notes.push(capability_summary(capabilities));
        notes
    }
}

/// Tool and image support for one model. `None` means no reliable source says
/// so, and the picker then shows "unverified" rather than implying support.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub tools: Option<bool>,
    pub images: Option<bool>,
}

/// Verified `(provider_id, model_id, capabilities)` rows. It is empty because no
/// source has verified tool or image support for any model yet.
const VERIFIED_CAPABILITIES: [(&str, &str, ModelCapabilities); 0] = [];

/// The capabilities recorded for one model, or all unknown.
pub fn model_capabilities(provider_id: &str, model_id: &str) -> ModelCapabilities {
    VERIFIED_CAPABILITIES
        .iter()
        .find(|(provider, model, _)| *provider == provider_id && *model == model_id)
        .map(|(_, _, capabilities)| *capabilities)
        .unwrap_or_default()
}

/// One capability as the picker words it.
fn capability_word(name: &str, support: Option<bool>) -> String {
    match support {
        Some(true) => format!("{name} supported"),
        Some(false) => format!("{name} not supported"),
        None => format!("{name} unverified"),
    }
}

/// The picker line, e.g. `Tools unverified · Images unverified`.
pub fn capability_summary(capabilities: ModelCapabilities) -> String {
    format!(
        "{} · {}",
        capability_word("Tools", capabilities.tools),
        capability_word("Images", capabilities.images)
    )
}

#[cfg(test)]
mod tests {
    use mesa_proto::{AppPatch, HarnessInfo, HarnessState, ProviderConfig, ProviderInfo};

    use super::*;

    fn provider(id: &str, model: &str, has_key: bool) -> ProviderInfo {
        ProviderInfo {
            config: ProviderConfig {
                provider_id: id.to_owned(),
                display_name: id.to_owned(),
                base_url: String::new(),
                enabled: true,
                default_model: model.to_owned(),
                custom_models: Vec::new(),
            },
            catalog_models: Vec::new(),
            has_api_key: has_key,
        }
    }

    fn select(model: &mut AppModel, provider_id: &str, model_id: &str) {
        model.selection = ModelSelection {
            provider_id: provider_id.to_owned(),
            model_id: model_id.to_owned(),
        };
    }

    #[test]
    fn the_assistant_selection_is_the_chats_provider_model_and_effort() {
        let mut model = AppModel {
            providers: vec![provider("openai", "gpt-x", true)],
            thinking: ThinkingLevel::High,
            ..AppModel::default()
        };
        assert_eq!(
            model.assistant_selection_key(),
            None,
            "an unset selection is not sent"
        );
        select(&mut model, "openai", "gpt-x");
        model.ensure_selection();
        assert_eq!(
            model.assistant_selection_key().as_deref(),
            Some("openai\tgpt-x\thigh")
        );
        model.thinking = ThinkingLevel::Low;
        assert_eq!(
            model.assistant_selection_key().as_deref(),
            Some("openai\tgpt-x\tlow")
        );
    }

    #[test]
    fn keeps_valid_selection() {
        let mut model = AppModel {
            providers: vec![provider("openai", "gpt-x", true)],
            ..AppModel::default()
        };
        select(&mut model, "openai", "gpt-x");
        model.ensure_selection();
        assert_eq!(model.selection.provider_id, "openai");
    }

    #[test]
    fn a_fresh_chat_falls_back_to_the_keyless_local_provider() {
        let mut model = AppModel {
            providers: vec![
                provider("anthropic", "claude-x", false),
                provider(mesa_proto::LOCAL_GGUF_PROVIDER_ID, "local.gguf", false),
            ],
            ..AppModel::default()
        };
        select(&mut model, "", "");
        model.ensure_selection();
        assert_eq!(
            model.selection.provider_id,
            mesa_proto::LOCAL_GGUF_PROVIDER_ID
        );
        assert_eq!(model.selection.model_id, "local.gguf");
    }

    #[test]
    fn a_removed_key_keeps_the_explicit_choice_and_says_so() {
        let mut model = AppModel {
            providers: vec![
                provider("anthropic", "claude-x", false),
                provider(mesa_proto::LOCAL_GGUF_PROVIDER_ID, "local.gguf", false),
            ],
            ..AppModel::default()
        };
        select(&mut model, "anthropic", "claude-x");
        model.ensure_selection();
        assert_eq!(model.selection.provider_id, "anthropic");
        assert_eq!(model.selection.model_id, "claude-x");
        let notice = model.send_block_notice().unwrap_or_default();
        assert!(notice.contains("has no usable model"), "{notice}");
    }

    #[test]
    fn falls_back_to_ready_harness() {
        let mut model = AppModel::default();
        model.harnesses.insert(
            HarnessId::Claude,
            HarnessInfo {
                id: HarnessId::Claude,
                state: HarnessState::Ready,
                installed: true,
                ..HarnessInfo::default()
            },
        );
        select(&mut model, "anthropic", "gone");
        model.ensure_selection();
        assert_eq!(model.selection.provider_id, "cli-claude");
        assert_eq!(model.selection.model_id, "default");
    }

    #[test]
    fn keeps_provider_while_key_flag_is_loading() {
        let mut model = AppModel {
            providers: vec![provider("openai", "gpt-x", false)],
            ..AppModel::default()
        };
        select(&mut model, "openai", "gpt-x");
        model.ensure_selection();
        assert_eq!(model.selection.provider_id, "openai");
        assert_eq!(model.selection.model_id, "gpt-x");
    }

    fn listed(id: &str, catalog: &[&str], custom: &[&str]) -> ProviderInfo {
        let mut info = provider(id, "saved-default", true);
        info.catalog_models = catalog.iter().map(|model| (*model).to_owned()).collect();
        info.config.custom_models = custom.iter().map(|model| (*model).to_owned()).collect();
        info
    }

    #[test]
    fn non_chat_ids_leave_the_chat_choices_but_stay_saved() {
        let mut info = listed(
            "opencode",
            &[
                "deepseek-v4-pro",
                "qwen3-embedding-8b",
                "gemini-embedding-2",
            ],
            // A legacy manual entry, and one that also appears in the catalog.
            &["glm-5.4", "deepseek-v4-pro", "qwen3-embedding-8b"],
        );
        info.config.default_model = "text-embedding-3-small".to_owned();
        let model = AppModel {
            providers: vec![info],
            ..AppModel::default()
        };
        let groups = model.model_options();
        assert_eq!(groups.len(), 1);
        // The saved non-chat default is not the first chat choice.
        assert_eq!(
            groups[0].models,
            vec!["deepseek-v4-pro".to_owned(), "glm-5.4".to_owned()]
        );
        // It is still stored on the provider, so it stays editable.
        assert_eq!(
            model.providers[0].config.default_model,
            "text-embedding-3-small"
        );
    }

    #[test]
    fn a_provider_with_no_chat_model_offers_no_group_and_keeps_its_saved_value() {
        let mut info = listed(
            "openai",
            &["text-embedding-3-small", "rerank-v3"],
            &["qwen3-embedding-8b"],
        );
        info.config.default_model = "text-embedding-3-small".to_owned();
        let mut model = AppModel {
            providers: vec![info],
            ..AppModel::default()
        };
        assert!(model.model_options().is_empty(), "no chat choice exists");
        assert!(
            model.role_model_options().len() <= 1,
            "only the Default row"
        );

        // The saved non-chat selection stays as the user saved it.
        select(&mut model, "openai", "text-embedding-3-small");
        model.ensure_selection();
        assert_eq!(model.selection.provider_id, "openai");
        assert_eq!(model.selection.model_id, "text-embedding-3-small");
    }

    #[test]
    fn automatic_fallback_never_picks_a_non_chat_id() {
        let mut embeddings = listed("openai", &["text-embedding-3-small"], &[]);
        embeddings.config.default_model = "text-embedding-3-small".to_owned();
        let mut chat = listed("anthropic", &["claude-haiku-5-5"], &[]);
        chat.config.default_model = "claude-haiku-5-5".to_owned();
        let mut model = AppModel {
            providers: vec![embeddings, chat],
            ..AppModel::default()
        };
        model.ensure_selection();
        assert_eq!(model.selection.provider_id, "anthropic");
        assert_eq!(model.selection.model_id, "claude-haiku-5-5");
    }

    /// The full offline sample, as test input only. It is not a catalog, and
    /// none of these ids is offered as available or verified by the app.
    const SAMPLE: [&str; 37] = [
        "beam-contributor",
        "claude-haiku-5-5",
        "deepseek-v4-pro",
        "deepseek-v4.1-flash",
        "gemini-4-argon",
        "gemini-decision-1",
        "gemini-embedding-2",
        "glm-5.3",
        "glm-5.3-flash",
        "glm-5.4",
        "gpt-5.6-luna",
        "gpt-6-luna",
        "gpt-6-luna-decision",
        "grok-4.7",
        "hy4",
        "hy4-flash",
        "iceman-contributor-free",
        "jev-1.14",
        "kimi-k3",
        "kimi-k3.1-pro",
        "longcat-2.5",
        "mimo-v2.6-flash",
        "mimo-v2.6-pro",
        "minimax-m3",
        "minimax-m3.1-flash",
        "minimax-m4",
        "muse-ember-1.1-free",
        "muse-spark-1.2-contributor",
        "muse-spark-1.3-contributor",
        "qwen3-embedding-8b",
        "qwen3.7-plus",
        "qwen3.8-flash",
        "qwen3.8-max",
        "qwen4-max",
        "step-5",
        "subq-savant-1.4-free",
        "text-embedding-3-small",
    ];

    #[test]
    fn the_offline_sample_offers_only_its_chat_ids_everywhere() {
        let non_chat: Vec<&str> = SAMPLE
            .iter()
            .copied()
            .filter(|id| is_non_chat_model(id))
            .collect();
        assert_eq!(
            non_chat,
            vec![
                "gemini-embedding-2",
                "qwen3-embedding-8b",
                "text-embedding-3-small",
            ]
        );
        assert_eq!(SAMPLE.len() - non_chat.len(), 34);

        // The saved default is a non-chat id, so it must not lead the list.
        let mut info = listed("opencode", &SAMPLE, &["text-embedding-3-small"]);
        info.config.default_model = "text-embedding-3-small".to_owned();
        let mut model = AppModel {
            providers: vec![info],
            ..AppModel::default()
        };
        let groups = model.model_options();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].models.len(), 34);
        assert!(groups[0].models.iter().all(|id| !is_non_chat_model(id)));
        assert!(model
            .role_model_options()
            .iter()
            .all(|(value, _)| !is_non_chat_model(value.split("::").last().unwrap_or_default())));

        // Selection persistence: a chat pick survives a refresh pass, and the
        // saved non-chat value is kept rather than rerouted.
        select(&mut model, "opencode", "deepseek-v4-pro");
        model.ensure_selection();
        assert_eq!(model.selection.model_id, "deepseek-v4-pro");
        select(&mut model, "opencode", "text-embedding-3-small");
        model.ensure_selection();
        assert_eq!(model.selection.model_id, "text-embedding-3-small");
    }

    #[test]
    fn classifies_non_chat_models_by_their_name() {
        for id in [
            "gemini-embedding-2",
            "qwen3-embedding-8b",
            "text-embedding-3-small",
            "openai/text-embedding-3-large",
            "rerank-v3",
            "omni-moderation-latest",
        ] {
            assert!(is_non_chat_model(id), "{id}");
        }
        for id in [
            "glm-5.4",
            "deepseek-v4-pro",
            "claude-haiku-5-5",
            "gpt-6-luna",
        ] {
            assert!(!is_non_chat_model(id), "{id}");
        }
    }

    /// Provider B is listed first, so it is the first eligible group. A holds
    /// its default and whatever else `a_models` lists.
    fn b_first_then_a(a_models: &[&str]) -> AppModel {
        let mut b = listed("openai", &["gpt-b"], &[]);
        b.config.default_model = "gpt-b".to_owned();
        let mut a = listed("anthropic", a_models, &[]);
        a.config.default_model = "claude-default".to_owned();
        AppModel {
            providers: vec![b, a],
            ..AppModel::default()
        }
    }

    fn selected(model: &AppModel) -> (&str, &str) {
        (
            model.selection.provider_id.as_str(),
            model.selection.model_id.as_str(),
        )
    }

    #[test]
    fn a_dropped_catalog_model_keeps_its_route_on_refresh_and_reopen() {
        let mut model = b_first_then_a(&["claude-default", "claude-catalog-only"]);
        select(&mut model, "anthropic", "claude-catalog-only");
        model.ensure_selection();

        // Refresh: A's catalog drops the model and keeps its default.
        let mut refreshed = listed("anthropic", &["claude-default"], &[]);
        refreshed.config.default_model = "claude-default".to_owned();
        model.apply_patch(AppPatch::ProviderUpdated(refreshed));
        assert_eq!(selected(&model), ("anthropic", "claude-catalog-only"));

        // Reopen: the same choice is validated again on an open chat.
        model.active_session_id = Some("session-1".to_owned());
        model.ensure_selection();
        assert_eq!(selected(&model), ("anthropic", "claude-catalog-only"));

        // Unknown-model routing stays open, and the picker says it is unlisted.
        assert!(!model.selection_listed());
        assert!(model.send_block_notice().is_none());
        let notes = model.selection_notes();
        assert!(notes.iter().any(|note| note.contains("no longer listed")));
    }

    #[test]
    fn a_removed_key_keeps_the_route_and_never_moves_to_provider_b() {
        let mut model = b_first_then_a(&["claude-default", "claude-catalog-only"]);
        select(&mut model, "anthropic", "claude-catalog-only");
        model.ensure_selection();

        let catalog = ["claude-default", "claude-catalog-only"];
        let mut keyless = listed("anthropic", &catalog, &[]);
        keyless.config.default_model = "claude-default".to_owned();
        keyless.has_api_key = false;
        model.apply_patch(AppPatch::ProviderUpdated(keyless));
        assert_eq!(selected(&model), ("anthropic", "claude-catalog-only"));

        let notice = model.send_block_notice().unwrap_or_default();
        assert!(notice.contains("has no usable model"), "{notice}");
    }

    #[test]
    fn a_fresh_chat_still_takes_the_first_eligible_group() {
        let mut model = b_first_then_a(&["claude-default"]);
        select(&mut model, "", "");
        model.ensure_selection();
        assert_eq!(selected(&model), ("openai", "gpt-b"));
    }

    #[test]
    fn a_saved_embedding_id_is_blocked_until_an_explicit_chat_choice() {
        let mut info = listed("opencode", &["deepseek-v4-pro"], &[]);
        info.config.default_model = "text-embedding-3-small".to_owned();
        let mut model = AppModel {
            providers: vec![info],
            ..AppModel::default()
        };
        select(&mut model, "opencode", "text-embedding-3-small");
        model.ensure_selection();
        // The saved setting survives, but the send is refused with a notice.
        assert_eq!(selected(&model), ("opencode", "text-embedding-3-small"));
        let notice = model.send_block_notice().unwrap_or_default();
        assert!(notice.contains("not a chat model"), "{notice}");

        // An explicit chat selection afterwards clears the block.
        select(&mut model, "opencode", "deepseek-v4-pro");
        model.ensure_selection();
        assert_eq!(selected(&model), ("opencode", "deepseek-v4-pro"));
        assert!(model.send_block_notice().is_none());
    }

    #[test]
    fn a_cli_harness_selection_is_never_blocked_by_the_guard() {
        let mut model = AppModel::default();
        select(&mut model, "cli-claude", "default");
        assert!(model.send_block_notice().is_none());
        assert!(model.selection_notes().is_empty());
    }

    #[test]
    fn an_unknown_model_reads_tools_and_images_unverified() {
        assert_eq!(
            capability_summary(model_capabilities("opencode", "deepseek-v4-pro")),
            "Tools unverified · Images unverified"
        );
        // No offline fixture is marked as verified.
        assert!(SAMPLE
            .iter()
            .all(|id| model_capabilities("opencode", id) == ModelCapabilities::default()));

        let mut model = AppModel {
            providers: vec![listed("opencode", &["deepseek-v4-pro"], &[])],
            ..AppModel::default()
        };
        select(&mut model, "opencode", "deepseek-v4-pro");
        let notes = model.selection_notes();
        assert_eq!(
            notes.last().map(String::as_str),
            Some("Tools unverified · Images unverified")
        );
    }

    #[test]
    fn empty_selection_gets_default() {
        let mut model = AppModel::default();
        select(&mut model, "", "");
        model.ensure_selection();
        assert_eq!(model.selection.provider_id, DEFAULT_PROVIDER);
    }
}
