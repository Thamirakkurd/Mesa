//! Live blocks: a screen, a chart or a small tool that a model builds inside its answer.
//!
//! In the text of the answer it is a fenced block whose first line is ` ```live Title `. The
//! page runs it in a locked frame (`mesa-live.js`). The same title again means a new version.

/// What a model must know to make one. It goes with every chat that is not on the phone's own
/// models, so it is short.
pub const LIVE_HINT: &str = "Mesa, the app this chat is in, can show something live inside your \
answer. Use it when seeing or touching says more than words: a screen or a button of an app, an \
animation, a chart, a diagram, a small tool. Write one fenced block whose first line is ```live \
Short title and put into it one piece of HTML: first its <style>, so that it looks right while \
you still write, then the elements, then its <script>. Nothing can be loaded: no network, no \
libraries, no fonts, no files, only inline SVG and canvas. It is about 330 px wide on a phone \
and may be up to 520 px high, so make things large enough for a finger. Take colours from these \
CSS variables where the design has none of its own: --bg, --surface, --text, --soft, --line, \
--accent, --on-accent, --good, --bad. To change it later, write the whole block again with the \
same title. Do not use it for plain text, or for code that the user wants as a file.";

/// The title of a fenced block with this first line, or `None` if it is no live block.
pub fn live_title(info: &str) -> Option<&str> {
    let info = info.trim();
    let (kind, title) = info.split_once(char::is_whitespace).unwrap_or((info, ""));
    if !kind.eq_ignore_ascii_case("live") {
        return None;
    }
    let title = title.trim().trim_matches(['"', '`']).trim();
    Some(if title.is_empty() { "Live" } else { title })
}

/// Every finished block called `title` in these answers, the oldest first.
pub fn live_versions<'a>(answers: impl Iterator<Item = &'a str>, title: &str) -> Vec<String> {
    let mut found = Vec::new();
    for answer in answers {
        // The marks that opened the block, and its lines so far if it is one of these.
        let mut open: Option<(&str, Option<String>)> = None;
        for line in answer.split_inclusive('\n') {
            let text = line.trim();
            let marks = &text[..text.len() - text.trim_start_matches('`').len()];
            match &mut open {
                None if marks.len() >= 3 => {
                    let wanted = live_title(&text[marks.len()..]) == Some(title);
                    open = Some((marks, wanted.then(String::new)));
                }
                None => {}
                Some((opened, code)) if marks.len() >= opened.len() && marks == text => {
                    found.extend(code.take());
                    open = None;
                }
                Some((_, Some(code))) => code.push_str(line),
                Some((_, None)) => {}
            }
        }
    }
    found
}

/// A live block as a page of its own, which any browser can open.
pub fn live_page(title: &str, code: &str) -> String {
    let start = code.trim_start().get(..14).unwrap_or_default();
    if start.eq_ignore_ascii_case("<!doctype html") || start.to_lowercase().starts_with("<html") {
        return code.to_owned();
    }
    let title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<!doctype html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
         <title>{title}</title>\n<style>\n{PAGE_STYLE}</style>\n</head>\n<body>\n{}\n</body>\n</html>\n",
        code.trim_end()
    )
}

/// The colours that Mesa gives a live block, for a page without Mesa.
const PAGE_STYLE: &str = "\
:root { color-scheme: light dark; --bg: light-dark(#fbf8fa, #17121a); \
--surface: light-dark(#ece6ec, #2a242c); --text: light-dark(#201a20, #f2ecf2); \
--soft: light-dark(#5a525a, #c5bcc5); --line: light-dark(#0002, #fff2); \
--accent: light-dark(#7a3a6c, #f0b0dc); --on-accent: light-dark(#fff, #3a1230); \
--good: light-dark(#1f7a3d, #8fd6a4); --bad: light-dark(#b3261e, #f2a59d); }
*, ::before, ::after { box-sizing: border-box; }
body { margin: 0 auto; max-width: 480px; padding: 18px; background: var(--bg); \
color: var(--text); font: 16px/1.5 system-ui, sans-serif; }
button, input, select, textarea { font: inherit; color: inherit; }
";

#[cfg(test)]
mod tests {
    use super::{live_page, live_title, live_versions};

    #[test]
    fn only_a_block_called_live_is_one() {
        assert_eq!(live_title("live Start button"), Some("Start button"));
        assert_eq!(live_title(" Live \"Build times\" "), Some("Build times"));
        assert_eq!(live_title("live"), Some("Live"));
        assert_eq!(live_title("html"), None);
        assert_eq!(live_title("livescript"), None);
        assert_eq!(live_title(""), None);
    }

    #[test]
    fn versions_are_the_blocks_with_the_same_title() {
        let first = "Two ways:\n```live Start button\n<b>1</b>\n```\nTap them.";
        let other = "```rust\nlet x = 1;\n```\n```live Chart\n<i>c</i>\n```\n";
        let second = "````live Start button\n<pre>```</pre>\n<b>2</b>\n````";
        let unfinished = "```live Start button\n<b>3";
        let answers = [first, other, second, unfinished];
        let found = live_versions(answers.into_iter(), "Start button");
        assert_eq!(found, ["<b>1</b>\n", "<pre>```</pre>\n<b>2</b>\n"]);
        assert_eq!(live_versions(answers.into_iter(), "Chart"), ["<i>c</i>\n"]);
    }

    #[test]
    fn a_page_can_stand_alone() {
        let page = live_page("A < B", "<button>Go</button>\n");
        assert!(page.starts_with("<!doctype html>"));
        assert!(page.contains("<title>A &lt; B</title>"));
        assert!(page.contains("<body>\n<button>Go</button>\n</body>"));
        let whole = "<!DOCTYPE html><html><body>x</body></html>";
        assert_eq!(live_page("t", whole), whole);
        assert_eq!(live_page("t", "é").matches("<body>").count(), 1);
    }
}
