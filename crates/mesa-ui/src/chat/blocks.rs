//! Incremental Markdown block splitting for the chat stress view.
//!
//! Completed blocks are rendered to HTML exactly once. The tail is re-rendered
//! each tick so an unclosed ``` fence appears immediately as styled code.

use pulldown_cmark::{Event, Options, Parser};

const MAX_BLOCKS: usize = 300;

#[derive(Debug, Clone, Default)]
pub struct Block {
    pub html: String,
}

#[derive(Debug, Clone, Default)]
pub struct TailView {
    pub prose_html: String,
    pub open_fence: Option<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub struct StreamingDoc {
    pub completed: Vec<Block>,
    tail: String,
}

impl StreamingDoc {
    /// Append streamed text and peel off every block that is now complete.
    pub fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.tail.push_str(text);
        while let Some((done, rest)) = split_completed(&self.tail) {
            self.tail = rest;
            if done.trim().is_empty() {
                continue;
            }
            self.completed.push(Block {
                html: render_markdown(&done),
            });
            if self.completed.len() > MAX_BLOCKS {
                self.completed.remove(0);
            }
        }
    }

    /// Render the still-growing tail, exposing an open fence verbatim.
    pub fn tail_view(&self) -> TailView {
        let (prose, fence) = split_open_fence(&self.tail);
        TailView {
            prose_html: render_markdown(prose),
            open_fence: fence,
        }
    }
}

/// Split after a blank line outside a fence, or after a closing fence line.
fn split_completed(tail: &str) -> Option<(String, String)> {
    let mut in_fence = false;
    let mut consumed = 0usize;
    for line in tail.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let is_fence = trimmed.starts_with("```");
        consumed += line.len();
        if in_fence {
            if is_fence {
                in_fence = false;
                if line.ends_with('\n') {
                    return Some((tail[..consumed].to_owned(), tail[consumed..].to_owned()));
                }
            }
        } else if is_fence {
            in_fence = true;
        } else if trimmed.trim().is_empty() {
            return Some((tail[..consumed].to_owned(), tail[consumed..].to_owned()));
        }
    }
    None
}

/// Separate prose from an unclosed fence's `(language, code)` pair.
fn split_open_fence(tail: &str) -> (&str, Option<(String, String)>) {
    let mut offset = 0usize;
    let mut prose_end = 0usize;
    let mut open: Option<(String, usize)> = None;
    for line in tail.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if open.is_some() {
                // A balanced pair (closing line not yet newline-terminated).
                return (tail, None);
            }
            let language = trimmed.trim_start_matches('`').trim().to_owned();
            prose_end = offset;
            open = Some((language, offset + line.len()));
        }
        offset += line.len();
    }
    match open {
        Some((language, code_start)) => {
            (&tail[..prose_end], Some((language, tail[code_start..].to_owned())))
        }
        None => (tail, None),
    }
}

/// Render Markdown while escaping any raw HTML the model may emit.
fn render_markdown(src: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_FENCED_CODE_BLOCKS);
    let parser = Parser::new_ext(src, options).map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        other => other,
    });
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, parser);
    html
}

#[cfg(test)]
mod tests {
    use super::StreamingDoc;

    #[test]
    fn blank_line_closes_completed_block() {
        let mut doc = StreamingDoc::default();
        doc.push("Hello **world**");
        assert!(doc.completed.is_empty());
        doc.push("\n\n");
        assert_eq!(doc.completed.len(), 1);
        assert!(doc.completed[0].html.contains("<strong>world</strong>"));
    }

    #[test]
    fn open_fence_is_exposed_verbatim() {
        let mut doc = StreamingDoc::default();
        doc.push("Intro\n\n```rust\nfn main() {}\n");
        let tail = doc.tail_view();
        assert!(tail.prose_html.contains("Intro"));
        let (language, code) = tail.open_fence.expect("open fence");
        assert_eq!(language, "rust");
        assert_eq!(code, "fn main() {}\n");
    }

    #[test]
    fn closing_fence_line_completes_the_block() {
        let mut doc = StreamingDoc::default();
        doc.push("```\ncode\n```\n");
        assert_eq!(doc.completed.len(), 1);
        assert!(doc.tail_view().open_fence.is_none());
    }
}
