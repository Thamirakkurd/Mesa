//! MCP JSON-RPC 2.0 handlers for `mesa-reddit`, `mesa-x` and `mesa-youtube`.
//!
//! Every tool exposed here is read-only research, so all three servers can be
//! pre-approved in Claude Code and Codex while still running through each
//! site's isolated Android WebView session.

use mesa_proto::{McpServerConfig, McpTestResult};
use serde_json::{json, Value};

use super::{WebMcpService, WebMcpSite};

pub const REDDIT_SERVER: &str = "mesa-reddit";
pub const X_SERVER: &str = "mesa-x";
pub const YOUTUBE_SERVER: &str = "mesa-youtube";

pub const REDDIT_FREE_TOOLS: &[&str] = &[
    "reddit_account",
    "reddit_search",
    "reddit_subreddit",
    "reddit_post",
    "reddit_user",
];

pub const X_FREE_TOOLS: &[&str] = &["x_account", "x_search", "x_thread", "x_profile"];

pub const YOUTUBE_FREE_TOOLS: &[&str] = &[
    "youtube_account",
    "youtube_search",
    "youtube_video",
    "youtube_transcript",
    "youtube_comments",
];

const PROTOCOL: &str = "2024-11-05";
const METHOD_NOT_FOUND: i64 = -32601;

/// Auto-allowed read-only tools for one of Mesa's built-in research servers.
pub fn free_tools(server: &str) -> Option<&'static [&'static str]> {
    match server {
        REDDIT_SERVER => Some(REDDIT_FREE_TOOLS),
        X_SERVER => Some(X_FREE_TOOLS),
        YOUTUBE_SERVER => Some(YOUTUBE_FREE_TOOLS),
        _ => None,
    }
}

/// Number of MCP tools advertised by one site.
pub fn tool_count(site: WebMcpSite) -> u32 {
    match site {
        WebMcpSite::Reddit => REDDIT_FREE_TOOLS.len() as u32,
        WebMcpSite::X => X_FREE_TOOLS.len() as u32,
        WebMcpSite::Youtube => YOUTUBE_FREE_TOOLS.len() as u32,
    }
}

/// Research WebView tool schemas shaped for Mesa's direct API provider tool loop.
pub fn api_tool_defs(site: WebMcpSite) -> Vec<crate::provider::McpToolDef> {
    let tools = tool_defs(site);
    tools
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
                server_id: site.server_id().to_owned(),
                name,
                description,
                input_schema,
            })
        })
        .collect()
}

/// Offline probe fallback when called without a live [`WebMcpService`].
pub fn probe_offline(server: &McpServerConfig) -> McpTestResult {
    let Some(site) = WebMcpSite::from_server_id(&server.id) else {
        return McpTestResult {
            server_id: server.id.clone(),
            ok: false,
            tool_count: 0,
            detail: "Unknown WebView MCP server".to_owned(),
        };
    };
    let count = tool_count(site);
    let detail = if site.works_as_guest() {
        format!("{count} tools · Ready (guest mode)")
    } else {
        format!(
            "{count} tools · Open {} in MCP menu to sign in",
            site.label()
        )
    };
    McpTestResult {
        server_id: server.id.clone(),
        ok: site.works_as_guest(),
        tool_count: count,
        detail,
    }
}

/// Handle one newline-delimited JSON-RPC 2.0 line for a research WebView MCP.
pub async fn handle_line(line: &str, site: WebMcpSite, service: &WebMcpService) -> Option<String> {
    let request: Value = serde_json::from_str(line).ok()?;
    let id = request.get("id").filter(|id| !id.is_null())?.clone();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = match request.get("method").and_then(Value::as_str)? {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            json!({
                "protocolVersion": asked.unwrap_or(PROTOCOL),
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": site.server_name(),
                    "version": env!("CARGO_PKG_VERSION"),
                },
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tool_defs(site) }),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let answer = call_tool(site, name, args, service).await;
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

async fn call_tool(
    site: WebMcpSite,
    name: &str,
    args: Value,
    service: &WebMcpService,
) -> Result<String, String> {
    let allowed = free_tools(site.server_name()).unwrap_or_default();
    if !allowed.contains(&name) {
        return Err(format!("unknown {} tool '{name}'", site.server_name()));
    }
    if name.ends_with("_account") {
        let status = service.status(site);
        let hint = if status.needs_attention {
            format!(
                "{} needs sign-in or verification: ask the user to open MCP servers -> {} -> Open {}.",
                site.label(),
                site.server_name(),
                site.label()
            )
        } else if status.signed_in {
            "Signed in.".to_owned()
        } else if site.works_as_guest() {
            "Guest mode ready (signing in is optional for subscriptions/age-gated videos)."
                .to_owned()
        } else {
            format!(
                "Not signed in yet: ask the user to open MCP servers -> {} -> Sign in.",
                site.server_name()
            )
        };
        let payload = json!({
            "site": status.site,
            "signed_in": status.signed_in,
            "needs_attention": status.needs_attention,
            "account_label": status.account_label,
            "detail": status.detail,
            "updated_at_ms": status.updated_at_ms,
            "hint": hint,
        });
        return Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()));
    }
    validate_required_arg(name, &args)?;
    service.call_rpc(site, name, args).await
}

fn validate_required_arg(name: &str, args: &Value) -> Result<(), String> {
    let required = match name {
        "reddit_search" | "x_search" | "youtube_search" => Some("query"),
        "reddit_subreddit" => Some("subreddit"),
        "reddit_post" | "x_thread" => Some("url_or_id"),
        "youtube_video" | "youtube_transcript" | "youtube_comments" => Some("url_or_id"),
        "reddit_user" | "x_profile" => Some("username"),
        _ => None,
    };
    let Some(key) = required else {
        return Ok(());
    };
    let present = args
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|val| !val.trim().is_empty());
    if present {
        Ok(())
    } else {
        Err(format!("{name} requires a non-empty '{key}' string"))
    }
}

fn tool_defs(site: WebMcpSite) -> Value {
    match site {
        WebMcpSite::Reddit => reddit_tools(),
        WebMcpSite::X => x_tools(),
        WebMcpSite::Youtube => youtube_tools(),
    }
}

fn reddit_tools() -> Value {
    json!([
        {
            "name": "reddit_account",
            "description": "Check the user's Reddit WebView sign-in status inside Mesa.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "reddit_search",
            "description": "Search Reddit posts across all of Reddit or inside one subreddit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query." },
                    "subreddit": { "type": "string", "description": "Optional subreddit name without r/." },
                    "sort": { "type": "string", "enum": ["relevance", "hot", "top", "new", "comments"] },
                    "time": { "type": "string", "enum": ["hour", "day", "week", "month", "year", "all"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "reddit_subreddit",
            "description": "List hot, new, top or rising posts in a subreddit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "subreddit": { "type": "string", "description": "Subreddit name without r/." },
                    "sort": { "type": "string", "enum": ["hot", "new", "top", "rising"] },
                    "time": { "type": "string", "enum": ["hour", "day", "week", "month", "year", "all"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["subreddit"],
                "additionalProperties": false
            }
        },
        {
            "name": "reddit_post",
            "description": "Read a Reddit post body and its comment tree from a post URL, permalink or id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "Reddit post URL, permalink or base36 post id." },
                    "sort": { "type": "string", "enum": ["best", "top", "new", "controversial", "qa"] },
                    "comment_limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "reddit_user",
            "description": "Read recent posts or comments from a Reddit user.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "username": { "type": "string", "description": "Reddit username without u/." },
                    "kind": { "type": "string", "enum": ["overview", "submitted", "comments"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["username"],
                "additionalProperties": false
            }
        }
    ])
}

fn x_tools() -> Value {
    json!([
        {
            "name": "x_account",
            "description": "Check the user's X (Twitter) WebView sign-in status inside Mesa.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "x_search",
            "description": "Search X (Twitter) posts using the signed-in X WebView session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query (supports X operators like from:user)." },
                    "tab": { "type": "string", "enum": ["top", "latest"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "x_thread",
            "description": "Read an X post, thread and replies from a status URL or numeric status id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "Full x.com/twitter.com status URL or numeric status id." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 40 }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "x_profile",
            "description": "Read an X user's profile summary and recent posts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "username": { "type": "string", "description": "X handle without @." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["username"],
                "additionalProperties": false
            }
        }
    ])
}

fn youtube_tools() -> Value {
    json!([
        {
            "name": "youtube_account",
            "description": "Check YouTube WebView status inside Mesa (works in guest mode or signed in).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "youtube_search",
            "description": "Search YouTube videos by keyword and return titles, channels, durations and video ids.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        },
        {
            "name": "youtube_video",
            "description": "Get metadata, views, description, chapters and available caption languages for a YouTube video.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "YouTube URL or 11-char video id." }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "youtube_transcript",
            "description": "Fetch the timestamped transcript/captions of a YouTube video with pagination for long videos.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "YouTube URL or 11-char video id." },
                    "lang": { "type": "string", "description": "Preferred ISO language code (e.g. en, ar, ku); defaults to en or first track." },
                    "offset_chars": { "type": "integer", "minimum": 0 },
                    "max_chars": { "type": "integer", "minimum": 1000, "maximum": 60000 }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "youtube_comments",
            "description": "Fetch top comments from a YouTube video.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "YouTube URL or 11-char video id." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::Value;

    use super::*;
    use crate::transport::RecordingTransport;

    async fn ask(line: &str, site: WebMcpSite, svc: &WebMcpService) -> Value {
        let answer = handle_line(line, site, svc).await.expect("answer");
        serde_json::from_str(&answer).expect("JSON")
    }

    #[tokio::test]
    async fn all_three_servers_list_tools_and_validate_args() {
        let transport = Arc::new(RecordingTransport::new());
        let svc = WebMcpService::new(transport);

        let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        assert_eq!(
            ask(list, WebMcpSite::Reddit, &svc).await["result"]["tools"]
                .as_array()
                .map(Vec::len),
            Some(5)
        );
        assert_eq!(
            ask(list, WebMcpSite::X, &svc).await["result"]["tools"]
                .as_array()
                .map(Vec::len),
            Some(4)
        );
        assert_eq!(
            ask(list, WebMcpSite::Youtube, &svc).await["result"]["tools"]
                .as_array()
                .map(Vec::len),
            Some(5)
        );

        let yt = ask(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"youtube_account","arguments":{}}}"#,
            WebMcpSite::Youtube,
            &svc,
        )
        .await;
        assert_eq!(yt["result"]["isError"], false);
        let yt_text = &yt["result"]["content"][0]["text"];
        assert!(yt_text.as_str().expect("text").contains("Guest mode ready"));

        let missing = ask(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"reddit_search","arguments":{}}}"#,
            WebMcpSite::Reddit,
            &svc,
        )
        .await;
        assert_eq!(missing["result"]["isError"], true);
    }
}
