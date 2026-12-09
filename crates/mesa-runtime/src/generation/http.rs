//! HTTP execution layer for provider streams.
//!
//! Uses rustls through reqwest only: no OpenSSL, no platform verifier, no
//! proxy auto-detection. Errors never include URLs with embedded credentials.

use std::error::Error;
use std::future::Future;

use reqwest::Client;

use crate::config::GEN_CONNECT_TIMEOUT;
use crate::provider::{extract_error_message, ChunkSource, HttpRequestSpec};

/// Cap on the response body read from a failed provider request.
const MAX_ERROR_BODY: usize = 8 * 1024;

/// POST one described request, returning the response on any 2xx status.
pub async fn send(client: &Client, spec: &HttpRequestSpec) -> Result<reqwest::Response, String> {
    let mut request = client.post(&spec.url);
    for (name, value) in &spec.headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request
        .header("accept", "text/event-stream")
        .json(&spec.body)
        .send()
        .await
        .map_err(describe)?;
    if response.status().is_success() {
        return Ok(response);
    }
    Err(failure(response).await)
}

/// Build a short, non-secret description of a non-2xx response.
async fn failure(mut response: reqwest::Response) -> String {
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
        Ok(None) => return head,
        Err(err) => return format!("{head}: {}", describe(err)),
    };
    let tail = &body[..body.len().min(MAX_ERROR_BODY)];
    let text = String::from_utf8_lossy(tail);
    let detail = extract_error_message(&text).unwrap_or_else(|| text.trim().to_owned());
    let detail = shorten(&detail);
    if detail.is_empty() {
        head
    } else {
        format!("{head}: {detail}")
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

/// Build the shared client once; `Client` is cheap to clone across generations.
pub fn build_client() -> Client {
    Client::builder()
        .connect_timeout(GEN_CONNECT_TIMEOUT)
        .no_proxy()
        .build()
        .unwrap_or_else(|_| Client::new())
}
