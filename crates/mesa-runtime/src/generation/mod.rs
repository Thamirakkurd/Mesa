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
use crate::local_llm::LocalLlmEnsure;
use crate::pilot::PilotService;
use crate::provider::tool_loop::{
    append_tool_turns, execute_tool_calls, loop_verdict, separator_for, should_retry_without_tools,
    LoopVerdict,
};
use crate::provider::{
    apply_gateway_headers, compact_history, pump_sse, resolve_adapter, GenerationRequest,
    ParsedToolCall, PumpOutcome, StreamEvent, ThinkingBlock, ToolWorkspace,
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
    /// Text of the iteration whose tool calls are about to execute; sent
    /// once per executed iteration so the actor can group the following
    /// tool-call deltas into one persisted trace iteration.
    IterationText(String),
    /// Token accounting reported by the provider.
    Usage {
        input_tokens: Option<u32>,
        output_tokens: Option<u32>,
        /// Prompt-cache read tokens (subset of the total input count).
        cached_input_tokens: u32,
        /// Reasoning/thinking tokens reported beside the output count.
        thinking_tokens: u32,
    },
    /// A CLI session id captured from `stream-json`; persisted for `--resume`.
    CliSession(String),
    /// The API tool loop stopped at its iteration cap; the turn can resume
    /// from a synthetic "Continue." user turn.
    Capped,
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
    /// Local GGUF auto-start handle (`local-gguf` turns only): ensures the
    /// managed `llama-server` is healthy before the first stream and
    /// refreshes its idle timer.
    pub local_llm: Option<LocalLlmEnsure>,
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
        local_llm,
    } = job;
    // Local GGUF turns auto-start the managed `llama-server` first; a
    // startup failure finishes the turn with a readable error instead of a
    // bare connection-refused from the first provider request.
    let local_ready = match &local_llm {
        Some(ensure) => ensure.ensure().await,
        None => Ok(()),
    };
    let result = match local_ready {
        Ok(()) => {
            stream(
                &message_id,
                &request,
                &client,
                &token,
                &events,
                tool_workspace.as_ref(),
                pilot.as_ref(),
            )
            .await
        }
        Err(err) => Err(Failure::Error(format!(
            "Local model failed to start: {err}"
        ))),
    };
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

/// One provider response: its streamed text plus any completed tool calls
/// and signed Anthropic thinking blocks.
struct CollectedTurn {
    text: String,
    tool_calls: Vec<ParsedToolCall>,
    thinking_blocks: Vec<ThinkingBlock>,
    usage: CollectedUsage,
}

/// Token accounting for one streamed iteration. Parsers report a running
/// picture (Anthropic sends input at `message_start` and the final output
/// count at `message_delta`; Gemini repeats cumulative metadata), so within
/// an iteration the last reported value per field wins. [`stream`] forwards
/// one summed event per iteration and the actor accumulates across
/// iterations, so a 40-iteration tool loop is billed for every request
/// instead of only the last one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CollectedUsage {
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
    cached_input_tokens: u32,
    thinking_tokens: u32,
}

impl CollectedUsage {
    fn merge(&mut self, input: Option<u32>, output: Option<u32>, cached: u32, thinking: u32) {
        if input.is_some() {
            self.input_tokens = input;
        }
        if output.is_some() {
            self.output_tokens = output;
        }
        if cached > 0 {
            self.cached_input_tokens = cached;
        }
        if thinking > 0 {
            self.thinking_tokens = thinking;
        }
    }

    fn has_any(&self) -> bool {
        self.input_tokens.is_some()
            || self.output_tokens.is_some()
            || self.cached_input_tokens > 0
            || self.thinking_tokens > 0
    }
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
    let cap = current.max_iterations.max(1);
    let mut tools_retried = false;
    let mut iteration = 0usize;
    let mut prior_text_emitted = false;
    loop {
        iteration += 1;
        // Rolling compaction: stale tool results digest and older images
        // prune before every request, so loop turns stay quota-cheap.
        compact_history(&mut current.turns, &current.quota);
        let prefix = separator_for(iteration, prior_text_emitted);
        let turn = stream_turn(message_id, &current, client, token, events, prefix).await;
        let collected = match turn {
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
        if !collected.text.is_empty() {
            prior_text_emitted = true;
        }
        // Usage is forwarded once per iteration with this request's totals;
        // the actor sums across iterations (see `CollectedUsage`).
        let usage = collected.usage;
        if usage.has_any() {
            let _ = events.send(GenEvent {
                message_id: message_id.to_owned(),
                kind: GenEventKind::Usage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cached_input_tokens: usage.cached_input_tokens,
                    thinking_tokens: usage.thinking_tokens,
                },
            });
        }
        let calls = collected.tool_calls;
        let verdict = loop_verdict(iteration, !calls.is_empty(), cap);
        if matches!(verdict, LoopVerdict::Done) {
            return Ok(());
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
        // Group boundary for the persisted trace: this iteration's text
        // precedes its tool-call deltas (see `GenEventKind::IterationText`).
        // The capped iteration executes too: its calls and results join
        // the trace and the in-memory turns, so Continue resumes from
        // their outputs instead of re-issuing (possibly mutating) calls.
        let _ = events.send(GenEvent {
            message_id: message_id.to_owned(),
            kind: GenEventKind::IterationText(collected.text.clone()),
        });
        let results = execute_tool_calls(
            &calls,
            &set,
            tool_workspace,
            pilot,
            token,
            &mut on_delta,
        )
        .await;
        append_tool_turns(
            &mut current.turns,
            &collected.text,
            &calls,
            &results,
            &collected.thinking_blocks,
        );
        if matches!(verdict, LoopVerdict::Capped) {
            let note = format!("\n\n[Tool loop paused after {cap} iterations — tap Continue]");
            let _ = events.send(GenEvent {
                message_id: message_id.to_owned(),
                kind: GenEventKind::Delta {
                    text: note,
                    thinking: String::new(),
                },
            });
            let _ = events.send(GenEvent {
                message_id: message_id.to_owned(),
                kind: GenEventKind::Capped,
            });
            return Ok(());
        }
        if token.is_cancelled() {
            return Err(Failure::Cancelled);
        }
    }
}

/// Build, send and pump one provider request, collecting its tool calls.
///
/// A transient send failure (see [`http::is_transient`]) retries the same
/// request up to twice with the [`http::RETRY_BACKOFF`] sleeps, each of
/// which stays cancellable. `text_prefix` is emitted ahead of this
/// iteration's first text chunk only (see `separator_for`).
async fn stream_turn(
    message_id: &str,
    request: &GenerationRequest,
    client: &reqwest::Client,
    token: &CancellationToken,
    events: &mpsc::UnboundedSender<GenEvent>,
    text_prefix: &'static str,
) -> Result<CollectedTurn, Failure> {
    let (adapter, routed) = resolve_adapter(request)
        .ok_or_else(|| Failure::Error(format!("Unknown provider: {}", request.provider_id)))?;
    let mut spec = adapter
        .build_request(&routed)
        .map_err(|err| Failure::Error(err.to_string()))?;
    apply_gateway_headers(&mut spec, request);
    let mut retries = 0usize;
    let response = loop {
        let result = tokio::select! {
            biased;
            _ = token.cancelled() => return Err(Failure::Cancelled),
            result = http::send(client, &spec) => result,
        };
        match result {
            Ok(response) => break response,
            Err(failure) => {
                if retries >= http::RETRY_BACKOFF.len() || !http::is_transient(&failure) {
                    return Err(Failure::Http(failure));
                }
                let delay = http::RETRY_BACKOFF[retries];
                retries += 1;
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err(Failure::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    };
    let mut source = http::ResponseSource(response);
    let mut parser = adapter.parser();
    let mut collected = CollectedTurn {
        text: String::new(),
        tool_calls: Vec::new(),
        thinking_blocks: Vec::new(),
        usage: CollectedUsage::default(),
    };
    let mut prefix_pending = !text_prefix.is_empty();
    let outcome = pump_sse(
        &mut source,
        &mut *parser,
        token,
        GEN_IDLE_TIMEOUT,
        |event| match event {
            StreamEvent::ToolCalls(calls) => collected.tool_calls.extend(calls),
            StreamEvent::ThinkingBlocks(blocks) => collected.thinking_blocks.extend(blocks),
            StreamEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
                thinking_tokens,
            } => collected.usage.merge(
                input_tokens,
                output_tokens,
                cached_input_tokens,
                thinking_tokens,
            ),
            StreamEvent::Text(text) => {
                let text = if prefix_pending {
                    prefix_pending = false;
                    format!("{text_prefix}{text}")
                } else {
                    text
                };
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
        // Tool calls, signed thinking blocks and usage are collected by
        // `stream_turn` (usage is forwarded once per iteration by
        // `stream`), not forwarded as text.
        StreamEvent::ToolCalls(_)
        | StreamEvent::ThinkingBlocks(_)
        | StreamEvent::Usage { .. }
        | StreamEvent::Done
        | StreamEvent::Error(_) => return,
    };
    let _ = events.send(GenEvent {
        message_id: message_id.to_owned(),
        kind,
    });
}

#[cfg(test)]
mod tests {
    use super::CollectedUsage;

    #[test]
    fn usage_merge_keeps_the_last_value_per_field_within_an_iteration() {
        // Anthropic shape: input + cache reads at message_start, final
        // output count at message_delta (which carries no cache fields).
        let mut usage = CollectedUsage::default();
        assert!(!usage.has_any());
        usage.merge(Some(120), Some(1), 30, 0);
        usage.merge(None, Some(45), 0, 0);
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.output_tokens, Some(45));
        assert_eq!(usage.cached_input_tokens, 30);
        assert_eq!(usage.thinking_tokens, 0);
        assert!(usage.has_any());
        // A later cumulative report replaces, never adds, within the
        // iteration; the actor is responsible for summing iterations.
        usage.merge(Some(200), Some(50), 40, 12);
        assert_eq!(usage.input_tokens, Some(200));
        assert_eq!(usage.output_tokens, Some(50));
        assert_eq!(usage.cached_input_tokens, 40);
        assert_eq!(usage.thinking_tokens, 12);
    }
}
