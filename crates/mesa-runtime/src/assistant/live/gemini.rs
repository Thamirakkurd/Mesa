//! Gemini Live over the Live Interactions WebSocket, which both models speak.
//!
//! `gemini-live-1` takes turns and can be typed to. `gemini-live-duplex-1` listens
//! and speaks at the same time, needs sound without a break, and only listens.
//! Reference: <https://aistudio.google.com/docs/live-api/live-interactions>

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{json, Value};

use super::audio;
use super::protocol::{is_temporary, Address, Brief, LiveEvent, Protocol, Speaker, ToolCall};
use super::tools;

const URL: &str = "wss://generativelanguage.googleapis.com/v1beta/interactions/live";
/// The service takes at most one picture per second.
const PICTURE_GAP: Duration = Duration::from_secs(1);

/// One sentence that is still being written down.
#[derive(Default)]
struct Sentence {
    from_user: bool,
    fixed: String,
    guess: String,
}

pub struct Gemini {
    key: String,
    duplex: bool,
    /// Lets a new connection continue the same conversation.
    interaction: Option<String>,
    sentences: HashMap<String, Sentence>,
}

impl Gemini {
    pub fn new(key: &str, duplex: bool) -> Self {
        Self {
            key: key.to_owned(),
            duplex,
            interaction: None,
            sentences: HashMap::new(),
        }
    }

    fn sentence(&mut self, message: &Value) -> &mut Sentence {
        self.sentences
            .entry(string(message, "transcript_id"))
            .or_default()
    }
}

fn string(message: &Value, key: &str) -> String {
    message[key].as_str().unwrap_or_default().to_owned()
}

impl Protocol for Gemini {
    fn address(&self) -> Address {
        Address {
            url: URL.to_owned(),
            headers: vec![("x-goog-api-key", self.key.clone())],
        }
    }

    fn open(&mut self, brief: &Brief) -> Vec<Value> {
        self.sentences.clear();
        if let Some(id) = &self.interaction {
            return vec![json!({"event_type": "interaction.connect", "id": id})];
        }
        let mut instructions = brief.text();
        if let (true, Some(task)) = (self.duplex, &brief.task) {
            // It cannot be typed to, so the first task is part of the brief.
            instructions.push_str("\nStart right away with this request of the user: ");
            instructions.push_str(task);
        }
        let (model, thinking) = if self.duplex {
            ("gemini-live-duplex-1", "low")
        } else {
            ("gemini-live-1", "minimal")
        };
        vec![json!({
            "event_type": "interaction.create",
            "model": model,
            "store": false,
            "system_instruction": instructions,
            "tools": brief.tools,
            "generation_config": {
                "thinking_level": thinking,
                "speech_config": [{"voice": "Fola", "language": "en-US"}],
                "audio_config": {"input_stream": "audio/pcm;rate=16000"},
            },
        })]
    }

    fn audio(&mut self, pcm: &[u8]) -> Value {
        json!({"event_type": "input.audio.append", "data": audio::encode(pcm)})
    }

    fn picture(&mut self, jpeg: &[u8]) -> Vec<Value> {
        vec![json!({
            "event_type": "input.video.append",
            "mime_type": "image/jpeg",
            "data": audio::encode(jpeg),
        })]
    }

    fn picture_gap(&self) -> Option<Duration> {
        Some(PICTURE_GAP)
    }

    fn text(&mut self, text: &str) -> Option<Vec<Value>> {
        (!self.duplex).then(|| {
            vec![json!({"event_type": "input", "content": [{"type": "text", "text": text}]})]
        })
    }

    fn result(&mut self, call: &ToolCall, output: &str) -> Vec<Value> {
        vec![json!({
            "event_type": "function_result",
            "call_id": call.id,
            "name": call.name,
            "is_error": false,
            "result": {"output": output},
        })]
    }

    fn needs_constant_sound(&self) -> bool {
        self.duplex
    }

    fn read(&mut self, message: &Value, _: &mut Vec<Value>) -> Vec<LiveEvent> {
        let event = match message["event_type"].as_str().unwrap_or_default() {
            "interaction.created" => {
                self.interaction = message["interaction_id"].as_str().map(str::to_owned);
                LiveEvent::Ready
            }
            "interaction.connected" => LiveEvent::Ready,
            "output.audio.append" => match message["data"].as_str().and_then(audio::decode) {
                Some(pcm) => LiveEvent::Audio(pcm),
                None => return Vec::new(),
            },
            "output.transcript.start" => {
                let from_user = message["source"] == "user";
                self.sentence(message).from_user = from_user;
                return Vec::new();
            }
            "output.transcript.delta" => {
                let text = string(message, "text");
                let last = message["transcription_type"] == "final";
                let sentence = self.sentence(message);
                if last {
                    sentence.fixed.push_str(&text);
                    sentence.guess.clear();
                } else {
                    sentence.guess = text;
                }
                sentence.words(false)
            }
            "output.transcript.stop" => {
                let id = string(message, "transcript_id");
                match self.sentences.remove(&id) {
                    Some(sentence) => sentence.words(true),
                    None => return Vec::new(),
                }
            }
            "output.interrupted" => LiveEvent::Interrupted,
            "function_call" => LiveEvent::Call(ToolCall {
                id: string(message, "call_id"),
                name: string(message, "name"),
                args: tools::arguments(&message["arguments"]),
            }),
            "interaction.status_update" => match message["status"].as_str() {
                Some("idle") => LiveEvent::TurnDone,
                Some(end @ ("failed" | "cancelled")) => {
                    LiveEvent::Error(format!("Gemini ended the conversation ({end})"))
                }
                _ => return Vec::new(),
            },
            "interaction.requires_reconnection" => LiveEvent::Moving,
            "error" => {
                let error = &message["error"];
                let reason = string(error, "message");
                let code = error["code"].to_string();
                if self.interaction.is_none() && !is_temporary(&code) {
                    // It would say the same again.
                    return vec![LiveEvent::Refused(format!("Gemini: {reason}"))];
                }
                if code.contains("not_found") {
                    // The old conversation is gone. The next connection starts a new one.
                    self.interaction = None;
                }
                LiveEvent::Error(reason)
            }
            _ => return Vec::new(),
        };
        vec![event]
    }
}

impl Sentence {
    fn words(&self, last: bool) -> LiveEvent {
        LiveEvent::Words {
            speaker: if self.from_user {
                Speaker::User
            } else {
                Speaker::Model
            },
            text: format!("{}{}", self.fixed, self.guess).trim().to_owned(),
            last,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(gemini: &mut Gemini, message: Value) -> Vec<LiveEvent> {
        gemini.read(&message, &mut Vec::new())
    }

    #[test]
    fn a_wrong_key_ends_it_at_once_and_a_busy_service_does_not() {
        let mut gemini = Gemini::new("k", false);
        let error = |code: &str| {
            json!({"event_type": "error", "error": {"code": code,
                "message": "API key not valid."}})
        };
        assert_eq!(
            read(&mut gemini, error("invalid_request")),
            [LiveEvent::Refused("Gemini: API key not valid.".to_owned())]
        );
        assert!(matches!(
            read(&mut gemini, error("unavailable"))[..],
            [LiveEvent::Error(_)]
        ));
    }

    fn brief() -> Brief {
        Brief {
            instructions: "Be brief.".to_owned(),
            tools: tools::definitions(false),
            task: Some("open maps".to_owned()),
            earlier: String::new(),
        }
    }

    #[test]
    fn a_new_connection_continues_the_same_conversation() {
        let mut gemini = Gemini::new("k", false);
        let first = gemini.open(&brief());
        assert_eq!(first[0]["event_type"], "interaction.create");
        assert_eq!(first[0]["model"], "gemini-live-1");
        assert_eq!(first[0]["store"], false);
        let created = json!({"event_type": "interaction.created", "interaction_id": "i-1"});
        assert_eq!(read(&mut gemini, created), [LiveEvent::Ready]);
        let again = gemini.open(&brief());
        assert_eq!(
            again,
            [json!({"event_type": "interaction.connect", "id": "i-1"})]
        );
        assert!(!gemini.address().url.contains('k'), "the key is a header");
    }

    #[test]
    fn duplex_gets_its_first_task_in_the_brief_because_it_cannot_be_typed_to() {
        let mut duplex = Gemini::new("k", true);
        let opened = duplex.open(&brief());
        assert_eq!(opened[0]["generation_config"]["thinking_level"], "low");
        let instructions = opened[0]["system_instruction"].as_str().unwrap();
        assert!(instructions.ends_with("open maps"), "{instructions}");
        assert_eq!(duplex.text("hello"), None);
        assert!(duplex.needs_constant_sound());
        assert!(Gemini::new("k", false).text("hello").is_some());
    }

    #[test]
    fn a_sentence_grows_until_it_is_final() {
        let mut gemini = Gemini::new("k", false);
        let id = "t1";
        read(
            &mut gemini,
            json!({"event_type": "output.transcript.start", "transcript_id": id, "source": "user"}),
        );
        let mut delta = |kind: &str, text: &str| {
            read(
                &mut gemini,
                json!({"event_type": "output.transcript.delta", "transcript_id": id,
                    "transcription_type": kind, "text": text}),
            )
        };
        let words = |text: &str, last: bool| LiveEvent::Words {
            speaker: Speaker::User,
            text: text.to_owned(),
            last,
        };
        assert_eq!(delta("interim", "open mops"), [words("open mops", false)]);
        assert_eq!(delta("final", "open maps"), [words("open maps", false)]);
        assert_eq!(delta("interim", " and"), [words("open maps and", false)]);
        let stop = json!({"event_type": "output.transcript.stop", "transcript_id": id});
        assert_eq!(read(&mut gemini, stop), [words("open maps and", true)]);
    }

    #[test]
    fn calls_carry_their_arguments() {
        let mut gemini = Gemini::new("k", false);
        let call = json!({"event_type": "function_call", "call_id": "c", "name": "phone",
            "arguments": {"commands": "key home"}});
        let events = read(&mut gemini, call);
        let [LiveEvent::Call(call)] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!(call.args["commands"], "key home");
        let reply = gemini.result(call, "Done.");
        assert_eq!(reply[0]["call_id"], "c");
        assert_eq!(reply[0]["result"]["output"], "Done.");
    }
}
