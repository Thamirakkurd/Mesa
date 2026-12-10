//! Cancellable provider generation engine.
//!
//! Network I/O lives in a spawned task, never in the session actor. Every turn
//! ends with exactly one [`GenEventKind::Finished`] event, including cancellation
//! and pre-flight build failures, so the actor can always finalize the row.
//!
//! When the request carries a tool set, [`stream`] drives the capped API
//! tool loop: stream one response, execute any calls in the guest, append
//! the results and repeat. A first HTTP 400 that rejects tools retries once
//! without them, keeping the workspace system turn in place.

mod http;
mod workspace_ctx;

pub use http::build_client;
pub use workspace_ctx::{collect_workspace_context, render_workspace_block, WorkspaceContext};

use std::sync::Arc;

use mesa_proto::{MessageStatus, ToolCallDelta};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::GEN_IDLE_TIMEOUT;
use crate::pilot::PilotService;
use crate::provider::tool_loop::{
    append_tool_turns, execute_tool_calls, loop_verdict, should_retry_without_tools, LoopVerdict,
    MAX_TOOL_ITERATIONS,
};
use crate::provider::{
    apply_gateway_headers, pump_sse, resolve_adapter, GenerationRequest, ParsedToolCall,
    PumpOutcome, StreamEvent, ToolWorkspace,
};

/// One coalescing-friendly event produced by a generation task.
#[derive(Debug, Clone, PartialEq)]
pub struct GenEvent {
    pub message_id: String,
    pub kind: GenEventKind,
}

/// Payload of a generation event. No secret data ever appears here.
#[derive(Debug, Clone, PartialEq)]
pub enum GenEventKind {
    /// Text or thinking text appended to the in-flight assistant turn.
    Delta { text: String, thinking: String },
    /// Live progress of one API tool call (running, then its result).
    ToolCall(ToolCallDelta),
    /// Token accounting reported by the provider.
    Usage {
        input_tokens: Option<u32>,
        output_tokens: Option<u32>,
    },
    /// A CLI session id captured from `stream-json`; persisted for `--resume`.
    CliSession(String),
    /// Terminal lifecycle of the assistant turn.
    Finished {
        status: MessageStatus,
        error_text: Option<String>,
    },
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
    /// Confined guest workspace for builtin tool execution, when tools are on.
    pub tool_workspace: Option<ToolWorkspace>,
    /// In-process `mesa-pilot` service for MCP tool calls, when offered.
    pub pilot: Option<Arc<PilotService>>,
}

/// Non-terminal stream failures, mapped to a final status by [`run_generation`].
enum Failure {
    Cancelled,
    Error(String),
    /// Structured HTTP failure kept for the one-shot 400 tools fallback.
    Http(http::HttpFailure),
}

/// Pump one turn to completion, then always emit one terminal event.
pub async fn run_generation(job: GenerationJob) {
    let GenerationJob {
        message_id,
        request,
        client,
        token,
        events,
        tool_workspace,
        pilot,
    } = job;
    let result = stream(
        &message_id,
        &request,
        &client,
        &token,
        &events,
        tool_workspace.as_ref(),
        pilot.as_ref(),
    )
    .await;
    let (status, error_text) = match result {
        Ok(()) => (MessageStatus::Complete, None),
        Err(Failure::Cancelled) => (MessageStatus::Cancelled, None),
        Err(Failure::Error(text)) => (MessageStatus::Error, Some(text)),
        Err(Failure::Http(failure)) => (MessageStatus::Error, Some(failure.message)),
    };
    let _ = events.send(GenEvent {
        message_id,
        kind: GenEventKind::Finished { status, error_text },
    });
}

/// One provider response: its streamed text plus any completed tool calls.
struct CollectedTurn {
    text: String,
    tool_calls: Vec<ParsedToolCall>,
}

/// Drive the (optionally tool-using) turn to completion.
///
/// Iterations are provider requests. Tool calls execute between requests;
/// the HTTP 400 tools fallback spends no iteration and fires at most once.
async fn stream(
    message_id: &str,
    request: &GenerationRequest,
    client: &reqwest::Client,
    token: &CancellationToken,
    events: &mpsc::UnboundedSender<GenEvent>,
    tool_workspace: Option<&ToolWorkspace>,
    pilot: Option<&Arc<PilotService>>,
) -> Result<(), Failure> {
    let mut current = request.clone();
    let mut tools_retried = false;
    let mut iteration = 0usize;
    loop {
        iteration += 1;
        let collected = match stream_turn(message_id, &current, client, token, events).await {
            Ok(collected) => collected,
            Err(Failure::Http(failure)) => {
                let offered = current.tool_set.is_some();
                if offered
                    && should_retry_without_tools(failure.status, &failure.body, tools_retried)
                {
                    tools_retried = true;
                    current.tool_set = None;
                    iteration -= 1;
                    continue;
                }
                return Err(Failure::Error(failure.message));
            }
            Err(other) => return Err(other),
        };
        let calls = collected.tool_calls;
        match loop_verdict(iteration, !calls.is_empty()) {
            LoopVerdict::Done => return Ok(()),
            LoopVerdict::Capped => {
                let note = format!("\n[Tool loop stopped after {MAX_TOOL_ITERATIONS} iterations]");
                let _ = events.send(GenEvent {
                    message_id: message_id.to_owned(),
                    kind: GenEventKind::Delta {
                        text: note,
                        thinking: String::new(),
                    },
                });
                return Ok(());
            }
            LoopVerdict::Continue => {}
        }
        let Some(set) = current.tool_set.clone() else {
            return Ok(());
        };
        let events_tx = events.clone();
        let mid = message_id.to_owned();
        let mut on_delta = |delta: ToolCallDelta| {
            let _ = events_tx.send(GenEvent {
                message_id: mid.clone(),
                kind: GenEventKind::ToolCall(delta),
            });
        };
        let results = execute_tool_calls(
            &calls,
            &set,
            tool_workspace,
            pilot,
            &mut on_delta,
        )
        .await;
        append_tool_turns(&mut current.turns, &collected.text, &calls, &results);
        if token.is_cancelled() {
            return Err(Failure::Cancelled);
        }
    }
}

/// Build, send and pump one provider request, collecting its tool calls.
async fn stream_turn(
    message_id: &str,
    request: &GenerationRequest,
    client: &reqwest::Client,
    token: &CancellationToken,
    events: &mpsc::UnboundedSender<GenEvent>,
) -> Result<CollectedTurn, Failure> {
    let (adapter, routed) = resolve_adapter(request)
        .ok_or_else(|| Failure::Error(format!("Unknown provider: {}", request.provider_id)))?;
    let mut spec = adapter
        .build_request(&routed)
        .map_err(|err| Failure::Error(err.to_string()))?;
    apply_gateway_headers(&mut spec, request);
    let response = tokio::select! {
        biased;
        _ = token.cancelled() => return Err(Failure::Cancelled),
        result = http::send(client, &spec) => result.map_err(Failure::Http)?,
    };
    let mut source = http::ResponseSource(response);
    let mut parser = adapter.parser();
    let mut collected = CollectedTurn {
        text: String::new(),
        tool_calls: Vec::new(),
    };
    let outcome = pump_sse(
        &mut source,
        &mut *parser,
        token,
        GEN_IDLE_TIMEOUT,
        |event| match event {
            StreamEvent::ToolCalls(calls) => collected.tool_calls.extend(calls),
            StreamEvent::Text(text) => {
                collected.text.push_str(&text);
                emit(message_id, events, StreamEvent::Text(text));
            }
            other => emit(message_id, events, other),
        },
    )
    .await;
    match outcome {
        PumpOutcome::Completed => Ok(collected),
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
        // Tool calls are collected by `stream_turn`, not forwarded as text.
        StreamEvent::ToolCalls(_) | StreamEvent::Done | StreamEvent::Error(_) => return,
    };
    let _ = events.send(GenEvent {
        message_id: message_id.to_owned(),
        kind,
    });
}
