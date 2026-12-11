//! HTTP execution layer for provider streams.
//!
//! Uses rustls through reqwest only: no OpenSSL, no platform verifier, no
//! proxy auto-detection. Errors never include URLs with embedded credentials.

use std::error::Error;
use std::future::Future;
use std::time::Duration;

use reqwest::Client;

use crate::config::GEN_CONNECT_TIMEOUT;
use crate::provider::{extract_error_message, ChunkSource, HttpRequestSpec};

/// Cap on the response body read from a failed provider request.
const MAX_ERROR_BODY: usize = 8 * 1024;

/// A failed provider request with its status and raw (bounded) body.
///
/// The tool loop needs both to make its one-shot HTTP 400 no-tools decision
/// without re-reading the response; `message` stays the human-facing form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpFailure {
    /// HTTP status code, or 0 for a transport failure with no response.
    pub status: u16,
    /// Raw response body up to [`MAX_ERROR_BODY`] bytes; empty on transport errors.
    pub body: String,
    /// Short user-facing description (existing `HTTP 400: detail` shape).
    pub message: String,
}

/// Backoff before each transient retry of one provider request (`1s`, `2.5s`).
pub const RETRY_BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_millis(2500)];

/// Whether `failure` is worth retrying: a transport failure with a connect
/// or timeout message (status 0), or a gateway status (502/503/504).
pub fn is_transient(f: &HttpFailure) -> bool {
    if matches!(f.status, 502 | 503 | 504) {
        return true;
    }
    if f.status != 0 {
        return false;
    }
    let message = f.message.to_ascii_lowercase();
    message.contains("connect") || message.contains("timeout") || message.contains("timed out")
}

/// POST one described request, returning the response on any 2xx status.
pub async fn send(
    client: &Client,
    spec: &HttpRequestSpec,
) -> Result<reqwest::Response, HttpFailure> {
    let mut request = client.post(&spec.url);
    for (name, value) in &spec.headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request
        .header("accept", "text/event-stream")
        .json(&spec.body)
        .send()
        .await
        .map_err(|err| HttpFailure {
            status: 0,
            body: String::new(),
            message: describe(err),
        })?;
    if response.status().is_success() {
        return Ok(response);
    }
    Err(failure(response).await)
}

/// Build the structured failure for a non-2xx response.
async fn failure(mut response: reqwest::Response) -> HttpFailure {
    let status = response.status();
    let code = status.as_u16();
    let reason = status.canonical_reason().unwrap_or("");
    let head = if reason.is_empty() {
        format!("HTTP {code}")
    } else {
        format!("HTTP {code} {reason}")
    };
    let body = match response.chunk().await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return HttpFailure {
                status: code,
                body: String::new(),
                message: head,
            };
        }
        Err(err) => {
            return HttpFailure {
                status: code,
                body: String::new(),
                message: format!("{head}: {}", describe(err)),
            };
        }
    };
    let tail = &body[..body.len().min(MAX_ERROR_BODY)];
    let text = String::from_utf8_lossy(tail).into_owned();
    let detail = extract_error_message(&text).unwrap_or_else(|| text.trim().to_owned());
    let detail = shorten(&detail);
    let message = if detail.is_empty() {
        head
    } else {
        format!("{head}: {detail}")
    };
    HttpFailure {
        status: code,
        body: text,
        message,
    }
}

/// Collapse whitespace and cap the upstream detail without cutting a UTF-8 char.
fn shorten(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match joined.char_indices().nth(400) {
        Some((cut, _)) => format!("{}…", &joined[..cut]),
        None => joined,
    }
}

/// Error text without the URL, plus the first source for connection failures.
fn describe(err: reqwest::Error) -> String {
    let err = err.without_url();
    let base = err.to_string();
    match err.source() {
        Some(source) => format!("{base}: {source}"),
        None => base,
    }
}

/// Adapts a reqwest streaming body to the provider-agnostic [`ChunkSource`].
pub struct ResponseSource(pub reqwest::Response);

impl ChunkSource for ResponseSource {
    fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Vec<u8>>, String>> + Send {
        let response = &mut self.0;
        async move {
            response
                .chunk()
                .await
                .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
                .map_err(describe)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{is_transient, HttpFailure, RETRY_BACKOFF};

    fn failure(status: u16, message: &str) -> HttpFailure {
        HttpFailure {
            status,
            body: String::new(),
            message: message.to_owned(),
        }
    }

    #[test]
    fn gateway_statuses_are_transient() {
        for status in [502, 503, 504] {
            assert!(
                is_transient(&failure(status, "HTTP bad gateway")),
                "{status}"
            );
        }
        for status in [400, 401, 403, 404, 429, 500] {
            assert!(!is_transient(&failure(status, "HTTP error")), "{status}");
        }
    }

    #[test]
    fn connect_and_timeout_transport_failures_are_transient() {
        assert!(is_transient(&failure(
            0,
            "error sending request: error connecting: connection refused"
        )));
        assert!(is_transient(&failure(0, "operation timed out")));
        assert!(is_transient(&failure(0, "CONNECT timeout occurred")));
        // A status-0 failure with an unrelated message is not retried.
        assert!(!is_transient(&failure(0, "error sending request")));
        assert!(!is_transient(&failure(0, "")));
        // Connect/timeout wording on a real HTTP status does not retry.
        assert!(!is_transient(&failure(
            400,
            "connect timeout param invalid"
        )));
    }

    #[test]
    fn retry_backoff_is_one_then_two_and_a_half_seconds() {
        assert_eq!(
            RETRY_BACKOFF,
            [Duration::from_secs(1), Duration::from_millis(2500)]
        );
    }
}

/// Build the shared client once; `Client` is cheap to clone across generations.
pub fn build_client() -> Client {
    Client::builder()
        .connect_timeout(GEN_CONNECT_TIMEOUT)
        .no_proxy()
        .build()
        .unwrap_or_else(|_| Client::new())
}
