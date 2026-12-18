//! Loopback-only (`127.0.0.1:<ephemeral>`) GET HTTP server for Draft UI.
//!
//! Serves the shared preview page shell, `/translator/*`, `/real/latest.jpg`,
//! `/__mesa/rev` (500 ms HTTP poll) and `/__mesa/src?loc=`.
//! Opened via the existing `OpenPreview` -> `PreviewActivity` path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mesa_proto::{UiDraftEngine, UiDraftViewport, UiFramework};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

use super::page::render_preview_shell;

/// Idle timeout after which the preview server shuts itself down.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// In-memory content served by the Draft UI preview server.
#[derive(Debug, Default)]
pub struct DraftHostContent {
    pub project_name: String,
    pub framework: UiFramework,
    /// Content refresh token: bumps whenever preview content changes.
    pub rev: u32,
    /// Draft revision number shown to the user (matches the Draft UI sheet).
    pub draft_rev: u32,
    /// Latest progress line (build/compile status) for the waiting views.
    pub status_line: String,
    /// Last build error; shown in the Real render / Live waiting views.
    pub last_error: String,
    pub dioxus_port: Option<u16>,
    pub translator_files: HashMap<String, String>,
    pub real_latest_jpg: Vec<u8>,
    pub last_access: Option<Instant>,
    /// Draft checkout the `/__mesa/src?loc=` snippet endpoint reads from.
    pub draft_dir: PathBuf,
}

/// Running loopback Draft UI preview server handle.
pub struct DraftHostHandle {
    pub port: u16,
    pub content: Arc<Mutex<DraftHostContent>>,
    /// Per-session bearer token required by every route (never logged).
    token: Arc<str>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl DraftHostHandle {
    /// Start the loopback HTTP server on `127.0.0.1:0`.
    ///
    /// A fresh per-session token is minted from the kernel CSPRNG; every
    /// request must present it (`?t=` on `/` or the `mesa_draft_session`
    /// cookie) or is answered with 403.
    pub async fn start(
        project_name: String,
        framework: UiFramework,
        draft_dir: PathBuf,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let token: Arc<str> = Arc::from(mint_session_token()?);
        let content = Arc::new(Mutex::new(DraftHostContent {
            project_name,
            framework,
            draft_dir,
            last_access: Some(Instant::now()),
            ..DraftHostContent::default()
        }));
        let (tx, mut rx) = oneshot::channel();
        let shared = content.clone();
        let shared_token = token.clone();
        tokio::spawn(async move {
            let mut idle_tick = tokio::time::interval(Duration::from_secs(30));
            loop {
                tokio::select! {
                    _ = &mut rx => break,
                    _ = idle_tick.tick() => {
                        let expired = shared
                            .lock()
                            .ok()
                            .and_then(|c| c.last_access)
                            .is_some_and(|t| t.elapsed() >= IDLE_TIMEOUT);
                        if expired {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        if let Ok((stream, _)) = accepted {
                            let state = shared.clone();
                            let token = shared_token.clone();
                            tokio::spawn(async move {
                                let _ = handle_conn(stream, state, token).await;
                            });
                        }
                    }
                }
            }
        });
        Ok(Self {
            port,
            content,
            token,
            shutdown: Some(tx),
        })
    }

    /// The per-session token, for building preview URLs. Never log it.
    pub fn session_token(&self) -> &str {
        &self.token
    }

    /// Build the `http://127.0.0.1:<port>/...` URL for `OpenPreview`.
    pub fn preview_url(&self, engine: UiDraftEngine, viewport: UiDraftViewport) -> String {
        format!(
            "http://127.0.0.1:{}/?t={}&engine={}&viewport={}",
            self.port,
            self.token,
            engine.as_str(),
            viewport.as_str()
        )
    }

    /// Stop the loopback HTTP server immediately.
    pub fn stop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for DraftHostHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Deadline for reading a request and writing its response.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Hard cap on the request head read from a preview client.
const MAX_HEAD_BYTES: usize = 8192;

/// Cookie carrying the session token once `/` has been opened with `?t=`.
const SESSION_COOKIE: &str = "mesa_draft_session";

/// 32 random bytes from the kernel CSPRNG, hex encoded.
fn mint_session_token() -> std::io::Result<String> {
    use std::io::Read as _;
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Constant-time token comparison (length leak only).
fn token_matches(presented: &str, expected: &str) -> bool {
    let (a, b) = (presented.as_bytes(), expected.as_bytes());
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn handle_conn(
    mut stream: TcpStream,
    content: Arc<Mutex<DraftHostContent>>,
    token: Arc<str>,
) -> std::io::Result<()> {
    // Read the full request head (up to the blank line) with a hard 8192-byte
    // cap, so a header block larger than one read cannot be silently truncated
    // into a forged first request.
    let mut head = Vec::new();
    let mut buf = [0u8; MAX_HEAD_BYTES];
    loop {
        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() >= MAX_HEAD_BYTES {
            break;
        }
        let n = match tokio::time::timeout(IO_TIMEOUT, stream.read(&mut buf)).await {
            Ok(read) => read?,
            Err(_) => return Ok(()),
        };
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
    }
    if head.is_empty() {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&head[..head.len().min(MAX_HEAD_BYTES)]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    if method != "GET" {
        return write_response(&mut stream, 405, "text/plain", b"Method Not Allowed").await;
    }

    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    // Auth: `?t=<token>` (opened URL) or the HttpOnly session cookie.
    let query_token = query_param(query, "t").unwrap_or_default();
    let cookie_token = req
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("cookie"))
        .and_then(|(_, value)| cookie_value(value, SESSION_COOKIE))
        .unwrap_or_default();
    if !token_matches(query_token, &token) && !token_matches(&cookie_token, &token) {
        return write_response(&mut stream, 403, "text/plain", b"Forbidden").await;
    }
    let set_cookie = token_matches(query_token, &token);
    let (status, mime, body) = route_get(path, query, &content).await;
    if set_cookie && status == 200 && path == "/" {
        write_response_with_cookie(&mut stream, status, mime, &body, SESSION_COOKIE, &token).await
    } else {
        write_response(&mut stream, status, mime, &body).await
    }
}

/// Value of `name` in a `Cookie:` header.
fn cookie_value(header: &str, name: &str) -> Option<String> {
    header.split(';').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k.trim() == name).then(|| v.trim().to_owned())
    })
}

async fn route_get(
    path: &str,
    query: &str,
    content: &Arc<Mutex<DraftHostContent>>,
) -> (u16, &'static str, Vec<u8>) {
    // Clone what the handlers need and drop the lock before any I/O, so a
    // slow disk read never blocks other requests on a Tokio worker.
    let (project_name, framework, dioxus_port, rev, draft_rev, status_line, last_error) = {
        let Ok(mut state) = content.lock() else {
            return (500, "text/plain", b"state lock poisoned".to_vec());
        };
        state.last_access = Some(Instant::now());
        (
            state.project_name.clone(),
            state.framework,
            state.dioxus_port,
            state.rev,
            state.draft_rev,
            state.status_line.clone(),
            state.last_error.clone(),
        )
    };

    if path == "/" || path == "/index.html" {
        let html = render_preview_shell(&project_name, framework, dioxus_port, rev, draft_rev);
        return (200, "text/html; charset=utf-8", html.into_bytes());
    }
    if path == "/__mesa/rev" {
        let live_url = dioxus_port
            .map(|p| format!("http://127.0.0.1:{p}/"))
            .unwrap_or_default();
        let body = serde_json::json!({
            "rev": rev,
            "draft_rev": draft_rev,
            "live_url": live_url,
            "status": status_line,
            "error": last_error,
        });
        return (200, "application/json", body.to_string().into_bytes());
    }
    if path == "/__mesa/src" {
        let loc = percent_decode(query_param(query, "loc").unwrap_or_default());
        let draft_dir = {
            let Ok(state) = content.lock() else {
                return (500, "text/plain", b"state lock poisoned".to_vec());
            };
            state.draft_dir.clone()
        };
        // File I/O off the async worker, with no mutex held.
        let body = tokio::task::spawn_blocking(move || src_snippet_json(&draft_dir, &loc))
            .await
            .unwrap_or_else(|_| "{}".to_owned());
        return (200, "application/json", body.into_bytes());
    }
    {
        let Ok(state) = content.lock() else {
            return (500, "text/plain", b"state lock poisoned".to_vec());
        };
        if path == "/real/latest.jpg" {
            if state.real_latest_jpg.is_empty() {
                return (404, "text/plain", b"No real render screenshot yet".to_vec());
            }
            return (200, "image/jpeg", state.real_latest_jpg.clone());
        }
        if let Some(rel) = path.strip_prefix("/translator/") {
            let key = if rel.is_empty() { "index.html" } else { rel };
            if let Some(file) = state.translator_files.get(key) {
                let mime = mime_for(key);
                return (200, mime, file.as_bytes().to_vec());
            }
            return (404, "text/plain", b"Translator output not ready".to_vec());
        }
    }
    (404, "text/plain", b"Not Found".to_vec())
}

/// Decode `%XX` escapes (invalid escapes are kept verbatim).
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Source snippet for a preview `loc` (`<relative path>:<line>`).
///
/// The path goes through `safe_join`, so `..`, absolute paths and symlink
/// escapes are refused. The reply carries at most ±5 lines around the
/// reported line, capped at 4 KiB, plus `file`/`line` for the UI.
fn src_snippet_json(draft_dir: &Path, loc: &str) -> String {
    let mut out = serde_json::Map::new();
    out.insert("loc".to_owned(), serde_json::Value::String(loc.to_owned()));
    let empty = || serde_json::Value::Object(out.clone()).to_string();
    if loc.is_empty() || draft_dir.as_os_str().is_empty() {
        return empty();
    }
    let (rel, line) = match loc.rsplit_once(':') {
        Some((rel, num)) if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) => {
            (rel, num.parse::<usize>().unwrap_or(1))
        }
        _ => (loc, 1),
    };
    let Ok(path) = crate::files::safe_join(draft_dir, rel) else {
        return empty();
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return empty();
    };
    if meta.len() > 1024 * 1024 {
        return empty();
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return empty();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return empty();
    }
    let line = line.clamp(1, lines.len());
    let start = line.saturating_sub(5).max(1);
    let end = (line + 5).min(lines.len());
    let mut snippet = String::new();
    for (offset, text) in lines[start - 1..end].iter().enumerate() {
        snippet.push_str(&format!("{}: {text}\n", start + offset));
    }
    truncate_on_char_boundary(&mut snippet, 4096);
    out.insert("file".to_owned(), serde_json::Value::String(rel.to_owned()));
    out.insert("line".to_owned(), serde_json::Value::from(line));
    out.insert("snippet".to_owned(), serde_json::Value::String(snippet));
    serde_json::Value::Object(out).to_string()
}

/// Truncate `s` to at most `max` bytes without splitting a UTF-8 character.
fn truncate_on_char_boundary(s: &mut String, max: usize) {
    if s.len() <= max {
        return;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

fn mime_for(path: &str) -> &'static str {
    if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else {
        "text/html; charset=utf-8"
    }
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    mime: &str,
    body: &[u8],
) -> std::io::Result<()> {
    write_response_full(stream, status, mime, body, None).await
}

/// Response carrying the HttpOnly, SameSite=Strict session cookie.
async fn write_response_with_cookie(
    stream: &mut TcpStream,
    status: u16,
    mime: &str,
    body: &[u8],
    cookie: &str,
    token: &str,
) -> std::io::Result<()> {
    write_response_full(
        stream,
        status,
        mime,
        body,
        Some(format!(
            "{cookie}={token}; Path=/; HttpOnly; SameSite=Strict"
        )),
    )
    .await
}

async fn write_response_full(
    stream: &mut TcpStream,
    status: u16,
    mime: &str,
    body: &[u8],
    set_cookie: Option<String>,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    };
    let cookie = set_cookie
        .map(|c| format!("Set-Cookie: {c}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\
         X-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\n{cookie}\
         Connection: close\r\n\r\n",
        body.len()
    );
    // Bound the write side too: a stalled client must not pin the task.
    match tokio::time::timeout(IO_TIMEOUT, async {
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(body).await?;
        stream.flush().await
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn serve(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        let _ =
            tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut reply)).await;
        reply
    }

    #[tokio::test]
    async fn unauthenticated_requests_are_forbidden() {
        let dir = std::env::temp_dir().join(format!("mesa-draft-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut handle = DraftHostHandle::start("demo".into(), UiFramework::Dioxus, dir)
            .await
            .unwrap();
        let port = handle.port;
        for path in [
            "/",
            "/__mesa/rev",
            "/__mesa/src?loc=a.rs:1",
            "/real/latest.jpg",
            "/translator/",
        ] {
            let reply = serve(port, &format!("GET {path} HTTP/1.1\r\n\r\n")).await;
            assert!(reply.starts_with("HTTP/1.1 403"), "{path}: {reply}");
        }
        // Wrong token is refused too.
        let reply = serve(port, "GET /?t=wrong HTTP/1.1\r\n\r\n").await;
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
        handle.stop();
    }

    #[tokio::test]
    async fn query_token_authenticates_and_sets_a_strict_cookie() {
        let dir = std::env::temp_dir().join(format!("mesa-draft-q-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut handle = DraftHostHandle::start("demo".into(), UiFramework::Dioxus, dir)
            .await
            .unwrap();
        let token = handle.session_token().to_owned();
        let url = handle.preview_url(UiDraftEngine::DioxusLive, UiDraftViewport::Phone);
        assert!(url.contains(&format!("?t={token}")));

        let reply = serve(handle.port, &format!("GET /?t={token} HTTP/1.1\r\n\r\n")).await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.contains("Set-Cookie: mesa_draft_session="));
        assert!(reply.contains("HttpOnly"));
        assert!(reply.contains("SameSite=Strict"));
        // The cookie alone is then enough for the polling endpoints.
        let reply = serve(
            handle.port,
            &format!("GET /__mesa/rev HTTP/1.1\r\nCookie: mesa_draft_session={token}\r\n\r\n"),
        )
        .await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        handle.stop();
    }

    #[test]
    fn token_comparison_and_cookie_parsing() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abc", "abd"));
        assert!(!token_matches("", ""));
        assert!(!token_matches("abc", "abcd"));
        assert_eq!(
            cookie_value("a=1; mesa_draft_session=xyz; b=2", SESSION_COOKIE),
            Some("xyz".to_owned())
        );
        assert_eq!(cookie_value("a=1", SESSION_COOKIE), None);
    }

    #[test]
    fn session_tokens_are_random_hex() {
        let a = mint_session_token().unwrap();
        let b = mint_session_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn truncation_never_splits_a_multibyte_character() {
        // 'é' is two bytes, so a 4096 limit lands mid-character.
        let mut s = "a".repeat(4095);
        s.push('é');
        s.push_str(&"b".repeat(100));
        truncate_on_char_boundary(&mut s, 4096);
        assert_eq!(s.len(), 4095);
        assert!(s.is_char_boundary(s.len()));

        // The snippet itself is truncated: 600 lines of multibyte text.
        let dir = std::env::temp_dir().join(format!("mesa-draft-u-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("wide.rs");
        std::fs::write(&file, "é".repeat(5000)).unwrap();
        let json = src_snippet_json(&dir, "wide.rs:1");
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        let snippet = parsed["snippet"].as_str().unwrap();
        assert!(snippet.len() <= 4096);
        assert!(snippet.is_char_boundary(snippet.len()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn percent_decoding_handles_escapes() {
        assert_eq!(percent_decode("src%2Fmain.rs%3A12"), "src/main.rs:12");
        assert_eq!(percent_decode("plain.rs:3"), "plain.rs:3");
        assert_eq!(percent_decode("bad%zz"), "bad%zz");
        assert_eq!(percent_decode("%e2%82%ac"), "€");
    }

    #[test]
    fn src_snippet_refuses_traversal() {
        let dir = std::env::temp_dir().join(format!("mesa-draft-t-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ok.rs"), "fn main() {}\n").unwrap();
        assert!(src_snippet_json(&dir, "ok.rs:1").contains("fn main"));
        for loc in ["../etc/passwd:1", "/etc/passwd:1", "a/../../x:1"] {
            let parsed: serde_json::Value =
                serde_json::from_str(&src_snippet_json(&dir, loc)).unwrap();
            assert!(parsed.get("snippet").is_none(), "{loc}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
