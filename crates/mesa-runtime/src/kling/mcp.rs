//! Built-in `mesa-kling` MCP JSON-RPC handler proxying Kling's official MCP.
//!
//! Exposes Mesa's local helpers (`kling_account`, `kling_capabilities`,
//! `kling_upload_file`, `kling_download`) alongside every live tool advertised
//! by `https://kling.ai/mcp`. Read-only tools are auto-allowed; every
//! credit-spending or mutating tool always blocks on Mesa's approval card.

use std::sync::Arc;

use mesa_proto::{McpServerConfig, McpTestResult};
use serde_json::{json, Value};

use super::KlingService;

/// Name of the built-in Kling MCP server in CLI configs.
pub const SERVER: &str = "mesa-kling";

/// Subcommand passed to `/usr/local/bin/mesa-pilot` to reach this server.
pub const ARGUMENT: &str = "kling";

/// Read-only / 0-credit Kling tools auto-allowed in Claude Code and Codex.
///
/// Every generation, edit, create or delete tool is deliberately excluded and
/// additionally gated by Mesa's in-daemon always-ask approval card.
pub const FREE_TOOLS: &[&str] = &[
    "kling_account",
    "kling_capabilities",
    "kling_upload_file",
    "kling_download",
    "who_am_i",
    "query_membership_and_credits",
    "query_tasks",
    "element_list",
    "element_get",
    "motion_library_list",
    "voice_list",
    "skill_catalog",
];

const PROTOCOL: &str = "2024-11-05";
const METHOD_NOT_FOUND: i64 = -32601;

/// True when `name` is a 0-credit read-only/helper tool that never spends credits.
pub fn is_read_only_tool(name: &str) -> bool {
    FREE_TOOLS.contains(&name)
}

/// Number of built-in Mesa Kling helper tools always advertised even offline.
pub fn helper_tool_count() -> u32 {
    4
}

/// Live `mesa-kling` tool schemas shaped for Mesa's direct API provider tool loop.
pub async fn api_tool_defs(kling: &KlingService) -> Vec<crate::provider::McpToolDef> {
    merged_tool_defs(kling)
        .await
        .into_iter()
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
                server_id: crate::mcp::KLING_SERVER_ID.to_owned(),
                name,
                description,
                input_schema,
            })
        })
        .collect()
}

/// Offline fallback probe used when no live [`KlingService`] handle is supplied.
pub fn probe_offline(server: &McpServerConfig) -> McpTestResult {
    let count = helper_tool_count();
    McpTestResult {
        server_id: server.id.clone(),
        ok: false,
        tool_count: count,
        detail: format!("{count} tools · Tap Connect Kling MCP in MCP menu"),
    }
}

/// Answer one newline-delimited JSON-RPC 2.0 request. Notifications get no reply.
pub async fn handle_line(
    line: &str,
    chat_session_id: &str,
    kling: &Arc<KlingService>,
) -> Option<String> {
    let request: Value = serde_json::from_str(line).ok()?;
    let id = request.get("id").filter(|id| !id.is_null())?.clone();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = match request.get("method").and_then(Value::as_str)? {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            json!({
                "protocolVersion": asked.unwrap_or(PROTOCOL),
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            let tools = merged_tool_defs(kling).await;
            json!({ "tools": tools })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let answer = call_tool(name, args, chat_session_id, kling).await;
            let failed = answer.is_err();
            let text = answer.unwrap_or_else(|err| err);
            json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
        }
        method => {
            let error = json!({ "code": METHOD_NOT_FOUND, "message": format!("no {method}") });
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }).to_string());
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string())
}

async fn merged_tool_defs(kling: &KlingService) -> Vec<Value> {
    let mut defs = helper_tool_defs();
    let upstream = kling.ensure_upstream_tools().await;
    for mut tool in upstream {
        let Some(name) = tool.get("name").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        if defs
            .iter()
            .any(|existing| existing.get("name").and_then(Value::as_str) == Some(name.as_str()))
        {
            continue;
        }
        if !is_read_only_tool(&name) {
            if let Some(obj) = tool.as_object_mut() {
                const NOTE: &str =
                    "[Always asks user confirmation in Mesa before spending Kling credits]";
                let prev = obj
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let next = if prev.is_empty() {
                    NOTE.to_owned()
                } else {
                    format!("{prev} {NOTE}")
                };
                obj.insert("description".to_owned(), Value::String(next));
            }
        }
        defs.push(tool);
    }
    defs
}

fn helper_tool_defs() -> Vec<Value> {
    vec![
        json!({
            "name": "kling_account",
            "description": "Check the user's live Kling AI consumer subscription tier, remaining credits, quota summary and OAuth connection state (0 credits).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "kling_capabilities",
            "description": "List available Kling MCP tools, credit-approval policy (always_ask), auto-download directory and live connection status (0 credits).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "kling_upload_file",
            "description": "Upload a local file inside /workspace/ (image, video or audio) to Kling and return a public URL for image_to_video, omni_ref_video, motion_control or voice_create (0 credits).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Workspace path such as /workspace/mesa/hero.png." }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "kling_download",
            "description": "Download a finished Kling asset URL (preferably works[].urlWithoutWatermark) into /workspace/.mesa/kling/ (0 credits).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "HTTPS Kling asset URL." },
                    "name": { "type": "string", "description": "Optional output filename stem without extension." }
                },
                "required": ["url"],
                "additionalProperties": false
            }
        }),
    ]
}

async fn call_tool(
    name: &str,
    args: Value,
    chat_session_id: &str,
    kling: &Arc<KlingService>,
) -> Result<String, String> {
    match name {
        "kling_account" => {
            let status = if kling.is_oauth_connected() {
                kling
                    .refresh_from_mcp()
                    .await
                    .unwrap_or_else(|_| kling.status())
            } else {
                kling.status()
            };
            let action_hint = if status.oauth_connected {
                "OAuth connected to https://kling.ai/mcp. Call who_am_i for exact live models and parameter constraints before submitting generation jobs."
            } else if status.signed_in {
                "Signed into Kling web, but OAuth MCP is not connected yet: ask the user to open MCP servers -> mesa-kling -> Connect Kling MCP."
            } else {
                "Not connected yet: ask the user to open MCP servers -> mesa-kling -> Connect Kling MCP."
            };
            let payload = json!({
                "oauth_connected": status.oauth_connected,
                "signed_in": status.signed_in,
                "needs_attention": status.needs_attention,
                "plan": status.plan,
                "credits_remaining": status.credits_remaining,
                "quota_summary": status.quota_summary,
                "account_label": status.account_label,
                "detail": status.detail,
                "updated_at_ms": status.updated_at_ms,
                "hint": action_hint,
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "kling_capabilities" => {
            let status = kling.status();
            let upstream: Vec<String> = kling
                .ensure_upstream_tools()
                .await
                .iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect();
            let payload = json!({
                "phase": 2,
                "backend": "official_kling_oauth_mcp",
                "endpoint": super::oauth::MCP_URL,
                "oauth_connected": status.oauth_connected,
                "plan": status.plan,
                "credits_remaining": status.credits_remaining,
                "credit_approval_policy": "always_ask",
                "auto_download_dir": "/workspace/.mesa/kling/",
                "auto_wake_chat_on_finish": true,
                "read_only_tools": FREE_TOOLS,
                "upstream_tools": upstream,
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "kling_upload_file" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "kling_upload_file requires a non-empty 'path'".to_owned())?;
            kling.upload_workspace_file(path).await
        }
        "kling_download" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "kling_download requires a non-empty 'url'".to_owned())?;
            let stem = args.get("name").and_then(Value::as_str);
            kling.download_to_workspace(url, stem).await
        }
        other if !other.is_empty() => kling.call_upstream(chat_session_id, other, args).await,
        _ => Err("missing mesa-kling tool name".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    async fn ask(line: &str, kling: &Arc<KlingService>) -> Value {
        let answer = handle_line(line, "ses_1", kling).await.expect("an answer");
        serde_json::from_str(&answer).expect("JSON")
    }

    #[tokio::test]
    async fn mcp_handshake_and_helper_tools_work() {
        let kling = Arc::new(KlingService::default());
        kling.apply_status_json(r#"{"signed_in":true,"plan":"Pro","credits_remaining":1500}"#);

        let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        assert_eq!(
            ask(hello, &kling).await["result"]["protocolVersion"],
            "2025-06-18"
        );
        let ready = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert!(handle_line(ready, "ses_1", &kling).await.is_none());

        let list = ask(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, &kling).await;
        assert_eq!(list["result"]["tools"].as_array().map(Vec::len), Some(4));

        let account = ask(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"kling_account","arguments":{}}}"#,
            &kling,
        )
        .await;
        assert_eq!(account["result"]["isError"], false);
        let body = account["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(body.contains("1500"));
        assert!(body.contains("Pro"));

        let caps = ask(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"kling_capabilities","arguments":{}}}"#,
            &kling,
        )
        .await;
        assert_eq!(caps["result"]["isError"], false);
        let caps_text = &caps["result"]["content"][0]["text"];
        assert!(caps_text.as_str().expect("text").contains("always_ask"));

        assert!(is_read_only_tool("query_tasks"));
        assert!(!is_read_only_tool("text_to_video"));
    }
}
