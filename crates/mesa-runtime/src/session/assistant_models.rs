//! Which model an assistant run uses, and what it may see.

use super::assistant_handlers::{SCREEN_SIZE_WAIT, USUAL_SCREEN};
use crate::assistant::device::PilotPlannerDevice;
use crate::assistant::model::{CliPlannerModel, ProviderPlannerModel};
use crate::assistant::screen::ScreenInput;
use crate::conv_writer::ConvCmd;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

/// Everything a planner run needs to think.
pub(super) struct PreparedPlanner {
    pub(super) model: Box<dyn crate::assistant::planner::PlannerModel>,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) screen: ScreenInput,
}

impl super::Session {
    /// The routed request for the assistant's chat provider.
    ///
    /// Shared by the planner model and the grounding client so both talk to
    /// exactly the same provider endpoint.
    pub(super) async fn routed_chat_request(
        &mut self,
    ) -> Result<
        (
            Box<dyn crate::provider::ProviderAdapter>,
            crate::provider::GenerationRequest,
        ),
        String,
    > {
        let (provider_id, model_id) = self.resolve_assistant_model().await?;
        self.request_to(provider_id, model_id).await
    }

    /// The same for any provider and model.
    pub(super) async fn request_to(
        &mut self,
        provider_id: String,
        model_id: String,
    ) -> Result<
        (
            Box<dyn crate::provider::ProviderAdapter>,
            crate::provider::GenerationRequest,
        ),
        String,
    > {
        if crate::provider::is_local_provider(&provider_id) {
            // Local GGUF models use the worker pipe and have no API key.
            let provider = self
                .load_provider_config(&provider_id)
                .await
                .unwrap_or_else(crate::provider::local_provider_config);
            let request = crate::provider::GenerationRequest {
                provider_id,
                base_url: provider.base_url,
                api_key: String::new(),
                model: model_id,
                thinking: mesa_core::ThinkingLevel::Off,
                turns: Vec::new(),
                session_id: String::new(),
                extra_headers: Vec::new(),
                attachments: Vec::new(),
                tool_set: None,
                auto_continue_limit: 1,
                quota: self.quota_settings.clone(),
            };
            return crate::provider::resolve_adapter(&request)
                .ok_or_else(|| "Unknown provider for the assistant".to_owned());
        }
        if matches!(provider_id.as_str(), "deepseek" | "openrouter") {
            let (vault_slot, base_url, display) = if provider_id == "deepseek" {
                (
                    "assistant_http_deepseek",
                    "https://api.deepseek.com/v1",
                    "DeepSeek HTTP",
                )
            } else {
                (
                    "assistant_http_openrouter",
                    "https://openrouter.ai/api/v1",
                    "OpenRouter HTTP",
                )
            };
            let Some(api_key) = self.shared.provider_key(vault_slot) else {
                return Err(format!(
                    "No API key set for {display} (vault slot {vault_slot})"
                ));
            };
            let request = crate::provider::GenerationRequest {
                provider_id: "openai".to_owned(),
                base_url: base_url.to_owned(),
                api_key,
                model: model_id,
                thinking: mesa_core::ThinkingLevel::Off,
                turns: Vec::new(),
                session_id: String::new(),
                extra_headers: Vec::new(),
                attachments: Vec::new(),
                tool_set: None,
                auto_continue_limit: 1,
                quota: self.quota_settings.clone(),
            };
            return crate::provider::resolve_adapter(&request)
                .ok_or_else(|| format!("Could not resolve adapter for {display}"));
        }
        if mesa_proto::provider_needs_api_key(&provider_id)
            && !self.shared.has_provider_key(&provider_id)
        {
            return Err(format!("No API key set for {provider_id}"));
        }
        let api_key = self.shared.provider_key(&provider_id).unwrap_or_default();
        let provider = self
            .load_provider_config(&provider_id)
            .await
            .ok_or_else(|| format!("Unknown provider {provider_id}"))?;
        let request = crate::provider::GenerationRequest {
            provider_id,
            base_url: provider.base_url,
            api_key,
            model: model_id,
            thinking: mesa_core::ThinkingLevel::Off,
            turns: Vec::new(),
            session_id: String::new(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: 1,
            quota: self.quota_settings.clone(),
        };
        crate::provider::resolve_adapter(&request)
            .ok_or_else(|| "Unknown provider for the assistant".to_owned())
    }

    /// Helper that returns the resolved `(provider_id, model_id)` pair.
    pub(super) async fn routed_chat_request_pair(&self) -> Result<(String, String), String> {
        self.resolve_assistant_model().await
    }

    /// Build the planner model from the active chat provider.
    ///
    /// Returns the model plus the screen size, or an error naming what is
    /// missing (no chat session, no key, unreadable screen).
    pub(super) async fn planner_model(
        &mut self,
        cancel: CancellationToken,
        warm: bool,
    ) -> Result<PreparedPlanner, String> {
        let (provider_id, model_id) = self.resolve_assistant_model().await?;
        let device = PilotPlannerDevice::new(self.shared.pilot());
        // Only a first guess: every reading of the screen brings its real size.
        let (width, height) = tokio::time::timeout(SCREEN_SIZE_WAIT, device.read_screen_size())
            .await
            .ok()
            .filter(|(width, height)| *width > 0 && *height > 0)
            .unwrap_or(USUAL_SCREEN);
        // Remembered for the start diagnostic (`assistant: started ...`).
        self.assistant_backend_label = "planner".to_owned();
        self.assistant_provider_label = provider_id.clone();
        self.assistant_model_label = model_id.clone();

        let screen = self.screen_input(&provider_id, &model_id)?;
        // CLI harnesses authenticate inside the signed-in vroot CLI, so they
        // are planned by the harness launcher and never need an HTTP key.
        if let Some(harness) = crate::assistant::model::harness_for_provider(&provider_id) {
            let launcher = self
                .shared
                .launcher()
                .ok_or_else(|| "The terminal is not available for the CLI harness".to_owned())?;
            // Assistant Planner uses its plain-text line protocol only, never
            // MCP tools: passing `None` skips unnecessary `mesa-pilot` init.
            let model = CliPlannerModel::new(harness, launcher, None, model_id)
                .with_workspace(None, None)
                .with_cancel(cancel);
            return Ok(PreparedPlanner {
                model: Box::new(model),
                width,
                height,
                screen,
            });
        }

        let mut local_ensure = self.assistant_engine(&screen, &model_id)?;
        if let Some(engine) = local_ensure.as_mut() {
            // Someone is waiting with the phone in their hand. A chat reply can wait.
            engine.preempt = true;
        }

        let (adapter, routed) = self.routed_chat_request().await?;
        // The model loads while the user is still speaking.
        if let Some(engine) = local_ensure.as_ref().filter(|_| warm) {
            self.prepare_engine(engine.clone());
        }
        Ok(PreparedPlanner {
            model: Box::new(
                ProviderPlannerModel::new(adapter, routed)
                    .with_cancel(cancel)
                    .with_local_llm(local_ensure),
            ),
            width,
            height,
            screen,
        })
    }

    /// Resolve the actual `(provider_id, model_id)` for this run.
    ///
    /// Strict order (never picks a random keyed provider and never substitutes
    /// a provider ID for a model ID):
    /// 1. Explicit frozen run config (when already started).
    /// 2. Explicit Assistant provider + model.
    /// 3. Explicit Assistant provider + its real configured default model.
    /// 4. Follow Active Chat (`load_active_session_id` -> `GetSession`), or
    ///    the most recent in-flight generation when no persisted session exists.
    /// 5. Clear model-selection error.
    pub(super) async fn resolve_assistant_model(&self) -> Result<(String, String), String> {
        if let Some(run) = self.assistant.active_run.as_ref() {
            if !run.frozen_provider_id.is_empty() && !run.frozen_model_id.is_empty() {
                return Ok((run.frozen_provider_id.clone(), run.frozen_model_id.clone()));
            }
        }
        let settings = &self.assistant.settings;
        if !settings.provider_id.trim().is_empty() {
            let provider_id = settings.provider_id.trim().to_owned();
            let model = if !settings.model_id.trim().is_empty() {
                settings.model_id.trim().to_owned()
            } else {
                self.default_model_for(&provider_id).await?
            };
            return Ok((provider_id, model));
        }
        if let Some((provider_id, model_id)) = self.active_chat_provider_model().await {
            let model = if !model_id.trim().is_empty() {
                model_id
            } else {
                self.default_model_for(&provider_id).await?
            };
            return Ok((provider_id, model));
        }
        if let Some((provider_id, model_id)) = self
            .gens
            .values()
            .max_by_key(|gen| gen.generation_id)
            .map(|gen| (gen.provider_id.clone(), gen.model_id.clone()))
        {
            if !provider_id.is_empty() && !model_id.is_empty() {
                return Ok((provider_id, model_id));
            }
        }
        Err(
            "Select a model in the Assistant sheet (or open a chat session with a model) before starting."
                .to_owned(),
        )
    }

    /// Active chat session's `(provider_id, model_id)` from SQLite.
    pub(super) async fn active_chat_provider_model(&self) -> Option<(String, String)> {
        let active_id = self.load_active_session_id().await??;
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetSession {
            id: active_id,
            reply,
        });
        match receiver.await {
            Ok(Ok(Some(session))) if !session.provider_id.is_empty() => {
                Some((session.provider_id, session.model_id))
            }
            _ => None,
        }
    }

    /// Real configured default model for `provider_id`; never returns the raw
    /// provider ID as a fake model ID.
    pub(super) async fn default_model_for(&self, provider_id: &str) -> Result<String, String> {
        if crate::provider::is_local_provider(provider_id) {
            return self.resolve_local_model("").ok_or_else(|| {
                "Select a GGUF file in Providers & Models → Local models.".to_owned()
            });
        }
        if let Some(harness) = crate::assistant::model::harness_for_provider(provider_id) {
            return Ok(crate::assistant::model::default_harness_model(harness));
        }
        if let Some(cfg) = self.load_provider_config(provider_id).await {
            if !cfg.default_model.trim().is_empty() {
                return Ok(cfg.default_model);
            }
            if let Some(first) = cfg.custom_models.first().filter(|m| !m.trim().is_empty()) {
                return Ok(first.clone());
            }
        }
        Err(format!(
            "No model selected for {provider_id}. Pick a specific model in the Assistant sheet."
        ))
    }

    pub(super) fn screen_input(&self, provider: &str, model: &str) -> Result<ScreenInput, String> {
        let local = crate::provider::is_local_provider(provider);
        let cli = crate::assistant::model::harness_for_provider(provider);
        let reads_pictures = cli != Some(mesa_proto::HarnessId::Deepseek);
        let mut screen = ScreenInput {
            local,
            direct: !local && reads_pictures && !self.assistant.settings.describe_only,
            native_gui: false,
            sparing: cli.is_some(),
            reader: None,
        };
        let Some(engine) = self.vision_engine()? else {
            return Ok(screen);
        };
        if local && engine.request.model_file == model {
            screen.direct = true;
            screen.native_gui = mesa_core::assistant::gui_owl::is_gui_owl_model(model);
        }
        // Never spawn a separate cold SmolVLM sidecar `LocalLlmService::new()`:
        // direct vision models receive Set-of-Mark screenshots directly, and
        // text-only / CLI models use the 13 ms spatial UI tree without a 15 s stall.
        Ok(screen)
    }

    /// The on-phone engine for the assistant, or `None` when its model runs elsewhere.
    fn assistant_engine(
        &self,
        screen: &ScreenInput,
        model: &str,
    ) -> Result<Option<crate::local_llm::LocalLlmEnsure>, String> {
        if !screen.local {
            return Ok(None);
        }
        if screen.direct {
            return self.vision_engine();
        }
        let file = self.resolve_local_model(model);
        Ok(file.and_then(|file| self.local_llm_ensure(file)))
    }

    /// Load the assistant's own model as soon as its sheet opens. A spoken command is
    /// over long before a model is loaded.
    pub(super) async fn prepare_assistant_model(&mut self) {
        if self.local_speed_test.is_some() || self.is_local_llm_busy() {
            return;
        }
        let Ok((provider, model)) = self.resolve_assistant_model().await else {
            return;
        };
        let engine = self
            .screen_input(&provider, &model)
            .and_then(|screen| self.assistant_engine(&screen, &model));
        if let Ok(Some(engine)) = engine {
            self.prepare_engine(engine);
        }
    }

    /// Pair two explicitly chosen, installed GGUF files. Never fall back to a
    /// different model for a projector, even if a saved selection was removed.
    pub(super) fn vision_engine(&self) -> Result<Option<crate::local_llm::LocalLlmEnsure>, String> {
        let settings = &self.assistant.settings;
        let model = &settings.screen_model;
        let projector = &settings.screen_projector;
        if model.is_empty() && projector.is_empty() {
            return Ok(None);
        }
        let installed = self.local_llm_status(100, "").models;
        let exists = |name: &str| installed.iter().any(|entry| entry.name == name);
        if model == projector || !exists(model) || !exists(projector) {
            return Err("Choose both GGUF files or clear the pair in Screen capture.".into());
        }
        let mut engine = self
            .local_llm_ensure(model.clone())
            .ok_or("Invalid vision model")?;
        let file = self
            .local_llm_ensure(projector.clone())
            .ok_or("Invalid projector")?;
        engine.request.projector = Some(file.request.path);
        Ok(Some(engine))
    }
}
