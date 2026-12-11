//! The capped API tool loop: execute calls, append results, decide the next
//! turn, and the one-shot HTTP 400 no-tools fallback decision.
//!
//! The HTTP leg itself lives in `generation` (reqwest send + SSE pump); this
//! module owns the pure loop arithmetic plus tool execution so either half
//! can be unit-tested without a network. Live progress is reported through
//! [`mesa_proto::ToolCallDelta`] callbacks, which `generation` forwards as
//! ordinary `StreamDelta` frames.

use std::sync::Arc;

use mesa_core::MessageRole;
use mesa_proto::ToolCallDelta;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::quota::head_tail_truncate;
use super::tools::{
    execute_builtin, is_builtin_tool, run_command_async, ParsedToolCall, ToolResultData, ToolSet,
    ToolWorkspace,
};
use crate::pilot::mcp::PilotServer;
use crate::pilot::PilotService;

/// Default provider requests (including tool iterations) per assistant turn.
pub const DEFAULT_TOOL_ITERATIONS: usize = 40;

/// Smallest configurable tool-loop iteration cap (Settings stepper floor).
pub const MIN_TOOL_ITERATIONS: usize = 10;

/// Largest configurable tool-loop iteration cap (Settings stepper ceiling).
pub const MAX_TOOL_ITERATIONS_LIMIT: usize = 100;

/// Clamp a user-configured cap into `MIN_TOOL_ITERATIONS..=MAX_TOOL_ITERATIONS_LIMIT`.
pub fn clamp_cap(v: u32) -> usize {
    (v as usize).clamp(MIN_TOOL_ITERATIONS, MAX_TOOL_ITERATIONS_LIMIT)
}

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
    /// No tool calls were issued; the turn is complete.
    Done,
    /// Tool results were appended; send the next provider request.
    Continue,
    /// The iteration cap is spent; finish with whatever text was streamed.
    Capped,
}

/// Decide the next step after `iteration` requests (1-based) in this turn.
///
/// A response without tool calls always finishes the turn. A response with
/// tool calls continues only while another request fits under `cap`; at
/// the cap the turn stops instead of looping.
pub fn loop_verdict(iteration: usize, had_tool_calls: bool, cap: usize) -> LoopVerdict {
    if !had_tool_calls {
        LoopVerdict::Done
    } else if iteration >= cap {
        LoopVerdict::Capped
    } else {
        LoopVerdict::Continue
    }
}

/// Pure 400-fallback decision: retry exactly once without `tools`.
///
/// True only for an HTTP 400 whose body mentions tools or functions (the
/// shapes gateways use when a model rejects function calling) and only when
/// no fallback has been spent yet on this turn. The workspace system block
/// is part of the turns, so stripping tools can never remove it.
pub fn should_retry_without_tools(status: u16, body: &str, already_retried: bool) -> bool {
    if already_retried || status != 400 {
        return false;
    }
    let lowered = body.to_ascii_lowercase();
    lowered.contains("tool") || lowered.contains("function")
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
    let mut results = Vec::with_capacity(calls.len());
    for call in calls {
        on_delta(ToolCallDelta {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: call.arguments_text(),
            result: None,
            failed: false,
        });
        let mut result = execute_one(call, set, workspace, pilot, token).await;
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

/// Execute one call, preferring an MCP definition over a builtin of any name.
async fn execute_one(
    call: &ParsedToolCall,
    set: &ToolSet,
    workspace: Option<&ToolWorkspace>,
    pilot: Option<&Arc<PilotService>>,
    token: &CancellationToken,
) -> ToolResultData {
    if set.mcp.iter().any(|tool| tool.name == call.name) {
        return execute_mcp(
            call,
            pilot,
            workspace,
            set.tool_output_cap_bytes,
            set.gen_tag.as_deref(),
        )
        .await;
    }
    if is_builtin_tool(&call.name) {
        // `run_command` is the only guest-backed builtin left; run it on
        // the async path so the turn token can kill its process group
        // immediately instead of waiting out a blocking guest call.
        if call.name == "run_command" {
            return run_command_async(call, set, workspace, token).await;
        }
        return execute_builtin_blocking(call, set, workspace).await;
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

/// Call one `mesa-pilot` tool in-process over its JSON-RPC handler.
///
/// Image blocks in the MCP result (screenshots, burst contact sheets) are
/// collected into [`ToolResultData::images`] so each dialect builder can
/// attach them natively; the text content stays the readable summary, which
/// names the staged JPEG paths the persisted tool trace keeps.
async fn execute_mcp(
    call: &ParsedToolCall,
    pilot: Option<&Arc<PilotService>>,
    workspace: Option<&ToolWorkspace>,
    cap: usize,
    gen_tag: Option<&str>,
) -> ToolResultData {
    let Some(pilot) = pilot else {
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
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": call.name, "arguments": call.arguments },
    });
    let server = PilotServer::new(Arc::clone(pilot))
        .with_guest_workspace(workspace.cloned())
        .with_gen_tag(gen_tag);
    let Some(line) = server.handle_line(&request.to_string()).await else {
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
            content: head_tail_truncate(&format!("MCP error: {message}"), cap.max(1)),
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
        content: head_tail_truncate(&text, cap.max(1)),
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
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use mesa_core::MessageRole;
    use serde_json::json;

    use super::{
        append_tool_turns, clamp_cap, execute_tool_calls, loop_verdict, mcp_result_images,
        redact_env_token, separator_for, should_retry_without_tools, CancellationToken,
        LoopVerdict, DEFAULT_TOOL_ITERATIONS, MAX_TOOL_ITERATIONS_LIMIT, MIN_TOOL_ITERATIONS,
    };
    use crate::provider::tools::{ParsedToolCall, ToolResultData, ToolSet, ToolWorkspace};
    use crate::shell::ShellLauncher;

    #[test]
    fn echoed_github_token_is_redacted_from_tool_results() {
        // A guest command printing its environment must not leak the
        // injected token into the UI pill, trace or replayed history.
        let workspace = ToolWorkspace {
            workspace: PathBuf::from("/tmp/mesa-ws"),
            root_path: "proj".to_owned(),
            launcher: None,
            extra_env: vec![
                ("GH_TOKEN".to_owned(), "ghp_secretvalue".to_owned()),
                ("GITHUB_TOKEN".to_owned(), "ghp_secretvalue".to_owned()),
                ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
            ],
        };
        let echoed = redact_env_token(
            "GH_TOKEN=ghp_secretvalue\nagain ghp_secretvalue",
            Some(&workspace),
        );
        assert_eq!(echoed, "GH_TOKEN=***\nagain ***");
        assert_eq!(redact_env_token("clean", Some(&workspace)), "clean");
        assert_eq!(redact_env_token("ghp_secretvalue", None), "ghp_secretvalue");
    }

    #[test]
    fn verdict_caps_at_the_configured_cap() {
        // The default cap is 40 iterations.
        assert_eq!(DEFAULT_TOOL_ITERATIONS, 40);
        assert_eq!(
            loop_verdict(1, false, DEFAULT_TOOL_ITERATIONS),
            LoopVerdict::Done
        );
        assert_eq!(
            loop_verdict(DEFAULT_TOOL_ITERATIONS, false, DEFAULT_TOOL_ITERATIONS),
            LoopVerdict::Done
        );
        assert_eq!(
            loop_verdict(1, true, DEFAULT_TOOL_ITERATIONS),
            LoopVerdict::Continue
        );
        assert_eq!(
            loop_verdict(DEFAULT_TOOL_ITERATIONS - 1, true, DEFAULT_TOOL_ITERATIONS),
            LoopVerdict::Continue
        );
        assert_eq!(
            loop_verdict(DEFAULT_TOOL_ITERATIONS, true, DEFAULT_TOOL_ITERATIONS),
            LoopVerdict::Capped
        );
        assert_eq!(
            loop_verdict(DEFAULT_TOOL_ITERATIONS + 5, true, DEFAULT_TOOL_ITERATIONS),
            LoopVerdict::Capped
        );
        // A smaller configured cap binds exactly the same way.
        assert_eq!(loop_verdict(9, true, 10), LoopVerdict::Continue);
        assert_eq!(loop_verdict(10, true, 10), LoopVerdict::Capped);
    }

    #[test]
    fn clamp_cap_honours_the_stepper_bounds() {
        assert_eq!(MIN_TOOL_ITERATIONS, 10);
        assert_eq!(MAX_TOOL_ITERATIONS_LIMIT, 100);
        assert_eq!(clamp_cap(0), MIN_TOOL_ITERATIONS);
        assert_eq!(clamp_cap(9), MIN_TOOL_ITERATIONS);
        assert_eq!(clamp_cap(10), MIN_TOOL_ITERATIONS);
        assert_eq!(clamp_cap(40), 40);
        assert_eq!(clamp_cap(100), MAX_TOOL_ITERATIONS_LIMIT);
        assert_eq!(clamp_cap(1_000), MAX_TOOL_ITERATIONS_LIMIT);
        assert_eq!(clamp_cap(u32::MAX), MAX_TOOL_ITERATIONS_LIMIT);
    }

    #[test]
    fn separator_joins_only_later_iterations_after_prior_text() {
        assert_eq!(separator_for(1, true), "");
        assert_eq!(separator_for(1, false), "");
        assert_eq!(separator_for(2, false), "");
        assert_eq!(separator_for(2, true), "\n\n");
        assert_eq!(separator_for(40, true), "\n\n");
    }

    #[test]
    fn four_hundred_tool_rejections_retry_exactly_once() {
        let body = r#"{"error":{"message":"tools are not supported by this model"}}"#;
        assert!(should_retry_without_tools(400, body, false));
        // The second identical rejection must not retry again.
        assert!(!should_retry_without_tools(400, body, true));
        assert!(!should_retry_without_tools(401, body, false));
        assert!(!should_retry_without_tools(429, body, false));
        assert!(!should_retry_without_tools(400, "bad model name", false));
        assert!(should_retry_without_tools(
            400,
            "Function calling is unsupported",
            false
        ));
        assert!(should_retry_without_tools(
            400,
            "unknown parameter: functions",
            false
        ));
        assert!(!should_retry_without_tools(400, "", false));
    }

    #[test]
    fn appended_turns_carry_calls_and_results() {
        let mut turns = vec![crate::provider::ChatTurn::new(
            MessageRole::User,
            "look at the repo",
        )];
        let calls = vec![ParsedToolCall {
            id: "c1".to_owned(),
            name: "list_dir".to_owned(),
            arguments: json!({ "path": "." }),
            thought_signature: None,
        }];
        let results = vec![ToolResultData {
            id: "c1".to_owned(),
            name: "list_dir".to_owned(),
            content: "src".to_owned(),
            is_error: false,
            images: Vec::new(),
        }];
        let thinking_blocks = vec![crate::provider::ThinkingBlock {
            thinking: "plan first".to_owned(),
            signature: "sig-1".to_owned(),
        }];
        append_tool_turns(
            &mut turns,
            "checking",
            &calls,
            &results,
            &thinking_blocks,
        );
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[1].role, MessageRole::Assistant);
        assert_eq!(turns[1].content, "checking");
        assert_eq!(turns[1].tool_calls, calls);
        assert_eq!(turns[1].thinking_blocks, thinking_blocks);
        assert_eq!(turns[2].role, MessageRole::User);
        assert_eq!(turns[2].tool_results, results);
    }

    #[tokio::test]
    async fn executes_calls_and_streams_running_then_result_deltas() {
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).expect("project");
        fs::write(project.join("hello.txt"), "hi from tools").expect("seed");
        let workspace = ToolWorkspace {
            workspace: dir.path().to_path_buf(),
            root_path: "proj".to_owned(),
            launcher: Some(ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: Vec::new(),
            }),
            extra_env: Vec::new(),
        };
        let calls = vec![ParsedToolCall {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            arguments: json!({ "path": "hello.txt" }),
            thought_signature: None,
        }];
        let mut deltas = Vec::new();
        let results = execute_tool_calls(
            &calls,
            &ToolSet::read_only(),
            Some(&workspace),
            None,
            &CancellationToken::new(),
            &mut |delta| deltas.push(delta),
        )
        .await;
        assert_eq!(results.len(), 1);
        assert!(!results[0].is_error, "{}", results[0].content);
        assert_eq!(results[0].content, "hi from tools");
        assert_eq!(deltas.len(), 2);
        assert!(deltas[0].result.is_none());
        assert_eq!(deltas[1].result.as_deref(), Some("hi from tools"));
        assert!(!deltas[1].failed);
    }

    #[tokio::test]
    async fn unknown_and_unavailable_tools_return_error_results() {
        let calls = vec![
            ParsedToolCall {
                id: "c1".to_owned(),
                name: "nope".to_owned(),
                arguments: json!({}),
                thought_signature: None,
            },
            ParsedToolCall {
                id: "c2".to_owned(),
                name: "tap".to_owned(),
                arguments: json!({}),
                thought_signature: None,
            },
        ];
        let mut set = ToolSet::read_only();
        set.mcp.push(crate::provider::tools::McpToolDef {
            server_id: "builtin-mesa-pilot".to_owned(),
            name: "tap".to_owned(),
            description: "Tap.".to_owned(),
            input_schema: json!({ "type": "object" }),
        });
        let results = execute_tool_calls(
            &calls,
            &set,
            None,
            None,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await;
        assert!(results[0].is_error);
        assert!(results[0].content.contains("unknown tool"));
        assert!(results[1].is_error);
        assert!(
            results[1].content.contains("Shizuku is not connected"),
            "{}",
            results[1].content
        );
    }

    #[test]
    fn mcp_image_blocks_are_collected_in_order() {
        let result = json!({
            "content": [
                { "type": "text", "text": "720x1600 JPEG" },
                { "type": "image", "data": "QUJD", "mimeType": "image/jpeg" },
                { "type": "image", "data": "", "mimeType": "image/jpeg" },
                { "type": "image", "data": "REVG" },
                { "type": "resource", "text": "ignored" }
            ],
            "isError": false
        });
        assert_eq!(
            mcp_result_images(&result),
            vec![
                ("image/jpeg".to_owned(), "QUJD".to_owned()),
                ("image/jpeg".to_owned(), "REVG".to_owned()),
            ]
        );
        assert!(mcp_result_images(&json!({})).is_empty());
    }

    #[tokio::test]
    async fn cancelled_token_aborts_run_command_promptly() {
        // The async `run_command` route: an already-cancelled turn token
        // must stop a `sleep` child right away instead of waiting it out.
        let dir = tempfile::tempdir().expect("tempdir");
        let project = dir.path().join("proj");
        fs::create_dir_all(&project).expect("project");
        let workspace = ToolWorkspace {
            workspace: dir.path().to_path_buf(),
            root_path: "proj".to_owned(),
            launcher: Some(ShellLauncher::Direct {
                program: PathBuf::from("/bin/sh"),
                args: Vec::new(),
            }),
            extra_env: Vec::new(),
        };
        let token = CancellationToken::new();
        token.cancel();
        let calls = vec![ParsedToolCall {
            id: "c1".to_owned(),
            name: "run_command".to_owned(),
            arguments: json!({ "command": "sleep 30" }),
            thought_signature: None,
        }];
        let results = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            execute_tool_calls(
                &calls,
                &ToolSet::writable(),
                Some(&workspace),
                None,
                &token,
                &mut |_| {},
            ),
        )
        .await
        .expect("run_command must abort promptly on a cancelled token");
        assert_eq!(results.len(), 1);
        assert!(results[0].is_error, "{}", results[0].content);
        assert!(
            results[0].content.contains("[cancelled]"),
            "{}",
            results[0].content
        );
    }
}
