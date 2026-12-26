//! Built-in Kling AI consumer session state, sanitized route diagnostics and MCP server.
//!
//! No cookies, tokens or raw credentials ever cross the Kotlin↔Rust boundary:
//! Android's isolated `KlingSheet` WebView owns the session cookies and reports
//! only non-secret quota metadata plus redacted endpoint schemas for Phase-2
//! adapter verification.

pub mod mcp;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use mesa_core::now_ms;
use mesa_proto::{KlingStatus, McpServerConfig, McpTestResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Maximum distinct sanitized routes retained in memory during diagnostics.
const MAX_ROUTES: usize = 128;
/// Maximum query parameter keys kept per route.
const MAX_QUERY_KEYS: usize = 32;
/// Maximum recursion depth for sanitized JSON shape snapshots.
const MAX_SHAPE_DEPTH: usize = 6;
/// Maximum array elements sampled in one JSON shape snapshot.
const MAX_SHAPE_ARRAY: usize = 4;
/// Maximum keys retained per JSON object in one shape snapshot.
const MAX_SHAPE_KEYS: usize = 32;
/// Maximum string sample length retained in one shape snapshot.
const MAX_SHAPE_STR_CHARS: usize = 120;

/// Lowercase key fragments whose values are always redacted in route traces.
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

/// One sanitized `klingai.com` network route observed inside `KlingSheet`.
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

/// Incoming non-secret status update from `KlingSheet.kt`.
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

/// Persisted Phase-1 diagnostics bundle written by [`KlingService::export_trace`].
#[derive(Debug, Clone, Serialize)]
struct TraceExport {
    status: KlingStatus,
    routes: Vec<KlingRouteRecord>,
}

/// Process-wide non-secret Kling state shared between JNI, the session actor and MCP.
#[derive(Debug, Default)]
pub struct KlingService {
    status: Mutex<KlingStatus>,
    routes: Mutex<BTreeMap<String, KlingRouteRecord>>,
}

impl KlingService {
    /// Create a fresh, signed-out Kling service.
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of the latest non-secret Kling session & consumer quota state.
    pub fn status(&self) -> KlingStatus {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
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
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(signed_in) = parsed.signed_in {
            status.signed_in = signed_in;
        }
        if let Some(needs_attention) = parsed.needs_attention {
            status.needs_attention = needs_attention;
        }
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
        status.captured_routes = route_count;
        status.updated_at_ms = now_ms();
        status.clone()
    }

    /// Record one or more sanitized `klingai.com` routes reported by `KlingSheet`.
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

    /// Compact list of observed sanitized route headers for `kling_capabilities`.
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

    /// Export the sanitized status + route discovery trace to `<root>/.mesa/kling/routes-trace.json`.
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
        fs::create_dir_all(&dir)
            .map_err(|err| format!("cannot create {}: {err}", dir.display()))?;
        let path = dir.join("routes-trace.json");
        let tmp = dir.join(".routes-trace.json.tmp");
        fs::write(&tmp, body).map_err(|err| format!("cannot write {}: {err}", tmp.display()))?;
        fs::rename(&tmp, &path)
            .map_err(|err| format!("cannot publish {}: {err}", path.display()))?;
        Ok(path)
    }

    /// Build a live MCP probe result for the MCP Servers sheet's Test button.
    pub fn probe(&self, server: &McpServerConfig) -> McpTestResult {
        let status = self.status();
        let count = mcp::tool_count();
        let ok = status.signed_in && !status.needs_attention;
        let state = if status.needs_attention {
            "Needs sign-in or verification (tap Open Kling)".to_owned()
        } else if status.signed_in {
            match status.credits_remaining {
                Some(credits) if !status.plan.is_empty() => {
                    format!("Signed in ({}) · {credits} cr", status.plan)
                }
                Some(credits) => format!("Signed in · {credits} cr"),
                None if !status.plan.is_empty() => format!("Signed in ({})", status.plan),
                None => "Signed in".to_owned(),
            }
        } else {
            "Not signed in (tap Open Kling in MCP menu)".to_owned()
        };
        McpTestResult {
            server_id: server.id.clone(),
            ok,
            tool_count: count,
            detail: format!("{count} tools · {state}"),
        }
    }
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

/// Recursively scrub secret keys, bound lengths and keep only compact structure.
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
    use mesa_proto::{McpServerConfig, KLING_SERVER_ID};
    use serde_json::json;

    use super::KlingService;

    #[test]
    fn status_and_trace_sanitize_secrets_and_export() {
        let svc = KlingService::new();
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
                "host": "api-app-global.klingai.com",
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
        assert_eq!(svc.route_summaries().len(), 1);

        // Non-Kling hosts are dropped.
        let status = svc.record_trace_json(
            &json!({
                "method": "GET",
                "host": "example.com",
                "path": "/api/ignored",
                "status": 200
            })
            .to_string(),
        );
        assert_eq!(status.captured_routes, 1);

        let dir = tempfile::tempdir().expect("tempdir");
        let path = svc.export_trace(dir.path()).expect("export");
        let text = std::fs::read_to_string(path).expect("read trace");
        assert!(!text.contains("super-secret"));
        assert!(!text.contains("me@example.com"));
        assert!(text.contains("<redacted>"));
        assert!(text.contains("/api/account/point"));

        let server = McpServerConfig {
            id: KLING_SERVER_ID.to_owned(),
            name: "mesa-kling".to_owned(),
            builtin: true,
            ..McpServerConfig::default()
        };
        let probe = svc.probe(&server);
        assert!(probe.ok);
        assert_eq!(probe.tool_count, 2);
        assert!(probe.detail.contains("2040 cr"));

        let cleared = svc.clear_session();
        assert!(!cleared.signed_in);
        assert_eq!(cleared.captured_routes, 0);
    }
}
