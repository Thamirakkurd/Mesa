//! The selected model as one decision at a time (Mesa 17).
//!
//! Every provider, local GGUF included, answers through the same isolated,
//! tool-free generation the Pilot planners use: two messages (system and user),
//! no chat history, no attachment, no project and nothing written to chat
//! storage. The reply must be exactly one JSON object, which the executor
//! validates, so a model without native tool calling works the same as one with.

use std::{fmt, sync::Arc};

use tokio_util::sync::CancellationToken;

use super::prompt::{system_prompt, user_prompt};
use super::{AgentModel, Fut, ModelContext};
use crate::pilot::session_prompt::PlannerTurn;
use crate::pilot::session_run::SessionPlanner;
use mesa_core::pilot_live_session::PlannerRoute;

/// One line naming the provider, model and where the route runs, so the mic
/// panel and the capabilities answer can never claim a route the run is not on.
pub fn describe_route(route: &PlannerRoute) -> String {
    match route {
        PlannerRoute::Local { model } => format!("Local · {model}"),
        PlannerRoute::Remote {
            provider,
            model,
            endpoint,
        } => {
            let kind = if endpoint.contains("anthropic") {
                "API · Anthropic"
            } else if endpoint.contains("generativelanguage") {
                "API · Gemini"
            } else if endpoint.contains("opencode") {
                "API · OpenCode Go"
            } else {
                "API"
            };
            format!("{kind} · {provider} · {model}")
        }
        PlannerRoute::Cli { harness, model } => format!("CLI · {harness} · {model}"),
    }
}

pub(crate) fn bounded_route(route: &PlannerRoute) -> String {
    describe_route(route)
}

/// Everything that decides where one assistant request goes. A run is bound to
/// one snapshot when it starts: if the choice, the effort, the endpoint, the
/// provider's key or the installed model changes, the snapshot no longer
/// matches and the run is cancelled instead of answering from the old route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteBinding {
    /// The planner route actually used: provider, model, endpoint, effort.
    pub route: String,
    /// The selection generation this run was bound to.
    pub selection: u64,
    /// The provider-key generation this run was bound to.
    pub keys: u64,
    /// The local model file, when the route is on-device.
    pub gguf: Option<String>,
}

impl RouteBinding {
    /// True when a newer snapshot describes the same route. Any difference in
    /// provider, model, effort, endpoint, key availability or GGUF identity
    /// counts as a different route.
    pub fn still_matches(&self, newer: &RouteBinding) -> bool {
        self == newer
    }

    /// Local routes never leave the phone.
    pub fn is_local(&self) -> bool {
        self.route.starts_with("Local") || self.route.starts_with("local") || self.gguf.is_some()
    }
}

impl fmt::Display for RouteBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (selection {}, keys {}",
            self.route, self.selection, self.keys
        )?;
        if let Some(gguf) = &self.gguf {
            write!(f, ", gguf {gguf}")?;
        }
        f.write_str(")")
    }
}

/// The selected model behind the Pilot planner adapter. The adapter pins the
/// endpoint, model and effort chosen when the route was bound.
pub struct PlannerModel {
    planner: Arc<dyn SessionPlanner>,
}

impl PlannerModel {
    pub fn new(planner: Arc<dyn SessionPlanner>) -> Self {
        Self { planner }
    }
}

impl AgentModel for PlannerModel {
    fn next<'a>(
        &'a self,
        ctx: &'a ModelContext,
        cancel: &'a CancellationToken,
    ) -> Fut<'a, Result<String, String>> {
        Box::pin(async move {
            let turn = PlannerTurn {
                system: system_prompt(),
                user: user_prompt(ctx),
            };
            self.planner.complete(&turn, cancel).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::RouteBinding;

    fn binding(route: &str, selection: u64, keys: u64, gguf: Option<&str>) -> RouteBinding {
        RouteBinding {
            route: route.to_owned(),
            selection,
            keys,
            gguf: gguf.map(str::to_owned),
        }
    }

    #[test]
    fn a_route_change_invalidates_the_old_run() {
        let remote = binding("Anthropic (API) · claude-sonnet-4-5", 4, 2, None);
        let local = binding("Local · qwen3-4b", 5, 2, Some("qwen3-4b.gguf"));
        assert!(!remote.still_matches(&local));
        // Same provider and model name is not enough: a new selection
        // generation means the run was bound to something older.
        let renamed = binding("Anthropic (API) · claude-sonnet-4-5", 5, 2, None);
        assert!(!remote.still_matches(&renamed));
    }

    #[test]
    fn a_key_or_gguf_change_invalidates_the_old_run() {
        let bound = binding("Local · qwen3-4b", 1, 1, Some("qwen3-4b.gguf"));
        assert!(bound.still_matches(&binding("Local · qwen3-4b", 1, 1, Some("qwen3-4b.gguf"))));
        assert!(!bound.still_matches(&binding("Local · qwen3-4b", 1, 2, Some("qwen3-4b.gguf"))));
        assert!(!bound.still_matches(&binding("Local · qwen3-4b", 1, 1, Some("qwen3-8b.gguf"))));
        assert!(!bound.still_matches(&binding("Local · qwen3-4b", 1, 1, None)));
    }

    #[test]
    fn local_routes_are_recognised_without_a_provider_name() {
        assert!(binding("Local · qwen3-4b", 1, 1, None).is_local());
        assert!(binding("Something", 1, 1, Some("m.gguf")).is_local());
        assert!(!binding("Anthropic (API) · claude-sonnet-4-5", 1, 1, None).is_local());
        // A CLI harness is never local: it runs a process, not a GGUF.
        assert!(!binding("CLI · claude-code", 1, 1, None).is_local());
    }

    #[test]
    fn a_bound_route_prints_what_it_is_bound_to() {
        let shown = binding("Local · qwen3-4b", 3, 1, Some("qwen3-4b.gguf")).to_string();
        assert_eq!(
            shown,
            "Local · qwen3-4b (selection 3, keys 1, gguf qwen3-4b.gguf)"
        );
        let shown = binding("Anthropic (API) · claude-sonnet-4-5", 3, 1, None).to_string();
        assert_eq!(
            shown,
            "Anthropic (API) · claude-sonnet-4-5 (selection 3, keys 1)"
        );
    }
}
