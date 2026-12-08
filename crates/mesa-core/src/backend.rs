//! Synchronous, object-safe contract for agent run event sources.

use std::pin::Pin;

use futures_core::Stream;
use thiserror::Error;

use crate::run::RunId;

/// One incremental item produced by an agent run.
pub enum AgentEvent {
    Delta(String),
    Completed,
    Failed(String),
}

/// Parameters used to start a run on a backend.
pub struct RunRequest {
    pub run_id: RunId,
    pub prompt: String,
}

/// Handle returned as soon as a run has been accepted.
pub struct RunHandle {
    pub run_id: RunId,
}

/// Boxed synchronous event stream; no async runtime is involved.
pub type EventStream = Pin<Box<dyn Stream<Item = AgentEvent> + Send + 'static>>;

/// Reasons a backend cannot start a run.
#[derive(Debug, Error)]
pub enum BackendError {
    #[error("backend unavailable: {0}")]
    Unavailable(String),
}

/// A synchronous backend that starts runs and returns their event streams.
pub trait AgentBackend: Send + Sync {
    fn start_run(&self, req: RunRequest) -> Result<(RunHandle, EventStream), BackendError>;
}
