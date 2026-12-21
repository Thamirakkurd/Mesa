//! Turns streamed text into whole lines and hands each one over at once.

use mesa_core::assistant::stream_guard::StreamGuard;
use tokio::sync::mpsc;

/// Most lines accepted from one reply.
const MAX_LINES: usize = 256;
/// Most text accepted from one reply.
const MAX_CHARS: usize = 64 * 1024;

/// Folds streamed text into whole lines.
#[derive(Default)]
pub(super) struct LineBuffer {
    pending: String,
}

impl LineBuffer {
    /// Append `chunk` and yield every completed line.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        self.pending.push_str(chunk);
        let mut lines = Vec::new();
        while let Some(at) = self.pending.find('\n') {
            lines.push(self.pending.drain(..=at).collect());
        }
        lines
    }

    /// Whatever is left when the stream ends.
    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.pending);
        (!rest.trim().is_empty()).then_some(rest)
    }
}

/// Receives one reply and forwards its lines to the batch that runs them.
pub(super) struct Reader {
    lines: mpsc::UnboundedSender<String>,
    buffer: LineBuffer,
    guard: StreamGuard,
    text: String,
    count: usize,
    overflowed: bool,
}

impl Reader {
    pub fn new(lines: mpsc::UnboundedSender<String>) -> Self {
        Self {
            lines,
            buffer: LineBuffer::default(),
            guard: StreamGuard::new(),
            text: String::new(),
            count: 0,
            overflowed: false,
        }
    }

    pub fn push(&mut self, chunk: &str) {
        if self.overflowed {
            return;
        }
        let text = self.guard.feed_plain(chunk);
        if self.text.len().saturating_add(text.len()) > MAX_CHARS {
            self.overflowed = true;
            return;
        }
        self.text.push_str(&text);
        for line in self.buffer.push(&text) {
            self.send(line);
        }
    }

    fn send(&mut self, line: String) {
        if self.count >= MAX_LINES {
            self.overflowed = true;
            return;
        }
        self.count += 1;
        let _ = self.lines.send(line);
    }

    /// End the reply. The last line only counts when the stream ended cleanly:
    /// half a command must never reach the phone.
    pub fn finish(mut self, result: Result<(), String>) -> Result<String, String> {
        result?;
        if let Some(rest) = self.buffer.finish() {
            self.send(rest);
        }
        if self.overflowed {
            return Err(format!(
                "Model reply exceeded safety limit ({MAX_LINES} lines / {MAX_CHARS} bytes)"
            ));
        }
        Ok(clean_reply(&self.text))
    }
}

/// Strip the fencing and stray whitespace models add around plain prose.
fn clean_reply(text: &str) -> String {
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix("```")
        .and_then(|rest| rest.strip_suffix("```"))
        .unwrap_or(trimmed);
    body.trim().to_owned()
}
