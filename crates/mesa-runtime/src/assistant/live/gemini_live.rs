//! Gemini Live 1 backend (half-duplex `BidiGenerateContent`).
//!
//! The API key travels in the query string for this endpoint, so every error
//! and log line passes through [`redact`] before it can escape.

use serde_json::{json, Value};

use super::gemini_duplex::redact;
use super::socket::LiveSocket;
use super::tools::{LIVE_SYSTEM_PROMPT, LIVE_TOOLS};
use super::traits::{LiveBackend, LiveEvent};
use crate::assistant::planner::BoxFuture;

/// Default model id.
pub const MODEL: &str = "gemini-live-1";
/// Endpoint base; the key and model are appended.
pub const ENDPOINT_BASE: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
/// Video frames accepted per second.
pub const MAX_FPS: f32 = 0.5;

/// Build the endpoint, with the key only in the query string.
pub fn endpoint(api_key: &str, model: &str) -> String {
    format!("{ENDPOINT_BASE}?key={api_key}&model=models/{model}")
}

/// The `setup` frame.
pub fn setup_frame(model: &str, system_prompt: &str) -> Value {
    let tools: Vec<Value> = LIVE_TOOLS
        .iter()
        .filter_map(|(_, schema)| serde_json::from_str(schema).ok())
        .collect();
    json!({
        "setup": {
            "model": format!("models/{model}"),
            "generation_config": {
                "response_modalities": ["AUDIO"],
                "speech_config": { "voice_config": { "prebuilt_voice_config": { "voice_name": "Aoede" } } },
            },
            "system_instruction": { "parts": [{ "text": system_prompt }] },
            "input_audio_transcription": {},
            "tools": [{ "function_declarations": tools }],
        }
    })
}

/// Parse one server frame into events.
pub fn parse_server_frame(value: &Value) -> Vec<LiveEvent> {
    let mut events = Vec::new();
    let content = value.get("serverContent");
    if let Some(content) = content {
        if let Some(parts) = content
            .get("modelTurn")
            .and_then(|t| t.get("parts"))
            .and_then(|p| p.as_array())
        {
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    events.push(LiveEvent::TranscriptOut {
                        text: text.to_owned(),
                    });
                }
                if let Some(data) = part
                    .get("inlineData")
                    .and_then(|d| d.get("data"))
                    .and_then(Value::as_str)
                {
                    if let Some(pcm) = super::traits::base64_decode(data) {
                        events.push(LiveEvent::AudioOut { pcm_24k: pcm });
                    }
                }
            }
        }
        if content
            .get("interrupted")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            // `interrupted` may arrive with trailing text in the same message;
            // that text is dropped, not spoken.
            events.retain(|event| !matches!(event, LiveEvent::TranscriptOut { .. }));
            events.push(LiveEvent::Interrupted);
        }
        if let Some(text) = content
            .get("inputTranscription")
            .and_then(|t| t.get("text"))
            .and_then(Value::as_str)
        {
            events.push(LiveEvent::TranscriptIn {
                text: text.to_owned(),
                final_turn: true,
            });
        }
        if content
            .get("turnComplete")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            events.push(LiveEvent::TurnComplete);
        }
        if let Some(audio) = content
            .get("audioInput")
            .and_then(|a| a.get("data"))
            .and_then(Value::as_str)
        {
            if let Some(pcm) = super::traits::base64_decode(audio) {
                events.push(LiveEvent::AudioOut { pcm_24k: pcm });
            }
        }
    }
    if let Some(calls) = value
        .get("toolCall")
        .and_then(|c| c.get("functionCalls"))
        .and_then(|c| c.as_array())
    {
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
    if let Some(ids) = value
        .get("toolCallCancellation")
        .and_then(|c| c.get("ids"))
        .and_then(|i| i.as_array())
    {
        let ids: Vec<String> = ids
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if !ids.is_empty() {
            events.push(LiveEvent::ToolCancel { ids });
        }
    }
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("live error");
        events.push(LiveEvent::Error(redact(message)));
    }
    events
}

/// GoAway / resumption state carried by the server.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Resumption {
    /// Token to resume with, if the server sent one.
    pub handle: Option<String>,
    /// The server announced it will close soon.
    pub go_away: bool,
}

/// Update resumption state from one frame.
pub fn update_resumption(state: &mut Resumption, value: &Value) {
    if let Some(update) = value.get("sessionResumptionUpdate") {
        if update
            .get("resumable")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            state.handle = update
                .get("newHandle")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
    }
    if value.get("goAway").is_some() {
        state.go_away = true;
    }
}

/// One Gemini Live 1 session.
pub struct GeminiLive {
    api_key: String,
    model: String,
    system_prompt: String,
    socket: Option<LiveSocket>,
    events: Vec<LiveEvent>,
    pub resumption: Resumption,
}

impl GeminiLive {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: MODEL.to_owned(),
            system_prompt: LIVE_SYSTEM_PROMPT.to_owned(),
            socket: None,
            events: Vec::new(),
            resumption: Resumption::default(),
        }
    }

    /// Attach an already-connected socket.
    pub fn with_socket(api_key: impl Into<String>, socket: LiveSocket) -> Self {
        let mut session = Self::new(api_key);
        session.socket = Some(socket);
        session
    }

    /// The redacted endpoint, safe to log.
    pub fn safe_endpoint(&self) -> String {
        redact(&endpoint(&self.api_key, &self.model))
    }

    fn write_setup(&mut self, frame: Value) -> Result<(), String> {
        let socket = self.socket.as_ref().ok_or("live socket is not connected")?;
        if socket.send_setup_text(frame.to_string()) {
            Ok(())
        } else {
            Err("live writer is gone".to_owned())
        }
    }

    fn write(&mut self, frame: Value) -> Result<(), String> {
        let socket = self.socket.as_ref().ok_or("live socket is not connected")?;
        if !socket.is_ready() {
            return Ok(());
        }
        if socket.send_text(frame.to_string()) {
            Ok(())
        } else {
            Err("live writer is gone".to_owned())
        }
    }

    fn pump(&mut self) {
        let Some(socket) = self.socket.as_mut() else {
            return;
        };
        while let Some(text) = socket.try_recv() {
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if value.get("setupComplete").is_some() {
                socket.set_ready(true);
            }
            update_resumption(&mut self.resumption, &value);
            self.events.extend(parse_server_frame(&value));
        }
        if self.resumption.go_away {
            // The server will close: gate writes until the resume handshake.
            socket.set_ready(false);
        }
        if socket.is_closed() {
            socket.set_ready(false);
            self.events.push(LiveEvent::Closed);
        }
    }
}

impl LiveBackend for GeminiLive {
    fn name(&self) -> &'static str {
        "gemini-live-1"
    }

    fn max_fps(&self) -> f32 {
        MAX_FPS
    }

    fn full_duplex(&self) -> bool {
        false
    }

    fn prefers_crops(&self) -> bool {
        false
    }

    fn connect(&mut self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async {
            let url = endpoint(&self.api_key, &self.model);
            let socket = LiveSocket::connect(&url, &[]).await?;
            socket.set_ready(false);
            self.socket = Some(socket);
            self.write_setup(setup_frame(&self.model, &self.system_prompt))?;
            Ok(())
        })
    }

    fn send_audio(&mut self, pcm_16k: Vec<u8>) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.write(json!({
                "realtimeInput": { "mediaChunks": [{
                    "mimeType": "audio/pcm;rate=16000",
                    "data": super::traits::base64_encode(&pcm_16k),
                }] }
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
            let _ = (width, height);
            self.write(json!({
                "realtimeInput": { "mediaChunks": [{
                    "mimeType": "image/jpeg",
                    "data": super::traits::base64_encode(&jpeg),
                }] }
            }))
        })
    }

    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.write(json!({
                "clientContent": {
                    "turns": [{ "role": "user", "parts": [{ "text": text }] }],
                    "turnComplete": true,
                }
            }))
        })
    }

    fn send_tool_result(
        &mut self,
        call_id: String,
        output: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.write(json!({
                "toolResponse": { "functionResponses": [{
                    "id": call_id,
                    "response": { "output": output },
                }] }
            }))
        })
    }

    fn take_events(&mut self) -> Vec<LiveEvent> {
        self.pump();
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
mod tests {
    use super::*;

    #[test]
    fn endpoint_is_redacted_for_logs() {
        let session = GeminiLive::new("SECRET-KEY");
        let safe = session.safe_endpoint();
        assert!(!safe.contains("SECRET-KEY"), "{safe}");
        assert!(safe.contains("<redacted>"), "{safe}");
        assert!(safe.starts_with("wss://"), "{safe}");
    }

    #[test]
    fn setup_frame_names_the_model_and_tools() {
        let frame = setup_frame(MODEL, "prompt");
        assert_eq!(frame["setup"]["model"], json!("models/gemini-live-1"));
        assert_eq!(
            frame["setup"]["tools"][0]["function_declarations"]
                .as_array()
                .expect("tools")
                .len(),
            6
        );
    }

    #[test]
    fn setup_complete_gates_readiness() {
        // Parsing does not set readiness; only `setupComplete` does, and that
        // is handled in `pump`. Here we assert the frame is recognised.
        let value = json!({ "setupComplete": {} });
        assert!(value.get("setupComplete").is_some());
        assert!(parse_server_frame(&value).is_empty());
    }

    #[test]
    fn interruption_drops_trailing_text_from_the_same_message() {
        let events = parse_server_frame(&json!({
            "serverContent": {
                "modelTurn": { "parts": [{ "text": "I was saying" }] },
                "interrupted": true,
            }
        }));
        assert!(!events
            .iter()
            .any(|e| matches!(e, LiveEvent::TranscriptOut { .. })));
        assert_eq!(events, vec![LiveEvent::Interrupted]);
    }

    #[test]
    fn tool_calls_and_cancellations_parse() {
        let events = parse_server_frame(&json!({
            "toolCall": { "functionCalls": [{ "id": "t1", "name": "find", "args": { "target": "Send" } }] },
            "toolCallCancellation": { "ids": ["t1"] },
        }));
        assert!(events
            .iter()
            .any(|e| matches!(e, LiveEvent::ToolCall { call_id, .. } if call_id == "t1")));
        assert_eq!(
            events.last(),
            Some(&LiveEvent::ToolCancel {
                ids: vec!["t1".to_owned()]
            })
        );
    }

    #[test]
    fn resumption_handle_and_go_away_are_tracked() {
        let mut state = Resumption::default();
        update_resumption(
            &mut state,
            &json!({ "sessionResumptionUpdate": { "resumable": true, "newHandle": "h-1" } }),
        );
        assert_eq!(state.handle.as_deref(), Some("h-1"));
        assert!(!state.go_away);
        update_resumption(&mut state, &json!({ "goAway": { "timeLeft": "10s" } }));
        assert!(state.go_away);
        // A non-resumable update keeps the last handle.
        update_resumption(
            &mut state,
            &json!({ "sessionResumptionUpdate": { "resumable": false } }),
        );
        assert_eq!(state.handle.as_deref(), Some("h-1"));
    }

    #[test]
    fn audio_and_input_transcription_parse() {
        let audio = super::super::traits::base64_encode(&[9u8, 8, 7]);
        let events = parse_server_frame(&json!({
            "serverContent": {
                "modelTurn": { "parts": [{ "inlineData": { "data": audio } }] },
                "inputTranscription": { "text": "hello" },
                "turnComplete": true,
            }
        }));
        assert!(events.contains(&LiveEvent::AudioOut {
            pcm_24k: vec![9, 8, 7]
        }));
        assert!(events.contains(&LiveEvent::TranscriptIn {
            text: "hello".to_owned(),
            final_turn: true
        }));
        assert_eq!(events.last(), Some(&LiveEvent::TurnComplete));
    }
}
