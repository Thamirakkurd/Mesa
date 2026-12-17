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
    shutdown: Option<oneshot::Sender<()>>,
}

impl DraftHostHandle {
    /// Start the loopback HTTP server on `127.0.0.1:0`.
    pub async fn start(
        project_name: String,
        framework: UiFramework,
        draft_dir: PathBuf,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let content = Arc::new(Mutex::new(DraftHostContent {
            project_name,
            framework,
            draft_dir,
            last_access: Some(Instant::now()),
            ..DraftHostContent::default()
        }));
        let (tx, mut rx) = oneshot::channel();
        let shared = content.clone();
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
                            tokio::spawn(async move {
                                let _ = handle_conn(stream, state).await;
                            });
                        }
                    }
                }
            }
        });
        Ok(Self {
            port,
            content,
            shutdown: Some(tx),
        })
    }

    /// Build the `http://127.0.0.1:<port>/...` URL for `OpenPreview`.
    pub fn preview_url(&self, engine: UiDraftEngine, viewport: UiDraftViewport) -> String {
        format!(
            "http://127.0.0.1:{}/?engine={}&viewport={}",
            self.port,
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

#[cfg(test)]
impl DraftHostHandle {
    /// A handle with no listener, so a test can observe the shared content
    /// without binding a socket.
    pub(crate) fn detached(draft_dir: PathBuf) -> Self {
        Self {
            port: 0,
            content: Arc::new(Mutex::new(DraftHostContent {
                draft_dir,
                ..DraftHostContent::default()
            })),
            shutdown: None,
        }
    }
}

impl Drop for DraftHostHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn handle_conn(
    mut stream: TcpStream,
    content: Arc<Mutex<DraftHostContent>>,
) -> std::io::Result<()> {
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).await?;
    if n == 0 {
        return Ok(());
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    if method != "GET" {
        return write_response(&mut stream, 405, "text/plain", b"Method Not Allowed").await;
    }

    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (status, mime, body) = route_get(path, query, &content);
    write_response(&mut stream, status, mime, &body).await
}

fn route_get(
    path: &str,
    query: &str,
    content: &Arc<Mutex<DraftHostContent>>,
) -> (u16, &'static str, Vec<u8>) {
    let Ok(mut state) = content.lock() else {
        return (500, "text/plain", b"state lock poisoned".to_vec());
    };
    state.last_access = Some(Instant::now());

    if path == "/" || path == "/index.html" {
        let html = render_preview_shell(
            &state.project_name,
            state.framework,
            state.dioxus_port,
            state.rev,
            state.draft_rev,
        );
        return (200, "text/html; charset=utf-8", html.into_bytes());
    }
    if path == "/__mesa/rev" {
        let live_url = state
            .dioxus_port
            .map(|p| format!("http://127.0.0.1:{p}/"))
            .unwrap_or_default();
        let body = serde_json::json!({
            "rev": state.rev,
            "draft_rev": state.draft_rev,
            "live_url": live_url,
            "status": state.status_line,
            "error": state.last_error,
        });
        return (200, "application/json", body.to_string().into_bytes());
    }
    if path == "/__mesa/src" {
        let loc = query_param(query, "loc").unwrap_or_default();
        let body = src_snippet_json(&state.draft_dir, loc);
        return (200, "application/json", body.into_bytes());
    }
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
    (404, "text/plain", b"Not Found".to_vec())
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
    snippet.truncate(4096);
    out.insert("file".to_owned(), serde_json::Value::String(rel.to_owned()));
    out.insert("line".to_owned(), serde_json::Value::from(line));
    out.insert("snippet".to_owned(), serde_json::Value::String(snippet));
    serde_json::Value::Object(out).to_string()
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
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}
