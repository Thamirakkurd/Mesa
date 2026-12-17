//! Cancellable provider generation engine.
//!
//! Network I/O lives in a spawned task, never in the session actor. Every turn
//! ends with exactly one [`GenEventKind::Finished`] event, including cancellation
//! and pre-flight build failures, so the actor can always finalize the row.
//!
//! When the request carries a tool set, [`stream`] drives the **unlimited**
//! API tool loop: stream one response, execute any calls in the guest,
//! append the results and repeat until the model stops calling tools, the
//! user taps Stop, a fatal error occurs, or the runaway guard pauses the
//! turn. Chat turns also pause once the configured tool-turn cap is spent
//! (the Continue chip); unattended turns (Orchestrator stages, Table seats)
//! have no chip to tap, so they run to a much higher ceiling and fail loudly
//! instead of stopping silently with nothing written. A reply cut off by the
//! output-token limit (`max_tokens`/`length`) auto-continues seamlessly up to
//! the request's auto-continue budget, then pauses with the Continue chip.
//! HTTP 400 recovery never silently strips
//! tools: a thinking+tools clash retries with tools intact (thinking
//! dropped and noted), and a genuine tool-schema rejection retries only
//! with a visible in-turn banner naming the exact provider error.
//!
//! Interactive Single API chat also compacts its outgoing context right after
//! Quota Saver (see `provider::compact`), before every request of the turn.
//! A confirmed context overflow shrinks the context and retries a bounded
//! number of times, before the HTTP 400 ladder above is ever considered.

#[cfg(test)]
mod compaction_tests;
mod http;
#[cfg(test)]
mod replay_pipeline_tests;
mod workspace_ctx;

pub use http::build_client;
pub use workspace_ctx::{collect_workspace_context, render_workspace_block, WorkspaceContext};

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use mesa_core::{MessageRole, ThinkingLevel};
use mesa_proto::{MessageStatus, ToolCallDelta};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::GEN_IDLE_TIMEOUT;
use crate::local_llm::LocalLlmEnsure;
use crate::pilot::{PilotOwner, PilotService};
use crate::provider::tool_loop::{
    append_tool_turns, classify_http_400, execute_tool_calls, loop_verdict, separator_for,
    thinking_disabled_notice, tools_disabled_notice, Http400Retry, LoopVerdict, RunawayGuard,
    READ_LOOP_NOTICE,
};
use crate::provider::{
    apply_gateway_headers, attachment_tokens, compact, compact_history, dialect_for,
    estimate_request, is_context_overflow, overflow_ceiling, pump_sse, resolve_adapter, ChatTurn,
    CompactBudget, GenerationRequest, ParsedToolCall, PumpOutcome, StreamEvent, ThinkingBlock,
    ToolWorkspace,
};

/// One coalescing-friendly event produced by a generation task.
#[derive(Debug, Clone, PartialEq)]
pub struct GenEvent {
    pub message_id: String,
    /// Immutable generation id allocated by the session actor before spawn.
    pub generation_id: u64,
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
    /// The CLI itself is running (sent at most once per spawn attempt, bound
    /// to the run's message/section id and generation id). The sole signal
    /// that can authorize a Pilot-capable CLI run to reopen a stopped
    /// loopback bridge.
    ///
    /// A direct launch sends it once `spawn` succeeded, because the spawned
    /// program is the CLI. A guest (PRoot) launch spawns only the outer
    /// launcher, which says nothing about the CLI (it may be missing, or fail
    /// to execute after being found), so it sends `Started` only on evidence
    /// the running CLI itself produced: its own structured initialization
    /// record on stdout (Claude Code, `agy`), or the acknowledgement of the
    /// MCP child it started presenting this attempt's launch token over the
    /// bridge (every CLI, including plain-text `dsh`). Command lookup, a
    /// marker printed before `exec`, elapsed time, arbitrary output and the
    /// absence of errors are never evidence; a guest program that fails to
    /// run, or that runs without producing any, never sends it. The token and
    /// the signal belong to one attempt: Stop, disabling `mesa-pilot`,
    /// cancellation, replacement, failure and retry invalidate them.
    Started,
    /// The turn paused (runaway guard or spent auto-continue budget); it
    /// can resume from the Continue chip with a synthetic "Continue." turn.
    Capped,
    /// The outgoing context was compacted for this reply. Sent at most once
    /// per generation; the text is a status notice, never assistant text.
    Compacted(String),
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
    /// Immutable generation id bound by the session actor before spawn.
    pub generation_id: u64,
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
    /// True for Orchestrator stages and Table seats. Those have no chat
    /// bubble to tap Continue on, so the tool-loop cap must not silently
    /// end them: the loop keeps going (the runaway guard still bounds a
    /// stuck model) instead of pausing into a dead end.
    pub unattended: bool,
}

/// Maximum automatic continuations after a mid-stream network drop.
const MAX_MID_STREAM_RECOVERIES: usize = 2;

/// Cooldown before reconnecting after a mid-stream network drop.
const MID_STREAM_RECOVERY_DELAY: Duration = Duration::from_millis(1500);

/// Output-token continuations an unattended turn may take on its own: the
/// chat budget times eight, so a long section is not cut off at max_tokens
/// with nobody there to tap Continue.
const UNATTENDED_AUTO_CONTINUES: usize = 24;

/// The output-token continuations one turn may take on its own. An unattended
/// turn with a budget gets the unattended budget. A request that asks for zero
/// (the Pilot planner: one bounded, complete reply) keeps zero, even unattended.
fn continue_budget(unattended: bool, requested: usize) -> usize {
    if unattended && requested > 0 {
        UNATTENDED_AUTO_CONTINUES
    } else {
        requested
    }
}

/// Newest turns the compactor always keeps verbatim: the latest tool batch
/// and the messages around it.
const COMPACT_RECENT_TURNS: usize = 8;

/// Retries after a confirmed context overflow before the error is surfaced.
const MAX_OVERFLOW_RETRIES: usize = 2;

/// Hard safety ceiling for the tool loop, chat and unattended alike: ten
/// times the configured cap, at least 1000 turns.
///
/// The configured value (Settings → Agent, 10–100) used to *stop* a reply:
/// single-mode chat paused there and Orchestrator stages ended there with
/// nothing written. It now scales the ceiling instead — a real long task is
/// never cut off, and only a genuinely stuck model reaches the wall.
pub fn tool_loop_ceiling(max_tool_turns: usize) -> usize {
    max_tool_turns.saturating_mul(10).max(1_000)
}

/// Non-terminal stream failures, mapped to a final status by [`run_generation`].
#[derive(Debug)]
enum Failure {
    Cancelled,
    Error(String),
    /// Structured HTTP failure kept for the HTTP 400 recovery ladder
    /// (drop thinking / bannered tools strip) in [`stream`].
    Http(http::HttpFailure),
    /// Transient mid-stream drop after text was already emitted; handled
    /// in [`stream`] up to [`MAX_MID_STREAM_RECOVERIES`].
    MidStreamDrop {
        partial: Box<CollectedTurn>,
        message: String,
    },
}

/// Pump one turn to completion, then always emit one terminal event.
pub async fn run_generation(job: GenerationJob) {
    let GenerationJob {
        message_id,
        generation_id,
        request,
        client,
        token,
        events,
        tool_workspace,
        pilot,
        local_llm,
        unattended,
    } = job;
    let sink = EventSink {
        message_id: &message_id,
        generation_id,
        tx: &events,
    };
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
                &sink,
                &request,
                &client,
                &token,
                TurnEnv {
                    tool_workspace: tool_workspace.as_ref(),
                    pilot: pilot.as_ref(),
                    unattended,
                },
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
        Err(Failure::MidStreamDrop { message, .. }) => (MessageStatus::Error, Some(message)),
    };
    sink.send(GenEventKind::Finished { status, error_text });
}

/// Event sender bound to one immutable `(message_id, generation_id)` pair.
#[derive(Clone, Copy)]
struct EventSink<'a> {
    message_id: &'a str,
    generation_id: u64,
    tx: &'a mpsc::UnboundedSender<GenEvent>,
}

impl EventSink<'_> {
    fn send(&self, kind: GenEventKind) {
        let _ = self.tx.send(GenEvent {
            message_id: self.message_id.to_owned(),
            generation_id: self.generation_id,
            kind,
        });
    }
}

/// One provider response: its streamed text plus any completed tool calls,
/// signed Anthropic thinking blocks, the stop reason, and usage totals.
#[derive(Debug)]
struct CollectedTurn {
    text: String,
    tool_calls: Vec<ParsedToolCall>,
    thinking_blocks: Vec<ThinkingBlock>,
    finish_reason: Option<String>,
    usage: CollectedUsage,
    emitted_thinking: bool,
}

/// Token accounting for one streamed iteration. Parsers report a running
/// picture (Anthropic sends input at `message_start` and the final output
/// count at `message_delta`; Gemini repeats cumulative metadata), so within
/// an iteration the last reported value per field wins. [`stream`] forwards
/// one summed event per iteration and the actor accumulates across
/// iterations, so every request of an unlimited loop is billed.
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

/// Ambient runtime resources for one streamed turn.
struct TurnEnv<'a> {
    tool_workspace: Option<&'a ToolWorkspace>,
    pilot: Option<&'a Arc<PilotService>>,
    /// Orchestrator stages and Table seats: no Continue chip exists, so the
    /// tool-loop cap and the truncation pause do not apply.
    unattended: bool,
}

/// Drive the (optionally tool-using) turn to completion.
///
/// Iterations are provider requests and are **unlimited**: tool calls
/// execute between requests until the model stops calling, the user taps
/// Stop, or a fatal error lands. Rolling compaction runs before every
/// request. HTTP 400 recovery spends no iteration: a thinking+tools clash
/// retries with tools intact (thinking dropped, noted in the turn), and a
/// genuine tool-schema rejection retries once without tools behind a
/// visible banner — never a silent strip. A `max_tokens`/`length`
/// truncation stitches via a synthetic Continue turn until the
/// auto-continue budget is spent, then pauses for the manual chip.
async fn stream(
    sink: &EventSink<'_>,
    request: &GenerationRequest,
    client: &reqwest::Client,
    token: &CancellationToken,
    env: TurnEnv<'_>,
) -> Result<(), Failure> {
    let TurnEnv {
        tool_workspace,
        pilot,
        unattended,
    } = env;
    let mut current = request.clone();
    let mut active_client = client.clone();
    let mut dropped_thinking = false;
    let mut stripped_tools = false;
    let mut auto_continues = 0usize;
    let mut mid_stream_recoveries = 0usize;
    // Tool-loop budget per reply (Settings → Agent, 10–100). Pauses with
    // the same Continue chip as the runaway guard instead of looping
    // forever on a stuck model.
    let mut tool_turns = 0usize;
    let max_tool_turns = current.quota.max_tool_turns as usize;
    // Both chat and unattended runs scale the configured cap into a high
    // safety ceiling: chat pauses at it (Continue chip), unattended fails
    // loudly there since it has no chip to tap.
    let turn_ceiling = tool_loop_ceiling(max_tool_turns);
    let auto_continue_limit = continue_budget(unattended, current.auto_continue_limit);
    let mut guard = RunawayGuard::default();
    let mut prior_text_emitted = false;
    let mut prior_thinking_emitted = false;
    let mut after_tool_iteration = false;
    // A `max_tokens` continuation stitches onto the partial text: injecting
    // a `\n\n` separator could split a sentence or a code fence in half.
    let mut auto_continuing = false;
    let mut compaction = CompactState::default();
    let mut iteration = 0usize;
    loop {
        iteration += 1;
        prepare_outgoing(sink, &mut current, &mut compaction, unattended);
        let prefix = if auto_continuing {
            ""
        } else {
            separator_for(if after_tool_iteration { 2 } else { 1 }, prior_text_emitted)
        };
        let thinking_prefix = if iteration >= 2 && prior_thinking_emitted {
            "\n\n"
        } else {
            ""
        };
        let collected = match stream_turn(
            sink,
            &current,
            &mut active_client,
            token,
            prefix,
            thinking_prefix,
        )
        .await
        {
            Ok(collected) => collected,
            Err(Failure::Http(failure)) => {
                // A confirmed context overflow is answered by shrinking the
                // context, never by stripping tools or thinking, so it is
                // checked before the HTTP 400 ladder. Unattended runs keep
                // the ladder exactly as before.
                if !unattended && is_context_overflow(failure.status, &failure.body) {
                    let cancelled = token.is_cancelled();
                    match overflow_step(sink, &mut current, &mut compaction, cancelled) {
                        OverflowStep::Retry => {
                            iteration -= 1;
                            continue;
                        }
                        OverflowStep::Cancelled => return Err(Failure::Cancelled),
                        OverflowStep::Surrender => return Err(Failure::Error(failure.message)),
                    }
                }
                match apply_http_retry(
                    failure,
                    &mut current,
                    &mut dropped_thinking,
                    &mut stripped_tools,
                    sink,
                ) {
                    Ok(()) => {
                        iteration -= 1;
                        continue;
                    }
                    Err(message) => return Err(Failure::Error(message)),
                }
            }
            Err(Failure::MidStreamDrop { partial, message }) => {
                recover_mid_stream_drop(
                    sink,
                    &partial,
                    message,
                    &mut mid_stream_recoveries,
                    &mut prior_text_emitted,
                    &mut prior_thinking_emitted,
                    &mut after_tool_iteration,
                    &mut current.turns,
                    &mut active_client,
                    token,
                )
                .await?;
                continue;
            }
            Err(other) => return Err(other),
        };
        prior_text_emitted |= !collected.text.is_empty();
        prior_thinking_emitted |= collected.emitted_thinking;
        forward_usage(sink, collected.usage);
        let calls = collected.tool_calls.clone();
        match loop_verdict(
            !calls.is_empty(),
            collected.finish_reason.as_deref(),
            auto_continues,
            auto_continue_limit,
        ) {
            LoopVerdict::Done => return Ok(()),
            LoopVerdict::AutoContinue => {
                append_continuation_turns(&mut current.turns, &collected);
                auto_continues += 1;
                after_tool_iteration = false;
                auto_continuing = true;
                continue;
            }
            LoopVerdict::PausedTruncated => {
                if unattended {
                    return Err(Failure::Error(
                        "Output truncated at max tokens and nobody could continue it".to_owned(),
                    ));
                }
                let note = "\n\n[Output truncated at max tokens — tap Continue to resume]";
                emit_note(sink, note.to_owned());
                send_capped(sink);
                return Ok(());
            }
            LoopVerdict::Continue => {}
        }
        auto_continuing = false;
        let Some(mut set) = current.tool_set.clone() else {
            return Ok(());
        };
        // Bind pilot calls to this generation before its first possible
        // action: the generation's own token is the request identity, so a
        // user Stop outlives every individual call, reply and retry.
        set.pilot_owner = Some(PilotOwner::new(
            set.gen_tag.as_deref().unwrap_or(sink.message_id),
            sink.generation_id,
            token.clone(),
        ));
        // Tool-loop cap: pause before spending another iteration once the
        // configured budget is exhausted. The Continue chip resumes the
        // same way as the runaway-guard pause.
        if tool_turns >= turn_ceiling {
            if unattended {
                return Err(Failure::Error(format!(
                    "Tool loop stopped after {tool_turns} tool turns without finishing"
                )));
            }
            let note =
                format!("\n\n[Tool loop paused after {tool_turns} tool turns — tap Continue]");
            emit_note(sink, note);
            send_capped(sink);
            return Ok(());
        }
        tool_turns += 1;
        if let Some(failure) = run_tool_step(
            sink,
            &mut current.turns,
            &collected,
            &calls,
            &set,
            tool_workspace,
            pilot,
            token,
            &mut guard,
            unattended,
        )
        .await
        {
            return failure;
        }
        after_tool_iteration = true;
    }
}

/// Recover from a mid-stream connection drop by recording partial output and backing off.
#[allow(clippy::too_many_arguments)]
async fn recover_mid_stream_drop(
    sink: &EventSink<'_>,
    partial: &CollectedTurn,
    message: String,
    mid_stream_recoveries: &mut usize,
    prior_text_emitted: &mut bool,
    prior_thinking_emitted: &mut bool,
    after_tool_iteration: &mut bool,
    turns: &mut Vec<ChatTurn>,
    active_client: &mut reqwest::Client,
    token: &CancellationToken,
) -> Result<(), Failure> {
    if *mid_stream_recoveries >= MAX_MID_STREAM_RECOVERIES {
        return Err(Failure::Error(message));
    }
    *mid_stream_recoveries += 1;
    if !partial.text.is_empty() {
        *prior_text_emitted = true;
    }
    if partial.emitted_thinking {
        *prior_thinking_emitted = true;
    }
    forward_usage(sink, partial.usage);
    append_mid_stream_recovery_turns(turns, partial);
    *after_tool_iteration = false;
    *active_client = http::build_client();
    tokio::select! {
        biased;
        _ = token.cancelled() => Err(Failure::Cancelled),
        _ = tokio::time::sleep(MID_STREAM_RECOVERY_DELAY) => Ok(()),
    }
}

/// Execute one iteration's tool calls, update history/guard, and pause or cancel if needed.
#[allow(clippy::too_many_arguments)]
async fn run_tool_step(
    sink: &EventSink<'_>,
    turns: &mut Vec<ChatTurn>,
    collected: &CollectedTurn,
    calls: &[ParsedToolCall],
    set: &crate::provider::ToolSet,
    tool_workspace: Option<&ToolWorkspace>,
    pilot: Option<&Arc<PilotService>>,
    token: &CancellationToken,
    guard: &mut RunawayGuard,
    unattended: bool,
) -> Option<Result<(), Failure>> {
    let events_tx = sink.tx.clone();
    let mid = sink.message_id.to_owned();
    let gid = sink.generation_id;
    let mut on_delta = |delta: ToolCallDelta| {
        let _ = events_tx.send(GenEvent {
            message_id: mid.clone(),
            generation_id: gid,
            kind: GenEventKind::ToolCall(delta),
        });
    };
    // Group boundary for the persisted trace: this iteration's text
    // precedes its tool-call deltas (see `GenEventKind::IterationText`).
    sink.send(GenEventKind::IterationText(collected.text.clone()));
    let results = execute_tool_calls(calls, set, tool_workspace, pilot, token, &mut on_delta).await;
    guard.record(calls, &results);
    guard.record_reads(calls, &results, &|name| {
        set.mcp.iter().any(|tool| tool.name == name)
    });
    append_tool_turns(
        turns,
        &collected.text,
        calls,
        &results,
        &collected.thinking_blocks,
    );
    // Every call/result pair is already recorded above; Stop outranks a pause.
    if guard.read_loop_tripped() && !token.is_cancelled() {
        if unattended {
            return Some(Err(Failure::Error(
                "Tool loop stopped: repeated successful reads returned identical results"
                    .to_owned(),
            )));
        }
        emit_note(sink, format!("\n\n{READ_LOOP_NOTICE}"));
        send_capped(sink);
        return Some(Ok(()));
    }
    if guard.tripped() {
        if unattended {
            return Some(Err(Failure::Error(
                "Tool loop stopped: repeated identical failing tool calls".to_owned(),
            )));
        }
        emit_note(
            sink,
            "\n\n[Tool loop paused: repeated identical failing tool calls — tap Continue]"
                .to_owned(),
        );
        send_capped(sink);
        return Some(Ok(()));
    }
    if token.is_cancelled() {
        return Some(Err(Failure::Cancelled));
    }
    None
}

/// Whether the adapter puts a thinking or effort field on the wire for
/// `request`, read from the built body rather than from the requested level.
/// OpenAI legacy ids send no `reasoning_effort`, a model without thinking sends
/// no `thinking`, and a pending unsigned tool turn omits `thinking`.
fn request_sends_thinking(request: &GenerationRequest) -> bool {
    let Some((adapter, routed)) = resolve_adapter(request) else {
        return false;
    };
    let Ok(spec) = adapter.build_request(&routed) else {
        return false;
    };
    let body = &spec.body;
    body.get("reasoning_effort").is_some()
        || body.get("thinking").is_some()
        || body.pointer("/generationConfig/thinkingConfig").is_some()
}

/// Apply one rung of the HTTP 400 recovery ladder to the live request.
///
/// `Ok(())` means the request was adjusted (thinking dropped with tools
/// intact, or tools stripped behind a visible banner) and the caller must
/// retry without spending an iteration. `Err(message)` is a failure the
/// ladder does not cover; the caller surfaces it as the turn error.
fn apply_http_retry(
    failure: http::HttpFailure,
    current: &mut GenerationRequest,
    dropped_thinking: &mut bool,
    stripped_tools: &mut bool,
    sink: &EventSink<'_>,
) -> Result<(), String> {
    // Only a request that really carried a thinking or effort field can have
    // been rejected for one. A requested level the adapter omits (a legacy id,
    // or a model without thinking) must not trigger the thinking rung, which
    // would retry an identical request.
    let thinking_on = request_sends_thinking(current);
    let retry = classify_http_400(
        failure.status,
        &failure.body,
        thinking_on,
        *dropped_thinking,
        *stripped_tools,
    );
    match retry {
        Http400Retry::DropThinkingKeepTools => {
            *dropped_thinking = true;
            current.thinking = ThinkingLevel::Off;
            emit_note(
                sink,
                thinking_disabled_notice(failure.status, &failure.body, &failure.message),
            );
            Ok(())
        }
        // The bannered strip only makes sense when tools were actually
        // offered; without them the rejection is a plain fatal error.
        Http400Retry::StripToolsWithBanner if current.tool_set.is_some() => {
            *stripped_tools = true;
            current.tool_set = None;
            emit_note(
                sink,
                tools_disabled_notice(failure.status, &failure.body, &failure.message),
            );
            Ok(())
        }
        Http400Retry::StripToolsWithBanner | Http400Retry::GiveUp => Err(failure.message),
    }
}

/// Forward one iteration's usage totals; the actor sums across iterations.
fn forward_usage(sink: &EventSink<'_>, usage: CollectedUsage) {
    if usage.has_any() {
        sink.send(GenEventKind::Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cached_input_tokens: usage.cached_input_tokens,
            thinking_tokens: usage.thinking_tokens,
        });
    }
}

/// Append a visible bracket note to the in-flight turn (recovery banners,
/// pause markers) so nothing about a degraded turn is ever silent.
fn emit_note(sink: &EventSink<'_>, text: String) {
    sink.send(GenEventKind::Delta {
        text,
        thinking: String::new(),
    });
}

/// Mark the turn paused-but-resumable (the Continue chip) without ending it
/// as an error.
fn send_capped(sink: &EventSink<'_>) {
    sink.send(GenEventKind::Capped);
}

/// Per-generation compaction state for interactive chat.
#[derive(Default)]
struct CompactState {
    /// Token ceiling a confirmed context overflow lowered, if any.
    ceiling: Option<usize>,
    /// Whether this generation's one compaction notice has been sent.
    announced: bool,
    /// Overflow retries spent, bounded by [`MAX_OVERFLOW_RETRIES`].
    overflow_retries: usize,
}

/// The compaction budget for one outgoing request: the default 32k trigger
/// and 24k target, narrowed to `ceiling` after a confirmed overflow. Schemas
/// follow the live tool set and wire dialect, and attachments are estimated
/// from their kind without reading their bytes.
fn compaction_budget(request: &GenerationRequest, ceiling: Option<usize>) -> CompactBudget {
    let mut budget = CompactBudget {
        tool_set: request.tool_set.clone(),
        dialect: dialect_for(request),
        extra_tokens: attachment_tokens(&request.attachments),
        ..CompactBudget::default()
    };
    if let Some(ceiling) = ceiling {
        budget.trigger_tokens = budget.trigger_tokens.min(ceiling);
        budget.target_tokens = budget.target_tokens.min(ceiling);
    }
    budget
}

/// Quota Saver replay, then Step 3 compaction, before every provider call of a
/// turn. Unattended runs keep only the digest step. Shared by `stream` and the
/// replay pipeline test.
fn prepare_outgoing(
    sink: &EventSink<'_>,
    current: &mut GenerationRequest,
    state: &mut CompactState,
    unattended: bool,
) {
    compact_history(&mut current.turns, &current.quota);
    if !unattended {
        compact_outgoing(sink, current, state);
    }
}

/// Compact the outgoing context in place. Returns whether anything shrank.
/// The status notice goes out at most once per generation, through the
/// generation event stream so the session can route it as a notice.
fn compact_outgoing(
    sink: &EventSink<'_>,
    current: &mut GenerationRequest,
    state: &mut CompactState,
) -> bool {
    let budget = compaction_budget(current, state.ceiling);
    let outcome = compact(&mut current.turns, COMPACT_RECENT_TURNS, 0, &budget);
    if outcome.stopped_at_protected {
        log::debug!("context compaction stopped: only protected content is left");
    }
    if outcome.compacted && !state.announced {
        state.announced = true;
        if let Some(text) = outcome.notice() {
            sink.send(GenEventKind::Compacted(text));
        }
    }
    outcome.compacted
}

/// What a confirmed context overflow does to the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverflowStep {
    /// The context really shrank: repeat the same request. No tool ran for
    /// it, because tools only run after a response has streamed.
    Retry,
    /// Stop was tapped: the turn ends as cancelled, nothing is retried.
    Cancelled,
    /// The retry budget is spent or nothing could shrink: surface the error.
    Surrender,
}

/// Decide one confirmed context overflow. Shrinking happens here, before the
/// request is repeated, and only a shrink that actually happened earns a
/// retry. Stop and the retry budget always win over a retry.
fn overflow_step(
    sink: &EventSink<'_>,
    current: &mut GenerationRequest,
    state: &mut CompactState,
    cancelled: bool,
) -> OverflowStep {
    if cancelled {
        return OverflowStep::Cancelled;
    }
    if state.overflow_retries >= MAX_OVERFLOW_RETRIES {
        return OverflowStep::Surrender;
    }
    state.overflow_retries += 1;
    let estimate = estimate_request(&current.turns, &compaction_budget(current, None));
    state.ceiling = Some(overflow_ceiling(estimate));
    if compact_outgoing(sink, current, state) {
        OverflowStep::Retry
    } else {
        OverflowStep::Surrender
    }
}

/// Append the partial assistant turn plus a synthetic Continue user turn so
/// the next request stitches onto the truncated reply mid-sentence.
fn append_continuation_turns(turns: &mut Vec<ChatTurn>, collected: &CollectedTurn) {
    let mut assistant = ChatTurn::new(MessageRole::Assistant, collected.text.clone());
    assistant.thinking_blocks = collected.thinking_blocks.clone();
    turns.push(assistant);
    turns.push(ChatTurn::synthetic_prompt("Continue."));
}

/// Append the partial assistant turn plus a continuation prompt after a
/// transient mid-stream network drop.
fn append_mid_stream_recovery_turns(turns: &mut Vec<ChatTurn>, partial: &CollectedTurn) {
    let mut assistant = ChatTurn::new(MessageRole::Assistant, partial.text.clone());
    assistant.thinking_blocks = partial.thinking_blocks.clone();
    turns.push(assistant);
    turns.push(ChatTurn::synthetic_prompt(
        "Continue from where your response was cut off by a network drop. \
         Do not repeat already written text.",
    ));
}

/// Build, send and pump one provider request, collecting its tool calls.
async fn stream_turn(
    sink: &EventSink<'_>,
    request: &GenerationRequest,
    client: &mut reqwest::Client,
    token: &CancellationToken,
    text_prefix: &'static str,
    thinking_prefix: &'static str,
) -> Result<CollectedTurn, Failure> {
    let (adapter, routed) = resolve_adapter(request)
        .ok_or_else(|| Failure::Error(format!("Unknown provider: {}", request.provider_id)))?;
    let mut spec = adapter
        .build_request(&routed)
        .map_err(|err| Failure::Error(err.to_string()))?;
    apply_gateway_headers(&mut spec, request);
    retry_turn(token, client, &mut |active_client| {
        let active_client = active_client.clone();
        let adapter = adapter.as_ref();
        let spec = &spec;
        async move {
            let response = tokio::select! {
                biased;
                _ = token.cancelled() => return Err(RetryOutcome::Fatal(Failure::Cancelled)),
                result = http::send(&active_client, spec) => result,
            };
            let response = match response {
                Ok(response) => response,
                Err(failure) => return Err(RetryOutcome::from(Failure::Http(failure))),
            };
            pump_turn(sink, adapter, response, token, text_prefix, thinking_prefix)
                .await
                .map_err(|err| match err {
                    PumpTurnError::Failure(failure) => RetryOutcome::Fatal(failure),
                    PumpTurnError::Transient(message) => RetryOutcome::Transient(message),
                    PumpTurnError::MidStreamDrop { partial, message } => {
                        RetryOutcome::MidStreamDrop { partial, message }
                    }
                })
        }
    })
    .await
}

/// Shared retry policy for request sends and pre-output stream drops.
async fn retry_turn<F, Fut>(
    token: &CancellationToken,
    client: &mut reqwest::Client,
    attempt: &mut F,
) -> Result<CollectedTurn, Failure>
where
    F: FnMut(&reqwest::Client) -> Fut,
    Fut: Future<Output = Result<CollectedTurn, RetryOutcome>>,
{
    let mut retries = 0usize;
    loop {
        match attempt(client).await {
            Ok(collected) => return Ok(collected),
            Err(RetryOutcome::Fatal(failure)) => return Err(failure),
            Err(RetryOutcome::MidStreamDrop { partial, message }) => {
                return Err(Failure::MidStreamDrop { partial, message });
            }
            Err(RetryOutcome::Transient(last_err)) if retries >= http::RETRY_BACKOFF.len() => {
                return Err(Failure::Error(format!(
                    "connection lost after retries: {last_err}"
                )));
            }
            Err(RetryOutcome::Transient(_)) => {
                let delay = http::RETRY_BACKOFF[retries];
                retries += 1;
                *client = http::build_client();
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err(Failure::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

/// An attempt failed fatally, with a retryable error, or mid-stream after text.
enum RetryOutcome {
    Fatal(Failure),
    Transient(String),
    MidStreamDrop {
        partial: Box<CollectedTurn>,
        message: String,
    },
}

impl From<Failure> for RetryOutcome {
    fn from(failure: Failure) -> Self {
        if let Failure::Http(http_failure) = &failure {
            if http::is_transient(http_failure) {
                return Self::Transient(http_failure.message.clone());
            }
        }
        Self::Fatal(failure)
    }
}

/// Why one streamed response could not be collected.
enum PumpTurnError {
    Failure(Failure),
    /// Safe to retry only before any answer text has escaped to the UI.
    Transient(String),
    /// Stream dropped after answer text was already emitted.
    MidStreamDrop {
        partial: Box<CollectedTurn>,
        message: String,
    },
}

/// Collect one response. The prefixes are emitted ahead of this iteration's
/// first text/thinking chunk only.
async fn pump_turn(
    sink: &EventSink<'_>,
    adapter: &dyn crate::provider::ProviderAdapter,
    response: reqwest::Response,
    token: &CancellationToken,
    text_prefix: &'static str,
    thinking_prefix: &'static str,
) -> Result<CollectedTurn, PumpTurnError> {
    let mut source = http::ResponseSource(response);
    let mut parser = adapter.parser();
    let mut collected = CollectedTurn {
        text: String::new(),
        tool_calls: Vec::new(),
        thinking_blocks: Vec::new(),
        finish_reason: None,
        usage: CollectedUsage::default(),
        emitted_thinking: false,
    };
    let mut text_prefix_pending = !text_prefix.is_empty();
    let mut thinking_prefix_pending = !thinking_prefix.is_empty();
    let mut emitted_text = false;
    let outcome = pump_sse(
        &mut source,
        &mut *parser,
        token,
        GEN_IDLE_TIMEOUT,
        |event| match event {
            StreamEvent::ToolCalls(calls) => {
                collected.tool_calls.extend(calls);
            }
            StreamEvent::FinishReason(reason) => collected.finish_reason = Some(reason),
            StreamEvent::ThinkingBlocks(blocks) => {
                collected.thinking_blocks.extend(blocks);
            }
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
                emitted_text = true;
                let text = if text_prefix_pending {
                    text_prefix_pending = false;
                    format!("{text_prefix}{text}")
                } else {
                    text
                };
                collected.text.push_str(&text);
                emit(sink, StreamEvent::Text(text));
            }
            StreamEvent::Thinking(thinking) => {
                collected.emitted_thinking = true;
                let thinking = if thinking_prefix_pending {
                    thinking_prefix_pending = false;
                    format!("{thinking_prefix}{thinking}")
                } else {
                    thinking
                };
                emit(sink, StreamEvent::Thinking(thinking));
            }
            other => emit(sink, other),
        },
    )
    .await;
    classify_pump_outcome(outcome, collected, emitted_text)
}

/// Classify the SSE pump outcome into completion, pre-text retry, or mid-stream drop.
fn classify_pump_outcome(
    outcome: PumpOutcome,
    collected: CollectedTurn,
    emitted_text: bool,
) -> Result<CollectedTurn, PumpTurnError> {
    match outcome {
        PumpOutcome::Completed => Ok(collected),
        PumpOutcome::Cancelled => Err(PumpTurnError::Failure(Failure::Cancelled)),
        PumpOutcome::Failed(text) => {
            let failure = http::HttpFailure {
                status: 0,
                body: String::new(),
                message: text.clone(),
            };
            if http::is_transient(&failure) {
                if !emitted_text {
                    Err(PumpTurnError::Transient(text))
                } else {
                    Err(PumpTurnError::MidStreamDrop {
                        partial: Box::new(collected),
                        message: text,
                    })
                }
            } else {
                Err(PumpTurnError::Failure(Failure::Error(text)))
            }
        }
    }
}

/// Turn one parser event into an actor event; Done/Error end up in `Finished`.
fn emit(sink: &EventSink<'_>, event: StreamEvent) {
    let kind = match event {
        StreamEvent::Text(text) => GenEventKind::Delta {
            text,
            thinking: String::new(),
        },
        StreamEvent::Thinking(thinking) => GenEventKind::Delta {
            text: String::new(),
            thinking,
        },
        // Tool calls, signed thinking blocks, the stop reason and usage are
        // collected by `stream_turn` (usage is forwarded once per iteration
        // by `stream`), not forwarded as text.
        StreamEvent::ToolCalls(_)
        | StreamEvent::ThinkingBlocks(_)
        | StreamEvent::FinishReason(_)
        | StreamEvent::Usage { .. }
        | StreamEvent::Done
        | StreamEvent::Error(_) => return,
    };
    sink.send(kind);
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use tokio_util::sync::CancellationToken;

    use super::{
        append_mid_stream_recovery_turns, classify_pump_outcome, continue_budget, retry_turn,
        tool_loop_ceiling, CollectedTurn, CollectedUsage, Failure, PumpTurnError, RetryOutcome,
        UNATTENDED_AUTO_CONTINUES,
    };
    use crate::provider::{
        pump_sse, ChunkSource, PumpOutcome, SseEvent, StreamEvent, StreamParser,
    };

    type FnSource = Box<dyn FnMut() -> Result<Option<Vec<u8>>, String> + Send>;

    struct TestSource(FnSource);

    impl ChunkSource for TestSource {
        fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, String>> + Send {
            let result = (self.0)();
            async move { result }
        }
    }

    struct TestParser {
        first: Option<String>,
    }

    impl StreamParser for TestParser {
        fn on_event(&mut self, _event: &SseEvent) -> Vec<StreamEvent> {
            match self.first.take() {
                Some(text) => vec![StreamEvent::Text(text)],
                None => Vec::new(),
            }
        }
    }

    #[tokio::test]
    async fn pre_output_transient_failure_retries_once_and_succeeds() {
        let token = CancellationToken::new();
        let mut client = super::build_client();
        let mut attempts = 0usize;
        let result: Result<CollectedTurn, Failure> = retry_turn(&token, &mut client, &mut |_| {
            attempts += 1;
            let outcome = if attempts == 1 {
                Err(RetryOutcome::Transient(
                    "error sending request: connection reset by peer".to_owned(),
                ))
            } else {
                Ok(CollectedTurn {
                    text: "ok".to_owned(),
                    tool_calls: Vec::new(),
                    thinking_blocks: Vec::new(),
                    finish_reason: None,
                    usage: CollectedUsage::default(),
                    emitted_thinking: false,
                })
            };
            std::future::ready(outcome)
        })
        .await;
        assert_eq!(attempts, 2, "transient pre-output failure must retry once");
        assert_eq!(result.expect("second attempt succeeds").text, "ok");
    }

    #[tokio::test]
    async fn fatal_failure_is_not_retried() {
        let token = CancellationToken::new();
        let mut client = super::build_client();
        let mut attempts = 0usize;
        let result: Result<CollectedTurn, Failure> = retry_turn(&token, &mut client, &mut |_| {
            attempts += 1;
            std::future::ready(Err(RetryOutcome::Fatal(Failure::Error(
                "non-transient".to_owned(),
            ))))
        })
        .await;
        assert_eq!(attempts, 1);
        assert!(result.is_err());
    }

    #[test]
    fn pump_outcome_distinguishes_pre_text_retry_from_mid_stream_drop() {
        let thinking_only = CollectedTurn {
            text: String::new(),
            tool_calls: Vec::new(),
            thinking_blocks: Vec::new(),
            finish_reason: None,
            usage: CollectedUsage::default(),
            emitted_thinking: true,
        };
        let res = classify_pump_outcome(
            PumpOutcome::Failed("connection reset by peer".to_owned()),
            thinking_only,
            false,
        );
        assert!(matches!(res, Err(PumpTurnError::Transient(_))));

        let partial = CollectedTurn {
            text: "partial answer".to_owned(),
            tool_calls: Vec::new(),
            thinking_blocks: Vec::new(),
            finish_reason: None,
            usage: CollectedUsage::default(),
            emitted_thinking: false,
        };
        let res = classify_pump_outcome(
            PumpOutcome::Failed("connection reset by peer".to_owned()),
            partial,
            true,
        );
        match res {
            Err(PumpTurnError::MidStreamDrop { partial, message }) => {
                assert_eq!(partial.text, "partial answer");
                assert_eq!(message, "connection reset by peer");
                let mut turns = Vec::new();
                append_mid_stream_recovery_turns(&mut turns, &partial);
                assert_eq!(turns.len(), 2);
                assert_eq!(turns[0].content, "partial answer");
                assert!(turns[1].content.contains("cut off by a network drop"));
            }
            _ => panic!("expected MidStreamDrop"),
        }
    }

    #[tokio::test]
    async fn stream_drop_after_output_does_not_retry_or_duplicate_text() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let mut source = TestSource(Box::new(move || {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(Some(b"data: hello\n\n".to_vec()))
            } else {
                Err("error sending request: connection reset by peer".to_owned())
            }
        }));
        let token = CancellationToken::new();
        let mut texts = Vec::new();
        let outcome = pump_sse(
            &mut source,
            &mut TestParser {
                first: Some("hello".to_owned()),
            },
            &token,
            Duration::from_millis(10),
            |event| {
                if let StreamEvent::Text(text) = event {
                    texts.push(text);
                }
            },
        )
        .await;
        assert!(matches!(outcome, PumpOutcome::Failed(_)));
        assert_eq!(texts, ["hello"]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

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

    #[test]
    fn tool_loop_ceiling_is_far_above_the_configured_cap() {
        // The default of 100 used to end every Orchestrator section, and to
        // pause ordinary chat replies mid-task.
        assert_eq!(tool_loop_ceiling(100), 1_000);
        assert_eq!(tool_loop_ceiling(250), 2_500);
        assert_eq!(tool_loop_ceiling(1), 1_000);
        let chat_continues = crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT;
        assert!(UNATTENDED_AUTO_CONTINUES > chat_continues);
    }

    #[test]
    fn a_zero_continuation_budget_stays_zero_even_when_unattended() {
        // The Pilot planner asks for one bounded reply per turn. Only budgets
        // that asked for continuation get the unattended budget.
        assert_eq!(continue_budget(true, 0), 0);
        assert_eq!(continue_budget(true, 3), UNATTENDED_AUTO_CONTINUES);
        assert_eq!(continue_budget(false, 0), 0);
        assert_eq!(continue_budget(false, 3), 3);
    }

    mod read_loop_step {
        use std::path::PathBuf;

        use serde_json::json;
        use tokio::sync::mpsc;
        use tokio_util::sync::CancellationToken;

        use super::super::{CollectedTurn, CollectedUsage, EventSink, Failure};
        use super::super::{GenEvent, GenEventKind};
        use crate::provider::tool_loop::{RunawayGuard, READ_LOOP_NOTICE};
        use crate::provider::tools::{ParsedToolCall, ToolSet, ToolWorkspace};
        use crate::provider::ChatTurn;
        use crate::shell::ShellLauncher;

        struct Fixture {
            _dir: tempfile::TempDir,
            workspace: ToolWorkspace,
        }

        fn fixture() -> Fixture {
            let dir = tempfile::tempdir().expect("tempdir");
            let project = dir.path().join("proj");
            std::fs::create_dir_all(&project).expect("project");
            std::fs::write(project.join("a.txt"), "alpha").expect("seed");
            let workspace = ToolWorkspace {
                workspace: dir.path().to_path_buf(),
                root_path: "proj".to_owned(),
                launcher: Some(ShellLauncher::Direct {
                    program: PathBuf::from("/bin/sh"),
                    args: Vec::new(),
                }),
                extra_env: Vec::new(),
            };
            Fixture {
                _dir: dir,
                workspace,
            }
        }

        fn collected() -> CollectedTurn {
            CollectedTurn {
                text: "I have the task now".to_owned(),
                tool_calls: Vec::new(),
                thinking_blocks: Vec::new(),
                finish_reason: Some("tool_calls".to_owned()),
                usage: CollectedUsage::default(),
                emitted_thinking: false,
            }
        }

        fn read(id: &str) -> Vec<ParsedToolCall> {
            vec![ParsedToolCall {
                id: id.to_owned(),
                name: "read_file".to_owned(),
                arguments: json!({ "path": "a.txt" }),
                thought_signature: None,
            }]
        }

        /// Drive `count` identical read steps; returns the last outcome,
        /// the emitted events and the recorded turns.
        async fn drive(
            count: usize,
            unattended: bool,
            token: &CancellationToken,
            guard: &mut RunawayGuard,
        ) -> (Option<Result<(), Failure>>, Vec<GenEvent>, Vec<ChatTurn>) {
            let fx = fixture();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let sink = EventSink {
                message_id: "m1",
                generation_id: 1,
                tx: &tx,
            };
            let set = ToolSet::writable();
            let mut turns = Vec::new();
            let mut outcome = None;
            for i in 0..count {
                let calls = read(&format!("call-{i}"));
                outcome = super::super::run_tool_step(
                    &sink,
                    &mut turns,
                    &collected(),
                    &calls,
                    &set,
                    Some(&fx.workspace),
                    None,
                    token,
                    guard,
                    unattended,
                )
                .await;
                if outcome.is_some() {
                    break;
                }
            }
            drop(tx);
            let mut events = Vec::new();
            while let Ok(event) = rx.try_recv() {
                events.push(event);
            }
            (outcome, events, turns)
        }

        fn notes(events: &[GenEvent]) -> usize {
            events
                .iter()
                .filter(|e| {
                    matches!(&e.kind, GenEventKind::Delta { text, .. } if text.contains(READ_LOOP_NOTICE))
                })
                .count()
        }

        fn capped(events: &[GenEvent]) -> usize {
            events
                .iter()
                .filter(|e| matches!(e.kind, GenEventKind::Capped))
                .count()
        }

        #[tokio::test]
        async fn third_identical_step_continues_and_fourth_pauses_once() {
            let token = CancellationToken::new();
            let mut guard = RunawayGuard::default();
            let (outcome, events, _) = drive(3, false, &token, &mut guard).await;
            assert!(outcome.is_none());
            assert_eq!(notes(&events), 0);
            assert_eq!(capped(&events), 0);

            let mut guard = RunawayGuard::default();
            let (outcome, events, turns) = drive(4, false, &token, &mut guard).await;
            assert!(matches!(outcome, Some(Ok(()))));
            assert_eq!(notes(&events), 1);
            assert_eq!(capped(&events), 1);
            // Four complete assistant/result pairs, each call matched once.
            assert_eq!(turns.len(), 8);
            for pair in turns.chunks(2) {
                assert_eq!(pair[0].tool_calls.len(), 1);
                assert_eq!(pair[1].tool_results.len(), 1);
                assert_eq!(pair[0].tool_calls[0].id, pair[1].tool_results[0].id);
            }
        }

        #[tokio::test]
        async fn stop_outranks_the_pause_but_still_records_results() {
            let token = CancellationToken::new();
            token.cancel();
            let mut guard = RunawayGuard::default();
            // A cancelled token yields error results, so nothing trips and
            // Stop is reported as cancellation with every pair recorded.
            let (outcome, events, turns) = drive(1, false, &token, &mut guard).await;
            assert!(matches!(outcome, Some(Err(Failure::Cancelled))));
            assert_eq!(notes(&events), 0);
            assert_eq!(capped(&events), 0);
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[1].tool_results.len(), 1);
        }

        #[tokio::test]
        async fn unattended_runs_fail_without_a_continue_prompt() {
            let token = CancellationToken::new();
            let mut guard = RunawayGuard::default();
            let (outcome, events, _) = drive(4, true, &token, &mut guard).await;
            match outcome {
                Some(Err(Failure::Error(message))) => {
                    assert!(message.contains("repeated successful reads"), "{message}");
                }
                _ => panic!("expected a specific unattended failure"),
            }
            assert_eq!(notes(&events), 0);
            assert_eq!(capped(&events), 0);
        }

        #[tokio::test]
        async fn a_fresh_generation_starts_with_fresh_guard_state() {
            let token = CancellationToken::new();
            let mut first = RunawayGuard::default();
            let (outcome, _, _) = drive(4, false, &token, &mut first).await;
            assert!(outcome.is_some());
            let mut second = RunawayGuard::default();
            let (outcome, _, _) = drive(3, false, &token, &mut second).await;
            assert!(outcome.is_none());
        }
    }

    fn request_for(
        provider: &str,
        base_url: &str,
        model: &str,
        thinking: mesa_core::ThinkingLevel,
    ) -> crate::provider::GenerationRequest {
        crate::provider::GenerationRequest {
            provider_id: provider.to_owned(),
            base_url: base_url.to_owned(),
            api_key: "test-key".to_owned(),
            model: model.to_owned(),
            thinking,
            turns: vec![crate::provider::ChatTurn::new(
                mesa_core::MessageRole::User,
                "hello",
            )],
            session_id: "session-1".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: mesa_proto::QuotaSettings::default(),
        }
    }

    /// The thinking rung of the HTTP 400 ladder asks what was sent, not what
    /// was requested: a field the adapter omits cannot have been rejected.
    #[test]
    fn the_thinking_rung_needs_a_thinking_field_on_the_wire() {
        use mesa_core::ThinkingLevel::{High, Off};
        let openai = "https://api.openai.test/v1";
        assert!(super::request_sends_thinking(&request_for(
            "openai", openai, "o3-mini", High
        )));
        assert!(!super::request_sends_thinking(&request_for(
            "openai", openai, "gpt-4o", High
        )));
        assert!(!super::request_sends_thinking(&request_for(
            "openai", openai, "o3-mini", Off
        )));
        let anthropic = "https://api.anthropic.test";
        let claude = |model: &str| request_for("anthropic", anthropic, model, High);
        assert!(super::request_sends_thinking(&claude("claude-sonnet-5-5")));
        assert!(!super::request_sends_thinking(&claude("claude-3-5-sonnet")));
        let local = request_for("local-gguf", "http://127.0.0.1:9931/v1", "m.gguf", High);
        assert!(!super::request_sends_thinking(&local));
    }

    /// A 429 is never a thinking or tool rejection, whatever the body says.
    #[test]
    fn a_rate_limit_never_drops_thinking_or_tools() {
        use crate::provider::tool_loop::{classify_http_400, Http400Retry};
        let body = r#"{"error":{"message":"reasoning and tools: rate limited"}}"#;
        assert_eq!(
            classify_http_400(429, body, true, false, false),
            Http400Retry::GiveUp
        );
    }
}
