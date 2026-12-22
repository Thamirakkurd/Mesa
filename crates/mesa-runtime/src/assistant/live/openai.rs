//! OpenAI Realtime over a WebSocket.
//!
//! The service decides when the user has finished. Tool answers and typed text need
//! an explicit request to speak, and only one answer may be in progress at a time.
//! Reference: <https://developers.openai.com/api/docs/guides/realtime-conversations>

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::audio::{self, MIC_RATE, SPEAKER_RATE};
use super::protocol::{is_temporary, Address, Brief, LiveEvent, Protocol, Speaker, ToolCall};
use super::tools;

const URL: &str = "wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1";
/// What writes down the user's words, best first. Without any, the voice still works.
const LISTENERS: [&str; 2] = ["gpt-live-transcribe", "gpt-4o-mini-transcribe"];

/// The spoken answer that is playing, to tell the service how much was heard.
struct Playing {
    item: String,
    since: Instant,
    sent: Duration,
}

pub struct OpenAi {
    key: String,
    brief: Brief,
    /// How many of [`LISTENERS`] the service refused.
    refused: usize,
    ready: bool,
    answering: bool,
    /// Something new was added while an answer was in progress.
    answer_again: bool,
    playing: Option<Playing>,
    sentences: HashMap<String, String>,
    /// Pictures and lists that a newer one replaces.
    picture: Option<String>,
    screen: Option<String>,
    count: u64,
}

impl OpenAi {
    pub fn new(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            brief: Brief::default(),
            refused: 0,
            ready: false,
            answering: false,
            answer_again: false,
            playing: None,
            sentences: HashMap::new(),
            picture: None,
            screen: None,
            count: 0,
        }
    }

    fn settings(&self) -> Value {
        let mut input = json!({
            "format": {"type": "audio/pcm", "rate": SPEAKER_RATE},
            "turn_detection": {
                "type": "semantic_vad",
                "eagerness": "high",
                "create_response": true,
                "interrupt_response": true,
            },
        });
        if let Some(listener) = LISTENERS.get(self.refused) {
            input["transcription"] = json!({"model": listener});
        }
        json!({
            "type": "session.update",
            "session": {
                "type": "realtime",
                "instructions": self.brief.text(),
                "output_modalities": ["audio"],
                "audio": {
                    "input": input,
                    "output": {
                        "format": {"type": "audio/pcm", "rate": SPEAKER_RATE},
                        "voice": "marin",
                    },
                },
                "tools": tools::definitions(),
                "tool_choice": "auto",
            },
        })
    }

    /// Add a message to the conversation and remember its id.
    fn message(&mut self, role: &str, content: Value) -> (String, Value) {
        self.count += 1;
        let id = format!("mesa_{}", self.count);
        let item = json!({
            "type": "conversation.item.create",
            "item": {"id": id, "type": "message", "role": role, "content": [content]},
        });
        (id, item)
    }

    /// Ask for an answer now, or right after the one in progress.
    fn answer(&mut self) -> Option<Value> {
        if self.answering {
            self.answer_again = true;
            return None;
        }
        self.answering = true;
        Some(json!({"type": "response.create"}))
    }

    fn sentence(&mut self, message: &Value, speaker: Speaker) -> LiveEvent {
        let text = self.sentences.entry(id(message)).or_default();
        text.push_str(message["delta"].as_str().unwrap_or_default());
        LiveEvent::Words {
            speaker,
            text: text.trim().to_owned(),
            last: false,
        }
    }

    fn finished(&mut self, message: &Value, speaker: Speaker) -> LiveEvent {
        self.sentences.remove(&id(message));
        LiveEvent::Words {
            speaker,
            text: message["transcript"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            last: true,
        }
    }
}

/// What an error means for the conversation.
fn problem(error: &Value, ready: bool) -> LiveEvent {
    let code = error["code"].as_str().or(error["type"].as_str());
    let code = code.unwrap_or_default();
    let reason = error["message"].as_str().unwrap_or("unknown error");
    if code == "insufficient_quota" {
        return LiveEvent::Refused(format!(
            "OpenAI: this key has no API credit. A ChatGPT plan does not include it. ({reason})"
        ));
    }
    if ready || is_temporary(code) {
        LiveEvent::Error(reason.to_owned())
    } else {
        LiveEvent::Refused(format!("OpenAI: {reason}"))
    }
}

fn id(message: &Value) -> String {
    message["item_id"].as_str().unwrap_or_default().to_owned()
}

fn delete(item: Option<String>) -> Option<Value> {
    item.map(|id| json!({"type": "conversation.item.delete", "item_id": id}))
}

impl Protocol for OpenAi {
    fn address(&self) -> Address {
        Address {
            url: URL.to_owned(),
            headers: vec![("Authorization", format!("Bearer {}", self.key))],
        }
    }

    fn open(&mut self, brief: &Brief) -> Vec<Value> {
        let (key, refused, count) = (std::mem::take(&mut self.key), self.refused, self.count);
        *self = Self {
            refused,
            count,
            brief: brief.clone(),
            ..Self::new(&key)
        };
        vec![self.settings()]
    }

    fn audio(&mut self, pcm: &[u8]) -> Value {
        let pcm = audio::resample(pcm, MIC_RATE, SPEAKER_RATE);
        json!({"type": "input_audio_buffer.append", "audio": audio::encode(&pcm)})
    }

    fn picture(&mut self, jpeg: &[u8]) -> Vec<Value> {
        let url = format!("data:image/jpeg;base64,{}", audio::encode(jpeg));
        let (id, item) = self.message("user", json!({"type": "input_image", "image_url": url}));
        let old = self.picture.replace(id);
        delete(old).into_iter().chain([item]).collect()
    }

    fn picture_gap(&self) -> Option<Duration> {
        // Every picture is paid for again with each answer.
        None
    }

    fn screen(&mut self, list: &str) -> Vec<Value> {
        let text = format!("The phone shows this now:\n{list}");
        let (id, item) = self.message("system", json!({"type": "input_text", "text": text}));
        let old = self.screen.replace(id);
        delete(old).into_iter().chain([item]).collect()
    }

    fn text(&mut self, text: &str) -> Option<Vec<Value>> {
        let (_, item) = self.message("user", json!({"type": "input_text", "text": text}));
        Some([Some(item), self.answer()].into_iter().flatten().collect())
    }

    fn result(&mut self, call: &ToolCall, output: &str) -> Vec<Value> {
        let item = json!({
            "type": "conversation.item.create",
            "item": {"type": "function_call_output", "call_id": call.id, "output": output},
        });
        [Some(item), self.answer()].into_iter().flatten().collect()
    }

    fn read(&mut self, message: &Value, out: &mut Vec<Value>) -> Vec<LiveEvent> {
        let event = match message["type"].as_str().unwrap_or_default() {
            "session.updated" => {
                self.ready = true;
                LiveEvent::Ready
            }
            "response.created" => {
                self.answering = true;
                return Vec::new();
            }
            "response.output_audio.delta" => {
                let Some(pcm) = message["delta"].as_str().and_then(audio::decode) else {
                    return Vec::new();
                };
                let item = id(message);
                if self.playing.as_ref().is_none_or(|now| now.item != item) {
                    self.playing = Some(Playing {
                        item,
                        since: Instant::now(),
                        sent: Duration::ZERO,
                    });
                }
                if let Some(now) = &mut self.playing {
                    now.sent += Duration::from_millis(audio::millis(pcm.len(), SPEAKER_RATE));
                }
                LiveEvent::Audio(pcm)
            }
            "response.output_audio_transcript.delta" => self.sentence(message, Speaker::Model),
            "response.output_audio_transcript.done" => self.finished(message, Speaker::Model),
            "conversation.item.input_audio_transcription.delta" => {
                self.sentence(message, Speaker::User)
            }
            "conversation.item.input_audio_transcription.completed" => {
                self.finished(message, Speaker::User)
            }
            "response.function_call_arguments.done" => LiveEvent::Call(ToolCall {
                id: message["call_id"].as_str().unwrap_or_default().to_owned(),
                name: message["name"].as_str().unwrap_or_default().to_owned(),
                args: tools::arguments(&message["arguments"]),
            }),
            "input_audio_buffer.speech_started" => {
                // Tell the service how much of its answer was really heard.
                let cut_off = self
                    .playing
                    .take()
                    .filter(|now| now.since.elapsed() < now.sent);
                let mut events = vec![LiveEvent::Speaking];
                if let Some(now) = cut_off {
                    out.push(json!({
                        "type": "conversation.item.truncate",
                        "item_id": now.item,
                        "content_index": 0,
                        "audio_end_ms": now.since.elapsed().as_millis() as u64,
                    }));
                    events.push(LiveEvent::Interrupted);
                }
                return events;
            }
            "response.done" => {
                self.answering = false;
                if std::mem::take(&mut self.answer_again) {
                    out.extend(self.answer());
                    return Vec::new();
                }
                match &message["response"]["status_details"]["error"] {
                    Value::Null => LiveEvent::TurnDone,
                    error => problem(error, self.ready),
                }
            }
            "error" => {
                let error = &message["error"];
                let about = error["param"].as_str().unwrap_or_default();
                if about.contains("transcription") && self.refused < LISTENERS.len() {
                    self.refused += 1;
                    out.push(self.settings());
                    return Vec::new();
                }
                problem(error, self.ready)
            }
            _ => return Vec::new(),
        };
        vec![event]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> OpenAi {
        let mut openai = OpenAi::new("k");
        openai.open(&Brief::default());
        let updated = json!({"type": "session.updated"});
        assert_eq!(openai.read(&updated, &mut Vec::new()), [LiveEvent::Ready]);
        openai
    }

    fn types(messages: &[Value]) -> Vec<&str> {
        messages
            .iter()
            .map(|message| message["type"].as_str().unwrap())
            .collect()
    }

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: "phone".to_owned(),
            args: Value::Null,
        }
    }

    #[test]
    fn only_one_answer_is_asked_for_at_a_time() {
        let mut openai = ready();
        let first = openai.result(&call("a"), "Done.");
        assert_eq!(
            types(&first),
            ["conversation.item.create", "response.create"]
        );
        let second = openai.result(&call("b"), "Done.");
        assert_eq!(types(&second), ["conversation.item.create"]);
        let mut out = Vec::new();
        let done = json!({"type": "response.done", "response": {"status": "completed"}});
        assert!(openai.read(&done, &mut out).is_empty());
        assert_eq!(types(&out), ["response.create"]);
        out.clear();
        assert_eq!(openai.read(&done, &mut out), [LiveEvent::TurnDone]);
        assert!(out.is_empty());
    }

    #[test]
    fn refused_settings_are_sent_again_with_less() {
        let mut openai = OpenAi::new("k");
        let first = openai.open(&Brief::default());
        let input = &first[0]["session"]["audio"]["input"];
        assert!(input["transcription"].is_object());
        assert_eq!(first[0]["session"]["type"], "realtime");
        let error = json!({"type": "error", "error": {"message": "unknown model",
            "param": "session.audio.input.transcription.model"}});
        let mut out = Vec::new();
        for listener in [json!({"model": LISTENERS[1]}), Value::Null] {
            assert!(openai.read(&error, &mut out).is_empty());
            let sent = out.pop().expect("new settings");
            assert_eq!(sent["session"]["audio"]["input"]["transcription"], listener);
        }
        let last = openai.read(&error, &mut out);
        assert_eq!(
            last,
            [LiveEvent::Refused("OpenAI: unknown model".to_owned())]
        );
    }

    #[test]
    fn a_wrong_key_or_missing_credit_ends_it_with_the_reason() {
        // What the service really sends for a wrong key, after connecting.
        let error = |code: &str| {
            json!({"type": "error", "error": {"type": "invalid_request_error",
                "code": code, "message": "Incorrect API key provided.", "param": null}})
        };
        let mut openai = OpenAi::new("k");
        openai.open(&Brief::default());
        let mut out = Vec::new();
        assert_eq!(
            openai.read(&error("invalid_api_key"), &mut out),
            [LiveEvent::Refused(
                "OpenAI: Incorrect API key provided.".to_owned()
            )]
        );
        assert!(out.is_empty(), "no other settings are tried");
        let mut openai = ready();
        assert!(matches!(
            &openai.read(&error("insufficient_quota"), &mut out)[..],
            [LiveEvent::Refused(reason)] if reason.contains("no API credit")
        ));
        assert!(matches!(
            openai.read(&error("server_error"), &mut out)[..],
            [LiveEvent::Error(_)]
        ));
    }

    #[test]
    fn speaking_over_the_model_cuts_its_answer_short() {
        let mut openai = ready();
        let sound = audio::encode(&vec![0; 48_000 * 5]);
        let delta = json!({"type": "response.output_audio.delta", "item_id": "i", "delta": sound});
        openai.read(&delta, &mut Vec::new());
        let started = json!({"type": "input_audio_buffer.speech_started"});
        let mut out = Vec::new();
        let events = openai.read(&started, &mut out);
        assert_eq!(events, [LiveEvent::Speaking, LiveEvent::Interrupted]);
        assert_eq!(types(&out), ["conversation.item.truncate"]);
        assert_eq!(out[0]["item_id"], "i");
        out.clear();
        let quiet = openai.read(&started, &mut out);
        assert_eq!(quiet, [LiveEvent::Speaking], "nothing is playing any more");
        assert!(out.is_empty());
    }

    #[test]
    fn a_newer_picture_replaces_the_old_one() {
        let mut openai = ready();
        assert_eq!(types(&openai.picture(&[1])), ["conversation.item.create"]);
        assert_eq!(
            types(&openai.picture(&[2])),
            ["conversation.item.delete", "conversation.item.create"]
        );
        assert_eq!(
            types(&openai.screen("- Back")),
            ["conversation.item.create"]
        );
    }

    #[test]
    fn sentences_grow_and_then_become_final() {
        let mut openai = ready();
        let kind = "response.output_audio_transcript";
        let mut read = |message: Value| openai.read(&message, &mut Vec::new());
        read(json!({"type": format!("{kind}.delta"), "item_id": "i", "delta": "Opening"}));
        let words = |text: &str, last| LiveEvent::Words {
            speaker: Speaker::Model,
            text: text.to_owned(),
            last,
        };
        let more = json!({"type": format!("{kind}.delta"), "item_id": "i", "delta": " maps"});
        assert_eq!(read(more), [words("Opening maps", false)]);
        let done = json!({"type": format!("{kind}.done"), "item_id": "i",
            "transcript": "Opening maps."});
        assert_eq!(read(done), [words("Opening maps.", true)]);
    }
}
