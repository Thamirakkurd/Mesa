//! Built-in `mesa-agents` MCP JSON-RPC 2.0 handler for Orchestrator V3.
//!
//! Only injected when Orchestrator mode is active in Select Model (never in
//! Single mode). Delegated workers always connect with `depth > 0` and receive
//! an empty tool list to prevent recursion loops.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use mesa_proto::{McpServerConfig, McpTestResult};
use serde_json::{json, Value};

use super::{AgentsService, DelegateMode, DelegateTaskInput};

/// MCP server name written to CLI harness configs.
pub const SERVER: &str = "mesa-agents";

/// Subcommand passed to `/usr/local/bin/mesa-pilot` to reach this server.
pub const ARGUMENT: &str = "agents";

/// Number of tools exposed by `mesa-agents`.
pub const TOOL_COUNT: u32 = 6;

/// Tools pre-approved in Claude/Codex CLI configs (Mesa handles per-model user
/// approval inside `AgentsService::delegate_tasks`).
pub const FREE_TOOLS: &[&str] = &[
    "list_agents",
    "delegate_tasks",
    "check_agents",
    "message_agent",
    "merge_agent",
    "discard_agent",
];

const PROTOCOL: &str = "2024-11-05";
const METHOD_NOT_FOUND: i64 = -32601;

/// Offline probe fallback when called without a live [`AgentsService`].
pub fn probe_offline(server: &McpServerConfig) -> McpTestResult {
    McpTestResult {
        server_id: server.id.clone(),
        ok: true,
        tool_count: TOOL_COUNT,
        detail: format!("{TOOL_COUNT} tools · Ready (active in Orchestrator mode)"),
    }
}

/// Tool definitions shaped for Mesa's direct API provider tool loop.
pub fn api_tool_defs() -> Vec<crate::provider::McpToolDef> {
    tool_defs()
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            let name = tool.get("name").and_then(Value::as_str)?.to_owned();
            let description = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let input_schema = tool
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            Some(crate::provider::McpToolDef {
                server_id: crate::mcp::AGENTS_SERVER_ID.to_owned(),
                name,
                description,
                input_schema,
            })
        })
        .collect()
}

/// Handle one newline-delimited JSON-RPC 2.0 request for `mesa-agents`.
///
/// Returns a boxed future to break the async recursion cycle between
/// `generation::run_generation` -> `tool_loop::execute_mcp` -> `agents` -> `run_generation`.
pub fn handle_line<'a>(
    line: &'a str,
    chat_session_id: &'a str,
    delegate_depth: u32,
    service: &'a Arc<AgentsService>,
) -> Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>> {
    Box::pin(async move {
        let request: Value = serde_json::from_str(line).ok()?;
        let id = request.get("id").filter(|id| !id.is_null())?.clone();
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let result = match request.get("method").and_then(Value::as_str)? {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                json!({
                    "protocolVersion": asked.unwrap_or(PROTOCOL),
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
                })
            }
            "ping" => json!({}),
            "tools/list" => {
                if delegate_depth > 0 {
                    json!({ "tools": [] })
                } else {
                    json!({ "tools": tool_defs() })
                }
            }
            "tools/call" => {
                if delegate_depth > 0 {
                    json!({
                        "content": [{
                            "type": "text",
                            "text": "Nested delegation is disabled for worker agents."
                        }],
                        "isError": true
                    })
                } else {
                    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                    let args = params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let answer = call_tool(name, args, chat_session_id, service).await;
                    let failed = answer.is_err();
                    let text = answer.unwrap_or_else(|err| err);
                    json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
                }
            }
            method => {
                let error = json!({ "code": METHOD_NOT_FOUND, "message": format!("no {method}") });
                return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string());
            }
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
    })
}

async fn call_tool(
    name: &str,
    args: Value,
    chat_session_id: &str,
    service: &Arc<AgentsService>,
) -> Result<String, String> {
    let val = match name {
        "list_agents" => service.list_agents().await?,
        "delegate_tasks" => {
            let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(true);
            let raw_tasks = args
                .get("tasks")
                .and_then(Value::as_array)
                .ok_or_else(|| "delegate_tasks requires a 'tasks' array.".to_owned())?;
            let mut tasks = Vec::with_capacity(raw_tasks.len());
            for item in raw_tasks {
                let provider = item
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let model = item.get("model").and_then(Value::as_str).map(str::to_owned);
                let role = item.get("role").and_then(Value::as_str).map(str::to_owned);
                let mode = DelegateMode::parse(item.get("mode").and_then(Value::as_str));
                let prompt = item
                    .get("prompt")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                tasks.push(DelegateTaskInput {
                    provider,
                    model,
                    role,
                    mode,
                    prompt,
                });
            }
            service.delegate_tasks(chat_session_id, tasks, wait).await?
        }
        "check_agents" => {
            let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(false);
            let timeout_secs = args.get("timeout_secs").and_then(Value::as_u64);
            let agent_ids: Vec<String> = args
                .get("agent_ids")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            service.check_agents(agent_ids, wait, timeout_secs).await?
        }
        "message_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            if agent_id.is_empty() {
                return Err("message_agent requires 'agent_id'.".to_owned());
            }
            let message = args
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let wait = args.get("wait").and_then(Value::as_bool).unwrap_or(true);
            service
                .message_agent(chat_session_id, &agent_id, message, wait)
                .await?
        }
        "merge_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            if agent_id.is_empty() {
                return Err("merge_agent requires 'agent_id'.".to_owned());
            }
            service.merge_agent(&agent_id).await?
        }
        "discard_agent" => {
            let agent_id = args
                .get("agent_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            if agent_id.is_empty() {
                return Err("discard_agent requires 'agent_id'.".to_owned());
            }
            service.discard_agent(&agent_id).await?
        }
        other => return Err(format!("unknown mesa-agents tool '{other}'")),
    };
    serde_json::to_string_pretty(&val).map_err(|err| format!("JSON encode error: {err}"))
}

fn tool_defs() -> Value {
    json!([
        {
            "name": "list_agents",
            "description": "List ready CLI harnesses (agy, claude, codex, dsh) and configured API providers/models (e.g. opencode/deepseek-v4.1-flash, gemini, openai) available for delegation. STRICT RULE: NEVER delegate unless the user explicitly asks or permits using another model/harness in this chat; otherwise do the work yourself normally.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "delegate_tasks",
            "description": "Spawn 1..N worker agents in parallel on user-permitted providers/models. Supports: (1) parallel helpers/research ('research' mode is read-only & fast; 'edit' mode uses an isolated git worktree), (2) sequential role pipelines (Planner->Executor->Reviewer->Fixer: run stages one-by-one with wait=true unless user asks for simultaneous work), and (3) Table mode (run parallel blind 'research' seats, optional follow-up via message_agent, then send all answers to a referee or synthesize yourself). Set wait=false to keep working while workers run in the background, then collect with check_agents. STRICT RULE: Only call when the user explicitly mentioned or authorized delegating to another model/harness.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "wait": {
                        "type": "boolean",
                        "description": "Wait for all tasks in this batch to finish before returning (default true). Set false to run in background while you keep working."
                    },
                    "tasks": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 6,
                        "items": {
                            "type": "object",
                            "properties": {
                                "provider": {
                                    "type": "string",
                                    "description": "Provider or CLI harness id/alias from list_agents (e.g. 'opencode', 'deepseek', 'codex', 'claude', 'agy', 'gemini')."
                                },
                                "model": {
                                    "type": "string",
                                    "description": "Optional model id or substring (e.g. 'deepseek-v4.1-flash', 'gpt-5.4'). Defaults to the provider's primary model."
                                },
                                "role": {
                                    "type": "string",
                                    "description": "Short role label (e.g. 'Researcher', 'Executor', 'Reviewer', 'Fixer', 'Seat 1', 'Referee')."
                                },
                                "mode": {
                                    "type": "string",
                                    "enum": ["research", "edit"],
                                    "description": "'research' (default, read-only, shared workspace, zero git overhead) or 'edit' (writable isolated git worktree returning diff_stat and diff_preview)."
                                },
                                "prompt": {
                                    "type": "string",
                                    "description": "Self-contained instructions for this worker."
                                }
                            },
                            "required": ["provider", "prompt"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["tasks"],
                "additionalProperties": false
            }
        },
        {
            "name": "check_agents",
            "description": "Check status, output, and git diff of delegated workers (pass wait=true to wait up to timeout_secs for background workers to complete; returns cleanly with timed_out=true and still_running if workers take longer).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Specific agent_ids to inspect (omit or empty to inspect all)."
                    },
                    "wait": {
                        "type": "boolean",
                        "description": "Wait until all listed workers finish before returning (default false)."
                    },
                    "timeout_secs": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 150,
                        "description": "Optional max seconds to wait when wait=true (default 120, max 150 so the call returns cleanly before MCP client timeouts)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "message_agent",
            "description": "Send a follow-up message to an existing worker, keeping its prior conversation and edit worktree intact (useful for review fixes, follow-up questions, or Table round 2).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string" },
                    "message": { "type": "string" },
                    "wait": { "type": "boolean", "description": "Wait for the reply before returning (default true)." }
                },
                "required": ["agent_id", "message"],
                "additionalProperties": false
            }
        },
        {
            "name": "merge_agent",
            "description": "Automatically merge a completed 'edit' worker's isolated git worktree branch into the main checkout after inspecting its diff.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string" }
                },
                "required": ["agent_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "discard_agent",
            "description": "Cancel a running worker or discard an unmerged 'edit' worker and delete its worktree branch.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent_id": { "type": "string" }
                },
                "required": ["agent_id"],
                "additionalProperties": false
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::RecordingTransport;
    use crate::web_mcp::WebMcpService;

    fn test_service() -> Arc<AgentsService> {
        let transport: Arc<dyn crate::transport::Transport> = Arc::new(RecordingTransport::new());
        let web_mcp = Arc::new(WebMcpService::new(transport));
        Arc::new(AgentsService::new(web_mcp))
    }

    #[tokio::test]
    async fn top_level_lists_all_six_tools_and_nested_workers_get_none() {
        let svc = test_service();
        let req = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;

        let top = handle_line(req, "ses_1", 0, &svc).await.expect("reply");
        let parsed: Value = serde_json::from_str(&top).expect("json");
        let tools = parsed["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), TOOL_COUNT as usize);

        let nested = handle_line(req, "ses_1", 1, &svc).await.expect("reply");
        let parsed: Value = serde_json::from_str(&nested).expect("json");
        let tools = parsed["result"]["tools"].as_array().expect("tools array");
        assert!(tools.is_empty());

        let call = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_agents","arguments":{}}}"#;
        let denied = handle_line(call, "ses_1", 1, &svc).await.expect("reply");
        let parsed: Value = serde_json::from_str(&denied).expect("json");
        assert_eq!(parsed["result"]["isError"], true);
    }

    #[test]
    fn api_tool_defs_match_free_tools_count() {
        let defs = api_tool_defs();
        assert_eq!(defs.len(), FREE_TOOLS.len());
        assert!(defs
            .iter()
            .all(|d| d.server_id == crate::mcp::AGENTS_SERVER_ID));
    }
}
