//! Built-in `mesa-kling` MCP JSON-RPC handler.
//!
//! Phase 1 exposes read-only account/quota inspection and capability discovery
//! over the same authenticated loopback bridge as `mesa-pilot` and `mesa-tasks`.
//! Credit-spending generation and edit tools join in Phase 2 behind Mesa's
//! always-ask approval card once live consumer routes are verified.

use mesa_proto::{McpServerConfig, McpTestResult};
use serde_json::{json, Value};

use super::KlingService;

/// Name of the built-in Kling MCP server in CLI configs.
pub const SERVER: &str = "mesa-kling";

/// Subcommand passed to `/usr/local/bin/mesa-pilot` to reach this server.
pub const ARGUMENT: &str = "kling";

/// Read-only Kling tools that cost zero credits and never mutate account state.
pub const FREE_TOOLS: &[&str] = &["kling_account", "kling_capabilities"];

const PROTOCOL: &str = "2024-11-05";
const METHOD_NOT_FOUND: i64 = -32601;

/// Number of tools advertised by [`handle_line`].
pub fn tool_count() -> u32 {
    FREE_TOOLS.len() as u32
}

/// Offline fallback probe used when no live [`KlingService`] handle is supplied.
pub fn probe_offline(server: &McpServerConfig) -> McpTestResult {
    let count = tool_count();
    McpTestResult {
        server_id: server.id.clone(),
        ok: false,
        tool_count: count,
        detail: format!("{count} tools · Open Kling in MCP menu to sign in"),
    }
}

/// Answer one newline-delimited JSON-RPC 2.0 request. Notifications get no reply.
pub fn handle_line(line: &str, kling: &KlingService) -> Option<String> {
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
        "tools/list" => json!({ "tools": tool_defs() }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let answer = call_tool(name, kling);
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

fn tool_defs() -> Value {
    json!([
        {
            "name": "kling_account",
            "description": "Check the user's Kling AI consumer subscription status, remaining credits, quota summary and sign-in state (0 credits).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "kling_capabilities",
            "description": "List available Kling MCP capabilities, credit-approval policy and discovered consumer web routes (0 credits).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }
    ])
}

fn call_tool(name: &str, kling: &KlingService) -> Result<String, String> {
    match name {
        "kling_account" => {
            let status = kling.status();
            let action_hint = if status.needs_attention {
                "Kling needs user sign-in or verification: ask the user to open MCP servers -> mesa-kling -> Open Kling."
            } else if !status.signed_in {
                "Not signed in yet: ask the user to open MCP servers -> mesa-kling -> Open Kling and sign into their Kling consumer account."
            } else {
                "Signed in."
            };
            let payload = json!({
                "signed_in": status.signed_in,
                "needs_attention": status.needs_attention,
                "plan": status.plan,
                "credits_remaining": status.credits_remaining,
                "quota_summary": status.quota_summary,
                "account_label": status.account_label,
                "detail": status.detail,
                "captured_routes": status.captured_routes,
                "updated_at_ms": status.updated_at_ms,
                "hint": action_hint,
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        "kling_capabilities" => {
            let status = kling.status();
            let payload = json!({
                "phase": 1,
                "plan_type": "consumer_webview_bridge",
                "credit_approval_policy": "always_ask",
                "auto_download_dir": ".mesa/kling/",
                "auto_wake_chat_on_finish": true,
                "signed_in": status.signed_in,
                "credits_remaining": status.credits_remaining,
                "read_only_tools": FREE_TOOLS,
                "planned_phase2_tools": [
                    "kling_jobs",
                    "kling_status",
                    "kling_download",
                    "kling_cancel",
                    "kling_generate_video",
                    "kling_generate_image",
                    "kling_edit_video"
                ],
                "captured_route_count": status.captured_routes,
                "captured_routes": kling.route_summaries(),
            });
            Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
        }
        other => Err(format!("unknown mesa-kling tool '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn ask(line: &str, kling: &KlingService) -> Value {
        let answer = handle_line(line, kling).expect("an answer");
        serde_json::from_str(&answer).expect("JSON")
    }

    #[test]
    fn mcp_handshake_and_read_only_tools_work() {
        let kling = KlingService::new();
        kling.apply_status_json(r#"{"signed_in":true,"plan":"Pro","credits_remaining":1500}"#);

        let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#;
        assert_eq!(
            ask(hello, &kling)["result"]["protocolVersion"],
            "2025-06-18"
        );
        let ready = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert!(handle_line(ready, &kling).is_none());

        let list = ask(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, &kling);
        assert_eq!(list["result"]["tools"].as_array().map(Vec::len), Some(2));

        let account = ask(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"kling_account","arguments":{}}}"#,
            &kling,
        );
        assert_eq!(account["result"]["isError"], false);
        let body = account["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(body.contains("1500"));
        assert!(body.contains("Pro"));

        let caps = ask(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"kling_capabilities","arguments":{}}}"#,
            &kling,
        );
        assert_eq!(caps["result"]["isError"], false);
        let caps_text = &caps["result"]["content"][0]["text"];
        assert!(caps_text.as_str().expect("text").contains("always_ask"));

        let unknown = ask(
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"kling_nope","arguments":{}}}"#,
            &kling,
        );
        assert_eq!(unknown["result"]["isError"], true);
    }
}
