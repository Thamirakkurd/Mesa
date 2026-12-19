//! Gemini Live Duplex backend.
//!
//! Full-duplex audio+video over one WebSocket. The `ready` gate is the fix for
//! the reconnect race in the prototype: it is cleared before a socket is
//! closed and only set again once the server confirms the new interaction, so
//! no audio or frame can be written into a half-open socket.

use serde_json::{json, Value};

use super::socket::LiveSocket;
use super::tools::{LIVE_SYSTEM_PROMPT, LIVE_TOOLS};
use super::traits::{silence_16k, LiveBackend, LiveEvent};
use crate::assistant::planner::BoxFuture;

/// Default model id.
pub const MODEL: &str = "gemini-live-duplex-1";
/// Endpoint for the duplex interaction API.
pub const ENDPOINT: &str = "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
/// Thinking level: `minimal` is rejected by the API, so `low` is the floor.
pub const THINKING_LEVEL: &str = "low";
/// Keepalive cadence while the microphone is idle.
pub const KEEPALIVE: std::time::Duration = std::time::Duration::from_millis(100);
/// Silence payload length: 100ms of 16kHz PCM16.
pub const KEEPALIVE_BYTES: usize = 3200;
/// Video frames accepted per second.
pub const MAX_FPS: f32 = 1.0;
/// Longest edge of a video frame.
pub const MAX_FRAME_EDGE: u32 = 1280;

/// Configuration for one duplex session.
#[derive(Debug, Clone)]
pub struct DuplexConfig {
    pub api_key: String,
    pub model: String,
    pub system_prompt: String,
}

impl DuplexConfig {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: MODEL.to_owned(),
            system_prompt: LIVE_SYSTEM_PROMPT.to_owned(),
        }
    }
}

/// The handshake frame sent once the socket is open.
pub fn handshake_frame(config: &DuplexConfig) -> Value {
    let tools: Vec<Value> = LIVE_TOOLS
        .iter()
        .filter_map(|(_, schema)| serde_json::from_str(schema).ok())
        .collect();
    json!({
        "interaction": {
            "create": {
                "model": config.model,
                "store": false,
                "generation_config": {
                    "audio_config": { "input_stream": "audio/pcm;rate=16000" }
                },
                "thinking_level": THINKING_LEVEL,
                "system_instruction": config.system_prompt,
                "tools": tools,
            }
        }
    })
}

/// Parse one server frame into events.
///
/// `interim` transcripts are skipped: only final text is shown.
pub fn parse_server_frame(value: &Value) -> Vec<LiveEvent> {
    let mut events = Vec::new();
    // A helper fn instead of a closure: the closure would hold a mutable
    // borrow of `events` while the rest of the parser also pushes to it.
    fn transcript(events: &mut Vec<LiveEvent>, text: &Value, final_turn: bool) {
        if let Some(text) = text.as_str() {
            if !text.is_empty() {
                events.push(LiveEvent::TranscriptOut {
                    text: text.to_owned(),
                });
                if final_turn {
                    events.push(LiveEvent::TurnComplete);
                }
            }
        }
    }
    if let Some(audio) = value
        .get("output")
        .and_then(|o| o.get("audio"))
        .and_then(|a| a.get("append"))
    {
        if let Some(data) = audio.get("data").and_then(Value::as_str) {
            if let Some(pcm) = super::traits::base64_decode(data) {
                events.push(LiveEvent::AudioOut { pcm_24k: pcm });
            }
        }
    }
    if let Some(start) = value
        .get("output")
        .and_then(|o| o.get("transcript"))
        .and_then(|t| t.get("start"))
    {
        transcript(
            &mut events,
            start.get("text").unwrap_or(&Value::Null),
            false,
        );
    }
    if let Some(delta) = value
        .get("output")
        .and_then(|o| o.get("transcript"))
        .and_then(|t| t.get("delta"))
    {
        transcript(
            &mut events,
            delta.get("text").unwrap_or(&Value::Null),
            false,
        );
    }
    if let Some(stop) = value
        .get("output")
        .and_then(|o| o.get("transcript"))
        .and_then(|t| t.get("stop"))
    {
        transcript(&mut events, stop.get("text").unwrap_or(&Value::Null), true);
    }
    if let Some(input) = value.get("input").and_then(|i| i.get("transcript")) {
        if input
            .get("interim")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            // Skip interim input transcripts.
        } else if let Some(text) = input.get("text").and_then(Value::as_str) {
            events.push(LiveEvent::TranscriptIn {
                text: text.to_owned(),
                final_turn: input.get("final").and_then(Value::as_bool).unwrap_or(true),
            });
        }
    }
    if let Some(calls) = value.get("function_call").and_then(|c| c.as_array()) {
        for call in calls {
            events.push(LiveEvent::ToolCall {
                call_id: call
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                name: call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                args: call
                    .get("args")
                    .map(|a| a.to_string())
                    .unwrap_or_else(|| "{}".to_owned()),
            });
        }
    }
    if value
        .get("output")
        .and_then(|o| o.get("interrupted"))
        .is_some()
        || value.get("interrupted").is_some()
    {
        events.push(LiveEvent::Interrupted);
    }
    if value
        .get("interaction")
        .and_then(|i| i.get("completed"))
        .is_some()
        || value
            .get("interaction")
            .and_then(|i| i.get("cancelled"))
            .is_some()
    {
        events.push(LiveEvent::TurnComplete);
    }
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("live backend error");
        events.push(LiveEvent::Error(redact(message)));
    }
    events
}

/// Strip anything that looks like a key from a message we may log or show.
///
/// Handles the two places a key can hide: a `key=` query parameter (up to the
/// next `&`) and an `x-goog-api-key` header value.
pub fn redact(text: &str) -> String {
    let mut out = redact_query_key(text);
    out = redact_header_key(&out, "x-goog-api-key");
    out
}

/// Replace every `key=<secret>` query value with `<redacted>`.
fn redact_query_key(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("key=") {
        out.push_str(&rest[..at]);
        out.push_str("key=<redacted>");
        let after = &rest[at + 4..];
        match after.find('&') {
            Some(end) => {
                rest = &after[end..];
            }
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Replace the value following `header` (up to whitespace or a comma).
fn redact_header_key(text: &str, header: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(header) {
        out.push_str(&rest[..at + header.len()]);
        out.push_str("=<redacted>");
        let after = &rest[at + header.len()..];
        let end = after
            .find(|c: char| c.is_whitespace() || c == ',')
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// Whether a server frame means the interaction is ready for traffic.
pub fn is_ready_frame(value: &Value) -> bool {
    value.get("interaction").is_some_and(|interaction| {
        interaction.get("created").is_some() || interaction.get("connected").is_some()
    })
}

/// Whether the server asked us to reconnect.
pub fn requires_reconnection(value: &Value) -> bool {
    value
        .get("interaction")
        .and_then(|i| i.get("requires_reconnection"))
        .is_some()
}

/// The reconnect frame.
pub fn reconnect_frame() -> Value {
    json!({ "interaction": { "connect": {} } })
}

/// One duplex session over a [`LiveSocket`].
pub struct GeminiDuplex {
    config: DuplexConfig,
    socket: Option<LiveSocket>,
    events: Vec<LiveEvent>,
    last_audio: std::time::Instant,
    frame_times: std::collections::VecDeque<std::time::Instant>,
}

impl GeminiDuplex {
    pub fn new(config: DuplexConfig) -> Self {
        Self {
            config,
            socket: None,
            events: Vec::new(),
            last_audio: std::time::Instant::now(),
            frame_times: std::collections::VecDeque::new(),
        }
    }

    /// Attach an already-connected socket (tests connect to a local server).
    pub fn with_socket(config: DuplexConfig, socket: LiveSocket) -> Self {
        let mut session = Self::new(config);
        session.socket = Some(socket);
        session
    }

    /// Write an initial handshake or reconnect frame bypassing the readiness gate.
    fn write_setup(&mut self, frame: Value) -> Result<(), String> {
        let socket = self
            .socket
            .as_ref()
            .ok_or("duplex socket is not connected")?;
        if socket.send_setup_text(frame.to_string()) {
            Ok(())
        } else {
            Err("duplex writer is gone".to_owned())
        }
    }

    /// Write one JSON frame if the socket is ready.
    fn write(&mut self, frame: Value) -> Result<(), String> {
        let socket = self
            .socket
            .as_ref()
            .ok_or("duplex socket is not connected")?;
        if !socket.is_ready() {
            // Gated: drop instead of writing into a half-open socket.
            return Ok(());
        }
        if socket.send_text(frame.to_string()) {
            Ok(())
        } else {
            Err("duplex writer is gone".to_owned())
        }
    }

    /// Drain the socket into `events`, handling reconnects.
    fn pump(&mut self) {
        let Some(socket) = self.socket.as_mut() else {
            return;
        };
        while let Some(text) = socket.try_recv() {
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if is_ready_frame(&value) {
                socket.set_ready(true);
            }
            if requires_reconnection(&value) {
                // Clear readiness BEFORE anything else touches the socket.
                socket.set_ready(false);
                if socket.send_setup_text(reconnect_frame().to_string()) {
                    self.events.push(LiveEvent::Activity { active: false });
                }
            }
            self.events.extend(parse_server_frame(&value));
        }
        if socket.is_closed() {
            socket.set_ready(false);
            self.events.push(LiveEvent::Closed);
        }
    }

    /// Send a keepalive when the mic has been idle for one interval.
    fn keepalive_due(&mut self) -> bool {
        if self.last_audio.elapsed() < KEEPALIVE {
            return false;
        }
        self.last_audio = std::time::Instant::now();
        true
    }

    /// Encode a video frame append.
    pub fn video_frame(jpeg: &[u8]) -> Value {
        json!({
            "input": {
                "video": {
                    "append": {
                        "mime_type": "image/jpeg",
                        "data": super::traits::base64_encode(jpeg),
                    }
                }
            }
        })
    }

    /// Whether another frame fits in the 1 FPS budget.
    fn frame_allowed(&mut self) -> bool {
        while let Some(front) = self.frame_times.front() {
            if front.elapsed() >= std::time::Duration::from_secs(1) {
                self.frame_times.pop_front();
            } else {
                break;
            }
        }
        frame_times_ok(&self.frame_times, MAX_FPS)
    }
}

/// Whether `times` leaves room for one more frame at `fps` right now.
///
/// Entries older than one second no longer count: they cannot be re-sent.
pub fn frame_times_ok(times: &std::collections::VecDeque<std::time::Instant>, fps: f32) -> bool {
    let now = std::time::Instant::now();
    let recent = times
        .iter()
        .filter(|at| now.duration_since(**at) < std::time::Duration::from_secs(1))
        .count();
    recent < fps.max(0.1).ceil() as usize
}

impl LiveBackend for GeminiDuplex {
    fn name(&self) -> &'static str {
        "gemini-duplex"
    }

    fn max_fps(&self) -> f32 {
        MAX_FPS
    }

    fn full_duplex(&self) -> bool {
        true
    }

    fn prefers_crops(&self) -> bool {
        false
    }

    fn connect(&mut self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async {
            let headers = [("x-goog-api-key", self.config.api_key.as_str())];
            let socket = LiveSocket::connect(ENDPOINT, &headers).await?;
            // Not ready yet: the handshake answer must arrive first.
            socket.set_ready(false);
            self.socket = Some(socket);
            self.write_setup(handshake_frame(&self.config))?;
            Ok(())
        })
    }

    fn send_audio(&mut self, pcm_16k: Vec<u8>) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.last_audio = std::time::Instant::now();
            self.write(json!({
                "input": { "audio": { "append": {
                    "mime_type": "audio/pcm;rate=16000",
                    "data": super::traits::base64_encode(&pcm_16k),
                } } }
            }))
        })
    }

    fn send_frame(
        &mut self,
        jpeg: Vec<u8>,
        width: u32,
        height: u32,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if width.max(height) > MAX_FRAME_EDGE {
                return Err(format!("frame {width}x{height} exceeds {MAX_FRAME_EDGE}px"));
            }
            if !self.frame_allowed() {
                return Ok(());
            }
            self.frame_times.push_back(std::time::Instant::now());
            self.write(Self::video_frame(&jpeg))
        })
    }

    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move { self.write(json!({ "input": { "text": { "append": text } } })) })
    }

    fn send_tool_result(
        &mut self,
        call_id: String,
        output: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.write(json!({
                "function_response": [{ "id": call_id, "response": { "output": output } }]
            }))
        })
    }

    fn take_events(&mut self) -> Vec<LiveEvent> {
        self.pump();
        if self.keepalive_due() && self.socket.as_ref().is_some_and(|s| s.is_ready()) {
            let silence = silence_16k(100);
            let _ = self.write(json!({
                "input": { "audio": { "append": {
                    "mime_type": "audio/pcm;rate=16000",
                    "data": super::traits::base64_encode(&silence),
                } } }
            }));
        }
        std::mem::take(&mut self.events)
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some(socket) = self.socket.take() {
                socket.close().await;
            }
            self.events.push(LiveEvent::Closed);
        })
    }
}

#[cfg(test)]
#[path = "gemini_duplex/tests.rs"]
mod tests;
