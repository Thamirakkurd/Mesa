//! Incremental Markdown block splitting for streamed chat text.
//!
//! Completed blocks are rendered to HTML exactly once. The tail is re-rendered
//! each tick so an unclosed ``` fence appears immediately as styled code.
//! Model-emitted HTML is escaped; only wrapper markup from this module is raw.

use mesa_proto::live_title;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use super::links::Links;
use crate::ui::files::code_view::{tok_class, tokenize, TokKind};

/// Wrap a fenced block with a language label and a one-tap copy button. What a browser can
/// show also gets a button that runs it (`mesa-live.js`).
fn code_head(lang: &str) -> String {
    let run = if matches!(lang.to_ascii_lowercase().as_str(), "html" | "svg") {
        "<button class=\"code-run\" type=\"button\">Show it</button>"
    } else {
        ""
    };
    format!(
        "<div class=\"code-block\"><div class=\"code-head\">\
         <span class=\"code-lang\">{}</span>{run}\
         <button class=\"code-copy\" type=\"button\">Copy</button></div>",
        escape_html(lang)
    )
}

/// A finished live block. `mesa-live.js` puts the card there and runs the code.
fn live_block_html(title: &str, body: &str) -> String {
    format!(
        "<div class=\"live-block\" data-title=\"{}\">\
         <pre class=\"live-code\"><code>{}</code></pre></div>",
        escape_html(title),
        escape_html(body)
    )
}

/// Escape every character that could break out of an HTML text/attribute node.
pub(super) fn escape_html(input: &str) -> String {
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

/// Map a fence name to the tokenizer's language string; anything else is plain.
fn tok_lang(fence: &str) -> &'static str {
    match fence.to_ascii_lowercase().as_str() {
        "rs" | "rust" => "rust",
        "js" | "jsx" | "javascript" => "javascript",
        "ts" | "tsx" | "typescript" => "typescript",
        "py" | "python" => "python",
        "sh" | "bash" | "shell" | "zsh" => "shell",
        "kt" | "kts" | "kotlin" => "kotlin",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        _ => "",
    }
}

/// A finished fenced block: the header, then the code with one coloured span
/// per highlighted token (plain text stays unwrapped).
fn code_block_html(fence: &str, body: &str) -> String {
    let mut html = code_head(fence);
    html.push_str("<pre><code>");
    let lang = tok_lang(fence);
    if lang.is_empty() {
        html.push_str(&escape_html(body));
    } else {
        for tok in tokenize(body, lang) {
            if tok.kind == TokKind::Plain {
                html.push_str(&escape_html(&tok.text));
            } else {
                html.push_str("<span class=\"");
                html.push_str(tok_class(tok.kind));
                html.push_str("\">");
                html.push_str(&escape_html(&tok.text));
                html.push_str("</span>");
            }
        }
    }
    html.push_str("</code></pre></div>");
    html
}

/// Render Markdown while escaping any raw HTML the model may emit.
///
/// The `Html -> Text` pass runs first. Fenced code is buffered until its end
/// event so the finished block can be coloured as a whole; the wrapper markup
/// is injected as `Html` events afterwards, so it survives unescaped.
fn render_markdown(src: &str) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);
    let mut events: Vec<Event> = Vec::new();
    let mut code: Option<(String, String)> = None;
    let mut links = Links::default();
    for event in Parser::new_ext(src, options) {
        let event = match event {
            Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
            other => other,
        };
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let fence = match &kind {
                    CodeBlockKind::Fenced(info) => info,
                    CodeBlockKind::Indented => "",
                };
                code = Some((fence.to_owned(), String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((fence, body)) = code.take() {
                    let html = match live_title(&fence) {
                        Some(title) => live_block_html(title, &body),
                        None => {
                            code_block_html(fence.split_whitespace().next().unwrap_or(""), &body)
                        }
                    };
                    events.push(Event::Html(html.into()));
                }
            }
            Event::Text(text) if code.is_some() => {
                if let Some((_, body)) = code.as_mut() {
                    body.push_str(&text);
                }
            }
            Event::Start(Tag::Table(..)) => {
                events.push(Event::Html("<div class=\"table-wrap\">".into()));
                events.push(event);
            }
            Event::End(TagEnd::Table) => {
                events.push(event);
                events.push(Event::Html("</div>".into()));
                links.below(&mut events);
            }
            event => match links.turn(event, &mut events) {
                Some(Event::Text(text)) if !links.is_open() => match autolink(&text) {
                    Some(html) => events.push(Event::Html(html.into())),
                    None => events.push(Event::Text(text)),
                },
                event => events.extend(event),
            },
        }
    }
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events.into_iter());
    html
}

/// End of the URL that starts at `rest` (which begins with `http(s)://`):
/// the first whitespace or `<`, minus trailing punctuation and an unbalanced
/// closing bracket.
fn url_end(rest: &str) -> usize {
    let mut end = rest
        .find(|c: char| c.is_whitespace() || c == '<')
        .unwrap_or(rest.len());
    loop {
        let url = &rest[..end];
        let Some(last) = url.chars().next_back() else {
            break;
        };
        let open = match last {
            ')' => Some('('),
            ']' => Some('['),
            _ => None,
        };
        let strip = match open {
            Some(open) => url.matches(open).count() < url.matches(last).count(),
            None => matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"'),
        };
        if !strip {
            break;
        }
        end -= last.len_utf8();
    }
    end
}

/// Turn bare `http://` / `https://` URLs in plain text into links. `None`
/// when the text has none. Only those two schemes are ever linked.
fn autolink(text: &str) -> Option<String> {
    if !text.contains("http://") && !text.contains("https://") {
        return None;
    }
    let mut out = String::new();
    let mut rest = text;
    let mut linked = false;
    while !rest.is_empty() {
        let at = [rest.find("http://"), rest.find("https://")]
            .into_iter()
            .flatten()
            .min();
        let Some(at) = at else {
            out.push_str(&escape_html(rest));
            break;
        };
        let end = url_end(&rest[at..]);
        let scheme = if rest[at..].starts_with("https://") {
            8
        } else {
            7
        };
        if end <= scheme {
            out.push_str(&escape_html(&rest[..at + scheme]));
            rest = &rest[at + scheme..];
            continue;
        }
        let url = &rest[at..at + end];
        out.push_str(&escape_html(&rest[..at]));
        let safe = escape_html(url);
        out.push_str(&format!("<a href=\"{safe}\">{safe}</a>"));
        linked = true;
        rest = &rest[at + end..];
    }
    linked.then_some(out)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Block {
    /// Stable per-document id (never reused, survives front trimming) used
    /// as the Dioxus key so trimming does not rewrite every block's HTML.
    pub id: u64,
    pub html: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailView {
    pub prose_html: String,
    pub open_fence: Option<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamingDoc {
    pub completed: Vec<Block>,
    tail: String,
    next_id: u64,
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
            let id = self.next_id;
            self.next_id += 1;
            let html = render_markdown(&done);
            self.completed.push(Block { id, html });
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
        let html = render_markdown(&tail);
        self.completed.push(Block { id, html });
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
    use super::{render_markdown, StreamingDoc};

    #[test]
    fn bare_url_becomes_a_link_and_full_stop_stays_outside() {
        let html = render_markdown("see https://github.com/Thamirakkurd/Mesa.git. ok");
        assert!(html.contains(
            "<a href=\"https://github.com/Thamirakkurd/Mesa.git\">https://github.com/Thamirakkurd/Mesa.git</a>. ok"
        ));
    }

    #[test]
    fn explicit_links_are_not_linked_twice() {
        let html = render_markdown("[x](https://a.example/p)");
        assert_eq!(html.matches("<a ").count(), 1);
    }

    #[test]
    fn urls_in_code_stay_plain() {
        let html = render_markdown("```\nhttps://a.example\n```");
        assert!(!html.contains("<a href"));
    }

    #[test]
    fn markup_next_to_a_url_is_still_escaped() {
        let html = render_markdown("<script>x</script> https://a.example/p");
        assert!(!html.contains("<script>"));
        assert!(html.contains("<a href=\"https://a.example/p\">"));
    }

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
        // Tokens are wrapped in highlight spans, so check the pieces.
        assert!(html.contains("main"));
    }

    #[test]
    fn fenced_rust_is_coloured_by_token() {
        let mut doc = StreamingDoc::default();
        doc.push("```rust\nfn x() { let n = 1; }\n```\n\n");
        let html = &doc.completed[0].html;
        assert!(html.contains("<span class=\"tok-kw\">fn</span>"), "{html}");
        assert!(html.contains("<span class=\"tok-num\">1</span>"), "{html}");
        assert!(html.contains("<pre><code>"));
        assert!(html.contains("class=\"code-copy\""));
    }

    #[test]
    fn a_live_block_keeps_its_title_and_its_code() {
        let mut doc = StreamingDoc::default();
        doc.push("```live Start \"button\nx\n\n<b onclick='go()'>1</b>\n");
        let (info, code) = doc.tail_view().open_fence.expect("still open");
        assert_eq!(info, "live Start \"button");
        assert_eq!(code, "x\n\n<b onclick='go()'>1</b>\n");
        doc.push("```\n");
        let html = &doc.completed[0].html;
        assert!(html.contains("class=\"live-block\" data-title=\"Start &quot;button\""));
        assert!(html.contains("<code>x\n\n&lt;b onclick=&#39;go()&#39;&gt;1&lt;/b&gt;\n</code>"));
        assert!(!html.contains("code-copy"));
    }

    #[test]
    fn only_what_a_browser_shows_can_be_run() {
        assert!(render_markdown("```html\n<b>1</b>\n```").contains("code-run"));
        assert!(!render_markdown("```rust\nlet x = 1;\n```").contains("code-run"));
    }

    #[test]
    fn unknown_fences_stay_plain_and_escaped() {
        let mut doc = StreamingDoc::default();
        doc.push("```text\na < b\n```\n\n");
        let html = &doc.completed[0].html;
        assert!(html.contains("a &lt; b"));
        assert!(!html.contains("tok-"));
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

    fn html_of(answer: &str) -> String {
        let mut doc = StreamingDoc::default();
        doc.push(answer);
        doc.finish();
        doc.completed.iter().map(|one| one.html.as_str()).collect()
    }

    #[test]
    fn a_picture_of_the_phone_shows_once_and_its_link_opens_it() {
        let html = html_of(
            "![The *map*](/root/a%20b.jpg) Open file: [a b.jpg](file:///root/a%20b.jpg)\n\n",
        );
        assert!(html.contains(
            "data-kind=\"picture\" data-file=\"/root/a b.jpg\" data-sure=\"1\">\
             <span class=\"made-name\">The map</span></span>"
        ));
        assert!(html.contains(
            "<button type=\"button\" class=\"file-link\" data-file=\"/root/a b.jpg\">a b.jpg</button>"
        ));
        assert_eq!(html.matches("class=\"made\"").count(), 1);
    }

    #[test]
    fn a_video_that_is_only_named_comes_below_the_text() {
        let html =
            html_of("- See `/workspace/app/out.mp4` and `logo.png`\n- [Clip](out/two.webm)\n");
        let clip = html
            .find("data-file=\"/workspace/app/out.mp4\"")
            .expect("the first");
        assert!(html.find("logo.png").expect("name") < clip);
        assert!(html.contains("data-kind=\"video\" data-file=\"out/two.webm\">"));
        assert_eq!(html.matches("class=\"made\"").count(), 2);
    }

    #[test]
    fn a_3d_model_shows_and_a_sound_waits_for_a_tap() {
        let html = html_of("[The smith](models/smith.glb) says [this](hello.wav).\n");
        assert!(html.contains("data-kind=\"model\" data-file=\"models/smith.glb\">"));
        assert_eq!(html.matches("class=\"made\"").count(), 1);
        assert!(html.contains("data-file=\"hello.wav\" data-kind=\"sound\""));
        assert!(html.contains("class=\"file-label\">this<"));
        let asset = |path: &str| {
            crate::chat::asset_html(&mesa_proto::Asset {
                path: path.to_owned(),
                size_bytes: 2048,
            })
        };
        let model = asset("models/a<b.glb");
        assert!(model.ends_with("<b>a&lt;b</b><small class=\"asset-facts\">2.0 KiB</small>"));
        assert!(asset("sounds/jump.wav").contains("data-kind=\"sound\""));
        assert!(asset("notes.md").is_empty());
    }

    #[test]
    fn general_downloads_are_buttons_while_streaming_and_on_replay() {
        let mut doc = StreamingDoc::default();
        doc.push("[Play](MESA.mp3), [Download](MESA.zip), [Player](Listen.html) ");
        doc.push("[Voice](sandbox:/mnt/data/MESA-F5-A.wav)");
        let html = doc.tail_view().prose_html;
        doc.finish();
        assert_eq!(doc.completed[0].html, html);
        assert_eq!(html.matches("class=\"file-actions\"").count(), 3);
        assert_eq!(html.matches("<button ").count(), 7);
        assert_eq!(html.matches("data-kind=\"sound\"").count(), 2);
        assert_eq!(html.matches("data-action=\"save\"").count(), 3);
        assert!(html.contains("data-file=\"MESA.zip\" data-action=\"save\""));
        assert!(html.contains("data-file=\"/mnt/data/MESA-F5-A.wav\""));
        assert!(html.contains(
            "<button type=\"button\" class=\"file-link\" data-file=\"Listen.html\">Player</button>"
        ));
        assert!(!html.contains("href="));
        assert_eq!(html, include_str!("../../tests/js/downloads.html"));
    }

    #[test]
    fn source_code_links_stay_inline_while_audio_and_archives_get_cards() {
        let html = html_of(
            "See [chip.rs](file:///workspace/mesa/chip.rs#L21-L26) and \
             [mesa-chip](file:///workspace/mesa/mesa-chip) plus [pack](out/app.tar.gz).\n",
        );
        assert!(html.contains(
            "<button type=\"button\" class=\"file-link\" data-file=\"/workspace/mesa/chip.rs\">chip.rs</button>"
        ));
        assert!(html.contains(
            "<button type=\"button\" class=\"file-link\" data-file=\"/workspace/mesa/mesa-chip\">mesa-chip</button>"
        ));
        assert_eq!(html.matches("class=\"file-actions\"").count(), 1);
        assert!(html.contains("data-file=\"out/app.tar.gz\" data-action=\"save\""));
    }

    #[test]
    fn file_buttons_escape_names_and_keep_formatted_labels() {
        let html = html_of("[**Play**](sandbox:/mnt/data/a%22%3C%26.wav) [bad](../x.zip)");
        assert!(html.contains("<strong>Play</strong>"));
        assert!(html.contains("a&quot;&lt;&amp;.wav"));
        assert!(!html.contains("x.zip"));
        assert!(html.contains(" bad"));
    }

    #[test]
    fn a_link_never_runs_anything() {
        let html =
            html_of("[a](javascript:alert(1)) [b](data:text/html,x) [c](mailto:a@b.example)\n");
        assert!(!html.contains("alert") && !html.contains("data:text"));
        assert!(html.contains("a b <a href=\"mailto:a@b.example\">c</a>"));
        let html = html_of("Open `http://localhost:8080` now\n");
        assert!(html.contains("<a href=\"http://localhost:8080\"><code>"));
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
}
