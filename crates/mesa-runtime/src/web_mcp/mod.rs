//! Built-in WebView-backed research MCPs for Reddit, X (Twitter) and YouTube.
//!
//! Each site runs in its own isolated Android WebView profile managed from
//! Mesa's MCP menu (`WebMcpSheet.kt`). Cookies and auth tokens stay inside
//! Android's WebView profile store and never cross the JNI boundary; tool
//! calls travel as correlated non-secret JSON RPCs.

pub mod mcp;
pub mod transcript;
pub mod watch;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use mesa_core::now_ms;
use mesa_proto::{
    McpServerConfig, McpTestResult, WebAccountStatus, REDDIT_SERVER_ID, X_SERVER_ID,
    YOUTUBE_SERVER_ID,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{oneshot, Mutex as AsyncMutex};

use crate::transport::Transport;

/// Timeout for one WebView RPC round-trip (page load + same-origin fetch).
const RPC_TIMEOUT: Duration = Duration::from_secs(35);

/// Automatic safety cooldown after a rate-limit or verification signal so models never hammer an account.
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);

/// Supported built-in research WebView sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebMcpSite {
    Reddit,
    X,
    Youtube,
}

impl WebMcpSite {
    /// Stable display order for snapshots and the MCP menu.
    pub const ALL: [Self; 3] = [Self::Reddit, Self::X, Self::Youtube];

    /// Parse a wire key or CLI bridge subcommand (`"reddit"` | `"x"` | `"youtube"`).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "reddit" => Some(Self::Reddit),
            "x" | "twitter" => Some(Self::X),
            "youtube" | "yt" => Some(Self::Youtube),
            _ => None,
        }
    }

    /// Map a built-in MCP server id to its site.
    pub fn from_server_id(id: &str) -> Option<Self> {
        match id {
            REDDIT_SERVER_ID => Some(Self::Reddit),
            X_SERVER_ID => Some(Self::X),
            YOUTUBE_SERVER_ID => Some(Self::Youtube),
            _ => None,
        }
    }

    /// Canonical wire/profile key (`"reddit"` | `"x"` | `"youtube"`).
    pub fn key(self) -> &'static str {
        match self {
            Self::Reddit => "reddit",
            Self::X => "x",
            Self::Youtube => "youtube",
        }
    }

    /// Built-in SQLite MCP server row id.
    pub fn server_id(self) -> &'static str {
        match self {
            Self::Reddit => REDDIT_SERVER_ID,
            Self::X => X_SERVER_ID,
            Self::Youtube => YOUTUBE_SERVER_ID,
        }
    }

    /// Server name written to CLI MCP configs.
    pub fn server_name(self) -> &'static str {
        match self {
            Self::Reddit => mcp::REDDIT_SERVER,
            Self::X => mcp::X_SERVER,
            Self::Youtube => mcp::YOUTUBE_SERVER,
        }
    }

    /// Human-readable site label for notices and badges.
    pub fn label(self) -> &'static str {
        match self {
            Self::Reddit => "Reddit",
            Self::X => "X",
            Self::Youtube => "YouTube",
        }
    }

    /// Whether research tools work even before signing into an account.
    pub fn works_as_guest(self) -> bool {
        matches!(self, Self::Youtube)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct StatusUpdate {
    #[serde(default)]
    signed_in: Option<bool>,
    #[serde(default)]
    needs_attention: Option<bool>,
    #[serde(default)]
    account_label: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Debug, Default)]
struct SiteGate {
    last_call: Option<Instant>,
    cooldown_until: Option<Instant>,
}

/// Shared non-secret state and async RPC router for Reddit, X and YouTube WebViews.
pub struct WebMcpService {
    transport: Arc<dyn Transport>,
    statuses: Mutex<HashMap<String, WebAccountStatus>>,
    pending: Mutex<HashMap<String, oneshot::Sender<Result<String, String>>>>,
    gates: HashMap<WebMcpSite, Arc<AsyncMutex<SiteGate>>>,
    transcript: transcript::TranscriptRuntime,
    next_req: AtomicU64,
}

impl WebMcpService {
    /// Create a fresh service seeded with default non-secret statuses for all 3 sites.
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        let mut statuses = HashMap::new();
        let mut gates = HashMap::new();
        for site in WebMcpSite::ALL {
            statuses.insert(site.key().to_owned(), default_status(site));
            gates.insert(site, Arc::new(AsyncMutex::new(SiteGate::default())));
        }
        Self {
            transport,
            statuses: Mutex::new(statuses),
            pending: Mutex::new(HashMap::new()),
            gates,
            transcript: transcript::TranscriptRuntime::default(),
            next_req: AtomicU64::new(1),
        }
    }

    /// Attach daemon `data_dir` and managed `WhisperServerService` for video transcripts.
    pub fn set_transcript_runtime(
        &self,
        data_dir: std::path::PathBuf,
        whisper_server: Arc<crate::voice_server::WhisperServerService>,
    ) {
        self.transcript.set_runtime(data_dir, whisper_server);
    }

    /// Mirror the active vroot shell launcher for guest audio extraction and Whisper.
    pub fn set_launcher(&self, launcher: crate::shell::ShellLauncher) {
        self.transcript.set_launcher(launcher);
    }

    /// Snapshot `(data_dir, launcher)` for guest `ffmpeg` video/audio work.
    pub fn guest_runtime(&self) -> Option<(std::path::PathBuf, crate::shell::ShellLauncher)> {
        self.transcript.guest_runtime()
    }

    /// Mirror Gemini or OpenAI keys for optional cloud audio transcription fallback.
    pub fn set_api_key(&self, provider_id: &str, value: &str) {
        self.transcript.set_api_key(provider_id, value);
    }

    /// Transcribe an X or Reddit video via captions, local Whisper, or cloud audio fallback.
    pub async fn transcribe_video(
        &self,
        mp4_url: &str,
        hls_url: &str,
    ) -> Result<transcript::TranscriptOutcome, String> {
        self.transcript.transcribe_video(mp4_url, hls_url).await
    }

    /// Current non-secret status for one site.
    pub fn status(&self, site: WebMcpSite) -> WebAccountStatus {
        self.statuses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(site.key())
            .cloned()
            .unwrap_or_else(|| default_status(site))
    }

    /// Current statuses for all built-in research sites in deterministic order.
    pub fn all_statuses(&self) -> Vec<WebAccountStatus> {
        let guard = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        WebMcpSite::ALL
            .iter()
            .map(|&site| {
                guard
                    .get(site.key())
                    .cloned()
                    .unwrap_or_else(|| default_status(site))
            })
            .collect()
    }

    /// Apply one non-secret status JSON update reported by Android `WebMcpSheet`.
    pub fn apply_status_json(&self, site_key: &str, payload: &str) -> Option<WebAccountStatus> {
        let site = WebMcpSite::parse(site_key)?;
        let parsed: StatusUpdate = match serde_json::from_str(payload) {
            Ok(update) => update,
            Err(err) => {
                log::warn!("ignoring malformed {} status payload: {err}", site.label());
                return None;
            }
        };
        let mut guard = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = guard
            .entry(site.key().to_owned())
            .or_insert_with(|| default_status(site));
        if let Some(signed_in) = parsed.signed_in {
            entry.signed_in = signed_in;
        }
        if let Some(needs_attention) = parsed.needs_attention {
            entry.needs_attention = needs_attention;
        }
        if let Some(label) = parsed.account_label {
            entry.account_label = clamp_text(&label, 64);
        }
        if let Some(detail) = parsed.detail {
            entry.detail = clamp_text(&detail, 200);
        }
        entry.updated_at_ms = now_ms();
        if entry.signed_in && !entry.needs_attention {
            if let Some(gate) = self.gates.get(&site) {
                if let Ok(mut g) = gate.try_lock() {
                    g.cooldown_until = None;
                }
            }
        }
        Some(entry.clone())
    }

    /// Reset one site's status after sign-out in the MCP menu.
    pub fn clear_session(&self, site_key: &str) -> Option<WebAccountStatus> {
        let site = WebMcpSite::parse(site_key)?;
        let mut guard = self.statuses.lock().unwrap_or_else(PoisonError::into_inner);
        let next = WebAccountStatus {
            site: site.key().to_owned(),
            detail: "Signed out".to_owned(),
            updated_at_ms: now_ms(),
            ..WebAccountStatus::default()
        };
        guard.insert(site.key().to_owned(), next.clone());
        Some(next)
    }

    /// Dispatch one async RPC into the site's isolated Android WebView and await its reply.
    ///
    /// Serializes requests per site with human-like pacing and pauses automatically on
    /// rate-limit or verification signals to protect the user's accounts from burst flags.
    pub async fn call_rpc(
        &self,
        site: WebMcpSite,
        action: &str,
        args: Value,
    ) -> Result<String, String> {
        let gate_arc = self.gates.get(&site).map(Arc::clone);
        let mut gate_guard = match gate_arc.as_ref() {
            Some(gate) => Some(gate.lock().await),
            None => None,
        };
        if let Some(gate) = gate_guard.as_mut() {
            let now = Instant::now();
            if let Some(until) = gate.cooldown_until {
                if now < until {
                    let secs = until.duration_since(now).as_secs().max(1);
                    let label = site.label();
                    return Err(format!(
                        "{label} is paused for {secs}s (account safety cooldown); wait or check {label} in Mesa's MCP menu"
                    ));
                }
                gate.cooldown_until = None;
            }
            if let Some(last) = gate.last_call {
                let min_gap = min_spacing(site);
                let elapsed = now.saturating_duration_since(last);
                if elapsed < min_gap {
                    tokio::time::sleep(min_gap - elapsed).await;
                }
            }
            gate.last_call = Some(Instant::now());
        }
        let seq = self.next_req.fetch_add(1, Ordering::SeqCst);
        let req_id = format!("wmcp_{seq}");
        let (tx, rx) = oneshot::channel();
        {
            let mut map = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            map.insert(req_id.clone(), tx);
        }
        let body = json!({
            "id": req_id,
            "site": site.key(),
            "action": action,
            "args": args,
        })
        .to_string();
        struct PendingGuard<'a> {
            svc: &'a WebMcpService,
            req_id: String,
        }
        impl Drop for PendingGuard<'_> {
            fn drop(&mut self) {
                self.svc.remove_pending(&self.req_id);
            }
        }
        let _pending_guard = PendingGuard {
            svc: self,
            req_id: req_id.clone(),
        };
        if let Err(err) = self.transport.host_request("web_mcp_rpc", &body) {
            return Err(format!("could not reach {} WebView: {err}", site.label()));
        }
        let outcome = match tokio::time::timeout(RPC_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(format!("{} WebView closed before answering", site.label())),
            Err(_) => Err(format!(
                "{} timed out — open {} in Mesa's MCP menu if sign-in or verification is needed",
                site.label(),
                site.label()
            )),
        };
        if let (Err(err), Some(gate)) = (&outcome, gate_guard.as_mut()) {
            if is_account_safety_error(err) {
                gate.cooldown_until = Some(Instant::now() + RATE_LIMIT_COOLDOWN);
            }
        }
        outcome
    }

    /// Resolve one pending WebView RPC directly from JNI without blocking the actor.
    pub fn complete_rpc(&self, req_id: &str, ok: bool, payload: String) -> bool {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(req_id);
        match sender {
            Some(tx) => {
                let outcome = if ok { Ok(payload) } else { Err(payload) };
                tx.send(outcome).is_ok()
            }
            None => false,
        }
    }

    /// Live probe result for the MCP Servers sheet's Test button.
    pub fn probe(&self, server: &McpServerConfig) -> McpTestResult {
        let Some(site) = WebMcpSite::from_server_id(&server.id) else {
            return McpTestResult {
                server_id: server.id.clone(),
                ok: false,
                tool_count: 0,
                detail: "Unknown WebView MCP server".to_owned(),
            };
        };
        let status = self.status(site);
        let count = mcp::tool_count(site);
        let ready = !status.needs_attention && (status.signed_in || site.works_as_guest());
        let state = if status.needs_attention {
            format!("Needs sign-in (tap Open {})", site.label())
        } else if status.signed_in {
            if status.account_label.is_empty() {
                "Signed in".to_owned()
            } else {
                format!("Signed in ({})", status.account_label)
            }
        } else if site.works_as_guest() {
            "Ready (guest mode; optional sign-in available)".to_owned()
        } else {
            format!("Not signed in (tap Open {} in MCP menu)", site.label())
        };
        McpTestResult {
            server_id: server.id.clone(),
            ok: ready,
            tool_count: count,
            detail: format!("{count} tools · {state}"),
        }
    }

    fn remove_pending(&self, req_id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(req_id);
    }
}

fn min_spacing(site: WebMcpSite) -> Duration {
    match site {
        WebMcpSite::X => Duration::from_millis(2_500),
        WebMcpSite::Reddit => Duration::from_millis(1_200),
        WebMcpSite::Youtube => Duration::from_millis(600),
    }
}

fn is_account_safety_error(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("429")
        || low.contains("rate limit")
        || low.contains("too many")
        || low.contains("captcha")
        || low.contains("verification")
        || low.contains("requires sign-in")
        || low.contains("blocked request")
}

fn default_status(site: WebMcpSite) -> WebAccountStatus {
    WebAccountStatus {
        site: site.key().to_owned(),
        ..WebAccountStatus::default()
    }
}

fn clamp_text(text: &str, max_chars: usize) -> String {
    text.trim().chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mesa_proto::{McpServerConfig, REDDIT_SERVER_ID, YOUTUBE_SERVER_ID};
    use serde_json::json;

    use super::{WebMcpService, WebMcpSite};
    use crate::transport::RecordingTransport;

    #[tokio::test]
    async fn rpc_round_trip_and_status_updates_work() {
        let transport = Arc::new(RecordingTransport::new());
        let svc = Arc::new(WebMcpService::new(Arc::clone(&transport) as _));

        let yt_server = McpServerConfig {
            id: YOUTUBE_SERVER_ID.to_owned(),
            name: "mesa-youtube".to_owned(),
            builtin: true,
            ..McpServerConfig::default()
        };
        assert!(svc.probe(&yt_server).ok);

        let reddit_server = McpServerConfig {
            id: REDDIT_SERVER_ID.to_owned(),
            name: "mesa-reddit".to_owned(),
            builtin: true,
            ..McpServerConfig::default()
        };
        assert!(!svc.probe(&reddit_server).ok);
        let payload = r#"{"signed_in":true,"account_label":"u/alice"}"#;
        let updated = svc.apply_status_json("reddit", payload).expect("updated");
        assert_eq!(updated.badge(), "u/alice");
        assert!(svc.probe(&reddit_server).ok);

        let svc_clone = Arc::clone(&svc);
        let caller = tokio::spawn(async move {
            let args = json!({"query": "rust"});
            svc_clone
                .call_rpc(WebMcpSite::Reddit, "reddit_search", args)
                .await
        });
        tokio::task::yield_now().await;
        let requests = transport.host_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "web_mcp_rpc");
        let parsed: serde_json::Value = serde_json::from_str(&requests[0].1).expect("json");
        let req_id = parsed["id"].as_str().expect("id").to_owned();
        assert_eq!(parsed["site"], "reddit");
        assert_eq!(parsed["action"], "reddit_search");
        assert!(svc.complete_rpc(&req_id, true, r#"{"posts":[]}"#.to_owned()));

        let reply = caller.await.expect("join").expect("rpc ok");
        assert_eq!(reply, r#"{"posts":[]}"#);

        let cleared = svc.clear_session("reddit").expect("cleared");
        assert!(!cleared.signed_in);
    }
}
