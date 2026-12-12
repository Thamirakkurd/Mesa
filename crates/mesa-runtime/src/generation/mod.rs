//! Cancellable provider generation engine.
//!
//! Network I/O lives in a spawned task, never in the session actor. Every turn
//! ends with exactly one [`GenEventKind::Finished`] event, including cancellation
//! and pre-flight build failures, so the actor can always finalize the row.
//!
//! [`stream`] makes exactly one provider request per turn (the API loop
//! feature was removed: tools are harness/pilot features, not direct-API
//! features, and any tool calls a model still emits are collected and
//! ignored rather than executed).

mod http;
mod workspace_ctx;

pub use http::build_client;
pub use workspace_ctx::{collect_workspace_context, render_workspace_block, WorkspaceContext};

use mesa_proto::MessageStatus;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::GEN_IDLE_TIMEOUT;
use crate::local_llm::LocalLlmEnsure;
use crate::provider::{
    apply_gateway_headers, compact_history, pump_sse, resolve_adapter, GenerationRequest,
    PumpOutcome, StreamEvent, ThinkingBlock,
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
    /// Local GGUF auto-start handle (`local-gguf` turns only): ensures the
    /// managed `llama-server` is healthy before the first stream and
    /// refreshes its idle timer.
    pub local_llm: Option<LocalLlmEnsure>,
}

/// Non-terminal stream failures, mapped to a final status by [`run_generation`].
enum Failure {
    Cancelled,
    Error(String),
    // (The structured HTTP failure variant was removed with the API loop;
    // failures now map straight to `Error(String)` via `Failure::Error`.)
}

/// Pump one turn to completion, then always emit one terminal event.
pub async fn run_generation(job: GenerationJob) {
    let GenerationJob {
        message_id,
        request,
        client,
        token,
        events,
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
            stream(&message_id, &request, &client, &token, &events).await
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

/// The single provider response: its streamed text, any tool calls the
/// model emitted anyway (collected and discarded — the API loop is gone),
/// signed Anthropic thinking blocks, and usage totals.
struct CollectedTurn {
    text: String,
    thinking_blocks: Vec<ThinkingBlock>,
    usage: CollectedUsage,
}

/// Token accounting for the streamed response. Parsers report a running
/// picture (Anthropic sends input at `message_start` and the final output
/// count at `message_delta`; Gemini repeats cumulative metadata), so the
/// last reported value per field wins. [`stream`] forwards one event.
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

/// Drive the turn to completion with exactly one provider request.
///
/// The API tool loop was removed: no tools are offered, no calls are
/// executed, and there is no iteration cap or Continue/resume state.
/// History compaction (stale tool results digest, older images prune)
/// still runs once before the request so long harness-era threads stay
/// quota-cheap.
async fn stream(
    message_id: &str,
    request: &GenerationRequest,
    client: &reqwest::Client,
    token: &CancellationToken,
    events: &mpsc::UnboundedSender<GenEvent>,
) -> Result<(), Failure> {
    let mut current = request.clone();
    compact_history(&mut current.turns, &current.quota);
    let collected = match stream_turn(message_id, &current, client, token, events, "").await {
        Ok(collected) => collected,
        Err(Failure::Http(failure)) => return Err(Failure::Error(failure.message)),
        Err(other) => return Err(other),
    };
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
    Ok(())
}

/// Build, send and pump the single provider request for this turn.
///
/// A transient send failure (see [`http::is_transient`]) retries the same
/// request up to twice with the [`http::RETRY_BACKOFF`] sleeps, each of
/// which stays cancellable.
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
            // Tool calls are parsed but never executed (API loop removed).
            StreamEvent::ToolCalls(_calls) => {}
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
        // `stream_turn` (usage is forwarded once by `stream`),
        // not forwarded as text.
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
        // A later cumulative report replaces, never adds.
        usage.merge(Some(200), Some(50), 40, 12);
        assert_eq!(usage.input_tokens, Some(200));
        assert_eq!(usage.output_tokens, Some(50));
        assert_eq!(usage.cached_input_tokens, 40);
        assert_eq!(usage.thinking_tokens, 12);
    }
}
