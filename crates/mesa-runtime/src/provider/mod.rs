//! Provider adapters and the transport-agnostic streaming contract.
//!
//! Adapters describe an HTTP request as plain data and return a parser for its
//! SSE events. An HTTP client plugs in later behind [`ChunkSource`], so no
//! sockets or TLS stack are needed to exercise the parsers and cancellation.

mod anthropic;
mod catalog;
mod gateway;
mod gemini;
mod openai;
mod pump;
pub mod quota;
mod responses;
mod sse;
pub mod tool_loop;
pub mod tools;
mod video_tool;

pub use anthropic::{AnthropicAdapter, AnthropicParser};
pub use catalog::{
    catalog_models, current_model, OPENCODE_ANTHROPIC_MODELS, OPENCODE_OPENAI_MODELS,
};
pub use gateway::{
    apply_gateway_headers, canonical_provider_id, dialect_for, is_local_provider, is_opencode_host,
    local_provider_config, opencode_base, opencode_route, opencode_session_uuid, resolve_adapter,
    Route,
};
pub use gemini::{GeminiAdapter, GeminiParser};
pub use openai::{OpenAiCompatibleAdapter, OpenAiParser};
pub use pump::{pump_sse, ChunkSource, PumpOutcome};
pub use quota::compact_history;
pub use responses::{is_openai_host, ResponsesAdapter};
pub use sse::{SseDecoder, SseEvent};
pub use tool_loop::{execute_tool_calls, execute_tool_calls_with_mcp, ApiMcpServices};
pub use tools::{
    confine_path, execute_builtin, is_acting, is_builtin_tool, is_mutating_tool, tool_schemas,
    Dialect, McpToolDef, ParsedToolCall, ToolResultData, ToolSet, ToolWorkspace, MUTATING_TOOLS,
    READ_ONLY_TOOLS,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use mesa_core::{MessageRole, ThinkingLevel};
use serde_json::Value;

use crate::attachments::video::{
    choose_video_strategy, inline_payload_fits, video_note, VideoStrategy,
};
use crate::attachments::StagedAttachment;

/// One decoded, coalescing-friendly event from a provider stream.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    Text(String),
    Thinking(String),
    Usage {
        input_tokens: Option<u32>,
        output_tokens: Option<u32>,
        /// Prompt-cache read tokens (subset of the total input count).
        cached_input_tokens: u32,
        /// Reasoning/thinking tokens reported beside the output count.
        thinking_tokens: u32,
    },
    /// One completed set of model tool calls from this SSE response.
    ToolCalls(Vec<ParsedToolCall>),
    /// One completed signed Anthropic extended-thinking block from this
    /// SSE response, captured so the tool loop can replay it verbatim
    /// ahead of the assistant tool-use turn that follows it.
    ThinkingBlocks(Vec<ThinkingBlock>),
    /// Why the provider stopped this response (`max_tokens`, `length`,
    /// `MAX_TOKENS`, `stop`, `tool_calls`, …). Collected by the generation
    /// engine so a truncated reply can auto-continue instead of cutting
    /// off dead; never forwarded as text.
    FinishReason(String),
    Done,
    Error(String),
}

/// Turns an SSE event into zero or more stream events.
pub trait StreamParser: Send {
    fn on_event(&mut self, ev: &SseEvent) -> Vec<StreamEvent>;
}

/// One signed Anthropic extended-thinking block.
///
/// Anthropic requires the exact `thinking`/`signature` pair a response
/// carried to be replayed unmodified ahead of the `tool_use` blocks that
/// followed it, so the parser captures both and the tool loop stores them
/// on the assistant turn. Empty for every other dialect (and for history
/// replayed from SQLite, which never persisted signatures).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThinkingBlock {
    pub thinking: String,
    pub signature: String,
}

/// One conversation turn sent to a provider.
#[derive(Clone, PartialEq)]
pub struct ChatTurn {
    pub role: MessageRole,
    pub content: String,
    /// Structured calls issued by this (assistant) turn, if any.
    pub tool_calls: Vec<ParsedToolCall>,
    /// Structured results answering earlier calls, if any.
    pub tool_results: Vec<ToolResultData>,
    /// Signed Anthropic thinking blocks issued by this (assistant) turn,
    /// replayed verbatim ahead of its tool calls; empty otherwise.
    /// `ChatTurn` is never (de)serialised, so no `#[serde(default)]` is
    /// needed — every construction goes through [`ChatTurn::new`].
    pub thinking_blocks: Vec<ThinkingBlock>,
    /// The pictures that came with these words, if the turn is an earlier one. Those of the
    /// newest words are in the request.
    pub files: Vec<StagedAttachment>,
}

impl ChatTurn {
    pub fn new(role: MessageRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            thinking_blocks: Vec::new(),
            files: Vec::new(),
        }
    }

    /// Whether this turn carries structured tool data instead of plain text.
    pub fn has_tool_data(&self) -> bool {
        !self.tool_calls.is_empty() || !self.tool_results.is_empty()
    }
}

/// Binary-ready inputs decoded from staged attachments.
pub(crate) struct MultimodalParts {
    /// Plain-text note naming attachments that have no binary representation.
    pub note: String,
    pub images: Vec<(String, String)>,
    pub videos: Vec<(String, String)>,
}

impl MultimodalParts {
    /// Captures are already bounded in memory. Reuse the adapter's image
    /// encoding without a filesystem round trip or a persistent attachment.
    fn with_screen(mut self, jpeg: Option<&[u8]>) -> Self {
        if let Some(bytes) = jpeg {
            self.images
                .push(("image/jpeg".to_owned(), STANDARD.encode(bytes)));
        }
        self
    }

    /// `words` with the note about files that the service cannot take.
    pub(crate) fn words(&self, words: &str) -> String {
        if self.note.is_empty() {
            return words.to_owned();
        }
        format!("{words}\n\n{}", self.note)
    }

    pub(crate) fn has_binary(&self) -> bool {
        !self.images.is_empty() || !self.videos.is_empty()
    }
}

const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
/// Cap on binary inputs per turn. Video keyframes arrive as extra image
/// chips (up to 8 per video, see `choose_video_strategy`), so a cap of 4
/// silently truncated a single video to 4 frames. Count attachments, not
/// parts, against this budget so one video's full frame set survives.
const MAX_BINARY_INPUTS: usize = 16;

/// What goes with the words of `turn`: the pictures it came with, and for the newest words of
/// the user (`newest`) also the files of the request and the picture of the screen.
pub(crate) fn parts_of(
    request: &GenerationRequest,
    turn: &ChatTurn,
    newest: bool,
    screen: Option<&[u8]>,
) -> MultimodalParts {
    let mut files = turn.files.clone();
    if newest {
        files.extend(request.attachments.iter().cloned());
    }
    multimodal_parts(&request.provider_id, &request.model, &files)
        .with_screen(screen.filter(|_| newest))
}

/// Read staged attachments into provider-neutral, base64-encoded parts.
///
/// Images with a readable, bounded payload become image parts. Videos are
/// inlined only when the shared strategy selects native upload and the base64
/// payload fits Gemini's inline ceiling; every other video is described by a
/// short text note. An attachment never blocks the text turn from being sent.
pub(crate) fn multimodal_parts(
    provider_id: &str,
    model_id: &str,
    attachments: &[StagedAttachment],
) -> MultimodalParts {
    let mut parts = MultimodalParts {
        note: String::new(),
        images: Vec::new(),
        videos: Vec::new(),
    };
    let mut omitted = 0usize;
    for attachment in attachments {
        let mime = if attachment.mime.is_empty() {
            "application/octet-stream".to_owned()
        } else {
            attachment.mime.clone()
        };
        if mime.starts_with("image/") {
            if parts.images.len() + parts.videos.len() >= MAX_BINARY_INPUTS {
                omitted += 1;
                continue;
            }
            push_image(&mut parts, attachment, &mime);
        } else if mime.starts_with("video/") {
            collect_video(
                &mut parts,
                provider_id,
                model_id,
                attachment,
                &mime,
                &mut omitted,
            );
        } else if crate::attachments::text::words_of(attachment).is_none() {
            // The words of a text file are in the message already.
            push_note(&mut parts, attachment, "unsupported type");
        }
    }
    if omitted > 0 {
        if !parts.note.is_empty() {
            parts.note.push('\n');
        }
        parts
            .note
            .push_str(&format!("[{omitted} more attachment(s) omitted]"));
    }
    parts
}

fn push_image(parts: &mut MultimodalParts, attachment: &StagedAttachment, mime: &str) {
    let small = std::fs::read(crate::attachments::sent_copy(&attachment.local_path)).ok();
    if let Some(bytes) = small {
        let jpeg = "image/jpeg".to_owned();
        parts.images.push((jpeg, STANDARD.encode(bytes)));
    } else if let Some(bytes) = read_bounded(attachment) {
        parts.images.push((mime.to_owned(), STANDARD.encode(bytes)));
    } else {
        push_note(parts, attachment, "could not be read");
    }
}

fn push_video_frames(
    parts: &mut MultimodalParts,
    frames: &[StagedAttachment],
    omitted: &mut usize,
) {
    for frame in frames {
        if parts.images.len() + parts.videos.len() >= MAX_BINARY_INPUTS {
            *omitted += 1;
            continue;
        }
        let frame_mime = if frame.mime.is_empty() {
            "image/jpeg"
        } else {
            frame.mime.as_str()
        };
        push_image(parts, frame, frame_mime);
    }
}

fn read_bounded(attachment: &StagedAttachment) -> Option<Vec<u8>> {
    use std::io::Read as _;

    if attachment.size_bytes > MAX_ATTACHMENT_BYTES {
        return None;
    }
    // Declared size is metadata only; cap the actual read as well.
    let mut bytes = Vec::new();
    std::fs::File::open(&attachment.local_path)
        .ok()?
        .take(MAX_ATTACHMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
        None
    } else {
        Some(bytes)
    }
}

fn collect_video(
    parts: &mut MultimodalParts,
    provider_id: &str,
    model_id: &str,
    attachment: &StagedAttachment,
    mime: &str,
    omitted: &mut usize,
) {
    // Request building is pure: no duration probe here. A zero duration selects
    // the smallest keyframe set for providers without native video support.
    let strategy = choose_video_strategy(provider_id, model_id, attachment.size_bytes, 0.0);
    if !matches!(strategy, VideoStrategy::NativeVideo) || provider_id != "gemini" {
        push_strategy_note(parts, attachment, &strategy);
        push_video_frames(parts, &attachment.video_frames, omitted);
        return;
    }
    let Some(bytes) = read_bounded(attachment) else {
        push_note(parts, attachment, "could not be read");
        return;
    };
    let encoded = STANDARD.encode(bytes);
    if !inline_payload_fits(encoded.len()) {
        push_note(parts, attachment, "too large to inline");
        push_video_frames(parts, &attachment.video_frames, omitted);
        return;
    }
    if parts.images.len() + parts.videos.len() >= MAX_BINARY_INPUTS {
        *omitted += 1;
        return;
    }
    parts.videos.push((mime.to_owned(), encoded));
}

fn push_strategy_note(
    parts: &mut MultimodalParts,
    attachment: &StagedAttachment,
    strategy: &VideoStrategy,
) {
    if !parts.note.is_empty() {
        parts.note.push('\n');
    }
    parts.note.push_str(&video_note(
        &attachment.name,
        attachment.size_bytes,
        strategy,
    ));
    // Image-only models can sample the video themselves on demand.
    let relative = crate::attachments::attachment_relative(&attachment.local_path);
    parts.note.push_str(&format!(
        " To see more of it, call the video_frames tool with path \
         {relative} (optionally count, start_sec, end_sec)."
    ));
}

fn push_note(parts: &mut MultimodalParts, attachment: &StagedAttachment, reason: &str) {
    if !parts.note.is_empty() {
        parts.note.push('\n');
    }
    parts.note.push_str(&format!(
        "[{}: {} ({} bytes, {reason})]",
        attachment.kind, attachment.name, attachment.size_bytes
    ));
}

/// Everything needed to build one provider request.
///
/// Deliberately has no `Debug` implementation: `api_key` must never appear in
/// a log line, and neither must the headers derived from it.
#[derive(Clone, PartialEq)]
pub struct GenerationRequest {
    pub provider_id: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub thinking: ThinkingLevel,
    pub turns: Vec<ChatTurn>,
    /// Stable SQLite session id, used to derive the OpenCode gateway header.
    pub session_id: String,
    /// Extra non-secret request headers (gateway session, ...).
    pub extra_headers: Vec<(String, String)>,
    /// Staged multimodal inputs attached to the final user turn.
    pub attachments: Vec<crate::attachments::StagedAttachment>,
    /// Workspace/MCP tools offered in this request. `Some` for every
    /// direct-API turn in an attached project workspace; the generation
    /// engine may only clear it after a provider genuinely rejects the
    /// tool schema, and then only with a visible in-turn notice (never
    /// silently). Tool iterations are **unlimited** — bounded only by the
    /// user tapping Stop, a fatal error, or the identical-failing-call
    /// runaway guard in `tool_loop`.
    pub tool_set: Option<ToolSet>,
    /// How many times a `max_tokens`/`length`-truncated reply stitches
    /// itself automatically before pausing for the manual Continue chip.
    pub auto_continue_limit: usize,
    /// Quota Saver controls for this turn (cache breakpoints, history
    /// compaction budgets); defaults come from Settings at dispatch.
    pub quota: mesa_proto::QuotaSettings,
}

/// A fully described request, ready for a later HTTP layer to execute.
#[derive(Clone, PartialEq)]
pub struct HttpRequestSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// Failures that can be detected before any bytes go on the wire.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("unknown provider: {0}")]
    UnknownProvider(String),
    #[error("provider configuration error: {0}")]
    Config(String),
}

/// Builds requests and the matching SSE parser for one provider API.
pub trait ProviderAdapter: Send + Sync {
    fn build_request(&self, req: &GenerationRequest) -> Result<HttpRequestSpec, ProviderError> {
        self.build_request_with_screen(req, None)
    }
    fn build_request_with_screen(
        &self,
        req: &GenerationRequest,
        screen: Option<&[u8]>,
    ) -> Result<HttpRequestSpec, ProviderError>;
    fn parser(&self) -> Box<dyn StreamParser>;
}

/// Select an adapter by the stable provider id carried in SQLite and on wire.
pub fn adapter_for(provider_id: &str) -> Option<Box<dyn ProviderAdapter>> {
    match provider_id {
        "anthropic" => Some(Box::new(AnthropicAdapter)),
        "openai" | "custom" | "local-gguf" => Some(Box::new(OpenAiCompatibleAdapter)),
        "gemini" => Some(Box::new(GeminiAdapter)),
        _ => None,
    }
}

/// Drop blank turns, fold adjacent same-role turns and discard leading
/// assistant turns so a replay can never prompt a model with its own answer.
pub fn normalize_turns(turns: Vec<ChatTurn>) -> Vec<ChatTurn> {
    let mut merged: Vec<ChatTurn> = Vec::new();
    for turn in turns {
        if turn.content.trim().is_empty() && !turn.has_tool_data() {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if last.role == turn.role && !last.has_tool_data() && !turn.has_tool_data() {
                last.content.push_str("\n\n");
                last.content.push_str(&turn.content);
                last.files.extend(turn.files);
                continue;
            }
        }
        merged.push(turn);
    }
    let first_real = merged
        .iter()
        .position(|turn| turn.role != MessageRole::Assistant)
        .unwrap_or(merged.len());
    merged.drain(..first_real);
    merged
}

/// Join a provider base URL with a path suffix, tolerating stray slashes.
pub fn join_url(base: &str, suffix: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        suffix.trim_start_matches('/')
    )
}

/// Reject a request that lacks the two fields every provider needs.
pub(crate) fn validate_request(req: &GenerationRequest) -> Result<(), ProviderError> {
    if req.base_url.trim().is_empty() {
        return Err(ProviderError::Config("Base URL is not set".to_owned()));
    }
    if req.model.trim().is_empty() {
        return Err(ProviderError::Config("No model selected".to_owned()));
    }
    Ok(())
}

/// Read an optional non-negative JSON token count.
pub(crate) fn token_u32(value: &Value, key: &str) -> Option<u32> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

/// Best-effort extraction of a provider's error text from a JSON body.
///
/// Covers the common `{"error":{"message":...}}`, typed Anthropic/OpenAI
/// errors and Gemini's top-level `{"message":...}` shape.
pub fn extract_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    if let Some(error) = value.get("error") {
        return error_detail(error).or_else(|| top_level_detail(&value));
    }
    top_level_detail(&value)
}

/// One upstream error detail, preferring OpenRouter's `error.metadata` block
/// (`provider_name`, verbatim `raw`, `error_type`) over the generic fields.
fn error_detail(error: &Value) -> Option<String> {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str());
    let metadata = error.get("metadata");
    let raw = metadata
        .and_then(|meta| meta.get("raw"))
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty());
    let provider_name = metadata
        .and_then(|meta| meta.get("provider_name"))
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty());
    let error_type = metadata
        .and_then(|meta| meta.get("error_type"))
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty());
    let kind = error
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| error.get("code").and_then(code_text));
    if raw.is_none() && message.is_none() && kind.is_none() && provider_name.is_none() {
        return None;
    }
    // The verbatim upstream reason wins; `error.message` is the fallback.
    let main = raw.or(message).unwrap_or_default();
    let main = if let Some(kind) = kind.filter(|kind| !main.contains(kind.as_str())) {
        if main.is_empty() {
            kind
        } else if metadata.is_some() {
            main.to_owned()
        } else {
            format!("{kind}: {main}")
        }
    } else {
        main.to_owned()
    };
    let mut detail = match provider_name {
        Some(provider) if !main.is_empty() => format!("({provider}): {main}"),
        Some(provider) => format!("({provider})"),
        None => main,
    };
    if let Some(error_type) = error_type.filter(|kind| !detail.contains(*kind)) {
        detail = format!("{detail} [{error_type}]");
    }
    Some(detail)
}

/// `error.code` may be numeric (OpenRouter uses `403`) or a string slug.
fn code_text(code: &Value) -> Option<String> {
    code.as_str()
        .map(str::to_owned)
        .or_else(|| code.as_i64().map(|number| number.to_string()))
        .or_else(|| code.as_u64().map(|number| number.to_string()))
}

fn top_level_detail(value: &Value) -> Option<String> {
    value
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::{
        adapter_for, extract_error_message, join_url, multimodal_parts, normalize_turns,
        validate_request, ChatTurn, GenerationRequest, ProviderError,
    };
    use crate::attachments::{AttachmentKind, StagedAttachment};
    use mesa_core::{MessageRole, ThinkingLevel};

    fn turn(role: MessageRole, content: &str) -> ChatTurn {
        ChatTurn::new(role, content)
    }

    fn request() -> GenerationRequest {
        GenerationRequest {
            provider_id: "anthropic".to_owned(),
            base_url: "https://api.example.test".to_owned(),
            api_key: "secret".to_owned(),
            model: "model-1".to_owned(),
            thinking: ThinkingLevel::Off,
            turns: Vec::new(),
            session_id: "session-1".to_owned(),
            extra_headers: Vec::new(),
            attachments: Vec::new(),
            tool_set: None,
            auto_continue_limit: crate::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
            quota: mesa_proto::QuotaSettings::default(),
        }
    }

    #[test]
    fn assistant_jpeg_is_inline_on_only_the_last_question_in_every_dialect() {
        let mut req = request();
        req.turns = vec![
            turn(MessageRole::User, "old"),
            turn(MessageRole::Assistant, "answer"),
            turn(MessageRole::User, "current"),
        ];
        for id in ["local-gguf", "openai", "custom", "anthropic", "gemini"] {
            req.provider_id = id.into();
            let adapter = adapter_for(id).unwrap();
            let spec = adapter
                .build_request_with_screen(&req, Some(b"ABC"))
                .unwrap();
            let body = &spec.body;
            match id {
                "anthropic" => {
                    let parts = &body["messages"][2]["content"];
                    assert_eq!(parts[1]["source"]["data"], "QUJD");
                    assert_eq!(parts[1]["source"]["media_type"], "image/jpeg");
                }
                "gemini" => {
                    let parts = &body["contents"][2]["parts"];
                    assert_eq!(parts[1]["inline_data"]["data"], "QUJD");
                    assert_eq!(parts[1]["inline_data"]["mime_type"], "image/jpeg");
                }
                _ => {
                    let parts = &body["messages"][2]["content"];
                    assert_eq!(parts[0]["text"], "current");
                    assert_eq!(parts[1]["image_url"]["url"], "data:image/jpeg;base64,QUJD");
                }
            }
            assert_eq!(body.to_string().matches("QUJD").count(), 1);
            let text = adapter.build_request(&req).unwrap();
            assert!(!text.body.to_string().contains("QUJD"));
        }
    }

    fn video_attachment(path: &str) -> StagedAttachment {
        StagedAttachment {
            id: "v1".to_owned(),
            name: "clip.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            size_bytes: 8,
            guest_path: "/workspace/clip.mp4".to_owned(),
            local_path: path.to_owned(),
            thumbnail: String::new(),
            kind: AttachmentKind::Video,
            detail: String::new(),
            video_frames: Vec::new(),
        }
    }

    #[test]
    fn a_text_file_stands_in_the_message_already() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stage = |name: &str, bytes: &[u8]| {
            let bytes = bytes.to_vec();
            crate::attachments::stage_bytes(dir.path(), name, String::new(), bytes, "f1")
        };
        let text = stage("plan.md", b"# Plan").expect("text");
        assert!(multimodal_parts("openai", "gpt-4o", &[text])
            .note
            .is_empty());
        let zip = stage("a.zip", b"PK\x03\x04\0").expect("zip");
        let parts = multimodal_parts("openai", "gpt-4o", &[zip]);
        assert!(parts.note.contains("a.zip"));
    }

    #[test]
    fn empty_attachments_add_no_parts_or_notes() {
        let parts = multimodal_parts("gemini", "gemini-test", &[]);
        assert!(parts.note.is_empty());
        assert!(parts.images.is_empty());
        assert!(parts.videos.is_empty());
        assert!(!parts.has_binary());
    }

    #[test]
    fn videos_are_noted_when_they_cannot_be_sent_natively() {
        let parts = multimodal_parts("openai", "gpt-4o", &[video_attachment("missing.mp4")]);
        assert!(parts.videos.is_empty());
        assert!(parts.note.contains("keyframes advised"));
        assert!(parts.note.contains("clip.mp4"));
        assert!(parts
            .note
            .contains("video_frames tool with path .mesa/attachments/missing.mp4"));
        let parts = multimodal_parts("gemini", "gemini-test", &[video_attachment("missing.mp4")]);
        assert!(parts.videos.is_empty());
        assert!(parts.note.contains("could not be read"));
    }

    #[test]
    fn gemini_video_is_inlined_only_within_the_base64_ceiling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("clip.mp4");
        std::fs::write(&path, b"12345678").expect("video bytes");
        let frame_path = dir.path().join("clip-frame-01.jpg");
        std::fs::write(&frame_path, b"JPEGDATA").expect("frame bytes");
        let mut video = video_attachment(&path.to_string_lossy());
        video.video_frames.push(StagedAttachment {
            id: "f1".to_owned(),
            name: "clip-frame-01.jpg".to_owned(),
            mime: "image/jpeg".to_owned(),
            size_bytes: 8,
            guest_path: String::new(),
            local_path: frame_path.to_string_lossy().into_owned(),
            thumbnail: String::new(),
            kind: AttachmentKind::Image,
            detail: String::new(),
            video_frames: Vec::new(),
        });

        // Native-video Gemini sends the video directly and skips internal frames.
        let gemini = multimodal_parts("gemini", "gemini-test", &[video.clone()]);
        assert_eq!(gemini.videos.len(), 1);
        assert!(gemini.images.is_empty());
        assert!(gemini.note.is_empty());

        // Image-only providers silently expand the video's internal keyframes.
        let openai = multimodal_parts("openai", "gpt-4o", &[video]);
        assert!(openai.videos.is_empty());
        assert_eq!(openai.images.len(), 1);
        assert_eq!(openai.images[0].0, "image/jpeg");
    }

    #[test]
    fn selects_adapters_by_provider_id() {
        assert!(adapter_for("anthropic").is_some());
        assert!(adapter_for("openai").is_some());
        assert!(adapter_for("custom").is_some());
        assert!(adapter_for("gemini").is_some());
        assert!(adapter_for("local-gguf").is_some());
        assert!(adapter_for("other").is_none());
    }

    #[test]
    fn local_gguf_routes_to_the_openai_adapter_without_a_key() {
        let mut req = request();
        req.provider_id = "local-gguf".to_owned();
        req.base_url = mesa_proto::LOCAL_LLM_BASE_URL.to_owned();
        req.api_key.clear();
        req.model = "model-q4_k_m.gguf".to_owned();
        let (adapter, routed) = crate::provider::resolve_adapter(&req).expect("local adapter");
        let spec = adapter.build_request(&routed).expect("local request");
        assert_eq!(spec.url, "http://127.0.0.1:9931/v1/chat/completions");
        assert_eq!(spec.headers.len(), 1, "no authorization header is sent");
        assert_eq!(spec.body["model"], "model-q4_k_m.gguf");
    }

    #[test]
    fn normalizes_turns() {
        let out = normalize_turns(vec![
            turn(MessageRole::Assistant, "drop me"),
            turn(MessageRole::User, "hello"),
            turn(MessageRole::User, "world"),
            turn(MessageRole::Assistant, ""),
            turn(MessageRole::Assistant, "first"),
            turn(MessageRole::Assistant, "second"),
            turn(MessageRole::System, "sys"),
        ]);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].content, "hello\n\nworld");
        assert_eq!(out[1].content, "first\n\nsecond");
        assert_eq!(out[2].role, MessageRole::System);
    }

    #[test]
    fn joins_url_slashes() {
        assert_eq!(
            join_url("https://api.example.test/", "/v1/messages"),
            "https://api.example.test/v1/messages"
        );
        assert_eq!(
            join_url("https://api.example.test/v1", "chat/completions"),
            "https://api.example.test/v1/chat/completions"
        );
    }

    #[test]
    fn reports_missing_base_url_and_model() {
        let mut req = request();
        req.base_url.clear();
        assert!(matches!(
            validate_request(&req),
            Err(ProviderError::Config(m)) if m == "Base URL is not set"
        ));
        req.base_url = "https://api.example.test".to_owned();
        req.model.clear();
        assert!(matches!(
            validate_request(&req),
            Err(ProviderError::Config(m)) if m == "No model selected"
        ));
    }

    #[test]
    fn extracts_nested_and_plain_error_text() {
        assert_eq!(
            extract_error_message(r#"{"error":{"message":"bad request"}}"#).as_deref(),
            Some("bad request")
        );
        assert_eq!(
            extract_error_message(r#"{"error":"plain failure"}"#).as_deref(),
            Some("plain failure")
        );
        assert_eq!(extract_error_message("not json"), None);
        assert_eq!(
            extract_error_message(r#"{"error":{"type":"invalid_request","message":"bad model"}}"#)
                .as_deref(),
            Some("invalid_request: bad model")
        );
        assert_eq!(
            extract_error_message(r#"{"message":"top level"}"#).as_deref(),
            Some("top level")
        );
    }

    #[test]
    fn extracts_openrouter_metadata_403_detail() {
        let body = r#"{"error":{"message":"Provider returned error","code":403,"metadata":{"provider_name":"OpenAI","raw":"This account is not eligible to use this model","error_type":"forbidden","moderation":"none"}}}"#;
        let detail = extract_error_message(body).expect("detail");
        assert!(detail.contains("(OpenAI)"), "{detail}");
        assert!(
            detail.contains("not eligible to use this model"),
            "{detail}"
        );
        assert!(detail.contains("[forbidden]"), "{detail}");
        // No metadata: numeric code still surfaces as the kind prefix.
        assert_eq!(
            extract_error_message(r#"{"error":{"message":"boom","code":429}}"#).as_deref(),
            Some("429: boom")
        );
    }
}
