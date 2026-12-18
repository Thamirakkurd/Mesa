//! The one text-only planner behind every Pilot Live route.
//!
//! Each turn is an isolated generation with exactly two messages: the system
//! text and the user text from [`super::session_prompt`]. There is no chat
//! history, no tool set, no attachment and no Pilot handle, and nothing is
//! written to chat storage: the generation reports to a private channel that
//! only this adapter reads. Only text deltas are kept; thinking is dropped.
//!
//! The client follows no redirect and uses no proxy, so a request can reach
//! only the endpoint the route was bound to. A Local route never leaves the
//! loopback endpoint, and its managed server is ensured before each turn.

use std::time::Duration;

use mesa_proto::{
    MessageRole, MessageStatus, QuotaSettings, ThinkingLevel, LOCAL_GGUF_PROVIDER_ID,
    LOCAL_LLM_BASE_URL,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::session_prompt::PlannerTurn;
use super::session_run::{PlannerFuture, SessionPlanner};
use crate::generation::{run_generation, GenEventKind, GenerationJob};
use crate::local_llm::LocalLlmEnsure;
use crate::provider::{ChatTurn, GenerationRequest};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const FAILED: &str = "The planner could not answer. Nothing was tapped.";
const CANCELLED: &str = "The planner request was stopped.";
const LOCAL_FAILED: &str = "The local model did not start. Nothing was sent.";

/// The HTTP client for planner requests: no proxy, and no redirect is followed.
pub fn planner_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "The planner connection could not be set up.".to_owned())
}

/// One bound endpoint and model, used for every turn of one session.
pub struct GenerationPlanner {
    client: reqwest::Client,
    provider_id: String,
    base_url: String,
    api_key: String,
    model: String,
    quota: QuotaSettings,
    /// Local route only: starts the managed loopback server before a turn.
    local: Option<LocalLlmEnsure>,
    /// The chat's reasoning effort, sent with every turn where the provider has one.
    effort: ThinkingLevel,
}

impl GenerationPlanner {
    /// An API provider or custom endpoint, pinned to `base_url`.
    pub fn remote(
        client: reqwest::Client,
        provider_id: &str,
        base_url: &str,
        api_key: &str,
        model: &str,
        quota: QuotaSettings,
    ) -> Self {
        Self {
            client,
            provider_id: provider_id.to_owned(),
            base_url: base_url.trim().to_owned(),
            api_key: api_key.to_owned(),
            model: model.trim().to_owned(),
            quota,
            local: None,
            effort: ThinkingLevel::default(),
        }
    }

    /// The on-device GGUF route: the loopback endpoint and no key. `model_file`
    /// is the installed file name, already checked by the actor.
    pub fn local(
        client: reqwest::Client,
        model_file: &str,
        ensure: LocalLlmEnsure,
        quota: QuotaSettings,
    ) -> Self {
        Self {
            client,
            provider_id: LOCAL_GGUF_PROVIDER_ID.to_owned(),
            base_url: LOCAL_LLM_BASE_URL.to_owned(),
            api_key: String::new(),
            model: model_file.to_owned(),
            quota,
            local: Some(ensure),
            effort: ThinkingLevel::default(),
        }
    }

    /// The exact model this planner sends to. Used by the actor's tests.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Use the chat's reasoning effort for every turn (`off` when unset).
    pub fn with_effort(mut self, effort: ThinkingLevel) -> Self {
        self.effort = effort;
        self
    }

    /// The exact endpoint this planner sends to.
    pub fn endpoint(&self) -> &str {
        &self.base_url
    }

    async fn answer(
        &self,
        turn: &PlannerTurn,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err(CANCELLED.to_owned());
        }
        if let Some(local) = &self.local {
            local.ensure().await.map_err(|_| LOCAL_FAILED.to_owned())?;
        }
        // Cancelling the worker's token ends this request. The guard ends it
        // too when this future is dropped, without touching the parent token.
        let token = cancel.child_token();
        let _guard = token.clone().drop_guard();
        let (events, mut received) = mpsc::unbounded_channel();
        let request = GenerationRequest {
            provider_id: self.provider_id.clone(),
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            model: self.model.clone(),
            thinking: self.effort,
            turns: vec![
                ChatTurn::new(MessageRole::System, turn.system.clone()),
                ChatTurn::new(MessageRole::User, turn.user.clone()),
            ],
            session_id: String::new(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: 0,
            quota: self.quota.clone(),
        };
        let job = GenerationJob {
            message_id: String::new(),
            generation_id: 1,
            request,
            client: self.client.clone(),
            token,
            events,
            tool_workspace: None,
            pilot: None,
            local_llm: None,
            unattended: true,
        };
        tokio::spawn(run_generation(job));
        let mut text = String::new();
        while let Some(event) = received.recv().await {
            match event.kind {
                GenEventKind::Delta { text: delta, .. } => text.push_str(&delta),
                GenEventKind::Finished { status, .. } => {
                    return match status {
                        MessageStatus::Complete => Ok(text),
                        MessageStatus::Cancelled => Err(CANCELLED.to_owned()),
                        _ => Err(FAILED.to_owned()),
                    };
                }
                _ => {}
            }
        }
        Err(FAILED.to_owned())
    }
}

impl SessionPlanner for GenerationPlanner {
    fn complete<'a>(
        &'a self,
        turn: &'a PlannerTurn,
        cancel: &'a CancellationToken,
    ) -> PlannerFuture<'a> {
        Box::pin(self.answer(turn, cancel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_planner_client_builds_with_no_proxy_and_no_redirects() {
        assert!(planner_client().is_ok());
    }

    #[test]
    fn a_remote_planner_is_pinned_to_its_exact_endpoint_and_model() {
        let client = planner_client().expect("client");
        let planner = GenerationPlanner::remote(
            client,
            "openai",
            " https://api.example.com/v1 ",
            "key",
            " gpt-5 ",
            QuotaSettings::default(),
        );
        assert_eq!(planner.endpoint(), "https://api.example.com/v1");
        assert_eq!(planner.model(), "gpt-5");
    }
}
