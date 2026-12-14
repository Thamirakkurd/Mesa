//! Providers, harnesses, model options and selection labels.

use super::*;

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
    pub(super) fn ensure_selection(&mut self) {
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
