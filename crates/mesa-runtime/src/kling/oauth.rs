//! Official Kling AI OAuth 2.1 (RFC 7591 DCR + PKCE S256) client.
//!
//! Connects Mesa directly to Kling's official Streamable HTTP MCP endpoint
//! (`https://kling.ai/mcp`) using the user's consumer subscription credits.
//! Tokens are serialized as JSON only into Android's encrypted `ProviderKeyStore`
//! under [`OAUTH_VAULT_SLOT`] and never written to SQLite or logged.

use std::io::Read as _;
use std::net::Ipv4Addr;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use mesa_core::now_ms;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Encrypted AndroidKeyStore vault slot holding serialized [`KlingOAuthTokens`].
pub const OAUTH_VAULT_SLOT: &str = "mcp_secret:kling_oauth";

/// Official Kling AI remote Streamable HTTP MCP resource endpoint.
pub const MCP_URL: &str = "https://kling.ai/mcp";

const REGISTER_URL: &str = "https://kling.ai/auth/register";
const AUTHORIZE_URL: &str = "https://kling.ai/auth/authorize";
const TOKEN_URL: &str = "https://kling.ai/auth/token";
const REVOKE_URL: &str = "https://kling.ai/auth/revoke";
const DEFAULT_SCOPE: &str = "generation.create generation.read account.credit.read";

/// Refresh tokens 2 minutes before expiry so in-flight calls rarely hit 401.
const EXPIRY_BUFFER_MS: u64 = 120_000;
/// Maximum time waiting for the user to tap Authorize in `KlingSheet`.
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// Persisted OAuth 2.1 credential bundle stored only in AndroidKeyStore.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KlingOAuthTokens {
    pub client_id: String,
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub expires_at_ms: u64,
    #[serde(default)]
    pub resource: String,
}

impl KlingOAuthTokens {
    /// True when the bundle contains a non-empty access token.
    pub fn has_access(&self) -> bool {
        !self.access_token.trim().is_empty()
    }

    /// True when the access token is expired or within [`EXPIRY_BUFFER_MS`] of expiring.
    pub fn needs_refresh(&self, current_ms: u64) -> bool {
        self.expires_at_ms > 0 && current_ms.saturating_add(EXPIRY_BUFFER_MS) >= self.expires_at_ms
    }

    /// Effective MCP resource URL (defaults to [`MCP_URL`]).
    pub fn mcp_url(&self) -> &str {
        if self.resource.trim().is_empty() {
            MCP_URL
        } else {
            self.resource.trim()
        }
    }
}

/// Active loopback OAuth 2.1 PKCE handshake awaiting browser redirect.
pub struct PendingOAuth {
    pub authorize_url: String,
    listener: TcpListener,
    client_id: String,
    redirect_uri: String,
    verifier: String,
    state: String,
}

#[derive(Deserialize)]
struct RegisterResponse {
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    expires_in: u64,
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

/// Start dynamic client registration + loopback callback listener + PKCE challenge.
pub async fn start_flow(client: &Client) -> Result<PendingOAuth, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|err| format!("cannot bind Kling OAuth callback: {err}"))?;
    let port = listener
        .local_addr()
        .map_err(|err| format!("cannot read Kling OAuth port: {err}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let client_id = register_client(client, &redirect_uri).await?;
    let verifier = random_base64url(32);
    let challenge = pkce_challenge(&verifier);
    let state = random_base64url(16);
    let authorize_url = build_authorize_url(&client_id, &redirect_uri, &challenge, &state)?;
    Ok(PendingOAuth {
        authorize_url,
        listener,
        client_id,
        redirect_uri,
        verifier,
        state,
    })
}

/// Wait for the loopback redirect from `KlingSheet` and exchange the code for tokens.
pub async fn finish_flow(
    pending: PendingOAuth,
    client: &Client,
) -> Result<KlingOAuthTokens, String> {
    let code = tokio::time::timeout(
        CALLBACK_TIMEOUT,
        accept_callback(&pending.listener, &pending.state),
    )
    .await
    .map_err(|_| "Kling OAuth timed out after 5 minutes".to_owned())??;
    exchange_code(
        client,
        &pending.client_id,
        &code,
        &pending.verifier,
        &pending.redirect_uri,
    )
    .await
}

/// Refresh an expired access token using its saved `refresh_token`.
pub async fn refresh_tokens(
    client: &Client,
    current: &KlingOAuthTokens,
) -> Result<KlingOAuthTokens, String> {
    if current.refresh_token.trim().is_empty() || current.client_id.trim().is_empty() {
        return Err("Kling OAuth session expired — reconnect in Mesa's MCP menu".to_owned());
    }
    let resource = current.mcp_url();
    let params = [
        ("grant_type", "refresh_token"),
        ("client_id", current.client_id.as_str()),
        ("refresh_token", current.refresh_token.as_str()),
        ("resource", resource),
    ];
    let response = client
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|err| format!("Kling token refresh failed: {err}"))?;
    let status = response.status();
    let body: TokenResponse = response
        .json()
        .await
        .map_err(|err| format!("Kling token refresh returned invalid JSON: {err}"))?;
    if !status.is_success() || body.access_token.trim().is_empty() {
        let detail = oauth_error_detail(&body.error, &body.error_description, status.as_u16());
        return Err(format!("Kling token refresh rejected: {detail}"));
    }
    let refresh = if body.refresh_token.trim().is_empty() {
        current.refresh_token.clone()
    } else {
        body.refresh_token
    };
    let expires_at_ms = expires_at_from(body.expires_in);
    Ok(KlingOAuthTokens {
        client_id: current.client_id.clone(),
        access_token: body.access_token,
        refresh_token: refresh,
        expires_at_ms,
        resource: resource.to_owned(),
    })
}

/// Best-effort revocation when the user signs out in the MCP menu.
pub async fn revoke_tokens(client: &Client, current: &KlingOAuthTokens) {
    if current.client_id.trim().is_empty() {
        return;
    }
    for token in [&current.refresh_token, &current.access_token] {
        if token.trim().is_empty() {
            continue;
        }
        let params = [
            ("client_id", current.client_id.as_str()),
            ("token", token.as_str()),
        ];
        let _ = client.post(REVOKE_URL).form(&params).send().await;
    }
}

async fn register_client(client: &Client, redirect_uri: &str) -> Result<String, String> {
    let payload = serde_json::json!({
        "client_name": "mesa-kling",
        "application_type": "native",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "scope": DEFAULT_SCOPE,
    });
    let response = client
        .post(REGISTER_URL)
        .json(&payload)
        .send()
        .await
        .map_err(|err| format!("Kling client registration failed: {err}"))?;
    let status = response.status();
    let body: RegisterResponse = response
        .json()
        .await
        .map_err(|err| format!("Kling client registration returned invalid JSON: {err}"))?;
    if !status.is_success() || body.client_id.trim().is_empty() {
        let detail = oauth_error_detail(&body.error, &body.error_description, status.as_u16());
        return Err(format!("Kling client registration rejected: {detail}"));
    }
    Ok(body.client_id)
}

async fn exchange_code(
    client: &Client,
    client_id: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<KlingOAuthTokens, String> {
    let params = [
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
        ("resource", MCP_URL),
    ];
    let response = client
        .post(TOKEN_URL)
        .form(&params)
        .send()
        .await
        .map_err(|err| format!("Kling token exchange failed: {err}"))?;
    let status = response.status();
    let body: TokenResponse = response
        .json()
        .await
        .map_err(|err| format!("Kling token exchange returned invalid JSON: {err}"))?;
    if !status.is_success() || body.access_token.trim().is_empty() {
        let detail = oauth_error_detail(&body.error, &body.error_description, status.as_u16());
        return Err(format!("Kling token exchange rejected: {detail}"));
    }
    Ok(KlingOAuthTokens {
        client_id: client_id.to_owned(),
        access_token: body.access_token,
        refresh_token: body.refresh_token,
        expires_at_ms: expires_at_from(body.expires_in),
        resource: MCP_URL.to_owned(),
    })
}

async fn accept_callback(listener: &TcpListener, expected_state: &str) -> Result<String, String> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|err| format!("Kling OAuth accept failed: {err}"))?;
        let mut buf = vec![0_u8; 8192];
        let read = stream.read(&mut buf).await.unwrap_or(0);
        if read == 0 {
            continue;
        }
        let head = String::from_utf8_lossy(&buf[..read]);
        let Some(target) = parse_http_target(&head) else {
            let _ = write_http_html(&mut stream, 400, "Invalid callback request.").await;
            continue;
        };
        if !target.starts_with("/callback") {
            let _ = write_http_html(&mut stream, 404, "Not found.").await;
            continue;
        }
        match parse_callback_target(target, expected_state) {
            Ok(code) => {
                let _ = write_http_html(
                    &mut stream,
                    200,
                    "Kling AI connected to Mesa! Returning to MCP servers…",
                )
                .await;
                return Ok(code);
            }
            Err(err) => {
                let _ = write_http_html(&mut stream, 400, &err).await;
                return Err(err);
            }
        }
    }
}

async fn write_http_html(
    stream: &mut tokio::net::TcpStream,
    code: u16,
    message: &str,
) -> std::io::Result<()> {
    let reason = if code == 200 { "OK" } else { "Bad Request" };
    let body = format!(
        "<!doctype html><html><meta charset=\"utf-8\">\
         <body style=\"font-family:system-ui;background:#111;color:#eee;\
         display:flex;align-items:center;justify-content:center;min-height:100vh;padding:24px\">\
         <div style=\"text-align:center\"><h2>Kling AI · Mesa</h2><p>{message}</p></div>\
         </body></html>"
    );
    let reply = format!(
        "HTTP/1.1 {code} {reason}\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(reply.as_bytes()).await?;
    stream.shutdown().await
}

fn parse_http_target(request: &str) -> Option<&str> {
    let first_line = request.lines().next()?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next()?;
    if method != "GET" {
        return None;
    }
    parts.next()
}

fn parse_callback_target(target: &str, expected_state: &str) -> Result<String, String> {
    let fake_url = format!("http://127.0.0.1{target}");
    let url = Url::parse(&fake_url).map_err(|_| "invalid Kling OAuth callback URL".to_owned())?;
    let mut code = String::new();
    let mut state = String::new();
    let mut error = String::new();
    let mut desc = String::new();
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => code = v.into_owned(),
            "state" => state = v.into_owned(),
            "error" => error = v.into_owned(),
            "error_description" => desc = v.into_owned(),
            _ => {}
        }
    }
    if !error.is_empty() {
        let detail = oauth_error_detail(&error, &desc, 400);
        return Err(format!("Kling authorization denied: {detail}"));
    }
    if code.trim().is_empty() {
        return Err("Kling OAuth callback missing authorization code".to_owned());
    }
    if state != expected_state {
        return Err("Kling OAuth callback state mismatch".to_owned());
    }
    Ok(code)
}

fn build_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
) -> Result<String, String> {
    let url = Url::parse_with_params(
        AUTHORIZE_URL,
        [
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("state", state),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("scope", DEFAULT_SCOPE),
            ("resource", MCP_URL),
        ],
    )
    .map_err(|err| format!("invalid Kling authorize URL: {err}"))?;
    Ok(url.into())
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn random_base64url(len: usize) -> String {
    let mut bytes = vec![0_u8; len];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        let seed = format!("{:?}-{}", std::time::SystemTime::now(), std::process::id());
        use std::hash::{Hash, Hasher};
        for (idx, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            seed.hash(&mut hasher);
            idx.hash(&mut hasher);
            let word = hasher.finish().to_le_bytes();
            chunk.copy_from_slice(&word[..chunk.len()]);
        }
    }
    URL_SAFE_NO_PAD.encode(bytes)
}

fn expires_at_from(expires_in_secs: u64) -> u64 {
    if expires_in_secs == 0 {
        0
    } else {
        now_ms().saturating_add(expires_in_secs.saturating_mul(1000))
    }
}

fn oauth_error_detail(error: &str, desc: &str, status: u16) -> String {
    match (error.trim(), desc.trim()) {
        ("", "") => format!("HTTP {status}"),
        (err, "") => err.to_owned(),
        ("", detail) => detail.to_owned(),
        (err, detail) => format!("{err}: {detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn authorize_url_and_callback_parsing_work() {
        let url = build_authorize_url("cid_1", "http://127.0.0.1:4242/callback", "ch_1", "st_1")
            .expect("url");
        assert!(url.contains("client_id=cid_1"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("resource=https%3A%2F%2Fkling.ai%2Fmcp"));

        assert_eq!(
            parse_callback_target("/callback?code=abc123&state=st_1", "st_1").expect("code"),
            "abc123"
        );
        assert!(parse_callback_target("/callback?code=abc123&state=wrong", "st_1").is_err());
        assert!(parse_callback_target("/callback?error=access_denied&state=st_1", "st_1").is_err());
    }
}
