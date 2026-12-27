//! Live MCP connection and tool-count probes.
//!
//! The built-in `mesa-pilot` server is queried in-process through the same
//! JSON-RPC handler the guest bridge uses. External stdio servers are spawned
//! inside vroot with resolved env; HTTP servers are called through `reqwest`
//! (rustls). Every probe is bounded by [`PROBE_TIMEOUT`] and a spawned stdio
//! child's process group is always killed before returning.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mesa_proto::{McpServerConfig, McpTestResult, McpTransport};
use reqwest::redirect::Policy;
use reqwest::{Client, Url};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt as _, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};
use tokio::time::timeout;

use crate::pilot::mcp::PilotServer;
use crate::pilot::PilotService;
use crate::shell::launch::is_reserved_env_key;
use crate::shell::{build_exec_plan, GuestExec, LaunchOptions, ShellLauncher};

/// Total handshake budget shared by every transport.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Hard cap on one probe response body or stdio line, in bytes.
const MAX_PROBE_BODY_BYTES: usize = 1024 * 1024;

/// Script used for a stdio server: argv reaches the program without parsing.
const EXEC_SCRIPT: &str = "exec \"$@\"";

/// Newline-delimited MCP handshake sent to a stdio child.
const STDIO_REQUESTS: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","#,
    r#""capabilities":{},"clientInfo":{"name":"mesa","version":"1"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
    "\n",
);

const INITIALIZE_BODY: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","#,
    r#""capabilities":{},"clientInfo":{"name":"mesa","version":"1"}}}"#,
);

const TOOLS_BODY: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;

/// Everything one probe needs, already stripped of unresolved secrets.
pub struct ProbeRequest {
    pub server: McpServerConfig,
    pub env: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub launcher: Option<ShellLauncher>,
    pub pilot: Arc<PilotService>,
    pub workspace: Option<PathBuf>,
    pub guest_cwd: Option<String>,
    /// Extra guest environment (GitHub credentials) for stdio servers.
    pub extra_env: Vec<(String, String)>,
}

/// Probe one server and report only a concise, non-secret result.
pub async fn probe(request: ProbeRequest) -> McpTestResult {
    if request.server.is_pilot() {
        return probe_builtin(&request.server, &request.pilot).await;
    }
    if request.server.is_kling() {
        return crate::kling::mcp::probe_offline(&request.server);
    }
    if request.server.is_web_research() {
        return crate::web_mcp::mcp::probe_offline(&request.server);
    }
    if request.server.is_agents() {
        return crate::agents::mcp::probe_offline(&request.server);
    }
    match request.server.transport {
        McpTransport::Stdio => probe_stdio(&request).await,
        McpTransport::Http => probe_http(&request).await,
    }
}

/// The first-party server is probed in-process through the pilot handler.
async fn probe_builtin(server: &McpServerConfig, pilot: &Arc<PilotService>) -> McpTestResult {
    let handler = PilotServer::new(Arc::clone(pilot));
    let line = handler.handle_line(TOOLS_BODY).await;
    let count = line.as_deref().and_then(parse_tool_count).unwrap_or(0);
    let status = pilot.status();
    let connected = status.state.connected();
    McpTestResult {
        server_id: server.id.clone(),
        ok: count > 0 && connected,
        tool_count: count,
        detail: format!("{count} tools · Shizuku {}", status.badge()),
    }
}

/// Spawn the external server inside vroot and complete the MCP handshake.
async fn probe_stdio(request: &ProbeRequest) -> McpTestResult {
    let server = &request.server;
    let Some(launcher) = request.launcher.clone() else {
        return failure(server, "shell launcher unavailable");
    };
    let command = server.command.trim();
    if command.is_empty() {
        return failure(server, "missing stdio command");
    }
    let args = guest_argv(command, &server.args, &request.env);
    let plan = match build_exec_plan(
        &launcher,
        &LaunchOptions {
            cols: 80,
            rows: 24,
            workspace: request.workspace.clone(),
            guest_cwd: request.guest_cwd.clone(),
            exec: Some(GuestExec {
                script: EXEC_SCRIPT.to_owned(),
                args,
            }),
            // Only trusted launcher env (GitHub credentials) reaches the host
            // vroot command. MCP `env` is untrusted and travels as `env K=V`
            // arguments of the guest command instead.
            extra_env: request.extra_env.clone(),
        },
    ) {
        Ok(plan) => plan,
        Err(err) => return failure(server, format!("launch plan failed: {err}")),
    };
    let mut cmd = plan.into_tokio_command(&[]);
    cmd.process_group(0);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return failure(server, format!("spawn failed: {err}")),
    };
    let pid = child.id().unwrap_or(0);
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        kill_group(pid);
        let _ = child.start_kill();
        let _ = child.wait().await;
        return failure(server, "stdio pipes unavailable");
    };
    let exchange = stdio_handshake(&mut stdin, stdout);
    let handshake = timeout(PROBE_TIMEOUT, exchange).await;
    kill_group(pid);
    let _ = child.start_kill();
    let _ = child.wait().await;
    match handshake {
        Ok(outcome) => handshake_result(server, outcome),
        Err(_) => failure(server, "handshake timed out after 10s"),
    }
}

/// Guest argv for a stdio server. Untrusted MCP `env` entries are validated
/// (`[A-Z0-9_]+`, no NUL, no loader control keys) and prefixed as `env -- K=V`, so
/// they only ever affect the guest process, never the host loader or vroot.
fn guest_argv(command: &str, args: &[String], env: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + env.len() + 3);
    let safe: Vec<&(String, String)> = env
        .iter()
        .filter(|(key, value)| {
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                && !is_reserved_env_key(key)
                && !value.contains('\0')
        })
        .collect();
    if !safe.is_empty() {
        out.push("env".to_owned());
        out.push("--".to_owned());
        for (key, value) in safe {
            out.push(format!("{key}={value}"));
        }
    }
    out.push(command.to_owned());
    out.extend(args.iter().cloned());
    out
}

/// Written requests then read responses until `tools/list` arrives or EOF.
async fn stdio_handshake(stdin: &mut ChildStdin, stdout: ChildStdout) -> Handshake {
    let mut outcome = Handshake::default();
    let written = stdin.write_all(STDIO_REQUESTS.as_bytes()).await;
    if written.is_err() {
        outcome.error = Some("cannot write to MCP server".to_owned());
        return outcome;
    }
    if stdin.flush().await.is_err() {
        outcome.error = Some("cannot flush MCP server input".to_owned());
        return outcome;
    }
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        // Bound the read itself: a flood without a newline would otherwise
        // grow `line` until the process OOMs, before any length check runs.
        let mut bounded = (&mut reader).take(MAX_PROBE_BODY_BYTES as u64 + 1);
        match AsyncBufReadExt::read_line(&mut bounded, &mut line).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => {
                outcome.error = Some("cannot read MCP server output".to_owned());
                break;
            }
        }
        if line.len() > MAX_PROBE_BODY_BYTES {
            outcome.error = Some("MCP server output too large".to_owned());
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match value.get("id").and_then(Value::as_i64) {
            Some(1) => {
                if value.get("error").is_some() {
                    outcome.error = Some(rpc_error_detail(&value));
                    return outcome;
                }
                outcome.initialized = true;
            }
            Some(2) => {
                if value.get("error").is_some() {
                    outcome.error = Some(rpc_error_detail(&value));
                    return outcome;
                }
                outcome.tool_count = rpc_tool_count(&value);
                return outcome;
            }
            _ => {}
        }
    }
    outcome
}

/// Map a finished stdio handshake onto a wire result.
fn handshake_result(server: &McpServerConfig, outcome: Handshake) -> McpTestResult {
    if let Some(error) = outcome.error {
        return failure(server, error);
    }
    match outcome.tool_count {
        Some(count) => McpTestResult {
            server_id: server.id.clone(),
            ok: count > 0,
            tool_count: count,
            detail: format!("{count} tools · stdio"),
        },
        None => failure(
            server,
            if outcome.initialized {
                "no tools/list response"
            } else {
                "no initialize response"
            },
        ),
    }
}

/// POST initialize then tools/list to a Streamable HTTP MCP endpoint.
async fn probe_http(request: &ProbeRequest) -> McpTestResult {
    let server = &request.server;
    let url = server.url.trim();
    if url.is_empty() {
        return failure(server, "missing HTTP URL");
    }
    if let Err(detail) = check_http_target(url) {
        return failure(server, detail);
    }
    let client = Client::builder()
        .timeout(PROBE_TIMEOUT)
        .no_proxy()
        .redirect(strip_secrets_on_cross_origin_redirect())
        .build();
    let client = match client {
        Ok(client) => client,
        Err(err) => return failure(server, format!("HTTP client failed: {err}")),
    };
    let handshake = http_handshake(&client, url, &request.headers);
    let result = timeout(PROBE_TIMEOUT, handshake).await;
    match result {
        Ok(Ok(count)) => McpTestResult {
            server_id: server.id.clone(),
            ok: count > 0,
            tool_count: count,
            detail: format!("{count} tools · http"),
        },
        Ok(Err(detail)) => failure(server, detail),
        Err(_) => failure(server, "handshake timed out after 10s"),
    }
}

/// Loopback ports owned by Mesa itself: the pilot bridge, the draft host and
/// the managed `llama-server`. A probed MCP URL must never point at these.
fn mesa_own_loopback_ports() -> Vec<u16> {
    let mut ports = vec![mesa_proto::LOCAL_LLM_PORT];
    for var in ["MESA_PILOT_PORT", "MESA_DRAFT_PORT"] {
        if let Some(port) = std::env::var(var)
            .ok()
            .and_then(|raw| raw.parse::<u16>().ok())
        {
            ports.push(port);
        }
    }
    ports
}

/// True for a loopback URL aimed at a port Mesa itself owns.
fn targets_mesa_own_service(url: &Url) -> bool {
    let Some(port) = url.port_or_known_default() else {
        return false;
    };
    matches!(
        url.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    ) && mesa_own_loopback_ports().contains(&port)
}

/// Only `https://`, or plain loopback (which never leaves the device), may be
/// probed; Mesa's own pilot/draft/llama ports are refused even on loopback.
pub(super) fn check_http_target(raw: &str) -> Result<(), String> {
    let url = Url::parse(raw).map_err(|err| format!("invalid HTTP URL: {err}"))?;
    if targets_mesa_own_service(&url) {
        return Err("refusing to probe Mesa's own loopback service".to_owned());
    }
    let loopback = matches!(
        url.host_str(),
        Some("127.0.0.1" | "localhost" | "::1" | "[::1]")
    );
    match url.scheme() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err("plain http is only allowed for loopback MCP servers".to_owned()),
        other => Err(format!("unsupported MCP URL scheme: {other}")),
    }
}

/// True when `next` leaves the origin of the URL the chain started at.
///
/// reqwest only strips its own sensitive headers (`Authorization`, cookies)
/// on a cross-*host* redirect; a hop to another port on the same host, or to
/// http from https, keeps them. This is the stricter origin check.
fn is_cross_origin_redirect(previous: &[Url], next: &Url) -> bool {
    previous
        .first()
        .is_none_or(|origin| origin.origin() != next.origin())
}

/// Redirect policy that keeps credentials on their origin.
///
/// Same-origin redirects are followed unchanged; a cross-origin hop is
/// refused outright after a short chain, so the secret headers configured for
/// an MCP server are never replayed to a different host, port or scheme.
pub(super) fn strip_secrets_on_cross_origin_redirect() -> Policy {
    Policy::custom(|attempt| {
        if attempt.previous().len() > 5 {
            return attempt.stop();
        }
        if is_cross_origin_redirect(attempt.previous(), attempt.url()) {
            return attempt.stop();
        }
        attempt.follow()
    })
}

/// Shared HTTP handshake; returns the advertised tool count.
async fn http_handshake(
    client: &Client,
    url: &str,
    headers: &[(String, String)],
) -> Result<u32, String> {
    let (session, body) = post_rpc(client, url, INITIALIZE_BODY, headers, None).await?;
    let value =
        parse_rpc_body(&body).ok_or_else(|| "server returned no JSON-RPC response".to_owned())?;
    if value.get("error").is_some() {
        return Err(rpc_error_detail(&value));
    }
    let (_, body) = post_rpc(client, url, TOOLS_BODY, headers, session.as_deref()).await?;
    let value =
        parse_rpc_body(&body).ok_or_else(|| "server returned no tools/list response".to_owned())?;
    if value.get("error").is_some() {
        return Err(rpc_error_detail(&value));
    }
    rpc_tool_count(&value).ok_or_else(|| "tools/list response has no tool array".to_owned())
}

/// One JSON-RPC POST; returns any session id plus the raw body.
async fn post_rpc(
    client: &Client,
    url: &str,
    body: &str,
    headers: &[(String, String)],
    session: Option<&str>,
) -> Result<(Option<String>, String), String> {
    let mut request = client
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(body.to_owned());
    for (key, value) in headers {
        request = request.header(key.as_str(), value.as_str());
    }
    if let Some(session) = session {
        request = request.header("mcp-session-id", session);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "HTTP request failed".to_owned())?;
    let status = response.status();
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .filter(|value| !value.is_empty());
    let mut response = response;
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "cannot read HTTP response".to_owned())?
    {
        if body.len() + chunk.len() > MAX_PROBE_BODY_BYTES {
            return Err("HTTP response too large".to_owned());
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&body).into_owned();
    if !status.is_success() {
        return Err(format!("HTTP {}", status.as_u16()));
    }
    Ok((session, text))
}

/// Tool count from a JSON-RPC `tools/list` result.
fn rpc_tool_count(value: &Value) -> Option<u32> {
    let tools = value.get("result")?.get("tools")?.as_array()?;
    Some(u32::try_from(tools.len()).unwrap_or(u32::MAX))
}

/// Parse a plain JSON response or a `data:` line from an SSE response.
fn parse_rpc_body(body: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        return Some(value);
    }
    for line in body.lines() {
        let Some(data) = line.trim_start().strip_prefix("data:") else {
            continue;
        };
        if let Ok(value) = serde_json::from_str::<Value>(data.trim()) {
            return Some(value);
        }
    }
    None
}

/// Concise JSON-RPC error text; the server's own message is never echoed.
fn rpc_error_detail(value: &Value) -> String {
    let code = value
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    format!("server returned JSON-RPC error {code}")
}

/// Tool count from a raw JSON-RPC text response.
fn parse_tool_count(response: &str) -> Option<u32> {
    let value: Value = serde_json::from_str(response).ok()?;
    rpc_tool_count(&value)
}

/// Kill a stdio child's whole process group after the probe.
fn kill_group(pid: u32) {
    if pid == 0 {
        return;
    }
    // The child was spawned with `process_group(0)`, so this only reaches the
    // MCP server and its descendants.
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
    }
}

fn failure(server: &McpServerConfig, detail: impl Into<String>) -> McpTestResult {
    McpTestResult {
        server_id: server.id.clone(),
        ok: false,
        tool_count: 0,
        detail: detail.into(),
    }
}

/// Intermediate result of one stdio handshake.
#[derive(Debug, Default)]
struct Handshake {
    initialized: bool,
    tool_count: Option<u32>,
    error: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{guest_argv, parse_rpc_body, parse_tool_count, rpc_error_detail, rpc_tool_count};

    #[test]
    fn mcp_env_goes_to_the_guest_argv_and_loader_keys_are_dropped() {
        let env = vec![
            ("API_TOKEN".to_owned(), "abc".to_owned()),
            ("LD_PRELOAD".to_owned(), "/tmp/evil.so".to_owned()),
            ("VROOT_FORCE_L2S".to_owned(), "1".to_owned()),
            ("bad-key".to_owned(), "x".to_owned()),
        ];
        let argv = guest_argv("npx", &["-y".to_owned(), "srv".to_owned()], &env);
        assert_eq!(argv, ["env", "--", "API_TOKEN=abc", "npx", "-y", "srv"]);
        let plain = guest_argv("srv", &[], &[]);
        assert_eq!(plain, ["srv"]);
    }

    #[test]
    fn plain_and_sse_responses_parse() {
        let plain = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{},{}]}}"#;
        assert_eq!(parse_tool_count(plain), Some(2));
        let sse = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{},{},{}]}}\n",
        );
        let value = parse_rpc_body(sse).expect("SSE data line");
        assert_eq!(rpc_tool_count(&value), Some(3));
        assert!(parse_rpc_body("not json").is_none());
        assert!(parse_tool_count("not json").is_none());
    }

    #[test]
    fn rpc_errors_are_not_echoed() {
        let value = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "error": {"code": -32001, "message": "invalid token super-secret"},
        });
        let detail = rpc_error_detail(&value);
        assert_eq!(detail, "server returned JSON-RPC error -32001");
        assert!(!detail.contains("super-secret"));
        assert!(rpc_tool_count(&json!({"result": {}})).is_none());
    }
}
