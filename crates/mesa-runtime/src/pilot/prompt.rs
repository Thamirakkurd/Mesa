//! Short, visible instructions for the person holding the phone. This path never
//! focuses a field, types, changes the clipboard or needs a shell connection.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::oneshot;

use super::{rish, PilotCall};

pub(super) const MAX_CHARS: usize = 160;
pub(super) const MAX_SECONDS: u32 = 120;
pub(super) const DEFAULT_SECONDS: u32 = 30;

/// A prompt sequence cannot change the foreground app. Keep the user on
/// their current screen even when the agent ends its turn after showing it.
pub(super) fn display_only_batch(args: &Value) -> bool {
    let Some(steps) = args.get("actions").and_then(Value::as_array) else {
        return false;
    };
    !steps.is_empty()
        && steps.iter().all(|step| {
            step.get("show_text").is_some()
                || step.get("wait").is_some()
                || step.get("wait_ms").is_some()
        })
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Prompt {
    text: String,
    #[serde(default = "default_seconds")]
    duration_sec: u32,
    #[serde(default = "default_position")]
    position: String,
}

fn default_seconds() -> u32 {
    DEFAULT_SECONDS
}

fn default_position() -> String {
    "top".to_owned()
}

impl Prompt {
    pub(super) fn parse(args: &Value) -> Result<Self, String> {
        let mut prompt: Self = serde_json::from_value(args.clone())
            .map_err(|err| format!("invalid show_text: {err}"))?;
        if !(1..=MAX_SECONDS).contains(&prompt.duration_sec) {
            return Err(format!("show_text duration_sec must be 1..={MAX_SECONDS}"));
        }
        if !matches!(prompt.position.as_str(), "top" | "center" | "bottom") {
            return Err("show_text position must be top, center or bottom".to_owned());
        }
        if prompt.text.chars().count() > MAX_CHARS {
            return Err(format!("show_text accepts at most {MAX_CHARS} characters"));
        }
        prompt.text = prompt.text.trim().replace("\r\n", "\n").replace('\t', " ");
        if prompt.text.lines().count() > 4
            || prompt.text.chars().any(|c| c.is_control() && c != '\n')
        {
            return Err("show_text accepts up to four lines of plain text".to_owned());
        }
        Ok(prompt)
    }

    pub(super) async fn show(&self, call: &PilotCall) -> Result<String, String> {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (send, reply) = oneshot::channel();
        let _pending = Pending(id);
        waiting().insert(id, send);
        {
            // Order delivery with Stop's clear. Never hold the gate awaiting Android.
            let service = &call.service;
            let _gate = service
                .status_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            call.ensure_live()?;
            if call.stop_epoch != service.stop_epoch() {
                return Err(rish::CANCELLED.to_owned());
            }
            let payload = format!(
                "{id}\t{}\t{}\t{}",
                self.duration_sec, self.position, self.text
            );
            service.emit_host_request_locked("pilot_text", &payload);
        }
        let answer = tokio::select! {
            biased;
            _ = call.token.cancelled() => return Err(rish::CANCELLED.to_owned()),
            result = tokio::time::timeout(Duration::from_secs(3), reply) => result,
        };
        match answer {
            Ok(Ok(status)) => match status.as_str() {
                "shown" => Ok(format!(
                    "Text shown at {} for {} seconds.",
                    self.position, self.duration_sec
                )),
                "cleared" => Ok("Text cleared.".to_owned()),
                "permission" => Err(
                    "Allow Mesa to display over other apps in Android settings to use show_text."
                        .to_owned(),
                ),
                _ => Err("Android could not display the Pilot text.".to_owned()),
            },
            _ => Err("Android did not confirm the Pilot text.".to_owned()),
        }
    }
}

// Return the acknowledgement directly to the waiting call, including when the
// session queue is busy. A late reply cannot complete a newer request.
type Waiters = HashMap<u64, oneshot::Sender<String>>;
static NEXT: AtomicU64 = AtomicU64::new(1);
static WAITING: LazyLock<Mutex<Waiters>> = LazyLock::new(Mutex::default);

fn waiting() -> std::sync::MutexGuard<'static, Waiters> {
    WAITING.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Pending(u64);

impl Drop for Pending {
    fn drop(&mut self) {
        waiting().remove(&self.0);
    }
}

/// Consume only replies to Pilot's on-screen text requests.
pub fn take_reply(message: &str) -> bool {
    let Some(body) = message.strip_prefix("pilot_text_reply\t") else {
        return false;
    };
    if let Some((id, status)) = body.split_once('\t') {
        let sender = id.parse().ok().and_then(|id| waiting().remove(&id));
        if let Some(sender) = sender {
            let _ = sender.send(status.to_owned());
        }
    }
    true
}
