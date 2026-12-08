//! Deterministic chat token generator for the Spike 1 stress view.

mod corpus;

use std::time::Duration;

use corpus::CORPUS;

/// One coalesced batch of streamed tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatBatch {
    pub first_token: u64,
    pub token_count: u32,
    pub text: String,
}

/// Endless token stream cut at whitespace or four-character boundaries.
pub struct ChatFlood {
    pub run_id: u64,
    pub tokens_per_sec: u32,
    pub max_tokens: u32,
    pub emitted: u64,
    pub cursor: usize,
    pub carry: f64,
    pub tokens: Vec<&'static str>,
}

impl ChatFlood {
    pub fn new(run_id: u64, tokens_per_sec: u32, max_tokens: u32) -> Self {
        Self {
            run_id,
            tokens_per_sec,
            max_tokens,
            emitted: 0,
            cursor: 0,
            carry: 0.0,
            tokens: tokenize(CORPUS),
        }
    }

    /// Advance by `elapsed` and emit the tokens that became due.
    pub fn next_batch(&mut self, elapsed: Duration) -> Option<ChatBatch> {
        if self.is_done() {
            return None;
        }
        self.carry += elapsed.as_secs_f64() * f64::from(self.tokens_per_sec);
        let due = self.carry.floor() as u64;
        if due == 0 {
            return None;
        }
        self.carry -= due as f64;
        let remaining = u64::from(self.max_tokens) - self.emitted;
        let count = due.min(remaining);
        if count == 0 {
            return None;
        }
        let first_token = self.emitted + 1;
        let mut text = String::new();
        for _ in 0..count {
            text.push_str(self.tokens[self.cursor]);
            self.cursor = (self.cursor + 1) % self.tokens.len();
        }
        self.emitted += count;
        Some(ChatBatch {
            first_token,
            token_count: count as u32,
            text,
        })
    }

    pub fn is_done(&self) -> bool {
        self.emitted >= u64::from(self.max_tokens)
    }
}

/// Split after whitespace or after four characters, whichever comes first.
fn tokenize(text: &'static str) -> Vec<&'static str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut char_no = 0usize;
    for (idx, ch) in text.char_indices() {
        let end = idx + ch.len_utf8();
        char_no += 1;
        if ch.is_whitespace() || char_no >= 4 {
            out.push(&text[start..end]);
            start = end;
            char_no = 0;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::ChatFlood;

    #[test]
    fn rate_math_emits_about_33_tokens_per_33ms() {
        let mut flood = ChatFlood::new(1, 1000, u32::MAX);
        let batch = flood.next_batch(Duration::from_millis(33)).unwrap();
        assert!((32..=34).contains(&batch.token_count));
        assert_eq!(batch.first_token, 1);
    }

    #[test]
    fn generator_stops_at_max_tokens() {
        let mut flood = ChatFlood::new(1, 1000, 5);
        let batch = flood.next_batch(Duration::from_millis(1000)).unwrap();
        assert_eq!(batch.token_count, 5);
        assert!(flood.is_done());
        assert!(flood.next_batch(Duration::from_millis(1000)).is_none());
    }

    #[test]
    fn stream_passes_through_an_unclosed_fence() {
        let mut flood = ChatFlood::new(1, 1000, u32::MAX);
        let mut text = String::new();
        let mut saw_open_fence = false;
        for _ in 0..400 {
            if let Some(batch) = flood.next_batch(Duration::from_millis(10)) {
                text.push_str(&batch.text);
                if text.matches("```").count() % 2 == 1 {
                    saw_open_fence = true;
                }
            }
        }
        assert!(saw_open_fence);
    }
}
