//! Tool traces, stream deltas, usage, queues, attachments and CI.

use serde::{Deserialize, Serialize};

use super::{ChatMessage, MessageStatus};

/// Live progress of one API tool call inside an in-flight assistant turn.
///
/// `result` is `None` while the call runs and `Some` once it finishes
/// (`failed` marks an error result). The text is already bounded by the
/// daemon and never carries a credential.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallDelta {
    pub id: String,
    pub name: String,
    /// JSON arguments rendered for display; empty until known.
    pub arguments: String,
    /// Bounded tool output; `None` while the call is still running.
    #[serde(default)]
    pub result: Option<String>,
    /// Whether the finished call reported an error.
    #[serde(default)]
    pub failed: bool,
}

/// One tool call inside a persisted trace iteration. `arguments` is the
/// compact JSON text a [`ToolCallDelta`] carries for display.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    /// How many bytes of the answer were there when it began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<u32>,
}

/// One tool result inside a persisted trace iteration. `content` is bounded
/// text only (never image base64 or a credential).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceResult {
    pub id: String,
    pub name: String,
    pub content: String,
    pub is_error: bool,
}

/// One tool-loop iteration of a persisted assistant turn: the text streamed
/// for that provider response plus every call it issued and their results.
///
/// The SQLite `messages.tool_trace` column stores a compact JSON list of
/// these iterations; [`ChatMessage::tool_trace`] and
/// [`ChatMessage::thinking_steps`] are the flattened projections the UI
/// renders as collapsible pills and interleaved timeline steps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolTraceIteration {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub thinking: String,
    #[serde(default)]
    pub calls: Vec<ToolTraceCall>,
    #[serde(default)]
    pub results: Vec<ToolTraceResult>,
}

/// One reasoning step anchored before tool call `before_tool` (or after all
/// tool calls when `before_tool == tool_trace.len()`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingStep {
    pub before_tool: usize,
    pub text: String,
}

/// Merge persisted trace iterations into finished deltas and interleaved
/// thinking steps.
///
/// Calls keep iteration order; a result with no matching call still becomes
/// a delta (with empty arguments) so no recorded output is ever dropped. A
/// trailing iteration with empty calls/results and non-empty `thinking` emits
/// zero extra deltas while placing that final [`ThinkingStep`] after the
/// last tool.
pub fn flatten_tool_trace_with_thinking(
    iterations: &[ToolTraceIteration],
) -> (Vec<ToolCallDelta>, Vec<ThinkingStep>) {
    let mut deltas = Vec::new();
    let mut steps = Vec::new();
    for iteration in iterations {
        let at = deltas.len();
        if !iteration.thinking.trim().is_empty() {
            steps.push(ThinkingStep {
                before_tool: at,
                text: iteration.thinking.clone(),
            });
        }
        for call in &iteration.calls {
            let result = iteration.results.iter().find(|r| r.id == call.id);
            deltas.push(ToolCallDelta {
                id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
                result: result.map(|r| r.content.clone()),
                failed: result.is_some_and(|r| r.is_error),
            });
        }
        for result in &iteration.results {
            if !iteration.calls.iter().any(|c| c.id == result.id) {
                deltas.push(ToolCallDelta {
                    id: result.id.clone(),
                    name: result.name.clone(),
                    arguments: String::new(),
                    result: Some(result.content.clone()),
                    failed: result.is_error,
                });
            }
        }
    }
    (deltas, steps)
}

/// Where in the answer each call of [`flatten_tool_trace_with_thinking`] began.
/// Empty for an answer that was saved before this was kept.
pub fn tool_places(iterations: &[ToolTraceIteration]) -> Vec<u32> {
    let calls = iterations.iter().flat_map(|one| &one.calls);
    let places: Option<Vec<u32>> = calls.map(|call| call.at).collect();
    let strays = iterations
        .iter()
        .any(|one| one.results.len() > one.calls.len());
    places.filter(|_| !strays).unwrap_or_default()
}

/// Coalesced text/thinking delta for an in-flight assistant turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamDelta {
    pub session_id: String,
    pub message_id: String,
    pub text_delta: String,
    pub thinking_delta: String,
    /// One API tool-call progress update; `None` for ordinary text deltas.
    #[serde(default)]
    pub tool_call: Option<ToolCallDelta>,
}

/// Final lifecycle event for an assistant turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFinished {
    pub session_id: String,
    pub message_id: String,
    pub status: MessageStatus,
    pub error_text: Option<String>,
    pub input_tokens: Option<u32>,
    pub output_tokens: Option<u32>,
    /// True when the turn paused mid-task and can resume via
    /// `ContinueTurn`: the unlimited tool loop's runaway guard tripped on
    /// repeated identical failing calls, or a `max_tokens`/`length`
    /// truncation outlived the auto-continue budget. (Named `capped` for
    /// wire compatibility; there is no iteration cap.)
    #[serde(default)]
    pub capped: bool,
    /// Prompt-cache read tokens reported for this turn.
    #[serde(default)]
    pub cached_input_tokens: Option<u32>,
    /// Reasoning/thinking tokens reported for this turn.
    #[serde(default)]
    pub thinking_tokens: Option<u32>,
    /// Inline vision images consumed by this turn.
    #[serde(default)]
    pub vision_images: Option<u32>,
    /// Estimated metered cost in micro-USD; `0` for free/local/subscription.
    #[serde(default)]
    pub usage_cost_micro_usd: u64,
    /// Billing class (`metered`, `free`, `local`, `subscription`).
    #[serde(default)]
    pub usage_billing: String,
}

/// One full-text search hit: the matching message plus its session title
/// and a snippet with the matched terms wrapped in `[` … `]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: String,
    pub message_id: String,
    pub title: String,
    pub snippet: String,
}

/// Per-turn token/cost accounting replayed beside `StreamFinished` and
/// mirrored onto the persisted `ChatMessage` usage fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageUsage {
    pub message_id: String,
    pub session_id: String,
    pub input_tokens: u32,
    pub cached_input_tokens: u32,
    pub output_tokens: u32,
    pub thinking_tokens: u32,
    pub vision_images: u32,
    /// Estimated metered cost in micro-USD; `0` unless billed `metered`.
    pub cost_micro_usd: u64,
    /// Billing class (`metered`, `free`, `local`, `subscription`).
    pub billing: String,
}

/// Token/cost totals over one window (today, last 7 days, or all time).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBucket {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
    pub vision_images: u64,
    pub cost_micro_usd: u64,
    pub turns: u64,
}

impl UsageBucket {
    /// Cache hit rate over the window as a whole percent (`cached / input`).
    pub fn cache_hit_percent(&self) -> u32 {
        if self.input_tokens == 0 {
            return 0;
        }
        let percent = self.cached_input_tokens.saturating_mul(100) / self.input_tokens;
        percent.min(100) as u32
    }
}

/// Token/cost totals grouped by one provider id or harness name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBreakdown {
    pub key: String,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cost_micro_usd: u64,
    pub turns: u64,
}

/// Settings → Usage & Quota summary (USD `$` always included by the UI).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSummary {
    pub today: UsageBucket,
    pub last_7_days: UsageBucket,
    pub total: UsageBucket,
    /// Per-provider totals, highest estimated cost first.
    pub by_provider: Vec<UsageBreakdown>,
    /// Per-harness totals (`api` plus `agy`/`claude`/`deepseek`), cost first.
    pub by_harness: Vec<UsageBreakdown>,
}

/// One page of older messages loaded for replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessagePage {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub has_more: bool,
}

/// One pending turn in a session's visible composer queue.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedItemSummary {
    pub id: String,
    pub session_id: String,
    pub text: String,
    pub attachment_count: u32,
    /// The agent that works now has it already, and reads it after the current step.
    #[serde(default)]
    pub handed_over: bool,
    /// It was said to the work that goes on, and not for afterwards.
    #[serde(default)]
    pub now: bool,
}

/// Non-secret composer chip for one staged attachment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub size_bytes: u64,
    /// Small base64 JPEG preview; empty for files without an image decoder.
    pub thumbnail: String,
    /// A second line, such as the site of a shared page.
    pub detail: String,
}

/// The files that went with one message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentFiles {
    pub message_id: String,
    pub files: Vec<AttachmentSummary>,
}

/// One photo or video offered by the long-press pop-up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentMediaItem {
    /// `content://` URI handed back in [`crate::ClientBody::AttachRecentMedia`].
    pub uri: String,
    pub video: bool,
    pub duration_ms: u64,
    /// Small base64 JPEG preview.
    pub thumbnail: String,
}

/// One GitHub Actions workflow run shown in the CI sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRun {
    pub id: String,
    pub workflow: String,
    pub conclusion: String,
    pub branch: String,
    pub html_url: String,
    pub created_at_ms: u64,
    pub failed: bool,
}

/// Non-secret CI watcher state; the token never leaves the daemon.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiStatus {
    pub runs: Vec<CiRun>,
    pub last_checked_ms: u64,
    pub watching: bool,
    pub error: String,
}
