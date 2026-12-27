//! Built-in Kling AI consumer MCP proxy, OAuth 2.1 manager, credit guardrails and job watcher.
//!
//! Connects to Kling's official remote Streamable HTTP MCP server
//! (`https://kling.ai/mcp`) using OAuth 2.1 PKCE tokens encrypted in Android's
//! `ProviderKeyStore` (`mcp_secret:kling_oauth`), enforces Mesa's always-ask
//! approval card before every credit-spending call, auto-downloads finished
//! renders into `.mesa/kling/`, and wakes the originating chat on completion.

pub mod client;
pub mod mcp;
pub mod oauth;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mesa_core::now_ms;
use mesa_proto::{KlingStatus, McpServerConfig, McpTestResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

use self::client::{
    call_tool, download_asset, extract_generation_id, http_client, list_tools, parse_account_info,
    parse_poll_outcome, upload_local_file, PollOutcome,
};
use self::oauth::KlingOAuthTokens;
use crate::transport::Transport;

const MAX_ROUTES: usize = 128;
const MAX_QUERY_KEYS: usize = 32;
const MAX_SHAPE_DEPTH: usize = 6;
const MAX_SHAPE_ARRAY: usize = 4;
const MAX_SHAPE_KEYS: usize = 32;
const MAX_SHAPE_STR_CHARS: usize = 120;
const JOB_POLL_INTERVAL: Duration = Duration::from_secs(12);
const JOB_MAX_POLLS: usize = 75;

const SECRET_KEY_FRAGMENTS: &[&str] = &[
    "token",
    "auth",
    "cookie",
    "secret",
    "password",
    "passwd",
    "session",
    "jwt",
    "apikey",
    "api_key",
    "signature",
    "nonce",
    "csrf",
    "email",
    "phone",
    "mobile",
    "credential",
    "ticket",
];

/// Requests sent from Kling MCP/background tasks into the session actor.
pub enum KlingAsk {
    /// Block a credit-spending Kling call until the user approves or denies it.
    Approve {
        chat_session_id: String,
        tool_name: String,
        summary: String,
        target: String,
        preview: String,
        reply: oneshot::Sender<(bool, Option<String>)>,
    },
    /// Persist encrypted OAuth tokens into `Shared` and AndroidKeyStore.
    SaveTokens { json: String },
    /// Push updated non-secret Kling status and remaining credits to the UI.
    StatusChanged(KlingStatus),
    /// Auto-downloaded job output ready (or failed); wake the originating chat.
    JobFinished {
        chat_session_id: String,
        generation_id: String,
        tool_name: String,
        saved_paths: Vec<String>,
        error: Option<String>,
    },
    /// Emit a non-secret MCP status notice.
    Notice { ok: bool, text: String },
}

/// One sanitized `kling.ai` network route observed inside `KlingSheet`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KlingRouteRecord {
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub query_keys: Vec<String>,
    #[serde(default)]
    pub status: u16,
    #[serde(default)]
    pub request_shape: Value,
    #[serde(default)]
    pub response_shape: Value,
    #[serde(default)]
    pub hits: u32,
    #[serde(default)]
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct StatusUpdate {
    #[serde(default)]
    signed_in: Option<bool>,
    #[serde(default)]
    needs_attention: Option<bool>,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    credits_remaining: Option<i64>,
    #[serde(default)]
    clear_credits: bool,
    #[serde(default)]
    quota_summary: Option<String>,
    #[serde(default)]
    account_label: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct TraceExport {
    status: KlingStatus,
    routes: Vec<KlingRouteRecord>,
}

/// Process-wide Kling service shared by JNI, the session actor and the MCP bridge.
pub struct KlingService {
    workspace_root: PathBuf,
    status: Mutex<KlingStatus>,
    routes: Mutex<BTreeMap<String, KlingRouteRecord>>,
    tokens: Mutex<Option<KlingOAuthTokens>>,
    upstream_tools: Mutex<Vec<Value>>,
    asks_tx: UnboundedSender<KlingAsk>,
    asks_rx: Mutex<Option<UnboundedReceiver<KlingAsk>>>,
}

impl Default for KlingService {
    fn default() -> Self {
        Self::new(PathBuf::from("."))
    }
}

impl KlingService {
    /// Create a fresh Kling service rooted at the guest `/workspace` host folder.
    pub fn new(workspace_root: PathBuf) -> Self {
        let (asks_tx, asks_rx) = mpsc::unbounded_channel();
        Self {
            workspace_root,
            status: Mutex::new(KlingStatus::default()),
            routes: Mutex::new(BTreeMap::new()),
            tokens: Mutex::new(None),
            upstream_tools: Mutex::new(Vec::new()),
            asks_tx,
            asks_rx: Mutex::new(Some(asks_rx)),
        }
    }

    /// Take the actor-side receiver once when `Session::run` starts.
    pub fn take_asks(&self) -> Option<UnboundedReceiver<KlingAsk>> {
        self.asks_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    /// Snapshot of the latest non-secret Kling session & consumer quota state.
    pub fn status(&self) -> KlingStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether official Kling OAuth tokens are loaded.
    pub fn is_oauth_connected(&self) -> bool {
        self.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(KlingOAuthTokens::has_access)
    }

    /// Hydrate OAuth tokens from AndroidKeyStore (empty clears the session).
    pub fn load_tokens_json(&self, raw: &str) {
        let trimmed = raw.trim();
        let parsed = if trimmed.is_empty() {
            None
        } else {
            serde_json::from_str::<KlingOAuthTokens>(trimmed)
                .ok()
                .filter(KlingOAuthTokens::has_access)
        };
        let connected = parsed.is_some();
        *self.tokens.lock().unwrap_or_else(PoisonError::into_inner) = parsed;
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        status.oauth_connected = connected;
        if connected {
            status.signed_in = true;
            status.needs_attention = false;
            if status.detail.is_empty() {
                status.detail = "Connected to official Kling MCP".to_owned();
            }
        }
    }

    /// Snapshot of cached upstream tools advertised by `https://kling.ai/mcp`.
    pub fn cached_upstream_tools(&self) -> Vec<Value> {
        self.upstream_tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Start official OAuth 2.1 PKCE login inside `KlingSheet` and finish in the background.
    pub fn start_oauth(self: &Arc<Self>, transport: Arc<dyn Transport>) {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let client = match http_client() {
                Ok(client) => client,
                Err(err) => {
                    service.send_notice(false, err);
                    return;
                }
            };
            let pending = match oauth::start_flow(&client).await {
                Ok(pending) => pending,
                Err(err) => {
                    service.send_notice(false, err);
                    return;
                }
            };
            let payload = format!("authorize\t{}", pending.authorize_url);
            if let Err(err) = transport.host_request("kling", &payload) {
                service.send_notice(false, format!("Could not open Kling OAuth: {err}"));
                return;
            }
            service.send_notice(true, "Authorize Kling MCP in the sheet…");
            let tokens = match oauth::finish_flow(pending, &client).await {
                Ok(tokens) => tokens,
                Err(err) => {
                    let _ = transport.host_request("kling", "close");
                    service.send_notice(false, err);
                    return;
                }
            };
            let _ = transport.host_request("kling", "close");
            service.store_tokens(tokens);
            match service.refresh_from_mcp().await {
                Ok(status) => {
                    let note = match status.credits_remaining {
                        Some(cr) => format!("Kling MCP connected ({cr} credits available)"),
                        None => "Kling MCP connected".to_owned(),
                    };
                    service.send_notice(true, note);
                }
                Err(err) => {
                    service.send_notice(true, format!("Kling OAuth saved ({err})"));
                }
            }
        });
    }

    /// Refresh live tool list, membership tier and consumer credits from `https://kling.ai/mcp`.
    pub async fn refresh_from_mcp(&self) -> Result<KlingStatus, String> {
        let client = http_client()?;
        let token = self.fresh_access_token(&client).await?;
        if let Ok(tools) = list_tools(&client, &token).await {
            *self
                .upstream_tools
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = tools;
        }
        let query = "query_membership_and_credits";
        let credits_res = call_tool(&client, &token, query, json!({})).await;
        let credits_text = match &credits_res {
            Ok(res) if !res.is_error => res.text.as_str(),
            _ => "",
        };
        let parsed = parse_account_info(credits_text, None);
        let status = {
            let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            st.signed_in = true;
            st.oauth_connected = true;
            st.needs_attention = false;
            if !parsed.plan.is_empty() {
                st.plan = parsed.plan;
            }
            if let Some(credits) = parsed.credits_remaining {
                st.credits_remaining = Some(credits);
            }
            if !parsed.quota_summary.is_empty() {
                st.quota_summary = parsed.quota_summary;
            }
            if !parsed.account_label.is_empty() {
                st.account_label = parsed.account_label;
            }
            st.detail = "Connected to official Kling MCP".to_owned();
            st.updated_at_ms = now_ms();
            st.clone()
        };
        let _ = self.asks_tx.send(KlingAsk::StatusChanged(status.clone()));
        Ok(status)
    }

    /// Fetch live upstream tools (using cache when populated).
    pub async fn ensure_upstream_tools(&self) -> Vec<Value> {
        let cached = self.cached_upstream_tools();
        if !cached.is_empty() || !self.is_oauth_connected() {
            return cached;
        }
        let Ok(client) = http_client() else {
            return Vec::new();
        };
        let Ok(token) = self.fresh_access_token(&client).await else {
            return Vec::new();
        };
        if let Ok(tools) = list_tools(&client, &token).await {
            *self
                .upstream_tools
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = tools.clone();
            return tools;
        }
        Vec::new()
    }

    /// Execute one official Kling MCP tool with always-ask approval for credit-spending calls.
    pub async fn call_upstream(
        self: &Arc<Self>,
        chat_session_id: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<String, String> {
        if !self.is_oauth_connected() {
            return Err(
                "Kling MCP is not authorized yet — ask the user to open MCP servers -> mesa-kling -> Connect Kling MCP."
                    .to_owned(),
            );
        }
        let read_only = mcp::is_read_only_tool(tool_name);
        if !read_only {
            let (approved, note) = self
                .request_credit_approval(chat_session_id, tool_name, &arguments)
                .await?;
            if !approved {
                return match note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(reason) => Err(format!(
                        "User declined Kling '{tool_name}' request (0 credits spent): {reason}"
                    )),
                    None => Err(format!(
                        "User declined Kling '{tool_name}' request (0 credits spent)."
                    )),
                };
            }
        }
        let client = http_client()?;
        let mut token = self.fresh_access_token(&client).await?;
        let mut outcome = call_tool(&client, &token, tool_name, arguments.clone()).await?;
        if outcome.unauthorized {
            token = self.force_refresh_access_token(&client).await?;
            outcome = call_tool(&client, &token, tool_name, arguments).await?;
        }
        if outcome.is_error {
            return Err(outcome.text);
        }
        if !read_only {
            if let Some(gen_id) = extract_generation_id(&outcome.text) {
                self.spawn_job_watcher(
                    chat_session_id.to_owned(),
                    gen_id.clone(),
                    tool_name.to_owned(),
                );
                let svc = Arc::clone(self);
                tokio::spawn(async move {
                    let _ = svc.refresh_from_mcp().await;
                });
                return Ok(format!(
                    "{}\n\n[Mesa: watching Kling job {gen_id} in the background; finished assets will auto-download into /workspace/.mesa/kling/ and wake this chat.]",
                    outcome.text
                ));
            }
        }
        Ok(outcome.text)
    }

    /// Upload a confined workspace file via Kling's official `file_upload` flow.
    pub async fn upload_workspace_file(&self, raw_path: &str) -> Result<String, String> {
        if !self.is_oauth_connected() {
            return Err(
                "Kling MCP is not authorized yet — tap Connect Kling MCP in Mesa's MCP menu."
                    .to_owned(),
            );
        }
        let host_path = self.confine_workspace_path(raw_path)?;
        let client = http_client()?;
        let token = self.fresh_access_token(&client).await?;
        let url = upload_local_file(&client, &token, &host_path).await?;
        let payload = json!({
            "url": url,
            "source_path": raw_path,
        });
        Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
    }

    /// Download a Kling output asset into `/workspace/.mesa/kling/` (or confined target path).
    pub async fn download_to_workspace(
        &self,
        url: &str,
        stem: Option<&str>,
    ) -> Result<String, String> {
        let client = http_client()?;
        let dest_dir = self.workspace_root.join(".mesa").join("kling");
        let name = stem
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("kling_{}", now_ms()));
        let saved = download_asset(&client, url, &dest_dir, &name).await?;
        let guest = self.to_guest_path(&saved);
        let payload = json!({
            "path": guest,
            "url": url,
        });
        Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
    }

    /// Revoke OAuth tokens and clear all cached state on sign-out.
    pub fn sign_out(self: &Arc<Self>) -> KlingStatus {
        let old_tokens = self
            .tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(tokens) = old_tokens {
            tokio::spawn(async move {
                if let Ok(client) = http_client() {
                    oauth::revoke_tokens(&client, &tokens).await;
                }
            });
        }
        self.upstream_tools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let json = String::new();
        let _ = self.asks_tx.send(KlingAsk::SaveTokens { json });
        self.clear_session()
    }

    /// Apply one non-secret status JSON payload reported by Android `KlingSheet`.
    pub fn apply_status_json(&self, payload: &str) -> KlingStatus {
        let parsed: StatusUpdate = match serde_json::from_str(payload) {
            Ok(update) => update,
            Err(err) => {
                log::warn!("ignoring malformed Kling status payload: {err}");
                return self.status();
            }
        };
        let route_count = self
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len() as u32;
        let oauth_connected = self.is_oauth_connected();
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(signed_in) = parsed.signed_in {
            status.signed_in = signed_in || oauth_connected;
        }
        if let Some(needs_attention) = parsed.needs_attention {
            status.needs_attention = needs_attention && !oauth_connected;
        }
        if !oauth_connected {
            if let Some(plan) = parsed.plan {
                status.plan = clamp_text(&plan, 64);
            }
            if parsed.clear_credits {
                status.credits_remaining = None;
            } else if let Some(credits) = parsed.credits_remaining {
                status.credits_remaining = Some(credits);
            }
            if let Some(summary) = parsed.quota_summary {
                status.quota_summary = clamp_text(&summary, 160);
            }
            if let Some(label) = parsed.account_label {
                status.account_label = clamp_text(&label, 64);
            }
            if let Some(detail) = parsed.detail {
                status.detail = clamp_text(&detail, 200);
            }
        }
        status.oauth_connected = oauth_connected;
        status.captured_routes = route_count;
        status.updated_at_ms = now_ms();
        status.clone()
    }

    /// Record one or more sanitized `kling.ai` routes reported by `KlingSheet`.
    pub fn record_trace_json(&self, payload: &str) -> KlingStatus {
        let value: Value = match serde_json::from_str(payload) {
            Ok(value) => value,
            Err(err) => {
                log::warn!("ignoring malformed Kling trace payload: {err}");
                return self.status();
            }
        };
        let incoming: Vec<KlingRouteRecord> = match value {
            Value::Array(_) => serde_json::from_value(value).unwrap_or_default(),
            Value::Object(_) => serde_json::from_value::<KlingRouteRecord>(value)
                .ok()
                .into_iter()
                .collect(),
            _ => Vec::new(),
        };
        if incoming.is_empty() {
            return self.status();
        }
        let now = now_ms();
        let route_count = {
            let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
            for raw in incoming {
                let Some((key, clean)) = sanitize_route(raw, now) else {
                    continue;
                };
                if let Some(existing) = routes.get_mut(&key) {
                    existing.status = clean.status;
                    existing.hits = existing.hits.saturating_add(1);
                    existing.last_seen_ms = now;
                    for query_key in clean.query_keys {
                        if existing.query_keys.len() < MAX_QUERY_KEYS
                            && !existing.query_keys.contains(&query_key)
                        {
                            existing.query_keys.push(query_key);
                        }
                    }
                    if !clean.request_shape.is_null() {
                        existing.request_shape = clean.request_shape;
                    }
                    if !clean.response_shape.is_null() {
                        existing.response_shape = clean.response_shape;
                    }
                } else if routes.len() < MAX_ROUTES {
                    routes.insert(key, clean);
                }
            }
            routes.len() as u32
        };
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        status.captured_routes = route_count;
        status.updated_at_ms = now;
        status.clone()
    }

    /// Clear session and quota state after the user signs out in the MCP menu.
    pub fn clear_session(&self) -> KlingStatus {
        let mut routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        routes.clear();
        drop(routes);
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        *status = KlingStatus {
            detail: "Signed out".to_owned(),
            updated_at_ms: now_ms(),
            ..KlingStatus::default()
        };
        status.clone()
    }

    /// Compact list of observed sanitized route headers for diagnostics.
    pub fn route_summaries(&self) -> Vec<String> {
        let routes = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        routes
            .values()
            .map(|route| {
                format!(
                    "{} https://{}{} (HTTP {}, {}x)",
                    route.method, route.host, route.path, route.status, route.hits
                )
            })
            .collect()
    }

    /// Export sanitized status + route discovery trace to `<root>/.mesa/kling/routes-trace.json`.
    pub fn export_trace(&self, root_dir: &Path) -> Result<PathBuf, String> {
        let status = self.status();
        let routes: Vec<KlingRouteRecord> = self
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        let export = TraceExport { status, routes };
        let body = serde_json::to_string_pretty(&export)
            .map_err(|err| format!("failed to serialize Kling trace: {err}"))?;
        let dir = root_dir.join(".mesa").join("kling");
        fs::create_dir_all(&dir).map_err(|err| format!("mkdir {}: {err}", dir.display()))?;
        let path = dir.join("routes-trace.json");
        let tmp = dir.join(".routes-trace.json.tmp");
        fs::write(&tmp, body).map_err(|err| format!("write {}: {err}", tmp.display()))?;
        fs::rename(&tmp, &path).map_err(|err| format!("publish {}: {err}", path.display()))?;
        Ok(path)
    }

    /// Build a live MCP probe result for the MCP Servers sheet's Test button.
    pub fn probe(&self, server: &McpServerConfig) -> McpTestResult {
        let status = self.status();
        let upstream_count = self.cached_upstream_tools().len() as u32;
        let count = mcp::helper_tool_count() + upstream_count;
        let ok = status.oauth_connected && !status.needs_attention;
        let state = if status.oauth_connected {
            match status.credits_remaining {
                Some(credits) if !status.plan.is_empty() => {
                    format!("MCP connected ({}) · {credits} cr", status.plan)
                }
                Some(credits) => format!("MCP connected · {credits} cr"),
                None if !status.plan.is_empty() => format!("MCP connected ({})", status.plan),
                None => "MCP connected".to_owned(),
            }
        } else if status.signed_in {
            "Web signed in — tap Connect Kling MCP to authorize tools".to_owned()
        } else {
            "Not connected — tap Connect Kling MCP in MCP menu".to_owned()
        };
        McpTestResult {
            server_id: server.id.clone(),
            ok,
            tool_count: count,
            detail: format!("{count} tools · {state}"),
        }
    }

    async fn request_credit_approval(
        &self,
        chat_session_id: &str,
        tool_name: &str,
        arguments: &Value,
    ) -> Result<(bool, Option<String>), String> {
        let status = self.status();
        let balance = match status.credits_remaining {
            Some(cr) if !status.plan.is_empty() => format!("{cr} cr left · {}", status.plan),
            Some(cr) => format!("{cr} cr left"),
            None if !status.plan.is_empty() => status.plan.clone(),
            None => "consumer credits".to_owned(),
        };
        let summary = format!("Spend Kling credits? ({balance})");
        let target = format_approval_target(tool_name, arguments);
        let preview = serde_json::to_string_pretty(arguments)
            .unwrap_or_else(|_| arguments.to_string())
            .chars()
            .take(1600)
            .collect();
        let (tx, rx) = oneshot::channel();
        self.asks_tx
            .send(KlingAsk::Approve {
                chat_session_id: chat_session_id.to_owned(),
                tool_name: tool_name.to_owned(),
                summary,
                target,
                preview,
                reply: tx,
            })
            .map_err(|_| "Mesa approval UI is unavailable".to_owned())?;
        let cancelled = "Kling approval prompt was cancelled";
        rx.await.map_err(|_| cancelled.to_owned())
    }

    fn spawn_job_watcher(
        self: &Arc<Self>,
        chat_session_id: String,
        generation_id: String,
        tool_name: String,
    ) {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(client) = http_client() else {
                return;
            };
            for _ in 0..JOB_MAX_POLLS {
                tokio::time::sleep(JOB_POLL_INTERVAL).await;
                let Ok(token) = service.fresh_access_token(&client).await else {
                    continue;
                };
                let args = json!({ "generationId": generation_id });
                let Ok(outcome) = call_tool(&client, &token, "query_tasks", args).await else {
                    continue;
                };
                if outcome.is_error {
                    continue;
                }
                match parse_poll_outcome(&outcome.text) {
                    PollOutcome::Pending(_) => continue,
                    PollOutcome::Failed(reason) => {
                        let _ = service.asks_tx.send(KlingAsk::JobFinished {
                            chat_session_id,
                            generation_id,
                            tool_name,
                            saved_paths: Vec::new(),
                            error: Some(reason),
                        });
                        return;
                    }
                    PollOutcome::Completed(urls) => {
                        let dest_dir = service.workspace_root.join(".mesa").join("kling");
                        let mut saved = Vec::new();
                        for (idx, url) in urls.iter().enumerate() {
                            let stem = if urls.len() == 1 {
                                format!("kling_{generation_id}")
                            } else {
                                format!("kling_{generation_id}_{}", idx + 1)
                            };
                            if let Ok(path) = download_asset(&client, url, &dest_dir, &stem).await {
                                saved.push(service.to_guest_path(&path));
                            }
                        }
                        let _ = service.refresh_from_mcp().await;
                        let _ = service.asks_tx.send(KlingAsk::JobFinished {
                            chat_session_id,
                            generation_id,
                            tool_name,
                            saved_paths: saved,
                            error: None,
                        });
                        return;
                    }
                }
            }
            let msg = "Timed out after 15 minutes — call query_tasks to check again";
            let _ = service.asks_tx.send(KlingAsk::JobFinished {
                chat_session_id,
                generation_id,
                tool_name,
                saved_paths: Vec::new(),
                error: Some(msg.to_owned()),
            });
        });
    }

    async fn fresh_access_token(&self, client: &reqwest::Client) -> Result<String, String> {
        let current = self
            .tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| "Kling OAuth not connected".to_owned())?;
        if !current.needs_refresh(now_ms()) {
            return Ok(current.access_token);
        }
        self.force_refresh_access_token(client).await
    }

    async fn force_refresh_access_token(&self, client: &reqwest::Client) -> Result<String, String> {
        let current = self
            .tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| "Kling OAuth not connected".to_owned())?;
        let refreshed = oauth::refresh_tokens(client, &current).await?;
        let access = refreshed.access_token.clone();
        self.store_tokens(refreshed);
        Ok(access)
    }

    fn store_tokens(&self, tokens: KlingOAuthTokens) {
        let serialized = serde_json::to_string(&tokens).unwrap_or_default();
        *self.tokens.lock().unwrap_or_else(PoisonError::into_inner) = Some(tokens);
        {
            let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            status.oauth_connected = true;
            status.signed_in = true;
            status.needs_attention = false;
            status.updated_at_ms = now_ms();
        }
        if !serialized.is_empty() {
            let _ = self.asks_tx.send(KlingAsk::SaveTokens { json: serialized });
        }
    }

    fn send_notice(&self, ok: bool, text: impl Into<String>) {
        let _ = self.asks_tx.send(KlingAsk::Notice {
            ok,
            text: text.into(),
        });
    }

    fn confine_workspace_path(&self, raw: &str) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        let rel = trimmed
            .strip_prefix("/workspace/")
            .or_else(|| trimmed.strip_prefix("./"))
            .unwrap_or(trimmed);
        if rel.is_empty() || Path::new(rel).is_absolute() {
            return Err("path must be inside /workspace/".to_owned());
        }
        let mut clean = PathBuf::new();
        for comp in Path::new(rel).components() {
            match comp {
                Component::Normal(part) => clean.push(part),
                Component::CurDir => {}
                _ => return Err("path traversal outside /workspace/ is not allowed".to_owned()),
            }
        }
        Ok(self.workspace_root.join(clean))
    }

    fn to_guest_path(&self, host_path: &Path) -> String {
        host_path
            .strip_prefix(&self.workspace_root)
            .map(|rel| format!("/workspace/{}", rel.display()))
            .unwrap_or_else(|_| host_path.display().to_string())
    }
}

fn format_approval_target(tool_name: &str, args: &Value) -> String {
    let mut parts = vec![tool_name.to_owned()];
    let nested = args.get("arguments");
    let lookup = |keys: &[&str]| -> Option<&Value> {
        for key in keys {
            if let Some(val) = args.get(*key) {
                return Some(val);
            }
            if let Some(val) = nested.and_then(|obj| obj.get(*key)) {
                return Some(val);
            }
        }
        None
    };
    let as_text = |val: &Value| -> Option<String> {
        match val {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    };
    if let Some(model) = lookup(&["model"]).and_then(as_text) {
        parts.push(model);
    }
    if let Some(dur) = lookup(&["duration"]).and_then(as_text) {
        let label = if dur.ends_with('s') {
            dur
        } else {
            format!("{dur}s")
        };
        parts.push(label);
    }
    if let Some(res) = lookup(&["resolution", "img_resolution"]).and_then(as_text) {
        parts.push(res);
    }
    if let Some(ratio) = lookup(&["aspect_ratio", "aspectRatio"]).and_then(as_text) {
        parts.push(ratio);
    }
    if let Some(qual) = lookup(&["quality", "mode"]).and_then(as_text) {
        parts.push(qual);
    }
    if let Some(cnt) = lookup(&["imageCount", "image_count"]).and_then(as_text) {
        if cnt != "1" {
            parts.push(format!("x{cnt}"));
        }
    }
    parts.join(" · ")
}

fn sanitize_route(raw: KlingRouteRecord, now: u64) -> Option<(String, KlingRouteRecord)> {
    let method = raw.method.trim().to_ascii_uppercase();
    if method.is_empty() || method.len() > 16 {
        return None;
    }
    let host = raw.host.trim().to_ascii_lowercase();
    if host.is_empty() || (!host.ends_with("klingai.com") && !host.ends_with("kling.ai")) {
        return None;
    }
    let path = clamp_text(raw.path.trim(), 240);
    if !path.starts_with('/') {
        return None;
    }
    let mut query_keys: Vec<String> = Vec::new();
    for key in raw.query_keys {
        let clean = clamp_text(key.trim(), 64);
        if clean.is_empty() || query_keys.contains(&clean) {
            continue;
        }
        if query_keys.len() == MAX_QUERY_KEYS {
            break;
        }
        query_keys.push(clean);
    }
    let record = KlingRouteRecord {
        method: method.clone(),
        host: host.clone(),
        path: path.clone(),
        query_keys,
        status: raw.status,
        request_shape: sanitize_value(&raw.request_shape, 0),
        response_shape: sanitize_value(&raw.response_shape, 0),
        hits: raw.hits.max(1),
        last_seen_ms: now,
    };
    Some((format!("{method} {host}{path}"), record))
}

fn sanitize_value(value: &Value, depth: usize) -> Value {
    if depth >= MAX_SHAPE_DEPTH {
        return Value::String("<depth>".to_owned());
    }
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(text) => {
            if text.chars().count() > MAX_SHAPE_STR_CHARS {
                Value::String(format!("<string:{}>", text.len()))
            } else {
                Value::String(text.clone())
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .take(MAX_SHAPE_ARRAY)
                .map(|item| sanitize_value(item, depth + 1))
                .collect(),
        ),
        Value::Object(map) => {
            let mut clean = Map::new();
            for (key, val) in map.iter().take(MAX_SHAPE_KEYS) {
                if is_secret_key(key) {
                    clean.insert(key.clone(), Value::String("<redacted>".to_owned()));
                } else {
                    clean.insert(key.clone(), sanitize_value(val, depth + 1));
                }
            }
            Value::Object(clean)
        }
    }
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_KEY_FRAGMENTS
        .iter()
        .any(|fragment| lower.contains(fragment))
}

fn clamp_text(text: &str, max_chars: usize) -> String {
    text.trim().chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mesa_proto::{McpServerConfig, KLING_SERVER_ID};
    use serde_json::json;

    use super::{KlingAsk, KlingService};

    #[tokio::test]
    async fn credit_spending_calls_always_ask_and_respect_deny() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svc = Arc::new(KlingService::new(dir.path().to_path_buf()));
        svc.load_tokens_json(
            r#"{"client_id":"c1","access_token":"tok","refresh_token":"ref","expires_at_ms":0}"#,
        );
        let mut asks = svc.take_asks().expect("asks");
        let svc_call = Arc::clone(&svc);
        let call = tokio::spawn(async move {
            let args = json!({
                "model": "kling-video-v4_5_preview",
                "arguments": {
                    "prompt": "ocean waves",
                    "duration": "10",
                    "resolution": "1080p",
                    "aspect_ratio": "16:9",
                },
            });
            svc_call.call_upstream("ses_1", "text_to_video", args).await
        });
        let ask = asks.recv().await.expect("approval request");
        match ask {
            KlingAsk::Approve {
                chat_session_id,
                tool_name,
                target,
                reply,
                ..
            } => {
                assert_eq!(chat_session_id, "ses_1");
                assert_eq!(tool_name, "text_to_video");
                assert!(target.contains("kling-video-v4_5_preview"));
                assert!(target.contains("10s"));
                assert!(target.contains("1080p"));
                assert!(target.contains("16:9"));
                let _ = reply.send((false, Some("use 5s".to_owned())));
            }
            _ => panic!("expected KlingAsk::Approve"),
        }
        let err = call.await.expect("join").expect_err("denied");
        assert!(err.contains("0 credits spent"));
        assert!(err.contains("use 5s"));
    }

    #[test]
    fn status_and_trace_sanitize_secrets_and_export() {
        let dir = tempfile::tempdir().expect("tempdir");
        let svc = KlingService::new(dir.path().to_path_buf());
        let status = svc.apply_status_json(
            r#"{"signed_in":true,"plan":"Pro","credits_remaining":2040,"quota_summary":"2040 / 3000","detail":"OK"}"#,
        );
        assert!(status.signed_in);
        assert_eq!(status.plan, "Pro");
        assert_eq!(status.credits_remaining, Some(2040));
        assert_eq!(status.badge(), "2040 cr");

        let status = svc.record_trace_json(
            &json!({
                "method": "get",
                "host": "kling.ai",
                "path": "/api/account/point",
                "query_keys": ["lang"],
                "status": 200,
                "request_shape": { "authToken": "super-secret", "page": 1 },
                "response_shape": {
                    "data": {
                        "total": 2040,
                        "userEmail": "me@example.com",
                        "nested": { "session_id": "abc" }
                    }
                }
            })
            .to_string(),
        );
        assert_eq!(status.captured_routes, 1);

        let path = svc.export_trace(dir.path()).expect("export");
        let text = std::fs::read_to_string(path).expect("read trace");
        assert!(!text.contains("super-secret"));
        assert!(!text.contains("me@example.com"));
        assert!(text.contains("<redacted>"));

        let server = McpServerConfig {
            id: KLING_SERVER_ID.to_owned(),
            name: "mesa-kling".to_owned(),
            builtin: true,
            ..McpServerConfig::default()
        };
        let probe = svc.probe(&server);
        assert!(!probe.ok);
        svc.load_tokens_json(r#"{"client_id":"c1","access_token":"tok"}"#);
        let probe = svc.probe(&server);
        assert!(probe.ok);
    }
}
