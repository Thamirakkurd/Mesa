//! Tier 2/3 grounding: ask the model which element to hit, or where to tap.
//!
//! Tier 1 (fuzzy matching over the accessibility tree) lives in `grounder`
//! and never needs the network. When it misses, these two cheaper questions
//! run instead of sending a whole screenshot for no reason:
//!
//! * [`GroundingClient::choose_element`] - text only, over the numbered list.
//! * [`GroundingClient::locate_in_frame`] - one image, one short answer.
//!
//! Both are bounded (tiny token budget, 15s timeout) and both honour the
//! run's cancellation token, so a Stop never waits on the network.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use mesa_core::assistant::commands::{parse_command_line, AssistantCmd, CoordSpace};
use mesa_core::MessageRole;
use tokio_util::sync::CancellationToken;

use crate::assistant::frame_ring::ScreenFrame;
use crate::attachments::{AttachmentKind, StagedAttachment};
use crate::provider::{apply_gateway_headers, ChatTurn, GenerationRequest, ProviderAdapter};

/// How long a single grounding call may take before it is abandoned.
const GROUNDING_TIMEOUT: Duration = Duration::from_secs(15);
/// The normalized grid both prompts and parsers agree on.
const NORM: i32 = 1000;

/// Boxed future matching the shape of the other runtime traits.
pub type GroundingFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The model-backed half of grounding, kept behind a trait so the tiers can
/// be tested without a network.
pub trait GroundingClient: Send + Sync {
    /// Pick which of `numbered_elements` (`#1..#N`) matches `target`.
    ///
    /// `Ok(None)` means "none of them"; a normal miss, not an error.
    fn choose_element<'a>(
        &'a self,
        target: &'a str,
        numbered_elements: &'a [String],
        cancel: &'a CancellationToken,
    ) -> GroundingFuture<'a, Result<Option<usize>, String>>;

    /// Where to tap for `target` on the 0..1000 grid of `frame`.
    ///
    /// `Ok(None)` means the model could not find it.
    fn locate_in_frame<'a>(
        &'a self,
        target: &'a str,
        frame: &'a ScreenFrame,
        cancel: &'a CancellationToken,
    ) -> GroundingFuture<'a, Result<Option<(i32, i32)>, String>>;
}

/// [`GroundingClient`] backed by Mesa's own provider adapter.
///
/// Same request/SSE stack as the planner (`assistant::model`): no extra HTTP
/// client, and nothing here leaves the normal provider path. A fully routed
/// request (provider id, base URL, key, model) is cloned per call and only
/// the prompt, the optional frame and the turn are swapped in.
pub struct ProviderGroundingClient {
    adapter: Box<dyn ProviderAdapter>,
    request: GenerationRequest,
    client: reqwest::Client,
}

impl ProviderGroundingClient {
    /// Build a client for an already routed request, if its provider is known.
    pub fn from_request(request: GenerationRequest) -> Option<Self> {
        let (adapter, request) = crate::provider::resolve_adapter(&request)?;
        Some(Self {
            adapter,
            request,
            client: crate::generation::build_client(),
        })
    }

    /// One short completion, raced against Stop and bounded by a timeout.
    ///
    /// The adapters take no per-request token budget, so the answer stays tiny
    /// by construction: the prompt asks for one number or one point, the
    /// parsers accept only the first such token, and [`GROUNDING_TIMEOUT`]
    /// bounds a chatty model. A frame is written to a scratch file because
    /// attachments carry a `local_path`; the adapter inlines the bytes while
    /// building the request, so the file is removed again immediately after.
    async fn complete(
        &self,
        prompt: String,
        frame_jpeg: Option<Vec<u8>>,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let mut request = self.request.clone();
        // One self-contained user turn: grounding never sees chat history.
        request.turns = vec![ChatTurn::new(MessageRole::User, prompt)];
        request.attachments = Vec::new();
        // No tools: the answer is one number or one point.
        request.tool_set = None;
        let scratch = match frame_jpeg {
            Some(bytes) => Some(stage_frame(bytes, &mut request)?),
            None => None,
        };
        let built = self.adapter.build_request(&request);
        if let Some(path) = scratch {
            let _ = std::fs::remove_file(path);
        }
        let mut spec = built.map_err(|err| format!("grounding request rejected: {err}"))?;
        apply_gateway_headers(&mut spec, &request);
        let work = collect_answer(&self.client, spec, self.adapter.parser(), cancel.clone());
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err("cancelled".to_owned()),
            timed = tokio::time::timeout(GROUNDING_TIMEOUT, work) => match timed {
                Err(_) => Err("grounding timed out".to_owned()),
                Ok(result) => result,
            },
        }
    }
}

/// Counter keeping scratch frame names unique within the process.
static FRAME_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write the frame to a scratch file and attach it; returns that path.
pub(crate) fn stage_frame(
    jpeg: Vec<u8>,
    request: &mut GenerationRequest,
) -> Result<std::path::PathBuf, String> {
    let name = format!(
        "mesa-grounding-{}-{}.jpg",
        std::process::id(),
        FRAME_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, &jpeg).map_err(|err| format!("cannot stage frame: {err}"))?;
    request.attachments.push(StagedAttachment {
        id: "grounding-frame".to_owned(),
        name: "frame.jpg".to_owned(),
        mime: "image/jpeg".to_owned(),
        size_bytes: u64::try_from(jpeg.len()).unwrap_or(u64::MAX),
        guest_path: String::new(),
        local_path: path.to_string_lossy().into_owned(),
        thumbnail: String::new(),
        kind: AttachmentKind::Screenshot,
    });
    Ok(path)
}

/// Execute one grounding request and concatenate its text deltas.
///
/// Shares the run's `cancel`, so `pump_sse` returns `Cancelled` the moment the
/// assistant is stopped and the socket is dropped with the future.
async fn collect_answer(
    client: &reqwest::Client,
    spec: crate::provider::HttpRequestSpec,
    parser: Box<dyn crate::provider::StreamParser>,
    cancel: CancellationToken,
) -> Result<String, String> {
    let mut builder = client.post(&spec.url).json(&spec.body);
    for (name, value) in &spec.headers {
        builder = builder.header(name, value);
    }
    let response = builder
        .send()
        .await
        .map_err(|err| format!("grounding request failed: {err}"))?;
    if !response.status().is_success() {
        // Never echo the body: it can contain the key or the prompt.
        return Err(format!("grounding provider returned {}", response.status()));
    }
    let mut source = crate::assistant::model::ReqwestByteStream::new(response);
    let mut parser = parser;
    let mut answer = String::new();
    let outcome = crate::provider::pump_sse(
        &mut source,
        parser.as_mut(),
        &cancel,
        GROUNDING_TIMEOUT,
        |event| {
            if let crate::provider::StreamEvent::Text(text) = event {
                answer.push_str(&text);
            }
        },
    )
    .await;
    match outcome {
        crate::provider::PumpOutcome::Completed => Ok(answer),
        crate::provider::PumpOutcome::Cancelled => Err("cancelled".to_owned()),
        crate::provider::PumpOutcome::Failed(err) => Err(format!("grounding stream failed: {err}")),
    }
}

/// Strip code fences, whitespace and stray quotes from a short answer.
fn clean_answer(raw: &str) -> String {
    let trimmed = raw.trim();
    let unfenced = trimmed
        .strip_prefix("```")
        .map(|rest| rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric()))
        .and_then(|rest| rest.strip_suffix("```"))
        .unwrap_or(trimmed);
    unfenced
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '.'))
        .trim()
        .to_owned()
}

/// Parse a choose answer: `#3`, `3`, or `none`. Returns a 0-based index.
fn parse_choice(raw: &str, count: usize) -> Option<usize> {
    let answer = clean_answer(raw);
    if answer.eq_ignore_ascii_case("none") || answer.is_empty() {
        return None;
    }
    let digits: String = answer
        .trim_start_matches('#')
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let index: usize = digits.parse().ok()?;
    // The model numbers from 1: only accept an element that exists.
    (index >= 1 && index <= count).then(|| index - 1)
}

/// Parse a locate answer into normalized 0..1000 coordinates.
fn parse_locate(raw: &str) -> Option<(i32, i32)> {
    let answer = clean_answer(raw);
    if answer.to_ascii_lowercase().contains("not found") {
        return None;
    }
    match parse_command_line(&answer, NORM, NORM, CoordSpace::Norm1000) {
        Ok(Some(AssistantCmd::Tap { x, y })) if on_grid(x) && on_grid(y) => Some((x, y)),
        _ => None,
    }
}

/// Whether a coordinate is inside the normalized grid.
fn on_grid(value: i32) -> bool {
    (0..=NORM).contains(&value)
}

impl GroundingClient for ProviderGroundingClient {
    fn choose_element<'a>(
        &'a self,
        target: &'a str,
        numbered_elements: &'a [String],
        cancel: &'a CancellationToken,
    ) -> GroundingFuture<'a, Result<Option<usize>, String>> {
        Box::pin(async move {
            if numbered_elements.is_empty() {
                return Ok(None);
            }
            let list = numbered_elements
                .iter()
                .enumerate()
                .map(|(index, element)| format!("#{} {element}", index + 1))
                .collect::<Vec<_>>()
                .join("\n");
            // Text only: no image is sent for a choice.
            let prompt = format!(
                "Which numbered screen element should be tapped for: {target}\n\n{list}\n\n\
                 Reply with only the number (like 3) or none."
            );
            let raw = self.complete(prompt, None, cancel).await?;
            Ok(parse_choice(&raw, numbered_elements.len()))
        })
    }

    fn locate_in_frame<'a>(
        &'a self,
        target: &'a str,
        frame: &'a ScreenFrame,
        cancel: &'a CancellationToken,
    ) -> GroundingFuture<'a, Result<Option<(i32, i32)>, String>> {
        Box::pin(async move {
            // One image, one line.
            let prompt = format!(
                "Find: {target}\nReply with only `tap X Y` on a 0..1000 grid \
                 (x right, y down), or `not found`."
            );
            let raw = self
                .complete(prompt, Some(frame.jpeg.clone()), cancel)
                .await?;
            Ok(parse_locate(&raw))
        })
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn choices_are_parsed_conservatively() {
        assert_eq!(parse_choice("#2", 3), Some(1));
        assert_eq!(parse_choice(" 3 ", 3), Some(2));
        assert_eq!(parse_choice("none", 3), None);
        assert_eq!(parse_choice("9", 3), None, "out of range is a miss");
        assert_eq!(parse_choice("", 3), None);
    }

    #[test]
    fn locate_answers_parse_to_norm_coordinates() {
        assert_eq!(parse_locate("tap 500 250"), Some((500, 250)));
        assert_eq!(parse_locate("```\ntap 120 900\n```"), Some((120, 900)));
        assert_eq!(parse_locate("not found"), None);
        assert_eq!(parse_locate("tap 1500 10"), None, "off-grid is dropped");
    }

    /// One-shot HTTP server that answers with `body` and records the request.
    async fn serve_once(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buf = vec![0u8; 8192];
            let read = socket.read(&mut buf).await.expect("read");
            let request = String::from_utf8_lossy(&buf[..read]).into_owned();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                 content-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket.write_all(response.as_bytes()).await.expect("write");
            request
        });
        (format!("http://{addr}"), handle)
    }

    /// OpenAI-compatible SSE carrying one assistant text delta.
    const SSE_TEXT: &str =
        "data: {\"choices\":[{\"delta\":{\"content\":\"#2\"}}]}\n\ndata: [DONE]\n\n";

    #[tokio::test]
    async fn a_real_request_and_sse_stream_grounds_the_element() {
        let (base_url, server) = serve_once(SSE_TEXT).await;
        let request = GenerationRequest {
            provider_id: "openai".to_owned(),
            base_url,
            api_key: "test-key".to_owned(),
            model: "gpt-test".to_owned(),
            thinking: mesa_core::ThinkingLevel::Off,
            turns: Vec::new(),
            session_id: String::new(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: 1,
            quota: mesa_proto::QuotaSettings::default(),
        };
        let client = ProviderGroundingClient::from_request(request).expect("routed");
        let elements = vec![
            "Button [Send] at (10, 10)".to_owned(),
            "Button [Cancel] at (20, 20)".to_owned(),
        ];
        let chosen = client
            .choose_element("cancel it", &elements, &CancellationToken::new())
            .await
            .expect("stream ok");
        assert_eq!(chosen, Some(1), "#2 is the second element");
        let sent = server.await.expect("server");
        assert!(
            sent.contains("chat/completions"),
            "the provider URL was used"
        );
        assert!(sent.contains("cancel it"), "the target reached the model");
    }

    #[tokio::test]
    async fn a_cancelled_grounding_call_returns_before_the_response() {
        // A server that never answers: only cancellation can end the call.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.expect("accept");
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let request = GenerationRequest {
            provider_id: "openai".to_owned(),
            base_url: format!("http://{addr}"),
            api_key: "test-key".to_owned(),
            model: "gpt-test".to_owned(),
            thinking: mesa_core::ThinkingLevel::Off,
            turns: Vec::new(),
            session_id: String::new(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: 1,
            quota: mesa_proto::QuotaSettings::default(),
        };
        let client = ProviderGroundingClient::from_request(request).expect("routed");
        let cancel = CancellationToken::new();
        let token = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            token.cancel();
        });
        let started = std::time::Instant::now();
        let result = client.choose_element("x", &["a".to_owned()], &cancel).await;
        assert!(result.is_err(), "a cancelled call is an error, not a hang");
        assert!(started.elapsed() < Duration::from_secs(10));
        server.abort();
    }
}
