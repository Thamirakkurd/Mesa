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
    "reddit_video_transcript",
    "reddit_video_watch",
    "reddit_user",
];

pub const X_FREE_TOOLS: &[&str] = &[
    "x_account",
    "x_search",
    "x_thread",
    "x_video_transcript",
    "x_video_watch",
    "x_profile",
];

pub const YOUTUBE_FREE_TOOLS: &[&str] = &[
    "youtube_account",
    "youtube_search",
    "youtube_video",
    "youtube_transcript",
    "youtube_watch",
    "youtube_comments",
];

/// Tool execution payload shaped for MCP `CallToolResult` (text plus optional inline images).
#[derive(Debug, Clone, Default)]
pub struct WebMcpOutcome {
    pub text: String,
    /// Inline pictures as `(mime_type, base64)` pairs in display order.
    pub images: Vec<(String, String)>,
}

impl WebMcpOutcome {
    /// Text-only outcome used by existing read-only research tools.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
        }
    }

    /// Serialize into an MCP `CallToolResult` object.
    pub fn to_result_json(&self) -> Value {
        let mut content = vec![json!({ "type": "text", "text": self.text })];
        for (mime_type, data) in &self.images {
            content.push(json!({
                "type": "image",
                "data": data,
                "mimeType": mime_type,
            }));
        }
        json!({ "content": content, "isError": false })
    }
}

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
            match call_tool(site, name, args, service).await {
                Ok(outcome) => outcome.to_result_json(),
                Err(err) => {
                    json!({ "content": [{ "type": "text", "text": err }], "isError": true })
                }
            }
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
) -> Result<WebMcpOutcome, String> {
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
        return Ok(WebMcpOutcome::text(
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()),
        ));
    }
    validate_required_arg(name, &args)?;
    if name == "youtube_watch" {
        return super::watch::watch_youtube(&args, service).await;
    }
    if name == "x_video_watch" {
        return super::watch::watch_x(&args, service).await;
    }
    if name == "reddit_video_watch" {
        return super::watch::watch_reddit(&args, service).await;
    }
    if name == "x_video_transcript" {
        return fetch_x_video_transcript(&args, service)
            .await
            .map(WebMcpOutcome::text);
    }
    if name == "reddit_video_transcript" {
        return fetch_reddit_video_transcript(&args, service)
            .await
            .map(WebMcpOutcome::text);
    }
    let include_media = args
        .get("include_media")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let raw = service.call_rpc(site, name, args).await?;
    let text = match site {
        WebMcpSite::X => enrich_x_output(&raw, name == "x_thread", include_media, service).await,
        WebMcpSite::Reddit => {
            enrich_reddit_output(&raw, name == "reddit_post", include_media, service).await
        }
        WebMcpSite::Youtube => raw,
    };
    Ok(WebMcpOutcome::text(text))
}

async fn fetch_x_video_transcript(args: &Value, service: &WebMcpService) -> Result<String, String> {
    let url_or_id = args
        .get("url_or_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let offset = args
        .get("offset_chars")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let max_chars = args
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(24_000) as usize;
    let raw = service
        .call_rpc(
            WebMcpSite::X,
            "x_thread",
            json!({ "url_or_id": url_or_id, "limit": 1 }),
        )
        .await?;
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|_| "Could not parse X thread payload for video transcript".to_owned())?;
    let focal = parsed
        .get("posts")
        .and_then(|p| p.get(0))
        .ok_or_else(|| "Could not find X post for transcript".to_owned())?;
    let (mp4, hls, duration) = extract_x_video_fields(focal)
        .ok_or_else(|| "This X post does not contain a video.".to_owned())?;
    let outcome = service.transcribe_video(&mp4, &hls).await?;
    let page = super::transcript::paginate_transcript(&outcome.text, offset, max_chars);
    let payload = json!({
        "url": focal.get("url").and_then(Value::as_str).unwrap_or(url_or_id),
        "author_name": focal.get("author_name").and_then(Value::as_str).unwrap_or(""),
        "handle": focal.get("handle").and_then(Value::as_str).unwrap_or(""),
        "text": focal.get("text").and_then(Value::as_str).unwrap_or(""),
        "video_duration_sec": duration,
        "source": outcome.source,
        "total_chars": page.total_chars,
        "offset_chars": page.offset_chars,
        "returned_chars": page.returned_chars,
        "next_offset_chars": page.next_offset_chars,
        "has_more": page.has_more,
        "transcript": page.transcript,
    });
    Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
}

async fn fetch_reddit_video_transcript(
    args: &Value,
    service: &WebMcpService,
) -> Result<String, String> {
    let url_or_id = args
        .get("url_or_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let offset = args
        .get("offset_chars")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let max_chars = args
        .get("max_chars")
        .and_then(Value::as_u64)
        .unwrap_or(24_000) as usize;
    let raw = service
        .call_rpc(
            WebMcpSite::Reddit,
            "reddit_post",
            json!({ "url_or_id": url_or_id, "comment_limit": 1 }),
        )
        .await?;
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|_| "Could not parse Reddit post payload for video transcript".to_owned())?;
    let post = parsed
        .get("post")
        .ok_or_else(|| "Could not find Reddit post for transcript".to_owned())?;
    let (mp4, hls, duration) = extract_reddit_video_fields(post)
        .ok_or_else(|| "This Reddit post does not contain a video.".to_owned())?;
    let outcome = service.transcribe_video(&mp4, &hls).await?;
    let page = super::transcript::paginate_transcript(&outcome.text, offset, max_chars);
    let payload = json!({
        "id": post.get("id").and_then(Value::as_str).unwrap_or(""),
        "subreddit": post.get("subreddit").and_then(Value::as_str).unwrap_or(""),
        "title": post.get("title").and_then(Value::as_str).unwrap_or(""),
        "author": post.get("author").and_then(Value::as_str).unwrap_or(""),
        "permalink": post.get("permalink").and_then(Value::as_str).unwrap_or(""),
        "video_duration_sec": duration,
        "source": outcome.source,
        "total_chars": page.total_chars,
        "offset_chars": page.offset_chars,
        "returned_chars": page.returned_chars,
        "next_offset_chars": page.next_offset_chars,
        "has_more": page.has_more,
        "transcript": page.transcript,
    });
    Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
}

async fn enrich_x_output(
    raw: &str,
    transcribe_focal: bool,
    include_media: bool,
    service: &WebMcpService,
) -> String {
    let Ok(mut val) = serde_json::from_str::<Value>(raw) else {
        return raw.to_owned();
    };
    let focal_video = if transcribe_focal {
        val.get("posts")
            .and_then(|p| p.get(0))
            .and_then(extract_x_video_fields)
    } else {
        None
    };
    let transcript_res = match focal_video {
        Some((mp4, hls, _)) => Some(service.transcribe_video(&mp4, &hls).await),
        None => None,
    };
    if let Some(posts) = val.get_mut("posts").and_then(Value::as_array_mut) {
        for (idx, post) in posts.iter_mut().enumerate() {
            let Some(obj) = post.as_object_mut() else {
                continue;
            };
            let video_info = extract_x_video_fields(&Value::Object(obj.clone()));
            if let Some((_, _, dur)) = video_info {
                obj.insert("has_video".to_owned(), Value::Bool(true));
                if dur > 0 {
                    obj.insert("video_duration_sec".to_owned(), json!(dur));
                }
            }
            let img_count = obj
                .get("images")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            if img_count > 0 {
                obj.insert("image_count".to_owned(), json!(img_count));
            }
            if idx == 0 {
                if let Some(res) = &transcript_res {
                    match res {
                        Ok(done) => {
                            let page =
                                super::transcript::paginate_transcript(&done.text, 0, 12_000);
                            obj.insert("video_transcript".to_owned(), json!(page.transcript));
                            obj.insert("video_transcript_source".to_owned(), json!(done.source));
                            if page.has_more {
                                obj.insert("video_transcript_has_more".to_owned(), json!(true));
                            }
                        }
                        Err(note) => {
                            obj.insert("video_transcript_note".to_owned(), json!(note));
                        }
                    }
                }
            }
            if !include_media {
                obj.remove("videos");
                obj.remove("images");
            }
        }
    }
    serde_json::to_string_pretty(&val).unwrap_or_else(|_| raw.to_owned())
}

async fn enrich_reddit_output(
    raw: &str,
    transcribe_post: bool,
    include_media: bool,
    service: &WebMcpService,
) -> String {
    let Ok(mut val) = serde_json::from_str::<Value>(raw) else {
        return raw.to_owned();
    };
    let post_video = if transcribe_post {
        val.get("post").and_then(extract_reddit_video_fields)
    } else {
        None
    };
    let transcript_res = match post_video {
        Some((mp4, hls, _)) => Some(service.transcribe_video(&mp4, &hls).await),
        None => None,
    };
    if let Some(post_obj) = val.get_mut("post").and_then(Value::as_object_mut) {
        summarize_reddit_media_obj(post_obj, include_media);
        if let Some(res) = &transcript_res {
            match res {
                Ok(done) => {
                    let page = super::transcript::paginate_transcript(&done.text, 0, 12_000);
                    post_obj.insert("video_transcript".to_owned(), json!(page.transcript));
                    post_obj.insert("video_transcript_source".to_owned(), json!(done.source));
                    if page.has_more {
                        post_obj.insert("video_transcript_has_more".to_owned(), json!(true));
                    }
                }
                Err(note) => {
                    post_obj.insert("video_transcript_note".to_owned(), json!(note));
                }
            }
        }
    }
    if let Some(items) = val.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(obj) = item.as_object_mut() {
                summarize_reddit_media_obj(obj, include_media);
            }
        }
    }
    serde_json::to_string_pretty(&val).unwrap_or_else(|_| raw.to_owned())
}

fn summarize_reddit_media_obj(obj: &mut serde_json::Map<String, Value>, include_media: bool) {
    let has_video = obj.contains_key("video");
    let video_dur = obj
        .get("video")
        .and_then(|v| v.get("duration_sec"))
        .and_then(Value::as_u64);
    if has_video {
        obj.insert("has_video".to_owned(), Value::Bool(true));
        if let Some(dur) = video_dur.filter(|&d| d > 0) {
            obj.insert("video_duration_sec".to_owned(), json!(dur));
        }
    }
    let img_count = obj
        .get("images")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if img_count > 0 {
        obj.insert("image_count".to_owned(), json!(img_count));
    }
    if !include_media {
        obj.remove("video");
        obj.remove("images");
    }
}

fn extract_x_video_fields(post: &Value) -> Option<(String, String, u64)> {
    let first = post.get("videos")?.as_array()?.first()?;
    let mp4 = first
        .get("mp4_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let hls = first
        .get("hls_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let dur = first
        .get("duration_sec")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if mp4.is_empty() && hls.is_empty() {
        None
    } else {
        Some((mp4, hls, dur))
    }
}

fn extract_reddit_video_fields(post: &Value) -> Option<(String, String, u64)> {
    let video = post.get("video")?;
    let mp4 = video
        .get("mp4_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let hls = video
        .get("hls_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let dur = video
        .get("duration_sec")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if mp4.is_empty() && hls.is_empty() {
        None
    } else {
        Some((mp4, hls, dur))
    }
}

fn validate_required_arg(name: &str, args: &Value) -> Result<(), String> {
    let required = match name {
        "reddit_search" | "x_search" | "youtube_search" => Some("query"),
        "reddit_subreddit" => Some("subreddit"),
        "reddit_post"
        | "reddit_video_transcript"
        | "reddit_video_watch"
        | "x_thread"
        | "x_video_transcript"
        | "x_video_watch" => Some("url_or_id"),
        "youtube_video" | "youtube_transcript" | "youtube_watch" | "youtube_comments" => {
            Some("url_or_id")
        }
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

fn watch_input_schema(url_desc: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "url_or_id": { "type": "string", "description": url_desc },
            "start_sec": {
                "type": "number",
                "minimum": 0,
                "description": "Optional start time in seconds (default: start of video)."
            },
            "end_sec": {
                "type": "number",
                "minimum": 0,
                "description": "Optional end time in seconds (default: end of video)."
            },
            "frames": {
                "type": "integer",
                "minimum": 1,
                "maximum": 48,
                "description": "Number of evenly spread frames to return (default 12, max 48)."
            },
            "layout": {
                "type": "string",
                "enum": ["grid", "individual"],
                "description": "Picture layout: 'grid' (default, timestamped contact sheets) or 'individual' (one timestamped picture per frame)."
            }
        },
        "required": ["url_or_id"],
        "additionalProperties": false
    })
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
            "description": "Read a Reddit post body, comment tree, and automatic video transcript (when the post has a video) from a URL, permalink or id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "Reddit post URL, permalink or base36 post id." },
                    "sort": { "type": "string", "enum": ["best", "top", "new", "controversial", "qa"] },
                    "comment_limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "include_media": { "type": "boolean", "description": "Include raw image/video stream URLs (default false; video transcript is returned by default)." }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "reddit_video_transcript",
            "description": "Transcribe a Reddit video post into text (captions first, then local Whisper or audio STT) with pagination and no saved media files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "Reddit post URL, permalink or base36 post id." },
                    "offset_chars": { "type": "integer", "minimum": 0 },
                    "max_chars": { "type": "integer", "minimum": 1000, "maximum": 60000 }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "reddit_video_watch",
            "description": "Watch a Reddit video post as evenly spread, timestamped pictures (contact sheets by default or individual frames) so you can see what happens visually.",
            "inputSchema": watch_input_schema("Reddit post URL, permalink or base36 post id.")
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
            "description": "Read an X post, thread, replies, and automatic video transcript (when the focal post has a video) from a status URL or numeric status id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "Full x.com/twitter.com status URL or numeric status id." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 40 },
                    "include_media": { "type": "boolean", "description": "Include raw image/video stream URLs (default false; video transcript is returned by default)." }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "x_video_transcript",
            "description": "Transcribe an X (Twitter) video post into text (captions first, then local Whisper or audio STT) with pagination and no saved media files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url_or_id": { "type": "string", "description": "Full x.com/twitter.com status URL or numeric status id." },
                    "offset_chars": { "type": "integer", "minimum": 0 },
                    "max_chars": { "type": "integer", "minimum": 1000, "maximum": 60000 }
                },
                "required": ["url_or_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "x_video_watch",
            "description": "Watch an X (Twitter) video post as evenly spread, timestamped pictures (contact sheets by default or individual frames) so you can see what happens visually.",
            "inputSchema": watch_input_schema("Full x.com/twitter.com status URL or numeric status id.")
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
            "name": "youtube_watch",
            "description": "Watch a YouTube video or Short as evenly spread, timestamped pictures (contact sheets by default or individual frames) so you can see what happens visually.",
            "inputSchema": watch_input_schema("YouTube URL, Shorts URL, or 11-char video id.")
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
        let reddit_tools = ask(list, WebMcpSite::Reddit, &svc).await["result"]["tools"]
            .as_array()
            .cloned()
            .expect("reddit tools");
        let x_tools = ask(list, WebMcpSite::X, &svc).await["result"]["tools"]
            .as_array()
            .cloned()
            .expect("x tools");
        let yt_tools = ask(list, WebMcpSite::Youtube, &svc).await["result"]["tools"]
            .as_array()
            .cloned()
            .expect("youtube tools");
        assert_eq!(reddit_tools.len(), 7);
        assert_eq!(x_tools.len(), 6);
        assert_eq!(yt_tools.len(), 6);

        // Verify all three watch tools share identical argument keys.
        let find_props = |tools: &[Value], name: &str| -> Vec<String> {
            let tool = tools
                .iter()
                .find(|t| t["name"] == name)
                .expect("watch tool present");
            let mut keys: Vec<String> = tool["inputSchema"]["properties"]
                .as_object()
                .expect("props")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        let expected_keys = vec![
            "end_sec".to_owned(),
            "frames".to_owned(),
            "layout".to_owned(),
            "start_sec".to_owned(),
            "url_or_id".to_owned(),
        ];
        assert_eq!(find_props(&yt_tools, "youtube_watch"), expected_keys);
        assert_eq!(find_props(&x_tools, "x_video_watch"), expected_keys);
        assert_eq!(
            find_props(&reddit_tools, "reddit_video_watch"),
            expected_keys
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

        // Watch tool argument validation returns clear MCP errors before network calls.
        let bad_frames = ask(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"youtube_watch","arguments":{"url_or_id":"oj-IjZr5Uyo","frames":99}}}"#,
            WebMcpSite::Youtube,
            &svc,
        )
        .await;
        assert_eq!(bad_frames["result"]["isError"], true);
        assert!(bad_frames["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("1 and 48"));

        let bad_layout = ask(
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"x_video_watch","arguments":{"url_or_id":"123456","layout":"strip"}}}"#,
            WebMcpSite::X,
            &svc,
        )
        .await;
        assert_eq!(bad_layout["result"]["isError"], true);

        let bad_window = ask(
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"reddit_video_watch","arguments":{"url_or_id":"1ykx7wp","start_sec":10,"end_sec":5}}}"#,
            WebMcpSite::Reddit,
            &svc,
        )
        .await;
        assert_eq!(bad_window["result"]["isError"], true);

        // Picture outcome serializes text plus MCP image content blocks.
        let outcome = WebMcpOutcome {
            text: r#"{"returned_frames":1}"#.to_owned(),
            images: vec![("image/jpeg".to_owned(), "AAAA".to_owned())],
        };
        let wire = outcome.to_result_json();
        assert_eq!(wire["isError"], false);
        assert_eq!(wire["content"][0]["type"], "text");
        assert_eq!(wire["content"][1]["type"], "image");
        assert_eq!(wire["content"][1]["mimeType"], "image/jpeg");
        assert_eq!(wire["content"][1]["data"], "AAAA");
    }
}
