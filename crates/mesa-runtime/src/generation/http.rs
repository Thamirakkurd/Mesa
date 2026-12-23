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

/// Maximum wait for initial response headers before treating the socket as dead.
const GEN_RESPONSE_TIMEOUT: Duration = Duration::from_secs(90);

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

/// Backoff before each transient retry of one provider request (`1s`, `2s`, `4s`, `6s`).
pub const RETRY_BACKOFF: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(6),
];

/// How long to wait after this failure. A broken connection is worth one more try at once.
pub fn wait_before(retries: usize, message: &str) -> Duration {
    if retries == 0 && !message.starts_with("HTTP ") {
        return Duration::ZERO;
    }
    RETRY_BACKOFF[retries]
}

/// Whether `failure` is worth retrying: a transient HTTP status (`408`, `500`,
/// `502..=504`, never `429`) or a status-0 transport failure caused by a
/// connect, timeout, DNS, TLS, or dropped connection / `SendRequest` error.
pub fn is_transient(f: &HttpFailure) -> bool {
    if f.status == 500 {
        let lower = f.message.to_ascii_lowercase();
        let body_lower = f.body.to_ascii_lowercase();
        let deterministic_local = [
            "requires --jinja",
            "exceeds the available context",
            "n_ctx",
            "context size",
            "cannot find template",
            "failed to parse",
        ];
        if deterministic_local
            .iter()
            .any(|needle| lower.contains(needle) || body_lower.contains(needle))
        {
            return false;
        }
    }
    if matches!(f.status, 408 | 500 | 502..=504) {
        return true;
    }
    if f.status != 0 {
        return false;
    }
    let message = f.message.to_ascii_lowercase();
    [
        "connect",
        "timeout",
        "timed out",
        "sendrequest",
        "closed",
        "reset",
        "broken pipe",
        "epipe",
        "eof",
        "aborted",
        "http2",
        "h2",
        "dns",
        "lookup",
        "resolve",
        "name or service",
        "network is unreachable",
        "enetunreach",
        "eperm",
        "eacces",
        "connection refused",
        "body error",
        "error decoding response body",
        "tls",
        "ssl",
        "hyper",
    ]
    .iter()
    .any(|needle| message.contains(needle))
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
    let response = match tokio::time::timeout(
        GEN_RESPONSE_TIMEOUT,
        request
            .header("accept", "text/event-stream")
            .json(&spec.body)
            .send(),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => {
            return Err(HttpFailure {
                status: 0,
                body: String::new(),
                message: describe(err),
            });
        }
        Err(_) => {
            return Err(HttpFailure {
                status: 0,
                body: String::new(),
                message: "response headers timed out".to_owned(),
            });
        }
    };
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
    let mut body = Vec::new();
    while body.len() < MAX_ERROR_BODY {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = MAX_ERROR_BODY - body.len();
                let take = chunk.len().min(remaining);
                body.extend_from_slice(&chunk[..take]);
            }
            Ok(None) => break,
            Err(err) => {
                if body.is_empty() {
                    return HttpFailure {
                        status: code,
                        body: String::new(),
                        message: format!("{head}: {}", describe(err)),
                    };
                }
                break;
            }
        }
    }
    if body.is_empty() {
        return HttpFailure {
            status: code,
            body: String::new(),
            message: head,
        };
    }
    let text = String::from_utf8_lossy(&body).into_owned();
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

/// Error text without the URL, walking the source chain so hyper/IO causes
/// hidden under `client error (SendRequest)` stay visible and retryable.
fn describe(err: reqwest::Error) -> String {
    let err = err.without_url();
    describe_chain(err.to_string(), err.source())
}

fn describe_chain(mut out: String, mut source: Option<&(dyn Error + 'static)>) -> String {
    let mut last = out.clone();
    for _ in 0..6 {
        let Some(next) = source else {
            break;
        };
        let text = next.to_string();
        if !text.is_empty() && text != last {
            out.push_str(": ");
            out.push_str(&text);
            last = text;
        }
        source = next.source();
    }
    out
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
///
/// Short idle pooling + TCP keep-alives avoid reusing NAT/VPN-dropped sockets
/// on mobile networks, which otherwise fail immediately with `SendRequest`.
pub fn build_client() -> Client {
    Client::builder()
        .connect_timeout(GEN_CONNECT_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(30))
        .no_proxy()
        .build()
        .unwrap_or_else(|_| Client::new())
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fmt;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::{
        build_client, describe_chain, is_transient, wait_before, HttpFailure, RETRY_BACKOFF,
    };

    fn failure(status: u16, message: &str) -> HttpFailure {
        HttpFailure {
            status,
            body: String::new(),
            message: message.to_owned(),
        }
    }

    #[tokio::test]
    async fn a_connection_made_ahead_is_used_by_the_message() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a free port");
        let base = format!("http://{}", listener.local_addr().expect("its address"));
        // This server takes one connection and never a second.
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("one connection");
            let mut bytes = [0; 4096];
            while stream.read(&mut bytes).await.is_ok_and(|count| count > 0) {
                let answer = if bytes.starts_with(b"HEAD") {
                    "HTTP/1.1 404 Not Found\r\ncontent-length: 1600\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nhi"
                };
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        let client = build_client();
        client.head(&base).send().await.expect("an open line");
        let message = client
            .post(&base)
            .body("hello")
            .timeout(Duration::from_secs(5));
        let answer = message.send().await.expect("an answer on the same line");
        assert_eq!(answer.text().await.expect("its text"), "hi");
    }

    #[test]
    fn gateway_statuses_are_transient() {
        for status in [408, 500, 502, 503, 504] {
            assert!(
                is_transient(&failure(status, "HTTP transient error")),
                "{status}"
            );
        }
        for status in [400, 401, 403, 404, 429] {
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
    fn retry_backoff_covers_android_background_wake() {
        assert_eq!(
            RETRY_BACKOFF,
            [
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(6),
            ]
        );
    }

    #[test]
    fn a_broken_connection_is_tried_again_at_once_and_a_busy_service_is_not() {
        assert_eq!(wait_before(0, "connection reset"), Duration::ZERO);
        assert_eq!(wait_before(1, "connection reset"), RETRY_BACKOFF[1]);
        assert_eq!(wait_before(0, "HTTP 503 busy"), RETRY_BACKOFF[0]);
    }

    #[test]
    fn dns_network_and_tls_transport_failures_are_transient() {
        for message in [
            "dns error: failed to lookup address information: Name or service not known",
            "failed to resolve host",
            "Network is unreachable (os error 101)",
            "ENETUNREACH while dialing",
            "Operation not permitted (EPERM)",
            "Permission denied (EACCES)",
            "EPIPE broken pipe",
            "error decoding response body",
            "body error reading stream",
            "tls handshake eof",
            "ssl certificate error",
            "hyper::Error(IncompleteMessage)",
        ] {
            assert!(is_transient(&failure(0, message)), "{message}");
        }
    }

    #[test]
    fn send_request_and_socket_drop_errors_are_transient() {
        for message in [
            "error sending request: client error (SendRequest)",
            "error sending request: connection closed before message completed",
            "error sending request: connection reset by peer",
            "error sending request: broken pipe",
            "error sending request: unexpected EOF",
            "error sending request: software caused connection abort (aborted)",
            "error sending request: http2 error: stream reset",
        ] {
            assert!(is_transient(&failure(0, message)), "{message}");
        }
        assert!(!is_transient(&failure(400, "SendRequest invalid")));
    }

    #[derive(Debug)]
    struct NestedErr {
        msg: &'static str,
        inner: Option<Box<NestedErr>>,
    }

    impl fmt::Display for NestedErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl Error for NestedErr {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.inner
                .as_deref()
                .map(|err| err as &(dyn Error + 'static))
        }
    }

    #[test]
    fn describe_chain_walks_nested_sources_and_deduplicates() {
        let leaf = NestedErr {
            msg: "connection closed before message completed",
            inner: None,
        };
        let mid = NestedErr {
            msg: "client error (SendRequest)",
            inner: Some(Box::new(leaf)),
        };
        let text = describe_chain("error sending request".to_owned(), Some(&mid));
        assert_eq!(
            text,
            "error sending request: client error (SendRequest): \
             connection closed before message completed"
        );
    }
}
