//! Cancellable provider generation engine.
//!
//! Network I/O lives in a spawned task, never in the session actor. Every turn
//! ends with exactly one [`GenEventKind::Finished`] event, including cancellation
//! and pre-flight build failures, so the actor can always finalize the row.

mod http;

pub use http::build_client;

use std::sync::Arc;

use mesa_proto::MessageStatus;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::GEN_IDLE_TIMEOUT;
use crate::oauth::google_bearer;
use crate::provider::{
    apply_gateway_headers, pump_sse, resolve_adapter, GenerationRequest, PumpOutcome, StreamEvent,
};
use crate::shared::Shared;

/// One coalescing-friendly event produced by a generation task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenEvent {
    pub message_id: String,
    pub kind: GenEventKind,
}

/// Payload of a generation event. No secret data ever appears here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenEventKind {
    /// Text or thinking text appended to the in-flight assistant turn.
    Delta { text: String, thinking: String },
    /// Token accounting reported by the provider.
    Usage {
        input_tokens: Option<u32>,
        output_tokens: Option<u32>,
    },
    /// Terminal lifecycle of the assistant turn.
    Finished {
        status: MessageStatus,
        error_text: Option<String>,
    },
}

/// How one turn authenticates with its provider.
pub enum AuthPlan {
    Static,
    /// Refresh (if needed) the host-provided Google token before sending.
    GoogleOAuth(Arc<Shared>),
}

/// One provider turn, owned by a task spawned off the session actor.
///
/// Deliberately has no `Debug` implementation: the request carries an API key.
pub struct GenerationJob {
    pub message_id: String,
    pub request: GenerationRequest,
    pub client: reqwest::Client,
    pub token: CancellationToken,
    pub events: mpsc::UnboundedSender<GenEvent>,
    pub auth: AuthPlan,
}

/// Non-terminal stream failures, mapped to a final status by [`run_generation`].
enum Failure {
    Cancelled,
    Error(String),
}

/// Pump one turn to completion, then always emit one terminal event.
pub async fn run_generation(job: GenerationJob) {
    let GenerationJob {
        message_id,
        request,
        client,
        token,
        events,
        auth,
    } = job;
    let result = match prepare_auth(&client, &auth, request).await {
        Ok(request) => stream(&message_id, &request, &client, &token, &events).await,
        Err(text) => Err(Failure::Error(text)),
    };
    let (status, error_text) = match result {
        Ok(()) => (MessageStatus::Complete, None),
        Err(Failure::Cancelled) => (MessageStatus::Cancelled, None),
        Err(Failure::Error(text)) => (MessageStatus::Error, Some(text)),
    };
    let _ = events.send(GenEvent {
        message_id,
        kind: GenEventKind::Finished { status, error_text },
    });
}

/// Resolve OAuth credentials, if any, before the request is built.
async fn prepare_auth(
    client: &reqwest::Client,
    auth: &AuthPlan,
    mut request: GenerationRequest,
) -> Result<GenerationRequest, String> {
    let AuthPlan::GoogleOAuth(shared) = auth else {
        return Ok(request);
    };
    let (token, project) = google_bearer(client, shared).await?;
    request.api_key.clear();
    request
        .extra_headers
        .push(("authorization".to_owned(), format!("Bearer {token}")));
    if let Some(project) = project {
        request
            .extra_headers
            .push(("x-goog-user-project".to_owned(), project));
    }
    Ok(request)
}

/// Build, send and pump one provider request, mapping failures to `Failure`.
async fn stream(
    message_id: &str,
    request: &GenerationRequest,
    client: &reqwest::Client,
    token: &CancellationToken,
    events: &mpsc::UnboundedSender<GenEvent>,
) -> Result<(), Failure> {
    let (adapter, routed) = resolve_adapter(request)
        .ok_or_else(|| Failure::Error(format!("Unknown provider: {}", request.provider_id)))?;
    let mut spec = adapter
        .build_request(&routed)
        .map_err(|err| Failure::Error(err.to_string()))?;
    apply_gateway_headers(&mut spec, request);
    let response = tokio::select! {
        biased;
        _ = token.cancelled() => return Err(Failure::Cancelled),
        result = http::send(client, &spec) => result.map_err(Failure::Error)?,
    };
    let mut source = http::ResponseSource(response);
    let mut parser = adapter.parser();
    let outcome = pump_sse(
        &mut source,
        &mut *parser,
        token,
        GEN_IDLE_TIMEOUT,
        |event| emit(message_id, events, event),
    )
    .await;
    match outcome {
        PumpOutcome::Completed => Ok(()),
        PumpOutcome::Cancelled => Err(Failure::Cancelled),
        PumpOutcome::Failed(text) => Err(Failure::Error(text)),
    }
}

/// Turn one parser event into an actor event; Done/Error end up in `Finished`.
fn emit(message_id: &str, events: &mpsc::UnboundedSender<GenEvent>, event: StreamEvent) {
    let kind = match event {
        StreamEvent::Text(text) => GenEventKind::Delta {
            text,
            thinking: String::new(),
        },
        StreamEvent::Thinking(thinking) => GenEventKind::Delta {
            text: String::new(),
            thinking,
        },
        StreamEvent::Usage {
            input_tokens,
            output_tokens,
        } => GenEventKind::Usage {
            input_tokens,
            output_tokens,
        },
        StreamEvent::Done | StreamEvent::Error(_) => return,
    };
    let _ = events.send(GenEvent {
        message_id: message_id.to_owned(),
        kind,
    });
}
