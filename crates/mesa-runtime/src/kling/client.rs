//! Official Kling AI Streamable HTTP MCP client, file uploader and asset downloader.

use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::Client;
use serde_json::{json, Value};

use super::oauth::MCP_URL;

const PROTOCOL_VERSION: &str = "2025-06-18";
const RPC_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_MAX_BYTES: u64 = 150 * 1024 * 1024;
const DOWNLOAD_MAX_BYTES: usize = 250 * 1024 * 1024;
const MAX_RPC_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Result of one upstream `tools/call` against `https://kling.ai/mcp`.
#[derive(Debug, Clone)]
pub struct UpstreamCallResult {
    pub text: String,
    pub is_error: bool,
    pub unauthorized: bool,
}

/// Consumer account & quota fields extracted from Kling's official MCP tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedAccountInfo {
    pub plan: String,
    pub credits_remaining: Option<i64>,
    pub quota_summary: String,
    pub account_label: String,
}

/// Status of a background Kling generation task polled via `query_tasks`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    Pending(String),
    Completed(Vec<String>),
    Failed(String),
}

/// Build a shared HTTP client suitable for Kling OAuth, MCP RPC, upload and download.
pub fn http_client() -> Result<Client, String> {
    Client::builder()
        .timeout(RPC_TIMEOUT)
        .no_proxy()
        .build()
        .map_err(|err| format!("Kling HTTP client failed: {err}"))
}

/// Fetch the live tool catalog from Kling's official MCP endpoint.
pub async fn list_tools(client: &Client, access_token: &str) -> Result<Vec<Value>, String> {
    let session = initialize_session(client, access_token).await?;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {},
    })
    .to_string();
    let (_, raw) = post_mcp(client, access_token, &body, session.as_deref()).await?;
    let value = parse_rpc_body(&raw)
        .ok_or_else(|| "Kling MCP returned an unreadable tools/list response".to_owned())?;
    if let Some(err) = value.get("error") {
        return Err(format!("Kling tools/list failed: {err}"));
    }
    let tools = value
        .get("result")
        .and_then(|res| res.get("tools"))
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| "Kling tools/list response missing tools array".to_owned())?;
    Ok(tools)
}

/// Invoke one tool on Kling's official MCP endpoint.
pub async fn call_tool(
    client: &Client,
    access_token: &str,
    name: &str,
    arguments: Value,
) -> Result<UpstreamCallResult, String> {
    let session = match initialize_session(client, access_token).await {
        Ok(session) => session,
        Err(err) if is_unauthorized_text(&err) => {
            return Ok(UpstreamCallResult {
                text: err,
                is_error: true,
                unauthorized: true,
            });
        }
        Err(err) => return Err(err),
    };
    let body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
        },
    })
    .to_string();
    let raw = match post_mcp(client, access_token, &body, session.as_deref()).await {
        Ok((_, raw)) => raw,
        Err(err) if is_unauthorized_text(&err) => {
            return Ok(UpstreamCallResult {
                text: err,
                is_error: true,
                unauthorized: true,
            });
        }
        Err(err) => return Err(err),
    };
    let value = parse_rpc_body(&raw)
        .ok_or_else(|| "Kling MCP returned an unreadable tools/call response".to_owned())?;
    if let Some(err) = value.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| err.to_string());
        let unauthorized = is_unauthorized_text(&msg);
        return Ok(UpstreamCallResult {
            text: msg,
            is_error: true,
            unauthorized,
        });
    }
    let result = value.get("result").cloned().unwrap_or(Value::Null);
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = extract_mcp_text(&result);
    let unauthorized = is_error && is_unauthorized_text(&text);
    Ok(UpstreamCallResult {
        text,
        is_error,
        unauthorized,
    })
}

/// Upload one local file through Kling's official `file_upload` ticket flow.
pub async fn upload_local_file(
    client: &Client,
    access_token: &str,
    path: &Path,
) -> Result<String, String> {
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|err| format!("cannot stat {}: {err}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > UPLOAD_MAX_BYTES {
        return Err("file exceeds Kling 150 MB upload limit".to_owned());
    }
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("upload.bin")
        .to_owned();
    let mime = mime_for_path(path);
    let ticket_res = call_tool(
        client,
        access_token,
        "file_upload",
        json!({
            "filename": filename,
            "contentType": mime,
            "size": meta.len(),
        }),
    )
    .await?;
    if ticket_res.is_error {
        let detail = ticket_res.text;
        return Err(format!("Kling file_upload ticket failed: {detail}"));
    }
    let ticket_json: Value = serde_json::from_str(&ticket_res.text)
        .map_err(|_| "Kling file_upload ticket returned non-JSON".to_owned())?;
    let (ticket, upload_url) = extract_upload_ticket(&ticket_json)
        .ok_or_else(|| "Kling file_upload response missing ticket or uploadUrl".to_owned())?;
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    let boundary = format!("----MesaKlingUpload{}", mesa_core::now_ms());
    let multipart = build_multipart(&boundary, &ticket, &filename, mime, &bytes);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let response = client
        .post(&upload_url)
        .header("content-type", content_type)
        .timeout(Duration::from_secs(180))
        .body(multipart)
        .send()
        .await
        .map_err(|err| format!("Kling file upload transfer failed: {err}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|err| format!("Kling file upload reply failed: {err}"))?;
    if !status.is_success() {
        return Err(format!("Kling upload HTTP {}", status.as_u16()));
    }
    let uploaded: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    find_https_url(&uploaded)
        .ok_or_else(|| "Kling upload succeeded but returned no file URL".to_owned())
}

/// Download a generated Kling asset (`https://...`) atomically into `dest_dir`.
pub async fn download_asset(
    client: &Client,
    url: &str,
    dest_dir: &Path,
    stem: &str,
) -> Result<PathBuf, String> {
    if !url.starts_with("https://") {
        return Err("refusing non-HTTPS Kling asset URL".to_owned());
    }
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(180))
        .send()
        .await
        .map_err(|err| format!("Kling download failed: {err}"))?;
    if !response.status().is_success() {
        let code = response.status().as_u16();
        return Err(format!("Kling download HTTP {code}"));
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let ext = extension_for(url, &content_type);
    let safe_stem: String = stem
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let safe_stem = if safe_stem.is_empty() {
        "kling_asset".to_owned()
    } else {
        safe_stem
    };
    tokio::fs::create_dir_all(dest_dir)
        .await
        .map_err(|err| format!("mkdir {}: {err}", dest_dir.display()))?;
    let final_path = dest_dir.join(format!("{safe_stem}.{ext}"));
    let tmp_path = dest_dir.join(format!(".{safe_stem}.{ext}.tmp"));
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("Kling download stream error: {err}"))?
    {
        if out.len() + chunk.len() > DOWNLOAD_MAX_BYTES {
            return Err("Kling asset exceeds 250 MB download limit".to_owned());
        }
        out.extend_from_slice(&chunk);
    }
    tokio::fs::write(&tmp_path, &out)
        .await
        .map_err(|err| format!("write {}: {err}", tmp_path.display()))?;
    tokio::fs::rename(&tmp_path, &final_path)
        .await
        .map_err(|err| format!("publish {}: {err}", final_path.display()))?;
    Ok(final_path)
}

/// Extract remaining credits, membership plan and user handle from official Kling JSON.
pub fn parse_account_info(credits_text: &str, who_am_i_text: Option<&str>) -> ParsedAccountInfo {
    let mut info = ParsedAccountInfo::default();
    if let Ok(val) = serde_json::from_str::<Value>(credits_text) {
        walk_account_json(&val, 0, &mut info);
    }
    if let Some(who) = who_am_i_text {
        if let Ok(val) = serde_json::from_str::<Value>(who) {
            walk_account_json(&val, 0, &mut info);
        }
    }
    if info.quota_summary.is_empty() {
        if let Some(credits) = info.credits_remaining {
            info.quota_summary = if info.plan.is_empty() {
                format!("{credits} credits available")
            } else {
                format!("{} · {credits} credits available", info.plan)
            };
        }
    }
    info
}

/// Extract `generationId` / `generation_id` from a Kling generation tool response.
pub fn extract_generation_id(text: &str) -> Option<String> {
    const KEYS: &[&str] = &["generationId", "generation_id", "taskId", "task_id"];
    let val: Value = serde_json::from_str(text).ok()?;
    find_string_key(&val, KEYS, 0)
}

/// Inspect a `query_tasks` response for completion, downloadable URLs or failure.
pub fn parse_poll_outcome(text: &str) -> PollOutcome {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return PollOutcome::Pending("waiting".to_owned());
    };
    let status = find_string_key(&val, &["status", "taskStatus", "state"], 0)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut urls = Vec::new();
    collect_work_urls(&val, 0, &mut urls);
    if matches!(
        status.as_str(),
        "failed" | "error" | "cancelled" | "canceled" | "expired"
    ) {
        let reason = find_string_key(&val, &["errorMessage", "message", "failReason"], 0)
            .unwrap_or_else(|| format!("Kling task {status}"));
        return PollOutcome::Failed(reason);
    }
    if !urls.is_empty()
        && matches!(
            status.as_str(),
            "succeed" | "succeeded" | "completed" | "success" | "done" | ""
        )
    {
        return PollOutcome::Completed(urls);
    }
    if matches!(
        status.as_str(),
        "succeed" | "succeeded" | "completed" | "success" | "done"
    ) {
        return PollOutcome::Completed(urls);
    }
    let label = if status.is_empty() {
        "processing".to_owned()
    } else {
        status
    };
    PollOutcome::Pending(label)
}

async fn initialize_session(client: &Client, access_token: &str) -> Result<Option<String>, String> {
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "mesa-kling",
                "version": env!("CARGO_PKG_VERSION"),
            },
        },
    })
    .to_string();
    let (session, raw) = post_mcp(client, access_token, &init_body, None).await?;
    let value = parse_rpc_body(&raw)
        .ok_or_else(|| "Kling MCP returned an unreadable initialize response".to_owned())?;
    if let Some(err) = value.get("error") {
        return Err(format!("Kling initialize failed: {err}"));
    }
    let notify = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {},
    })
    .to_string();
    let _ = post_mcp(client, access_token, &notify, session.as_deref()).await;
    Ok(session)
}

async fn post_mcp(
    client: &Client,
    access_token: &str,
    body: &str,
    session: Option<&str>,
) -> Result<(Option<String>, String), String> {
    let mut req = client
        .post(MCP_URL)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {access_token}"))
        .body(body.to_owned());
    if let Some(sid) = session {
        req = req.header("mcp-session-id", sid);
    }
    let mut res = req
        .send()
        .await
        .map_err(|err| format!("Kling MCP HTTP error: {err}"))?;
    let status = res.status();
    let next_session = res
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .filter(|v| !v.is_empty())
        .or_else(|| session.map(str::to_owned));
    let mut bytes = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|err| format!("Kling MCP read error: {err}"))?
    {
        if bytes.len() + chunk.len() > MAX_RPC_BODY_BYTES {
            return Err("Kling MCP response exceeded 4 MB".to_owned());
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if status.as_u16() == 401 {
        return Err("HTTP 401 unauthorized".to_owned());
    }
    if !status.is_success() {
        let code = status.as_u16();
        let msg = text.trim();
        return Err(format!("Kling MCP HTTP {code}: {msg}"));
    }
    Ok((next_session, text))
}

/// Decode either plain JSON-RPC or Streamable HTTP `text/event-stream` SSE lines.
fn parse_rpc_body(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Some(val);
    }
    let mut last_json = None;
    for line in trimmed.lines() {
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        let candidate = rest.trim();
        if candidate.is_empty() || candidate == "[DONE]" {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<Value>(candidate) {
            if val.get("result").is_some() || val.get("error").is_some() {
                last_json = Some(val);
            }
        }
    }
    last_json
}

fn extract_mcp_text(result: &Value) -> String {
    if let Some(structured) = result.get("structuredContent").filter(|v| !v.is_null()) {
        return serde_json::to_string_pretty(structured).unwrap_or_else(|_| structured.to_string());
    }
    if let Some(items) = result.get("content").and_then(Value::as_array) {
        let texts: Vec<&str> = items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect();
        if !texts.is_empty() {
            return texts.join("\n");
        }
    }
    serde_json::to_string_pretty(result).unwrap_or_else(|_| result.to_string())
}

fn is_unauthorized_text(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("401")
        || low.contains("unauthorized")
        || low.contains("invalid_token")
        || low.contains("token_expired")
        || low.contains("token expired")
}

fn build_multipart(
    boundary: &str,
    ticket: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> Vec<u8> {
    let safe_name = filename.replace(['"', '\r', '\n'], "_");
    let mut out = Vec::with_capacity(bytes.len() + 512);
    out.extend_from_slice(
        format!(
            "--{boundary}\r\n\
             Content-Disposition: form-data; name=\"ticket\"\r\n\r\n\
             {ticket}\r\n\
             --{boundary}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"{safe_name}\"\r\n\
             Content-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(bytes);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

fn extract_upload_ticket(val: &Value) -> Option<(String, String)> {
    let ticket = find_string_key(val, &["ticket", "uploadTicket"], 0)?;
    let url = find_string_key(val, &["uploadUrl", "upload_url"], 0)?;
    if url.starts_with("https://") {
        Some((ticket, url))
    } else {
        None
    }
}

fn find_https_url(val: &Value) -> Option<String> {
    find_string_key(
        val,
        &["url", "file_url", "fileUrl", "resource_url", "resourceUrl"],
        0,
    )
    .filter(|u| u.starts_with("https://"))
}

fn find_string_key(val: &Value, keys: &[&str], depth: usize) -> Option<String> {
    if depth > 6 {
        return None;
    }
    match val {
        Value::Object(map) => {
            for key in keys {
                if let Some(s) = map.get(*key).and_then(Value::as_str) {
                    if !s.trim().is_empty() {
                        return Some(s.trim().to_owned());
                    }
                }
            }
            for child in map.values() {
                if let Some(found) = find_string_key(child, keys, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => {
            for item in items.iter().take(12) {
                if let Some(found) = find_string_key(item, keys, depth + 1) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn collect_work_urls(val: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 6 || out.len() >= 12 {
        return;
    }
    match val {
        Value::Object(map) => {
            if let Some(works) = map.get("works").and_then(Value::as_array) {
                for work in works {
                    let chosen = work
                        .get("urlWithoutWatermark")
                        .and_then(Value::as_str)
                        .filter(|s| s.starts_with("https://"))
                        .or_else(|| {
                            work.get("url")
                                .and_then(Value::as_str)
                                .filter(|s| s.starts_with("https://"))
                        });
                    if let Some(url) = chosen {
                        if !out.contains(&url.to_owned()) {
                            out.push(url.to_owned());
                        }
                    }
                }
                return;
            }
            for child in map.values() {
                collect_work_urls(child, depth + 1, out);
            }
        }
        Value::Array(items) => {
            for item in items.iter().take(12) {
                collect_work_urls(item, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn walk_account_json(val: &Value, depth: usize, info: &mut ParsedAccountInfo) {
    if depth > 6 {
        return;
    }
    match val {
        Value::Object(map) => {
            for (key, value) in map {
                let low = key.to_ascii_lowercase();
                if value.is_object() || value.is_array() {
                    walk_account_json(value, depth + 1, info);
                    continue;
                }
                if info.credits_remaining.is_none()
                    && matches!(
                        low.as_str(),
                        "availableremaincredits"
                            | "available_remain_credits"
                            | "remaincredits"
                            | "remain_credits"
                            | "total"
                            | "totalcredits"
                            | "total_credits"
                            | "availablecredits"
                            | "available_credits"
                            | "remainingcredits"
                            | "remaining_credits"
                            | "credits"
                            | "points"
                            | "balance"
                            | "remaining"
                            | "remain"
                    )
                {
                    if let Some(n) = value_as_i64(value) {
                        if n >= 0 {
                            info.credits_remaining = Some(n);
                        }
                    }
                }
                if matches!(
                    low.as_str(),
                    "membershiptypedescription" | "membership_type_description"
                ) {
                    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        info.plan = s.chars().take(48).collect();
                    }
                } else if info.plan.is_empty()
                    && matches!(
                        low.as_str(),
                        "plan"
                            | "planname"
                            | "plan_name"
                            | "tier"
                            | "membership"
                            | "membershiptype"
                            | "membership_type"
                            | "membershiplevel"
                            | "membership_level"
                            | "memberlevel"
                    )
                {
                    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        info.plan = s.chars().take(48).collect();
                    }
                }
                if info.account_label.is_empty()
                    && matches!(
                        low.as_str(),
                        "username" | "user_name" | "nickname" | "nick_name" | "displayname"
                    )
                {
                    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        info.account_label = s.chars().take(48).collect();
                    }
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter().take(12) {
                walk_account_json(item, depth + 1, info);
            }
        }
        _ => {}
    }
}

fn value_as_i64(val: &Value) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        return Some(n);
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() {
            return Some(f.round() as i64);
        }
    }
    val.as_str()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|f| f.is_finite())
        .map(|f| f.round() as i64)
}

fn mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "ogg" => "audio/ogg",
        _ => "application/octet-stream",
    }
}

fn extension_for(url: &str, content_type: &str) -> &'static str {
    let clean = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    for (suffix, ext) in [
        (".mp4", "mp4"),
        (".webm", "webm"),
        (".mov", "mov"),
        (".png", "png"),
        (".jpg", "jpg"),
        (".jpeg", "jpg"),
        (".webp", "webp"),
        (".mp3", "mp3"),
        (".wav", "wav"),
        (".zip", "zip"),
    ] {
        if clean.ends_with(suffix) {
            return ext;
        }
    }
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("video/mp4") {
        "mp4"
    } else if ct.contains("video/webm") {
        "webm"
    } else if ct.contains("image/png") {
        "png"
    } else if ct.contains("image/jpeg") {
        "jpg"
    } else if ct.contains("image/webp") {
        "webp"
    } else if ct.contains("audio/mpeg") {
        "mp3"
    } else if ct.contains("audio/wav") {
        "wav"
    } else if ct.contains("application/zip") {
        "zip"
    } else {
        "bin"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_rpc_body_and_poll_outcomes_parse_cleanly() {
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}}\n\n";
        let parsed = parse_rpc_body(sse).expect("sse json");
        assert_eq!(extract_mcp_text(&parsed["result"]), "ok");

        let done = r#"{"status":"succeeded","works":[{"url":"https://kling.ai/a.mp4","urlWithoutWatermark":"https://kling.ai/a-clean.mp4"}]}"#;
        assert_eq!(
            parse_poll_outcome(done),
            PollOutcome::Completed(vec!["https://kling.ai/a-clean.mp4".to_owned()])
        );

        let acc = parse_account_info(
            r#"{"userId":506646260,"membershipType":"VIP","membershipTypeDescription":"Standard","availableRemainCredits":391.0}"#,
            Some(r#"{"userName":"thamir"}"#),
        );
        assert_eq!(acc.plan, "Standard");
        assert_eq!(acc.credits_remaining, Some(391));
        assert_eq!(acc.quota_summary, "Standard · 391 credits available");
        assert_eq!(acc.account_label, "thamir");

        let body = build_multipart("B1", "tkt", "a.png", "image/png", b"PNG");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"ticket\""));
        assert!(text.contains("filename=\"a.png\""));
    }
}
