//! The selected model as one decision at a time (Mesa 17).
//!
//! Every provider, local GGUF included, answers through the same isolated,
//! tool-free generation the Pilot planners use: two messages (system and user),
//! no chat history, no attachment, no project and nothing written to chat
//! storage. The reply must be exactly one JSON object, which the executor
//! validates, so a model without native tool calling works the same as one with.

use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::prompt::{system_prompt, user_prompt};
use super::{AgentModel, Fut, ModelContext};
use crate::pilot::session_prompt::PlannerTurn;
use crate::pilot::session_run::SessionPlanner;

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
