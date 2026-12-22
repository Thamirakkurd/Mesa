//! Shared zero-network test doubles for the stress suite.
//!
//! [`MockHttp`] is a threaded `127.0.0.1` HTTP/1.1 server with scripted or
//! handler-driven responses; every request is recorded so tests can assert
//! on headers (notably `Authorization` stripping) and request bodies. It
//! runs on plain OS threads, so it serves both the synchronous daemon tests
//! (whose generations run on the daemon's own runtime) and `#[tokio::test]`
//! bodies. [`MockRish`] implements `RishRunner` with a programmable
//! responder for `mesa-pilot` tests built through
//! `PilotService::with_runner`.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use mesa_daemon::pilot::rish::{RishFuture, RishOutput, RishRunner};
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Recorded requests
// ---------------------------------------------------------------------------

/// One HTTP request exactly as the mock server received it.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    /// Path including any query string.
    pub path: String,
    /// Lower-cased header names, in arrival order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl RecordedRequest {
    /// First value of `name` (case-insensitive), if present.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Request body parsed as JSON (`Value::Null` when it does not parse).
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }

    /// Lossy body text for prompt-marker sniffing in handlers.
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

// ---------------------------------------------------------------------------
// One-shot gate: holds a scripted response until the test opens it
// ---------------------------------------------------------------------------

/// A latch a [`MockResponse`] can wait on, for deterministic mid-flight
/// interleavings (reattach, queue edits, cancels) without sleeps.
#[derive(Debug, Default)]
pub struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn open(&self) {
        if let Ok(mut held) = self.open.lock() {
            *held = true;
        }
        self.changed.notify_all();
    }

    pub fn is_open(&self) -> bool {
        self.open.lock().map(|held| *held).unwrap_or(false)
    }

    /// Block until opened (bounded at 15 s so a failed test cannot wedge
    /// the mock thread forever), then proceed anyway.
    pub fn wait(&self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        if let Ok(mut held) = self.open.lock() {
            while !*held {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, _) = self
                    .changed
                    .wait_timeout(held, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                held = guard;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Scripted responses
// ---------------------------------------------------------------------------

/// One scripted HTTP response. Bodies may be split into segments written
/// with a pause between them (mid-stream scenarios).
#[derive(Debug, Clone)]
pub struct MockResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub segments: Vec<Vec<u8>>,
    /// Pause before each segment after the first.
    pub segment_delay: Duration,
    /// Optional pre-write delay.
    pub delay: Duration,
    gate: Option<Arc<Gate>>,
}

impl MockResponse {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
            segments: vec![body.into()],
            segment_delay: Duration::ZERO,
            delay: Duration::ZERO,
            gate: None,
        }
    }

    pub fn text(status: u16, body: &str) -> Self {
        Self::new(status, body.as_bytes().to_vec())
    }

    pub fn json(status: u16, body: &str) -> Self {
        let mut response = Self::new(status, body.as_bytes().to_vec());
        response.headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        response
    }

    /// `200` SSE response with the given raw event stream.
    pub fn sse(body: &str) -> Self {
        let mut response = Self::new(200, body.as_bytes().to_vec());
        response.headers = vec![("content-type".to_owned(), "text/event-stream".to_owned())];
        response
    }

    /// SSE response streamed one chunk at a time with `delay` between
    /// chunks, so a test can act mid-stream.
    pub fn sse_chunks(chunks: Vec<String>, delay: Duration) -> Self {
        let mut response = Self::sse("");
        response.segments = chunks.into_iter().map(|chunk| chunk.into_bytes()).collect();
        response.segment_delay = delay;
        response
    }

    /// Redirect (`302`) to `location`.
    pub fn redirect(location: &str) -> Self {
        let mut response = Self::new(302, Vec::new());
        response
            .headers
            .push(("location".to_owned(), location.to_owned()));
        response
    }

    /// Hold this response until `gate` opens.
    pub fn gated(mut self, gate: Arc<Gate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Pause `delay` before writing anything.
    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn reason(status: u16) -> &'static str {
        match status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            206 => "Partial Content",
            302 => "Found",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            416 => "Range Not Satisfiable",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => "Status",
        }
    }

    fn write_to(&self, stream: &mut TcpStream) {
        if let Some(gate) = &self.gate {
            gate.wait();
        }
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        let mut head = format!("HTTP/1.1 {} {}\r\n", self.status, Self::reason(self.status));
        let total: usize = self.segments.iter().map(Vec::len).sum();
        head.push_str(&format!("content-length: {total}\r\n"));
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("connection: close\r\n\r\n");
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 && !self.segment_delay.is_zero() {
                std::thread::sleep(self.segment_delay);
            }
            if stream.write_all(segment).is_err() {
                return;
            }
            let _ = stream.flush();
        }
    }
}

// ---------------------------------------------------------------------------
// Mock HTTP server
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MockState {
    requests: Vec<RecordedRequest>,
    routes: HashMap<String, VecDeque<MockResponse>>,
    script: VecDeque<MockResponse>,
}

type MockHandler = Arc<dyn Fn(&RecordedRequest) -> Option<MockResponse> + Send + Sync>;

/// Scripted loopback HTTP server. Responses resolve in this order:
/// exact-path route queue, global script queue, handler closure, then 404.
pub struct MockHttp {
    base_url: String,
    state: Arc<Mutex<MockState>>,
}

impl MockHttp {
    /// Server answering 404 to everything not routed or scripted.
    pub fn new() -> Self {
        Self::build(None, Vec::new())
    }

    /// Server answering requests from `responses`, in arrival order.
    pub fn scripted(responses: Vec<MockResponse>) -> Self {
        Self::build(None, responses)
    }

    /// Server delegating every unrouted request to `handler`.
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> MockResponse + Send + Sync + 'static,
    {
        Self::build(
            Some(Arc::new(move |request| Some(handler(request)))),
            Vec::new(),
        )
    }

    fn build(handler: Option<MockHandler>, script: Vec<MockResponse>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let addr = listener.local_addr().expect("mock server addr");
        let state = Arc::new(Mutex::new(MockState {
            requests: Vec::new(),
            routes: HashMap::new(),
            script: script.into(),
        }));
        let thread_state = Arc::clone(&state);
        let thread_handler = handler.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let conn_state = Arc::clone(&thread_state);
                let conn_handler = thread_handler.clone();
                std::thread::spawn(move || {
                    handle_connection(stream, &conn_state, conn_handler.as_deref());
                });
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
        }
    }

    /// `http://127.0.0.1:<port>` base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Absolute URL for `path` (which should start with `/`).
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// Queue `response` for the next request whose path starts with `prefix`.
    pub fn route(&self, prefix: &str, response: MockResponse) {
        let mut state = self.state.lock().expect("mock state");
        state
            .routes
            .entry(prefix.to_owned())
            .or_default()
            .push_back(response);
    }

    /// Every recorded request, in arrival order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().expect("mock state").requests.clone()
    }

    pub fn request_count(&self) -> usize {
        self.state.lock().expect("mock state").requests.len()
    }

    /// Recorded requests whose path starts with `prefix`.
    pub fn requests_to(&self, prefix: &str) -> Vec<RecordedRequest> {
        self.requests()
            .into_iter()
            .filter(|request| request.path.starts_with(prefix))
            .collect()
    }

    pub fn count_to(&self, prefix: &str) -> usize {
        self.requests_to(prefix).len()
    }

    /// Poll until at least `count` requests arrived or `timeout` elapses.
    pub fn wait_for_requests(&self, count: usize, timeout: Duration) -> bool {
        let started = Instant::now();
        while started.elapsed() < timeout {
            if self.request_count() >= count {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.request_count() >= count
    }

    /// Parsed JSON bodies of requests to `prefix`, skipping non-JSON ones.
    pub fn bodies_json_to(&self, prefix: &str) -> Vec<serde_json::Value> {
        self.requests_to(prefix)
            .iter()
            .map(RecordedRequest::json)
            .filter(|value| !value.is_null())
            .collect()
    }
}

impl Default for MockHttp {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(clippy::type_complexity)]
fn handle_connection(
    mut stream: TcpStream,
    state: &Arc<Mutex<MockState>>,
    handler: Option<&(dyn Fn(&RecordedRequest) -> Option<MockResponse> + Send + Sync)>,
) {
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    // Mesa asks for the model list by itself. Tests count and script only the rest.
    let is_routed = |held: &MockState| held.routes.contains_key(&request.path);
    if request.path.ends_with("/models") && !is_routed(&state.lock().expect("mock state")) {
        MockResponse::text(200, r#"{"data":[]}"#).write_to(&mut stream);
        return;
    }
    let response = {
        let mut held = state.lock().expect("mock state");
        held.requests.push(request.clone());
        take_response(&mut held, &request)
    };
    let response = response
        .or_else(|| handler.and_then(|handle| handle(&request)))
        .unwrap_or_else(|| MockResponse::text(404, "mock: no route"));
    response.write_to(&mut stream);
}

fn take_response(state: &mut MockState, request: &RecordedRequest) -> Option<MockResponse> {
    let path_only = request.path.split('?').next().unwrap_or(&request.path);
    if let Some(queue) = state.routes.get_mut(path_only) {
        if let Some(response) = queue.pop_front() {
            return Some(response);
        }
    }
    state.script.pop_front()
}

/// Read one request: request line, headers and the `Content-Length` body.
fn read_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut buf: Vec<u8> = Vec::new();
    let mut byte = [0_u8; 1];
    let header_len = loop {
        match stream.read(&mut byte) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        buf.push(byte[0]);
        if buf.ends_with(b"\r\n\r\n") {
            break buf.len();
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_len]).into_owned();
    let mut lines = head.lines();
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut content_len = 0_usize;
    let mut expects_continue = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_owned();
        if name == "content-length" {
            content_len = value.parse().unwrap_or(0);
        } else if name == "expect" && value.eq_ignore_ascii_case("100-continue") {
            expects_continue = true;
        }
        headers.push((name, value));
    }
    if expects_continue {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    while buf.len() < header_len + content_len {
        let mut chunk = [0_u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(count) => buf.extend_from_slice(&chunk[..count]),
        }
    }
    let body = buf[header_len.min(buf.len())..].to_vec();
    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

// ---------------------------------------------------------------------------
// Mock rish runner
// ---------------------------------------------------------------------------

/// One programmed runner outcome: optional delay, then output or failure.
#[derive(Debug, Clone)]
pub struct MockOutcome {
    pub delay: Duration,
    pub result: Result<RishOutput, String>,
}

impl MockOutcome {
    pub fn ok(stdout: impl Into<Vec<u8>>) -> Self {
        Self {
            delay: Duration::ZERO,
            result: Ok(RishOutput {
                code: 0,
                stdout: stdout.into(),
                stderr: String::new(),
            }),
        }
    }

    pub fn output(code: i32, stdout: impl Into<Vec<u8>>, stderr: &str) -> Self {
        Self {
            delay: Duration::ZERO,
            result: Ok(RishOutput {
                code,
                stdout: stdout.into(),
                stderr: stderr.to_owned(),
            }),
        }
    }

    pub fn fail(message: &str) -> Self {
        Self {
            delay: Duration::ZERO,
            result: Err(message.to_owned()),
        }
    }

    pub fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

#[allow(clippy::type_complexity)]
struct MockRishInner {
    responder: Mutex<Box<dyn FnMut(&str) -> MockOutcome + Send>>,
    calls: Mutex<Vec<String>>,
    stdin_calls: Mutex<Vec<(String, Vec<u8>)>>,
    resets: Mutex<usize>,
    warm: Mutex<Result<u32, String>>,
}

/// Programmable [`RishRunner`] for `PilotService::with_runner` tests.
/// Keep an `Arc<MockRish>` before boxing it as `Arc<dyn RishRunner>` to
/// inspect recorded calls afterwards.
pub struct MockRish {
    inner: Arc<MockRishInner>,
}

impl MockRish {
    pub fn new<F>(responder: F) -> Self
    where
        F: FnMut(&str) -> MockOutcome + Send + 'static,
    {
        Self {
            inner: Arc::new(MockRishInner {
                responder: Mutex::new(Box::new(responder)),
                calls: Mutex::new(Vec::new()),
                stdin_calls: Mutex::new(Vec::new()),
                resets: Mutex::new(0),
                warm: Mutex::new(Ok(2000)),
            }),
        }
    }

    /// Responder always returns `output` with exit code 0.
    pub fn responding<F>(mut responder: F) -> Self
    where
        F: FnMut(&str) -> RishOutput + Send + 'static,
    {
        Self::new(move |cmd| MockOutcome {
            delay: Duration::ZERO,
            result: Ok(responder(cmd)),
        })
    }

    /// Outcomes popped in call order; `ok` once the script runs out.
    pub fn scripted(outcomes: Vec<MockOutcome>) -> Self {
        let mut queue: VecDeque<MockOutcome> = outcomes.into();
        Self::new(move |_| queue.pop_front().unwrap_or_else(|| MockOutcome::ok("ok")))
    }

    /// Configure what `warm_up` returns (default `Ok(2000)`).
    pub fn set_warm(&self, warm: Result<u32, String>) {
        *self.inner.warm.lock().expect("warm") = warm;
    }

    /// Every shell command seen, in arrival order.
    pub fn calls(&self) -> Vec<String> {
        self.inner.calls.lock().expect("calls").clone()
    }

    /// `(command, stdin bytes)` for every stdin call.
    pub fn stdin_calls(&self) -> Vec<(String, Vec<u8>)> {
        self.inner.stdin_calls.lock().expect("stdin calls").clone()
    }

    pub fn reset_count(&self) -> usize {
        *self.inner.resets.lock().expect("resets")
    }

    fn respond(&self, cmd: &str) -> MockOutcome {
        let mut responder = self.inner.responder.lock().expect("responder");
        responder(cmd)
    }

    async fn settle(
        outcome: MockOutcome,
        cancel: &CancellationToken,
    ) -> Result<RishOutput, String> {
        if outcome.delay.is_zero() {
            return outcome.result;
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("cancelled".to_owned()),
            () = tokio::time::sleep(outcome.delay) => outcome.result,
        }
    }
}

impl RishRunner for MockRish {
    fn run_shell<'a>(&'a self, cmd: &'a str, cancel: &'a CancellationToken) -> RishFuture<'a> {
        Box::pin(async move {
            self.inner.calls.lock().expect("calls").push(cmd.to_owned());
            let outcome = self.respond(cmd);
            Self::settle(outcome, cancel).await
        })
    }

    fn run_shell_timeout<'a>(
        &'a self,
        cmd: &'a str,
        timeout: Duration,
        cancel: &'a CancellationToken,
    ) -> RishFuture<'a> {
        Box::pin(async move {
            self.inner.calls.lock().expect("calls").push(cmd.to_owned());
            let outcome = self.respond(cmd);
            if outcome.delay > timeout {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err("cancelled".to_owned()),
                    () = tokio::time::sleep(timeout) => {
                        Err(format!("timed out after {timeout:?}"))
                    },
                }
            } else {
                Self::settle(outcome, cancel).await
            }
        })
    }

    fn run_shell_stdin<'a>(
        &'a self,
        cmd: &'a str,
        stdin: Vec<u8>,
        _timeout: Duration,
        cancel: &'a CancellationToken,
    ) -> RishFuture<'a> {
        Box::pin(async move {
            self.inner.calls.lock().expect("calls").push(cmd.to_owned());
            self.inner
                .stdin_calls
                .lock()
                .expect("stdin calls")
                .push((cmd.to_owned(), stdin));
            let outcome = self.respond(cmd);
            Self::settle(outcome, cancel).await
        })
    }

    fn warm_up<'a>(
        &'a self,
        _cancel: &'a CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u32, String>> + Send + 'a>> {
        Box::pin(async move { self.inner.warm.lock().expect("warm").clone() })
    }

    fn reset(&self) {
        *self.inner.resets.lock().expect("resets") += 1;
    }
}

// ---------------------------------------------------------------------------
// SSE body builders (shapes pinned by the crate unit tests)
// ---------------------------------------------------------------------------

/// OpenAI-compatible SSE stream emitting `text` then `[DONE]`.
pub fn openai_text_sse(text: &str) -> String {
    let chunk = serde_json::json!({ "choices": [{ "delta": { "content": text } }] });
    let usage = serde_json::json!({
        "choices": [],
        "usage": { "prompt_tokens": 3, "completion_tokens": 5 }
    });
    format!("data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

/// OpenAI-compatible SSE stream issuing one tool call, then finishing.
pub fn openai_tool_sse(id: &str, name: &str, arguments: serde_json::Value) -> String {
    let chunk = serde_json::json!({
        "choices": [{
            "delta": { "tool_calls": [{
                "index": 0,
                "id": id,
                "function": { "name": name, "arguments": arguments.to_string() }
            }] },
            "finish_reason": "tool_calls"
        }]
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

/// Anthropic Messages SSE stream emitting `text` then `message_stop`.
pub fn anthropic_text_sse(text: &str) -> String {
    let start = r#"{"type":"message_start","message":{
        "usage":{"input_tokens":12,"output_tokens":1}}}"#;
    let delta = serde_json::json!({
        "type": "content_block_delta",
        "delta": { "type": "text_delta", "text": text }
    });
    let stop = r#"{"type":"message_stop"}"#;
    format!(
        "event: message_start\ndata: {start}\n\n\
         event: content_block_delta\ndata: {delta}\n\n\
         event: message_stop\ndata: {stop}\n\n"
    )
}

/// A valid PNG of `width`x`height` black pixels, for burst screencaps.
pub fn sample_png(width: u32, height: u32) -> Vec<u8> {
    let image = image::DynamicImage::new_rgb8(width, height);
    let mut cursor = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode sample png");
    cursor.into_inner()
}
