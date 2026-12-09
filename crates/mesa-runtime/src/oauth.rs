//! Google OAuth token handling for Gemini.
//!
//! The host performs the interactive PKCE flow and writes the resulting token
//! JSON into the AndroidKeyStore-backed vault. This module only reads that
//! non-UI data, refreshes expired access tokens and hands a bearer token to the
//! generation engine. Token values are never logged or put in a frame.

use serde::{Deserialize, Serialize};

use mesa_core::now_ms;

use crate::shared::Shared;

const TOKEN_ID: &str = "gemini_oauth";
const CLIENT_ID: &str = "gemini_oauth_client";
const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
/// Refresh this many milliseconds before the recorded expiry.
const REFRESH_SKEW_MS: u64 = 60_000;

/// Deliberately has no `Debug`: these fields are secrets.
#[derive(Clone, Deserialize, Serialize)]
pub struct GoogleTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_ms: u64,
    pub email: String,
}

/// Non-confidential installed-app OAuth client settings injected by the host.
#[derive(Clone, Deserialize)]
struct GoogleClient {
    client_id: String,
    client_secret: String,
    project: String,
}

/// Best-effort signed-in account label for the UI (never a token).
pub fn signed_in_email(shared: &Shared) -> Option<String> {
    let json = shared.provider_key(TOKEN_ID)?;
    let tokens: GoogleTokens = serde_json::from_str(&json).ok()?;
    if tokens.email.trim().is_empty() {
        None
    } else {
        Some(tokens.email)
    }
}

/// True when the access token is expired or about to expire.
fn needs_refresh(expires_at_ms: u64, now: u64) -> bool {
    expires_at_ms <= now.saturating_add(REFRESH_SKEW_MS)
}

fn client_settings(shared: &Shared) -> Option<GoogleClient> {
    let json = shared.provider_key(CLIENT_ID)?;
    serde_json::from_str(&json).ok()
}

/// Return a usable bearer token plus the optional Cloud project id.
///
/// On expiry a refresh is performed with the stored refresh token; the result
/// is written back to the vault so the next generation does not refresh again.
pub async fn google_bearer(
    client: &reqwest::Client,
    shared: &Shared,
) -> Result<(String, Option<String>), String> {
    let json = shared
        .provider_key(TOKEN_ID)
        .ok_or_else(|| "Google sign-in required — sign in with Google".to_owned())?;
    let mut tokens: GoogleTokens = serde_json::from_str(&json)
        .map_err(|_| "Google sign-in expired — sign in again".to_owned())?;
    let settings = client_settings(shared);
    let now = now_ms();
    if needs_refresh(tokens.expires_at_ms, now) {
        let config = settings
            .clone()
            .ok_or_else(|| "Google sign-in is not configured in this build".to_owned())?;
        let form = [
            ("client_id", config.client_id),
            ("client_secret", config.client_secret),
            ("refresh_token", tokens.refresh_token.clone()),
            ("grant_type", "refresh_token".to_owned()),
        ];
        let response = client
            .post(TOKEN_ENDPOINT)
            .form(&form)
            .send()
            .await
            .map_err(|err| err.without_url().to_string())?;
        let code = response.status().as_u16();
        if !response.status().is_success() {
            return Err(format!(
                "Google sign-in expired — sign in again (HTTP {code})"
            ));
        }
        let refreshed: RefreshResponse = response
            .json()
            .await
            .map_err(|err| err.without_url().to_string())?;
        tokens.access_token = refreshed.access_token;
        if !refreshed.refresh_token.is_empty() {
            tokens.refresh_token = refreshed.refresh_token;
        }
        tokens.expires_at_ms = now.saturating_add(
            refreshed
                .expires_in
                .saturating_mul(1_000)
                .min(u64::MAX - now),
        );
        let updated = serde_json::to_string(&tokens)
            .map_err(|_| "Google sign-in token could not be stored".to_owned())?;
        shared.set_provider_key(TOKEN_ID, &updated);
        if let Err(err) = shared.transport.persist_provider_key(TOKEN_ID, &updated) {
            log::error!("Google token persistence failed: {err}");
        }
    }
    let project = settings
        .map(|config| config.project)
        .filter(|project| !project.is_empty());
    Ok((tokens.access_token, project))
}

/// Minimal shape of a successful Google token refresh response.
#[derive(Deserialize)]
struct RefreshResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    expires_in: u64,
}

#[cfg(test)]
mod tests {
    use super::{needs_refresh, GoogleTokens};

    #[test]
    fn refreshes_only_inside_the_expiry_window() {
        let now = 1_700_000_000_000;
        assert!(needs_refresh(now + 59_999, now));
        assert!(needs_refresh(now, now));
        assert!(!needs_refresh(now + 60_001, now));
    }

    #[test]
    fn token_json_round_trips_with_fake_values() {
        let tokens = GoogleTokens {
            access_token: "fake-access".to_owned(),
            refresh_token: "fake-refresh".to_owned(),
            expires_at_ms: 1_700_000_060_000,
            email: "user@example.test".to_owned(),
        };
        let json = serde_json::to_string(&tokens).expect("encode");
        let decoded: GoogleTokens = serde_json::from_str(&json).expect("decode");
        assert_eq!(decoded.access_token, "fake-access");
        assert_eq!(decoded.refresh_token, "fake-refresh");
        assert_eq!(decoded.expires_at_ms, tokens.expires_at_ms);
        assert_eq!(decoded.email, "user@example.test");
    }
}
