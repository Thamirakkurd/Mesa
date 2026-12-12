//! Incremental Markdown block splitting for streamed chat text.
//!
//! Completed blocks are rendered to HTML exactly once. The tail is re-rendered
//! each tick so an unclosed ``` fence appears immediately as styled code.
//! Model-emitted HTML is escaped; only wrapper markup from this module is raw.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

/// Wrap a fenced block with a language label and a one-tap copy button.
fn code_head(lang: &str) -> String {
    format!(
        "<div class=\"code-block\"><div class=\"code-head\">\
         <span class=\"code-lang\">{}</span>\
         <button class=\"code-copy\" type=\"button\">Copy</button></div>\
         <div class=\"code-scroll hscroll\" data-no-swipe=\"true\">",
        escape_html(lang)
    )
}

/// Escape every character that could break out of an HTML text/attribute node.
fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Render Markdown while escaping any raw HTML the model may emit.
///
/// The `Html -> Text` pass runs first. The wrapper pass runs afterwards, so the
/// `Html` events it injects survive as markup instead of being escaped too.
fn render_markdown(src: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let events = Parser::new_ext(src, options)
        .map(|event| match event {
            Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
            other => other,
        })
        .flat_map(|event| match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match &kind {
                    CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or(""),
                    CodeBlockKind::Indented => "",
                };
                vec![
                    Event::Html(code_head(lang).into()),
                    Event::Start(Tag::CodeBlock(kind)),
                ]
            }
            Event::End(TagEnd::CodeBlock) => {
                vec![
                    Event::End(TagEnd::CodeBlock),
                    Event::Html("</div></div>".into()),
                ]
            }
            Event::Start(Tag::Table(..)) => {
                vec![Event::Html("<div class=\"table-wrap\">".into()), event]
            }
            Event::End(TagEnd::Table) => vec![event, Event::Html("</div>".into())],
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => vec![Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            })],
            Event::End(TagEnd::Image) => vec![Event::End(TagEnd::Link)],
            other => vec![other],
        });
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events);
    html
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Block {
    /// Stable per-document id (never reused, survives front trimming) used
    /// as the Dioxus key so trimming does not rewrite every block's HTML.
    pub id: u64,
    pub html: String,
}

#[derive(Debug, Clone, Default)]
pub struct TailView {
    pub prose_html: String,
    pub open_fence: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamingDoc {
    pub completed: Vec<Block>,
    tail: String,
    cap: Option<usize>,
    next_id: u64,
}

impl StreamingDoc {
    /// Keep at most `n` completed blocks, dropping the oldest ones.
    pub fn capped(n: usize) -> Self {
        Self {
            cap: Some(n),
            ..Self::default()
        }
    }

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
            let id = self.next_id;
            self.next_id += 1;
            self.completed.push(Block {
                id,
                html: render_markdown(&done),
            });
            self.trim();
        }
    }

    /// Number of completed blocks; live tool pills anchor to this count so
    /// they render between the text blocks that preceded them.
    pub fn completed_len(&self) -> usize {
        self.completed.len()
    }

    /// Render the still-growing tail, exposing an open fence verbatim.
    pub fn tail_view(&self) -> TailView {
        let (prose, fence) = split_open_fence(&self.tail);
        TailView {
            prose_html: render_markdown(prose),
            open_fence: fence,
        }
    }

    /// Render the remaining tail as a final completed block and clear it.
    pub fn finish(&mut self) {
        if self.tail.is_empty() {
            return;
        }
        let tail = std::mem::take(&mut self.tail);
        let id = self.next_id;
        self.next_id += 1;
        self.completed.push(Block {
            id,
            html: render_markdown(&tail),
        });
        self.trim();
    }

    fn trim(&mut self) {
        if let Some(cap) = self.cap {
            while self.completed.len() > cap {
                self.completed.remove(0);
            }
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
        Some((language, code_start)) => (
            &tail[..prose_end],
            Some((language, tail[code_start..].to_owned())),
        ),
        None => (tail, None),
    }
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
        doc.push("Intro\n```rust\nfn main() {}\n");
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

    #[test]
    fn fenced_blocks_get_a_language_and_copy_button() {
        let mut doc = StreamingDoc::default();
        doc.push("```rust\nfn main() {}\n```\n\n");
        let html = &doc.completed[0].html;
        assert!(html.contains("class=\"code-block\""));
        assert!(html.contains("class=\"code-copy\""));
        assert!(html.contains("class=\"code-lang\">rust<"));
        assert!(html.contains("fn main()"));
    }

    #[test]
    fn tables_are_wrapped_for_horizontal_scroll() {
        let mut doc = StreamingDoc::default();
        doc.push("| A | B |\n| - | - |\n| 1 | 2 |\n\n");
        let html = &doc.completed[0].html;
        assert!(html.contains("class=\"table-wrap\""));
        assert!(html.contains("<table>"));
    }

    #[test]
    fn raw_html_from_the_model_is_escaped() {
        let mut doc = StreamingDoc::default();
        doc.push("<script>alert('x')</script>\n\n");
        let html = &doc.completed[0].html;
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn images_downgrade_to_links() {
        let mut doc = StreamingDoc::default();
        doc.push("![alt](https://example.com/x.png)\n\n");
        let html = &doc.completed[0].html;
        assert!(html.contains("<a href="));
        assert!(!html.contains("<img"));
    }

    #[test]
    fn finish_flushes_the_tail_once() {
        let mut doc = StreamingDoc::default();
        doc.push("Hello **world**");
        assert!(doc.completed.is_empty());
        doc.finish();
        assert_eq!(doc.completed.len(), 1);
        assert!(doc.completed[0].html.contains("<strong>world</strong>"));
        assert!(doc.tail.is_empty());
        assert!(doc.tail_view().prose_html.is_empty());
        doc.finish();
        assert_eq!(doc.completed.len(), 1);
    }

    #[test]
    fn cap_drops_oldest_blocks_only() {
        let mut capped = StreamingDoc::capped(2);
        let mut unbounded = StreamingDoc::default();
        for part in ["a\n\n", "b\n\n", "c\n\n"] {
            capped.push(part);
            unbounded.push(part);
        }
        assert_eq!(unbounded.completed.len(), 3);
        assert_eq!(capped.completed.len(), 2);
        assert!(capped.completed[0].html.contains('b'));
        assert!(capped.completed[1].html.contains('c'));
        // Ids stay stable across trimming: the dropped block's id (0) is
        // gone and the survivors keep theirs, strictly increasing.
        let ids: Vec<u64> = capped.completed.iter().map(|block| block.id).collect();
        assert_eq!(ids, vec![1, 2]);
        let all_ids: Vec<u64> = unbounded.completed.iter().map(|block| block.id).collect();
        assert_eq!(all_ids, vec![0, 1, 2]);
    }
}
