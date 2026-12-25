//! What every live service has in common.

use std::time::Duration;

use serde_json::Value;

/// Who said something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    User,
    Model,
}

/// One request of the model to do something on the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

/// What a service can tell us.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// It listens now. Nothing but the opening messages may be sent before this.
    Ready,
    /// The whole sentence so far. It may still change until `last`.
    Words {
        speaker: Speaker,
        text: String,
        last: bool,
    },
    /// 24 kHz mono samples to play.
    Audio(Vec<u8>),
    Call(ToolCall),
    /// These calls are no longer wanted.
    Withdrawn(Vec<String>),
    /// The user began to speak.
    Speaking,
    /// Stop playing: the user spoke over the model.
    Interrupted,
    TurnDone,
    /// The service asks to connect again soon. The conversation goes on.
    Moving,
    Error(String),
    /// Trying again cannot help, for example with a wrong key or without credit.
    Refused(String),
}

/// Whether an error code means that the service itself has a problem that may pass.
pub fn is_temporary(code: &str) -> bool {
    [
        "server",
        "internal",
        "unavailable",
        "overloaded",
        "deadline",
        "timeout",
    ]
    .iter()
    .any(|sign| code.to_lowercase().contains(sign))
}

/// Where and how to connect.
pub struct Address {
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
}

/// What the model is told once.
#[derive(Debug, Clone, Default)]
pub struct Brief {
    pub instructions: String,
    /// What it may do, from [`super::tools::definitions`].
    pub tools: serde_json::Value,
    /// The first task, if there is one already.
    pub task: Option<String>,
    /// What was said before, after a connection was lost for good.
    pub earlier: String,
}

impl Brief {
    pub fn text(&self) -> String {
        let mut text = self.instructions.clone();
        if !self.earlier.is_empty() {
            text.push_str("\nThe conversation so far:\n");
            text.push_str(&self.earlier);
        }
        text
    }
}

/// Translates between Mesa and one service. It never touches the network.
pub trait Protocol: Send {
    fn address(&self) -> Address;
    /// The first messages on a new connection.
    fn open(&mut self, brief: &Brief) -> Vec<Value>;
    /// 16 kHz mono samples from the microphone.
    fn audio(&mut self, pcm: &[u8]) -> Value;
    /// A new picture of the screen.
    fn picture(&mut self, jpeg: &[u8]) -> Vec<Value>;
    /// Shortest time between two pictures. `None`: only when the user speaks.
    fn picture_gap(&self) -> Option<Duration>;
    /// The current screen in words, for services that can take it silently.
    fn screen(&mut self, list: &str) -> Vec<Value> {
        let _ = list;
        Vec::new()
    }
    /// Something the user typed. `None` if this service only listens.
    fn text(&mut self, text: &str) -> Option<Vec<Value>>;
    fn result(&mut self, call: &ToolCall, output: &str) -> Vec<Value>;
    /// Understand one message. Replies that must go out at once go to `out`.
    fn read(&mut self, message: &Value, out: &mut Vec<Value>) -> Vec<LiveEvent>;
    /// The service gives up when it hears nothing, not even silence.
    fn needs_constant_sound(&self) -> bool {
        false
    }
}
