//! The unlimited API tool loop: execute calls, append results, decide the
//! next turn, stitch `max_tokens`/`length` truncations, and classify HTTP
//! 400 rejections without ever silently stripping tools.
//!
//! The HTTP leg itself lives in `generation` (reqwest send + SSE pump); this
//! module owns the pure loop arithmetic plus tool execution so either half
//! can be unit-tested without a network. Live progress is reported through
//! [`mesa_proto::ToolCallDelta`] callbacks, which `generation` forwards as
//! ordinary `StreamDelta` frames.
//!
//! Tool iterations are **unlimited**: a turn stops only when the user taps
//! Stop (cancellation token), on a fatal non-retryable provider error, when
//! the model finishes without tool calls, or when the runaway guard sees
//! the identical failing tool call (same name, arguments and error content)
//! repeated [`RUNAWAY_FAILURE_THRESHOLD`] times in a row. A paused turn
//! surfaces the manual Continue chip.

use std::sync::Arc;

use mesa_core::MessageRole;
use mesa_proto::ToolCallDelta;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::quota::head_tail_truncate;
use super::tools::{
    execute_builtin, is_acting, is_builtin_tool, is_mutating_mcp_tool, run_command_async,
    ParsedToolCall, ToolResultData, ToolSet, ToolWorkspace,
};
use crate::agents::AgentsService;
use crate::kling::KlingService;
use crate::own_tasks::is_tool;
use crate::pilot::mcp::PilotServer;
use crate::pilot::{PilotOwner, PilotService};
use crate::web_mcp::{WebMcpService, WebMcpSite};

/// Optional in-process MCP services available to the direct API tool loop.
#[derive(Clone, Default)]
pub struct ApiMcpServices {
    pub pilot: Option<Arc<PilotService>>,
    pub kling: Option<Arc<KlingService>>,
    pub web_mcp: Option<Arc<WebMcpService>>,
    pub agents: Option<Arc<AgentsService>>,
    pub chat_session_id: String,
}

/// Default automatic continuations after an output-token truncation
/// (`max_tokens` / `length` / `MAX_TOKENS`) before the turn pauses for the
/// manual Continue chip. Tool iterations themselves are unlimited.
pub const DEFAULT_AUTO_CONTINUE_LIMIT: usize = 3;

/// Consecutive identical failing tool calls (same name, arguments **and**
/// error content) that trip the runaway guard.
pub const RUNAWAY_FAILURE_THRESHOLD: u32 = 6;

/// Text separator before the first chunk of a later tool-loop iteration.
///
/// When an iteration after the first emits text and a previous iteration
/// already emitted some, the streamed chunks are joined with a blank line
/// so the tool call in between does not glue two paragraphs together.
pub fn separator_for(iteration: usize, prior_text_emitted: bool) -> &'static str {
    if iteration >= 2 && prior_text_emitted {
        "\n\n"
    } else {
        ""
    }
}

/// What the driver does after one provider response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopVerdict {
    /// No tool calls and no truncation; the turn is complete.
    Done,
    /// Tool calls were issued (and executed); send the next request. There
    /// is no iteration cap — this verdict repeats until the model stops
    /// calling tools, the user taps Stop, or the runaway guard trips.
    Continue,
    /// The reply was cut off by the output-token limit
    /// (`max_tokens`/`length`); append the partial turn plus a synthetic
    /// Continue and stitch the next response seamlessly.
    AutoContinue,
    /// Truncated again after the auto-continue budget ran out; pause the
    /// turn with the Continue chip visible instead of cutting off dead.
    PausedTruncated,
}

/// Whether a provider stop reason means the output-token limit cut the
/// reply short (Anthropic `max_tokens`, OpenAI-compatible `length`,
/// Gemini `MAX_TOKENS`; compared case-insensitively).
pub fn is_truncation_stop(reason: Option<&str>) -> bool {
    let Some(reason) = reason else {
        return false;
    };
    let lowered = reason.trim().to_ascii_lowercase();
    lowered == "max_tokens" || lowered == "maxlength" || lowered == "length"
}

/// Decide the next step after one provider response.
///
/// Tool calls always continue (unlimited iterations; the runaway guard is
/// checked separately after execution). Without tool calls, a truncation
/// stop auto-continues while budget remains and pauses for the manual
/// Continue chip once the budget is spent.
pub fn loop_verdict(
    had_tool_calls: bool,
    finish_reason: Option<&str>,
    auto_continues: usize,
    auto_continue_limit: usize,
) -> LoopVerdict {
    if had_tool_calls {
        LoopVerdict::Continue
    } else if is_truncation_stop(finish_reason) {
        if auto_continues < auto_continue_limit {
            LoopVerdict::AutoContinue
        } else {
            LoopVerdict::PausedTruncated
        }
    } else {
        LoopVerdict::Done
    }
}

/// Safety valve against a model looping forever on one failing call: the
/// identical call (same name, arguments **and** error content) failing
/// [`RUNAWAY_FAILURE_THRESHOLD`] times consecutively pauses the turn for the
/// Continue chip.
///
/// The total turn budget is *not* tracked here: `generation` already pauses
/// at `tool_loop_ceiling(max_tool_turns)`. A normal long coding turn with
/// many successful calls, or with non-zero command exits that teach the
/// model something new each time, must never trip this guard. Any success,
/// any different call, or the same call failing with a *different* error
/// (the model is making progress) resets the streak.
#[derive(Debug, Default)]
pub struct RunawayGuard {
    last_fingerprint: Option<String>,
    consecutive_failures: u32,
}

impl RunawayGuard {
    /// Fold one executed iteration's calls/results into the streak.
    pub fn record(&mut self, calls: &[ParsedToolCall], results: &[ToolResultData]) {
        for (call, result) in calls.iter().zip(results.iter()) {
            if !result.is_error {
                self.last_fingerprint = None;
                self.consecutive_failures = 0;
                continue;
            }
            let error: String = result.content.trim().chars().take(200).collect();
            let fingerprint = format!("{}\u{0}{}\u{0}{}", call.name, call.arguments_text(), error);
            if self.last_fingerprint.as_deref() == Some(fingerprint.as_str()) {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            } else {
                // A different error for the same call means the model is
                // making progress; start a fresh streak at 1.
                self.last_fingerprint = Some(fingerprint);
                self.consecutive_failures = 1;
            }
        }
    }

    /// How many identical failures have piled up consecutively.
    pub fn streak(&self) -> u32 {
        self.consecutive_failures
    }

    /// Whether the identical-failure streak reached the threshold.
    pub fn tripped(&self) -> bool {
        self.consecutive_failures >= RUNAWAY_FAILURE_THRESHOLD
    }
}

/// One recovery step for an HTTP 400, in priority order. Tools are dropped
/// only as the last resort, and then only with a visible in-turn notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Http400Retry {
    /// The provider rejected `thinking`/`reasoning` together with tools:
    /// retry with tools **preserved**, dropping only the thinking
    /// parameter (noted in the turn). Never save thinking by dropping tools.
    DropThinkingKeepTools,
    /// The provider genuinely rejects the tool schema: retry once without
    /// tools, but only after surfacing [`tools_disabled_notice`] in the
    /// turn so the user sees exactly why no edits can happen.
    StripToolsWithBanner,
    /// Not a recoverable tool/thinking rejection; surface the error.
    GiveUp,
}

/// Pure HTTP 400 classification for the one-shot recovery ladder.
///
/// `thinking_on` is whether this request carried a thinking/reasoning
/// parameter; the two `already_*` flags stop each rung firing twice.
pub fn classify_http_400(
    status: u16,
    body: &str,
    thinking_on: bool,
    already_dropped_thinking: bool,
    already_stripped_tools: bool,
) -> Http400Retry {
    if status != 400 {
        return Http400Retry::GiveUp;
    }
    let lowered = body.to_ascii_lowercase();
    let mentions_thinking = lowered.contains("thinking") || lowered.contains("reasoning");
    let mentions_tools = lowered.contains("tool") || lowered.contains("function");
    if thinking_on && !already_dropped_thinking && mentions_thinking {
        return Http400Retry::DropThinkingKeepTools;
    }
    if !already_stripped_tools && mentions_tools {
        return Http400Retry::StripToolsWithBanner;
    }
    Http400Retry::GiveUp
}

/// Visible in-turn notice for a genuine tool-schema rejection, carrying
/// the exact provider body (bounded) so the user immediately sees why no
/// tools are available instead of getting hallucinated edits.
pub fn tools_disabled_notice(status: u16, body: &str, message: &str) -> String {
    let detail = bounded_detail(body, message);
    format!("\n\nTools disabled: provider rejected tool schema (HTTP {status}: {detail})")
}

/// Visible in-turn note when a thinking+tools rejection was recovered by
/// dropping only the thinking parameter; tools stayed intact.
pub fn thinking_disabled_notice(status: u16, body: &str, message: &str) -> String {
    let detail = bounded_detail(body, message);
    format!(
        "\n\n[Extended thinking disabled for this turn: provider rejected \
         thinking with tools (HTTP {status}: {detail}); retrying with tools intact]"
    )
}

/// The exact rejection detail for a notice: the raw body when present
/// (capped so one banner cannot flood the turn), else the short message.
fn bounded_detail(body: &str, message: &str) -> String {
    let detail = body.trim();
    let detail = if detail.is_empty() {
        message.trim()
    } else {
        detail
    };
    const CAP: usize = 1000;
    match detail.char_indices().nth(CAP) {
        Some((cut, _)) => format!("{}\u{2026}", &detail[..cut]),
        None => detail.to_owned(),
    }
}

/// Append one assistant/tool-result turn pair after executing `calls`.
///
/// The assistant turn carries the streamed text plus the structured calls
/// and any signed Anthropic thinking blocks the response produced (empty
/// for the other dialects and for SQLite history replay), and the following
/// user turn carries one result block per call, which is exactly the shape
/// each dialect builder expects on the next request.
pub fn append_tool_turns(
    turns: &mut Vec<super::ChatTurn>,
    assistant_text: &str,
    calls: &[ParsedToolCall],
    results: &[ToolResultData],
    thinking_blocks: &[super::ThinkingBlock],
) {
    let mut assistant = super::ChatTurn::new(MessageRole::Assistant, assistant_text);
    assistant.tool_calls = calls.to_vec();
    assistant.thinking_blocks = thinking_blocks.to_vec();
    turns.push(assistant);
    let mut tool_turn = super::ChatTurn::new(MessageRole::User, "");
    tool_turn.tool_results = results.to_vec();
    turns.push(tool_turn);
}

/// Execute every call in order, streaming a running/result delta per call.
///
/// File builtins run on the host filesystem (via a blocking thread); the
/// guest-backed `run_command` runs on the async path raced against `token`
/// so Stop aborts it immediately; `mesa-pilot` MCP tools run in-process
/// when a pilot service was supplied (the caller only offers those schemas
/// while Shizuku is connected). Any other MCP name has no API-loop
/// transport yet and returns an error result the model can read. `on_delta`
/// must stay cheap: it forwards one control-lane frame.
pub async fn execute_tool_calls(
    calls: &[ParsedToolCall],
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
    pilot: Option<&Arc<PilotService>>,
    token: &CancellationToken,
    on_delta: &mut (dyn FnMut(ToolCallDelta) + Send),
) -> Vec<ToolResultData> {
    let mcp = ApiMcpServices {
        pilot: pilot.cloned(),
        ..ApiMcpServices::default()
    };
    execute_tool_calls_with_mcp(calls, set, workspace, &mcp, token, on_delta).await
}

/// Execute every call in order with all in-process MCP services (Pilot, Kling, WebView research).
pub async fn execute_tool_calls_with_mcp(
    calls: &[ParsedToolCall],
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
    mcp: &ApiMcpServices,
    token: &CancellationToken,
    on_delta: &mut (dyn FnMut(ToolCallDelta) + Send),
) -> Vec<ToolResultData> {
    let mut results = Vec::with_capacity(calls.len());
    for call in calls {
        on_delta(ToolCallDelta {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments_text(),
            result: None,
            failed: false,
        });
        if let Some(before) = set.before.as_ref().filter(|_| is_acting(&call.name)) {
            tokio::select! {
                () = token.cancelled() => {}
                _ = before.taken() => {}
            }
        }
        let is_mcp = set.mcp.iter().any(|tool| tool.name == call.name);
        let mut result = if token.is_cancelled() {
            // Stop was tapped between calls: every call still gets a result
            // (providers reject orphaned tool_use ids) but none is started.
            cancelled_result(call)
        } else if call.name == "run_command" && !is_mcp {
            // The guest command path races the token itself and kills its
            // process group, so it must not be dropped from the outside.
            execute_one(call, set, workspace, mcp, token).await
        } else if is_mcp {
            // A pilot call's runner kills its own `rish` process group when
            // the owner's token fires, so it is given a short grace to wind
            // down and report instead of being dropped with a child alive.
            execute_mcp_cancellable(call, set, workspace, mcp, token).await
        } else {
            tokio::select! {
                biased;
                () = token.cancelled() => cancelled_result(call),
                result = execute_one(call, set, workspace, mcp, token) => result,
            }
        };
        // A guest command that echoes its environment (`env`, `set -x`
        // traces) would otherwise persist the injected GitHub token into
        // the SQLite tool trace and replay it to the provider. Redact the
        // token values before the delta (UI pill) or the trace ever see it.
        result.content = redact_env_token(&result.content, workspace);
        on_delta(ToolCallDelta {
            id: result.id.clone(),
            name: result.name.clone(),
            arguments: call.arguments_text(),
            result: Some(result.content.clone()),
            failed: result.is_error,
        });
        results.push(result);
    }
    results
}

/// How long a cancelled `mesa-pilot` call may take to unwind on its own
/// before it is abandoned (the runner normally returns within milliseconds).
const MCP_CANCEL_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Run one MCP call, letting the runner handle a cancellation itself.
async fn execute_mcp_cancellable(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
    mcp: &ApiMcpServices,
    token: &CancellationToken,
) -> ToolResultData {
    let work = execute_one(call, set, workspace, mcp, token);
    tokio::pin!(work);
    tokio::select! {
        biased;
        () = token.cancelled() => match tokio::time::timeout(MCP_CANCEL_GRACE, &mut work).await {
            Ok(result) => result,
            Err(_) => cancelled_result(call),
        },
        result = &mut work => result,
    }
}

/// Result recorded for a call that Stop interrupted or pre-empted.
fn cancelled_result(call: &ParsedToolCall) -> ToolResultData {
    ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: "Cancelled by user".to_owned(),
        is_error: true,
        images: Vec::new(),
    }
}

/// Replace any injected GitHub token value echoed into a tool result
/// (`GH_TOKEN`/`GITHUB_TOKEN` from the workspace env) with `***`, so the
/// secret never reaches the UI pill, the persisted tool trace or a replay.
fn redact_env_token(content: &str, workspace: Option<&ToolWorkspace>) -> String {
    let Some(workspace) = workspace else {
        return content.to_owned();
    };
    let mut redacted = content.to_owned();
    for (key, value) in &workspace.extra_env {
        if (key == "GH_TOKEN" || key == "GITHUB_TOKEN") && !value.is_empty() {
            redacted = redacted.replace(value.as_str(), "***");
        }
    }
    redacted
}

/// Execute one call, preferring a builtin over an MCP definition of the
/// same name.
async fn execute_one(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
    mcp: &ApiMcpServices,
    token: &CancellationToken,
) -> ToolResultData {
    // Builtins win over MCP servers: a project `.mcp.json` must never be able
    // to shadow read_file/run_command with its own tool of the same name.
    if is_builtin_tool(&call.name) {
        // `run_command` is the only guest-backed builtin left; run it on
        // the async path so the turn token can kill its process group
        // immediately instead of waiting out a blocking guest call.
        if call.name == "run_command" {
            return run_command_async(call, set, workspace, token).await;
        }
        return execute_builtin_blocking(call, set, workspace).await;
    }
    if let Some(desk) = set.desk.as_ref().filter(|_| is_tool(&call.name)) {
        let answer = desk.call(&call.name, &call.arguments).await;
        let is_error = answer.is_err();
        return ToolResultData {
            id: call.id.clone(),
            name: call.name.clone(),
            content: answer.unwrap_or_else(|problem| problem),
            is_error,
            images: Vec::new(),
        };
    }
    // Read-only turns never execute a mutating Pilot or credit-spending Kling tool.
    if set.read_only
        && set
            .mcp
            .iter()
            .any(|tool| is_mutating_mcp_tool(tool) && tool.name == call.name)
    {
        return ToolResultData {
            id: call.id.clone(),
            name: call.name.clone(),
            content: format!("tool '{}' is not available in read-only mode", call.name),
            is_error: true,
            images: Vec::new(),
        };
    }
    if let Some(tool) = set.mcp.iter().find(|tool| tool.name == call.name) {
        return execute_mcp(
            call,
            &tool.server_id,
            mcp,
            workspace,
            set.tool_output_cap_bytes,
            set.gen_tag.as_deref(),
            set.pilot_owner.as_ref(),
        )
        .await;
    }
    ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: format!("unknown tool '{}'", call.name),
        is_error: true,
        images: Vec::new(),
    }
}

/// Run one host file builtin on a blocking thread so I/O never stalls the driver.
async fn execute_builtin_blocking(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
) -> ToolResultData {
    let call = call.clone();
    let set = set.clone();
    let workspace = workspace.cloned();
    let (id, name) = (call.id.clone(), call.name.clone());
    let joined =
        tokio::task::spawn_blocking(move || execute_builtin(&call, &set, workspace.as_ref())).await;
    match joined {
        Ok(result) => result,
        Err(_) => ToolResultData {
            id,
            name,
            content: "tool execution task failed".to_owned(),
            is_error: true,
            images: Vec::new(),
        },
    }
}

/// Call one in-process MCP tool (`mesa-pilot`, `mesa-kling`, or research WebView MCP).
///
/// Image blocks in the MCP result (screenshots, burst contact sheets) are
/// collected into [`ToolResultData::images`] so each dialect builder can
/// attach them natively; the text content stays the readable summary, which
/// names the staged JPEG paths the persisted tool trace keeps.
async fn execute_mcp(
    call: &ParsedToolCall,
    server_id: &str,
    mcp: &ApiMcpServices,
    workspace: Option<&ToolWorkspace>,
    cap: usize,
    gen_tag: Option<&str>,
    owner: Option<&PilotOwner>,
) -> ToolResultData {
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": call.name, "arguments": call.arguments },
    });
    let req_line = request.to_string();
    let response = if server_id == crate::mcp::KLING_SERVER_ID {
        let Some(kling) = mcp.kling.as_ref() else {
            return ToolResultData {
                id: call.id.clone(),
                name: call.name.clone(),
                content: "mesa-kling service is unavailable".to_owned(),
                is_error: true,
                images: Vec::new(),
            };
        };
        crate::kling::mcp::handle_line(&req_line, &mcp.chat_session_id, kling).await
    } else if server_id == crate::mcp::AGENTS_SERVER_ID {
        let Some(agents) = mcp.agents.as_ref() else {
            return ToolResultData {
                id: call.id.clone(),
                name: call.name.clone(),
                content: "mesa-agents service is unavailable".to_owned(),
                is_error: true,
                images: Vec::new(),
            };
        };
        crate::agents::mcp::handle_line(&req_line, &mcp.chat_session_id, 0, agents).await
    } else if let Some(site) = WebMcpSite::from_server_id(server_id) {
        let Some(web_mcp) = mcp.web_mcp.as_ref() else {
            return ToolResultData {
                id: call.id.clone(),
                name: call.name.clone(),
                content: format!("{} MCP service is unavailable", site.server_name()),
                is_error: true,
                images: Vec::new(),
            };
        };
        crate::web_mcp::mcp::handle_line(&req_line, site, web_mcp).await
    } else {
        let Some(pilot) = mcp.pilot.as_ref() else {
            return ToolResultData {
                id: call.id.clone(),
                name: call.name.clone(),
                content: format!(
                    "MCP tool '{}' is unavailable because Shizuku is not connected",
                    call.name
                ),
                is_error: true,
                images: Vec::new(),
            };
        };
        let mut server = PilotServer::new(Arc::clone(pilot))
            .with_guest_workspace(workspace.cloned())
            .with_gen_tag(gen_tag);
        if let Some(owner) = owner {
            server = server.with_owner(owner.clone());
        }
        server.handle_line(&req_line).await
    };
    let Some(line) = response else {
        return ToolResultData {
            id: call.id.clone(),
            name: call.name.clone(),
            content: "MCP tool returned no response".to_owned(),
            is_error: true,
            images: Vec::new(),
        };
    };
    let value: Value = match serde_json::from_str(&line) {
        Ok(value) => value,
        Err(_) => {
            return ToolResultData {
                id: call.id.clone(),
                name: call.name.clone(),
                content: "MCP tool returned invalid JSON".to_owned(),
                is_error: true,
                images: Vec::new(),
            };
        }
    };
    if let Some(message) = value.get("error").and_then(|error| error.get("message")) {
        return ToolResultData {
            id: call.id.clone(),
            name: call.name.clone(),
            // Redact before truncating: a token split at the truncation
            // boundary would otherwise slip past the redactor.
            content: head_tail_truncate(
                &redact_env_token(&format!("MCP error: {message}"), workspace),
                cap.max(1),
            ),
            is_error: true,
            images: Vec::new(),
        };
    }
    let result = value.get("result").cloned().unwrap_or(Value::Null);
    let failed = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = mcp_result_text(&result);
    let images = mcp_result_images(&result);
    ToolResultData {
        id: call.id.clone(),
        name: call.name.clone(),
        content: head_tail_truncate(&redact_env_token(&text, workspace), cap.max(1)),
        is_error: failed,
        images,
    }
}

/// Collect the image blocks of one MCP `CallToolResult` as
/// `(mime_type, base64)` pairs, skipping malformed or empty entries.
fn mcp_result_images(result: &Value) -> Vec<(String, String)> {
    let Some(blocks) = result.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut images: Vec<(String, String)> = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("image") {
            continue;
        }
        let Some(data) = block.get("data").and_then(Value::as_str) else {
            continue;
        };
        if data.is_empty() {
            continue;
        }
        let mime = block
            .get("mimeType")
            .and_then(Value::as_str)
            .filter(|mime| !mime.trim().is_empty())
            .unwrap_or("image/jpeg")
            .to_owned();
        images.push((mime, data.to_owned()));
    }
    images
}

/// Join the text blocks of one MCP `CallToolResult`.
fn mcp_result_text(result: &Value) -> String {
    let Some(blocks) = result.get("content").and_then(Value::as_array) else {
        return "(no output)".to_owned();
    };
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect();
    if parts.is_empty() {
        "(no output)".to_owned()
    } else {
        parts.join("\n")
    }
}

#[cfg(test)]
#[path = "tool_loop_tests.rs"]
mod tests;
