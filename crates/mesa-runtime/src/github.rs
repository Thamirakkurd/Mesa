//! GitHub repository browsing and the OAuth device flow, in Rust.
//!
//! The stored token (PAT or device-flow result) lives only in the
//! AndroidKeyStore vault (`git_pat`, shared with PRoot git, the CI watcher
//! and the updater) and is sent only to `api.github.com` (or the OAuth token
//! endpoint). It is never written into a clone URL or `.git/config`.

use std::time::Duration;

use mesa_proto::{GitHubDeviceFlow, GitHubRepo};
use reqwest::Client;
use serde_json::Value;

use crate::provider::extract_error_message;

/// GitHub REST root; the token is attached only for this host.
pub const GITHUB_API: &str = "https://api.github.com";
/// OAuth device-code endpoint.
pub const DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
/// OAuth token endpoint polled after the user approves the device code.
pub const ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
/// Registered Mesa GitHub OAuth app client id. Empty in builds without one:
/// the device-flow button then explains PAT connect instead of failing.
pub const GITHUB_CLIENT_ID: &str = "";
/// Hard ceiling on one GitHub JSON response body.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Device-flow poll budget (about eight minutes at the default interval).
const MAX_TOKEN_POLLS: u32 = 60;

/// Parse the `/user/repos` array (public and private rows share one shape).
pub fn parse_repos(body: &str) -> Result<Vec<GitHubRepo>, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| format!("invalid repo JSON: {err}"))?;
    let array = value
        .as_array()
        .ok_or_else(|| "GitHub repos response is not an array".to_owned())?;
    let mut repos = Vec::new();
    for entry in array {
        let Some(full_name) = entry.get("full_name").and_then(Value::as_str) else {
            continue;
        };
        if full_name.trim().is_empty() || !full_name.contains('/') {
            continue;
        }
        let clone_url = entry
            .get("clone_url")
            .and_then(Value::as_str)
            .filter(|url| !url.trim().is_empty())
            .map_or_else(
                || format!("https://github.com/{full_name}.git"),
                str::to_owned,
            );
        repos.push(GitHubRepo {
            full_name: full_name.to_owned(),
            private: entry
                .get("private")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            default_branch: entry
                .get("default_branch")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_owned(),
            clone_url,
            html_url: entry
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
    }
    Ok(repos)
}

/// Numeric `id` of a release document, used for PATCH upserts.
pub fn parse_release_id(value: &Value) -> Option<u64> {
    value.get("id").and_then(Value::as_u64)
}

/// Browser `html_url` of a release document, when present and non-empty.
pub fn parse_release_html_url(value: &Value) -> Option<String> {
    value
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|url| !url.trim().is_empty())
        .map(str::to_owned)
}

/// Read the `login` field of a `/user` document.
pub fn parse_user_login(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value
        .get("login")
        .and_then(Value::as_str)
        .filter(|login| !login.trim().is_empty())
        .map(str::to_owned)
}

fn github_get(client: &Client, url: &str, token: &str) -> reqwest::RequestBuilder {
    client
        .get(url)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "Mesa")
        .header("authorization", format!("Bearer {token}"))
}

/// Read a bounded JSON body, mapping HTTP failures to the upstream detail.
async fn read_json(response: reqwest::Response, what: &str) -> Result<String, String> {
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|err| format!("{what} request failed: {err}"))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(format!("{what} response exceeds the size limit"));
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if status.is_success() {
        return Ok(text);
    }
    let detail = extract_error_message(&text).unwrap_or_else(|| text.trim().to_owned());
    Err(format!("HTTP {}: {detail}", status.as_u16()))
}

/// The name of the user that the stored token belongs to (`GET /user`).
pub async fn fetch_login(client: &Client, token: &str) -> Result<String, String> {
    let user_url = format!("{GITHUB_API}/user");
    let user_response = github_get(client, &user_url, token)
        .send()
        .await
        .map_err(|err| format!("user request failed: {err}"))?;
    let user_body = read_json(user_response, "/user").await?;
    Ok(parse_user_login(&user_body).unwrap_or_default())
}

/// Fetch `(login, repos)` for the stored token (`GET /user` + `/user/repos`).
pub async fn fetch_repos(
    client: &Client,
    token: &str,
) -> Result<(String, Vec<GitHubRepo>), String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("Connect GitHub first".to_owned());
    }
    let login = fetch_login(client, token).await?;
    let repos_url = format!(
        "{GITHUB_API}/user/repos?affiliation=owner,collaborator,organization_member&sort=updated&per_page=100"
    );
    let repos_response = github_get(client, &repos_url, token)
        .send()
        .await
        .map_err(|err| format!("repos request failed: {err}"))?;
    let repos_body = read_json(repos_response, "/user/repos").await?;
    let repos = parse_repos(&repos_body)?;
    Ok((login, repos))
}

/// Request a device code; the token exchange happens in [`poll_device_token`].
pub async fn request_device_code(
    client: &Client,
) -> Result<(GitHubDeviceFlow, String, u64), String> {
    if GITHUB_CLIENT_ID.trim().is_empty() {
        return Err(
            "Device flow needs a registered GitHub OAuth app in this build; connect with a PAT instead"
                .to_owned(),
        );
    }
    let response = client
        .post(DEVICE_CODE_URL)
        .header("accept", "application/json")
        .form(&[("client_id", GITHUB_CLIENT_ID), ("scope", "repo")])
        .send()
        .await
        .map_err(|err| format!("device code request failed: {err}"))?;
    let text = read_json(response, "device code").await?;
    let value: Value =
        serde_json::from_str(&text).map_err(|err| format!("invalid device code JSON: {err}"))?;
    let device_code = value
        .get("device_code")
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty())
        .ok_or_else(|| "GitHub returned no device code".to_owned())?
        .to_owned();
    let flow = GitHubDeviceFlow {
        user_code: value
            .get("user_code")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        verification_url: value
            .get("verification_uri")
            .and_then(Value::as_str)
            .unwrap_or("https://github.com/login/device")
            .to_owned(),
    };
    let interval = value.get("interval").and_then(Value::as_u64).unwrap_or(5);
    Ok((flow, device_code, interval))
}

/// Poll the token endpoint until the user approves (or the budget expires).
pub async fn poll_device_token(
    client: &Client,
    device_code: &str,
    interval_secs: u64,
) -> Result<String, String> {
    let mut interval = Duration::from_secs(interval_secs.max(1));
    for _ in 0..MAX_TOKEN_POLLS {
        tokio::time::sleep(interval).await;
        let response = client
            .post(ACCESS_TOKEN_URL)
            .header("accept", "application/json")
            .form(&[
                ("client_id", GITHUB_CLIENT_ID),
                ("device_code", device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ])
            .send()
            .await
            .map_err(|err| format!("token request failed: {err}"))?;
        let text = read_json(response, "token").await?;
        let value: Value =
            serde_json::from_str(&text).map_err(|err| format!("invalid token JSON: {err}"))?;
        if let Some(token) = value.get("access_token").and_then(Value::as_str) {
            if !token.is_empty() {
                return Ok(token.to_owned());
            }
        }
        match value.get("error").and_then(Value::as_str) {
            Some("authorization_pending") => continue,
            Some("slow_down") => {
                interval += Duration::from_secs(5);
                continue;
            }
            Some(other) => return Err(format!("GitHub sign-in failed: {other}")),
            None => continue,
        }
    }
    Err("GitHub sign-in timed out; try again".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_public_and_private_repos() {
        let body = r#"[
          {"full_name":"octocat/hello","private":false,"default_branch":"main","clone_url":"https://github.com/octocat/hello.git","html_url":"https://github.com/octocat/hello"},
          {"full_name":"octocat/secret","private":true,"default_branch":"dev"},
          {"full_name":"broken-no-slash","private":false}
        ]"#;
        let repos = parse_repos(body).expect("parse");
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0].full_name, "octocat/hello");
        assert!(!repos[0].private);
        assert_eq!(repos[0].default_branch, "main");
        assert!(repos[1].private);
        assert_eq!(repos[1].default_branch, "dev");
        assert_eq!(repos[1].clone_url, "https://github.com/octocat/secret.git");
    }

    #[test]
    fn parses_release_id_and_html_url() {
        use serde_json::json;
        let value: Value = serde_json::from_str(
            r#"{"id":42,"html_url":"https://github.com/o/r/releases/tag/v1"}"#,
        )
        .expect("json");
        assert_eq!(parse_release_id(&value), Some(42));
        assert_eq!(
            parse_release_html_url(&value).as_deref(),
            Some("https://github.com/o/r/releases/tag/v1")
        );
        assert_eq!(parse_release_id(&Value::Null), None);
        assert_eq!(parse_release_html_url(&json!({"html_url": "  "})), None);
    }

    #[test]
    fn parses_user_login_and_rejects_non_arrays() {
        assert_eq!(
            parse_user_login(r#"{"login":"octocat"}"#).as_deref(),
            Some("octocat")
        );
        assert!(parse_repos(r#"{"message":"bad"}"#).is_err());
    }
}
