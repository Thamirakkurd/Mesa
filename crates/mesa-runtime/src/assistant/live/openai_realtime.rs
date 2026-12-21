//! OpenAI Realtime backend.
//!
//! Differences from the Gemini backends: the mic stream must be resampled from
//! 16 kHz to 24 kHz, server-side VAD owns turn boundaries, frames are slow
//! (0.5 FPS), and images are managed: only changed-region crops are sent once a
//! full frame exists, and old images are deleted - dependent crops before the
//! full frame they were cut from.

use serde_json::{json, Value};

use super::socket::LiveSocket;
use super::tools::{LIVE_SYSTEM_PROMPT, LIVE_TOOLS};
use super::traits::{
    base64_decode, base64_encode, resample_pcm16_mono, LiveBackend, LiveEvent, MIC_RATE, OUT_RATE,
};
use crate::assistant::planner::BoxFuture;

/// Default model id.
pub const MODEL: &str = "gpt-realtime-2.1";
/// Endpoint without the model.
pub const ENDPOINT_BASE: &str = "wss://api.openai.com/v1/realtime";
/// Frames per second accepted.
pub const MAX_FPS: f32 = 0.5;
/// Full frames kept before old images are retired.
pub const KEEP_IMAGES: usize = 2;
/// Changed-region threshold: below this share of changed pixels, send a crop.
pub const CROP_DIFF_PCT: f32 = 30.0;

/// Build the endpoint URL.
pub fn endpoint(model: &str) -> String {
    format!("{ENDPOINT_BASE}?model={model}")
}

/// The session update sent after connect.
pub fn session_update(model: &str, system_prompt: &str) -> Value {
    let tools: Vec<Value> = LIVE_TOOLS
        .iter()
        .filter_map(|(_, schema)| {
            let value: Value = serde_json::from_str(schema).ok()?;
            Some(json!({
                "type": "function",
                "name": value["name"],
                "description": value["description"],
                "parameters": value["parameters"],
            }))
        })
        .collect();
    json!({
        "type": "session.update",
        "session": {
            "model": model,
            "modalities": ["audio", "text"],
            "instructions": system_prompt,
            "voice": "alloy",
            "input_audio_format": "pcm16",
            "output_audio_format": "pcm16",
            "turn_detection": { "type": "server_vad" },
            "input_audio_transcription": { "model": "whisper-1" },
            "tools": tools,
        }
    })
}

/// One tracked image: the id the server knows, plus what it was cut from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentImage {
    pub item_id: String,
    /// `None` for a full frame, `Some(base)` for a crop of that frame.
    pub base: Option<String>,
}

/// Image bookkeeping for the session.
#[derive(Debug, Default)]
pub struct ImageTracker {
    sent: Vec<SentImage>,
    next_id: u64,
}

impl ImageTracker {
    /// Record a full frame and return its item id.
    pub fn push_full(&mut self) -> String {
        self.next_id += 1;
        let item_id = format!("img-{}", self.next_id);
        self.sent.push(SentImage {
            item_id: item_id.clone(),
            base: None,
        });
        item_id
    }

    /// Record a crop cut from `base` and return its item id.
    pub fn push_crop(&mut self, base: &str) -> String {
        self.next_id += 1;
        let item_id = format!("img-{}", self.next_id);
        self.sent.push(SentImage {
            item_id: item_id.clone(),
            base: Some(base.to_owned()),
        });
        item_id
    }

    pub fn len(&self) -> usize {
        self.sent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }

    /// Ids to delete, oldest first, so a base is never deleted before the
    /// crops that reference it. Keeps `keep` full frames.
    pub fn retire(&mut self, keep: usize) -> Vec<String> {
        let fulls: Vec<usize> = self
            .sent
            .iter()
            .enumerate()
            .filter(|(_, image)| image.base.is_none())
            .map(|(index, _)| index)
            .collect();
        if fulls.len() <= keep {
            return Vec::new();
        }
        let excess = fulls.len() - keep;
        let doomed_bases: Vec<String> = fulls
            .iter()
            .take(excess)
            .map(|index| self.sent[*index].item_id.clone())
            .collect();
        let mut out: Vec<String> = self
            .sent
            .iter()
            .filter(|image| {
                image
                    .base
                    .as_ref()
                    .is_some_and(|base| doomed_bases.contains(base))
            })
            .map(|image| image.item_id.clone())
            .collect();
        out.extend(doomed_bases.iter().cloned());
        self.sent.retain(|image| !out.contains(&image.item_id));
        out
    }
}

/// Whether a diff share justifies a crop instead of a full frame.
pub fn should_send_crop(changed_pct: f32) -> bool {
    changed_pct < CROP_DIFF_PCT
}

/// Parse one server frame into events.
pub fn parse_server_frame(value: &Value) -> Vec<LiveEvent> {
    let mut events = Vec::new();
    match value
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "response.audio.delta" | "response.output_audio.delta" => {
            if let Some(pcm) = value
                .get("delta")
                .and_then(Value::as_str)
                .and_then(base64_decode)
            {
                events.push(LiveEvent::AudioOut { pcm_24k: pcm });
            }
        }
        "response.audio_transcript.delta" | "response.output_audio_transcript.delta" => {
            if let Some(text) = value.get("delta").and_then(Value::as_str) {
                events.push(LiveEvent::TranscriptOut {
                    text: text.to_owned(),
                });
            }
        }
        "conversation.item.input_audio_transcription.completed" => {
            if let Some(text) = value.get("transcript").and_then(Value::as_str) {
                events.push(LiveEvent::TranscriptIn {
                    text: text.to_owned(),
                    final_turn: true,
                });
            }
        }
        "input_audio_buffer.speech_started" => events.push(LiveEvent::Activity { active: true }),
        "input_audio_buffer.speech_stopped" => events.push(LiveEvent::Activity { active: false }),
        "response.function_call_arguments.done" => events.push(LiveEvent::ToolCall {
            call_id: value
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            name: value
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            args: value
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}")
                .to_owned(),
        }),
        "response.done" => events.push(LiveEvent::TurnComplete),
        "error" => {
            let message = value
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("openai realtime error");
            events.push(LiveEvent::Error(message.to_owned()));
        }
        _ => {}
    }
    events
}

/// One OpenAI Realtime session.
pub struct OpenAiRealtime {
    api_key: String,
    model: String,
    system_prompt: String,
    socket: Option<LiveSocket>,
    events: Vec<LiveEvent>,
    pub images: ImageTracker,
    last_frame: Option<std::time::Instant>,
}

impl OpenAiRealtime {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            model: MODEL.to_owned(),
            system_prompt: LIVE_SYSTEM_PROMPT.to_owned(),
            socket: None,
            events: Vec::new(),
            images: ImageTracker::default(),
            last_frame: None,
        }
    }

    /// Attach an already-connected socket.
    pub fn with_socket(api_key: impl Into<String>, socket: LiveSocket) -> Self {
        let mut session = Self::new(api_key);
        session.socket = Some(socket);
        session
    }

    fn write_setup(&mut self, frame: Value) -> Result<(), String> {
        let socket = self
            .socket
            .as_ref()
            .ok_or("realtime socket is not connected")?;
        if socket.send_setup_text(frame.to_string()) {
            Ok(())
        } else {
            Err("realtime writer is gone".to_owned())
        }
    }

    fn write(&mut self, frame: Value) -> Result<(), String> {
        let socket = self
            .socket
            .as_ref()
            .ok_or("realtime socket is not connected")?;
        if !socket.is_ready() {
            return Ok(());
        }
        if socket.send_text(frame.to_string()) {
            Ok(())
        } else {
            Err("realtime writer is gone".to_owned())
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
            if value.get("type").and_then(Value::as_str) == Some("session.updated") {
                socket.set_ready(true);
            }
            self.events.extend(parse_server_frame(&value));
        }
        if socket.is_closed() {
            socket.set_ready(false);
            self.events.push(LiveEvent::Closed);
        }
    }
}

impl LiveBackend for OpenAiRealtime {
    fn name(&self) -> &'static str {
        "openai-realtime"
    }

    fn max_fps(&self) -> f32 {
        MAX_FPS
    }

    fn full_duplex(&self) -> bool {
        true
    }

    fn prefers_crops(&self) -> bool {
        true
    }

    fn connect(&mut self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async {
            let url = endpoint(&self.model);
            let auth = format!("Bearer {}", self.api_key);
            let socket = LiveSocket::connect(&url, &[("Authorization", auth.as_str())]).await?;
            socket.set_ready(false);
            self.socket = Some(socket);
            self.write_setup(session_update(&self.model, &self.system_prompt))?;
            Ok(())
        })
    }

    fn send_audio(&mut self, pcm_16k: Vec<u8>) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let pcm_24k = resample_pcm16_mono(&pcm_16k, MIC_RATE, OUT_RATE);
            self.write(json!({
                "type": "input_audio_buffer.append",
                "audio": base64_encode(&pcm_24k),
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
            let now = std::time::Instant::now();
            if let Some(last) = self.last_frame {
                let min_gap = std::time::Duration::from_secs_f32(1.0 / MAX_FPS);
                if now.duration_since(last) < min_gap {
                    return Ok(());
                }
            }
            self.last_frame = Some(now);
            let item_id = self.images.push_full();
            self.write(json!({
                "type": "conversation.item.create",
                "item": {
                    "id": item_id,
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_image",
                        "image_url": format!("data:image/jpeg;base64,{}", base64_encode(&jpeg)),
                    }],
                }
            }))?;
            let _ = (width, height);
            for id in self.images.retire(KEEP_IMAGES) {
                self.write(json!({ "type": "conversation.item.delete", "item_id": id }))?;
            }
            Ok(())
        })
    }

    fn send_text(&mut self, text: String) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.write(json!({
                "type": "conversation.item.create",
                "item": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": text }],
                }
            }))?;
            self.write(json!({ "type": "response.create" }))
        })
    }

    fn send_tool_result(
        &mut self,
        call_id: String,
        output: String,
    ) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.write(json!({
                "type": "conversation.item.create",
                "item": {
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": output,
                }
            }))?;
            self.write(json!({ "type": "response.create" }))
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
    fn session_update_requests_server_vad_and_tools() {
        let frame = session_update(MODEL, "prompt");
        let session = &frame["session"];
        assert_eq!(session["turn_detection"]["type"], json!("server_vad"));
        assert_eq!(session["tools"].as_array().expect("tools").len(), 6);
        assert_eq!(session["tools"][0]["type"], json!("function"));
        assert_eq!(session["instructions"], json!("prompt"));
        assert_eq!(
            endpoint(MODEL),
            "wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1"
        );
    }

    #[test]
    fn the_api_key_is_not_in_the_endpoint() {
        // The key goes in the Authorization header only.
        assert!(!endpoint(MODEL).contains("key="));
    }

    #[test]
    fn crops_are_preferred_for_small_changes() {
        assert!(should_send_crop(5.0));
        assert!(should_send_crop(29.9));
        assert!(!should_send_crop(30.0));
        assert!(!should_send_crop(80.0));
    }

    #[test]
    fn retire_deletes_crops_before_their_base() {
        let mut tracker = ImageTracker::default();
        let base1 = tracker.push_full();
        tracker.push_crop(&base1);
        tracker.push_crop(&base1);
        let base2 = tracker.push_full();
        assert_eq!(tracker.len(), 4);
        // Keep only one full frame: base1 and its crops must go.
        let retired = tracker.retire(1);
        // Exactly two crops plus the base, and the base is deleted LAST so a
        // crop is never left pointing at a deleted image.
        assert_eq!(retired.len(), 3, "{retired:?}");
        assert_eq!(retired.last(), Some(&base1), "the base is deleted last");
        assert!(retired[..2].iter().all(|id| id != &base1 && id != &base2));
        assert_eq!(tracker.len(), 1, "only base2 remains");
        assert_eq!(tracker.retire(1), Vec::<String>::new());
        assert_eq!(base2, "img-4");
    }

    #[test]
    fn retire_keeps_everything_under_the_limit() {
        let mut tracker = ImageTracker::default();
        tracker.push_full();
        tracker.push_full();
        assert!(tracker.retire(2).is_empty());
    }

    #[test]
    fn audio_and_transcript_events_parse() {
        let audio = base64_encode(&[1u8, 2, 3]);
        let events = parse_server_frame(&json!({ "type": "response.audio.delta", "delta": audio }));
        assert_eq!(
            events,
            vec![LiveEvent::AudioOut {
                pcm_24k: vec![1, 2, 3]
            }]
        );

        let events = parse_server_frame(&json!({
            "type": "response.audio_transcript.delta", "delta": "hi"
        }));
        assert_eq!(
            events,
            vec![LiveEvent::TranscriptOut {
                text: "hi".to_owned()
            }]
        );

        let events = parse_server_frame(&json!({
            "type": "conversation.item.input_audio_transcription.completed", "transcript": "hello"
        }));
        assert_eq!(
            events,
            vec![LiveEvent::TranscriptIn {
                text: "hello".to_owned(),
                final_turn: true
            }]
        );
    }

    #[test]
    fn vad_and_tool_events_parse() {
        assert_eq!(
            parse_server_frame(&json!({ "type": "input_audio_buffer.speech_started" })),
            vec![LiveEvent::Activity { active: true }]
        );
        assert_eq!(
            parse_server_frame(&json!({ "type": "input_audio_buffer.speech_stopped" })),
            vec![LiveEvent::Activity { active: false }]
        );
        let events = parse_server_frame(&json!({
            "type": "response.function_call_arguments.done",
            "call_id": "c9", "name": "act", "arguments": "{\"command\":\"tap 1 2\"}"
        }));
        match &events[0] {
            LiveEvent::ToolCall {
                call_id,
                name,
                args,
            } => {
                assert_eq!(call_id, "c9");
                assert_eq!(name, "act");
                assert!(args.contains("tap 1 2"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            parse_server_frame(&json!({ "type": "response.done" })),
            vec![LiveEvent::TurnComplete]
        );
    }

    #[test]
    fn unknown_frames_are_ignored() {
        assert!(parse_server_frame(&json!({ "type": "rate_limits.updated" })).is_empty());
    }
}
