//! Incremental Server-Sent Events framing for provider streams.
//!
//! Bytes are buffered until a newline arrives, so a multi-byte UTF-8 character
//! split across HTTP chunks is decoded exactly once. Only `data:` and `event:`
//! fields are retained; comments, `id:` and `retry:` are ignored.

/// Longest partial line retained before the buffer is treated as malformed.
const MAX_PARTIAL_BYTES: usize = 1024 * 1024;

/// One dispatched SSE event. The name defaults to `message`, per the SSE spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

/// Stateful decoder turning arbitrary byte chunks into complete SSE events.
#[derive(Debug)]
pub struct SseDecoder {
    partial: Vec<u8>,
    /// How much of `partial` is known to hold no newline.
    searched: usize,
    limit: usize,
    name: String,
    data: Vec<String>,
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self::with_limit(MAX_PARTIAL_BYTES)
    }
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// For streams whose single lines may be longer than those of a model.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            partial: Vec::new(),
            searched: 0,
            limit,
            name: String::new(),
            data: Vec::new(),
        }
    }

    /// Feed a chunk, returning every event completed by it.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.partial.extend_from_slice(chunk);
        let mut out = Vec::new();
        self.drain(&mut out, false);
        out
    }

    /// Flush a trailing unterminated line and any pending data at EOF.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        self.drain(&mut out, true);
        if !self.data.is_empty() {
            self.dispatch(&mut out);
        }
        self.name.clear();
        self.data.clear();
        out
    }

    /// Consume every complete line currently buffered.
    fn drain(&mut self, out: &mut Vec<SseEvent>, eof: bool) {
        loop {
            let unseen = &self.partial[self.searched..];
            if let Some(pos) = unseen.iter().position(|b| *b == b'\n') {
                let pos = self.searched + pos;
                self.searched = 0;
                let line: Vec<u8> = self.partial.drain(..=pos).collect();
                self.apply_line(&line, out);
            } else if eof && !self.partial.is_empty() {
                self.searched = 0;
                let line = std::mem::take(&mut self.partial);
                self.apply_line(&line, out);
                break;
            } else {
                if self.partial.len() > self.limit {
                    log::warn!(
                        "SSE partial line exceeded {} bytes; dropping buffer",
                        self.limit
                    );
                    self.partial.clear();
                }
                self.searched = self.partial.len();
                break;
            }
        }
    }

    /// Interpret one line (including its newline terminator, if any).
    fn apply_line(&mut self, raw: &[u8], out: &mut Vec<SseEvent>) {
        let decoded = String::from_utf8_lossy(raw);
        let line = decoded.trim_end_matches(['\n', '\r']);
        if line.is_empty() {
            self.dispatch(out);
            self.name.clear();
            self.data.clear();
            return;
        }
        if line.starts_with(':') {
            // Keep-alive comment: nothing to do.
            return;
        }
        if let Some(value) = line.strip_prefix("data:") {
            self.data.push(strip_one_space(value).to_owned());
        } else if let Some(value) = line.strip_prefix("event:") {
            self.name.clear();
            self.name.push_str(strip_one_space(value));
        }
        // `id:`, `retry:` and unknown fields carry no stream payload.
    }

    /// Emit the accumulated event only when it carries at least one data line.
    fn dispatch(&self, out: &mut Vec<SseEvent>) {
        if self.data.is_empty() {
            return;
        }
        let name = if self.name.is_empty() {
            "message"
        } else {
            &self.name
        };
        out.push(SseEvent {
            event: name.to_owned(),
            data: self.data.join("\n"),
        });
    }
}

/// SSE fields may have exactly one optional leading space after the colon.
fn strip_one_space(value: &str) -> &str {
    value.strip_prefix(' ').unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::{SseDecoder, SseEvent, MAX_PARTIAL_BYTES};

    fn event(name: &str, data: &str) -> SseEvent {
        SseEvent {
            event: name.to_owned(),
            data: data.to_owned(),
        }
    }

    #[test]
    fn keeps_utf8_split_across_chunks() {
        let bytes = b"data: caf\xc3\xa9 \xf0\x9f\x98\x80\n\n";
        let mut decoder = SseDecoder::new();
        let mut out = Vec::new();
        out.extend(decoder.push(&bytes[..10]));
        out.extend(decoder.push(&bytes[10..14]));
        out.extend(decoder.push(&bytes[14..]));
        assert_eq!(out, vec![event("message", "caf\u{e9} \u{1f600}")]);
    }

    #[test]
    fn handles_crlf_multiline_data_and_comments() {
        let mut decoder = SseDecoder::new();
        let out = decoder.push(
            b"event: update\r\ndata: first\r\n: keep-alive\r\ndata: second\r\nid: 7\r\nretry: 1\r\n\r\n",
        );
        assert_eq!(out, vec![event("update", "first\nsecond")]);
    }

    #[test]
    fn finish_flushes_unterminated_data() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"data: tail").is_empty());
        assert_eq!(decoder.finish(), vec![event("message", "tail")]);
        assert!(decoder.finish().is_empty());
    }

    #[test]
    fn resets_event_name_after_a_blank_line() {
        let mut decoder = SseDecoder::new();
        let out = decoder.push(b"event: one\ndata: a\n\ndata: b\n\n");
        assert_eq!(out, vec![event("one", "a"), event("message", "b")]);
    }

    #[test]
    fn drops_an_oversized_partial_line() {
        let mut decoder = SseDecoder::new();
        let oversized = vec![b'x'; MAX_PARTIAL_BYTES + 2];
        assert!(decoder.push(&oversized).is_empty());
        assert_eq!(decoder.push(b"data: ok\n\n"), vec![event("message", "ok")]);
    }
}
