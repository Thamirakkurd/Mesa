//! Code viewer + Quick Edit: line numbers, search-in-file with next/prev,
//! and lightweight highlighting from a pure tokenizer (keywords, strings,
//! comments, numbers). Editing writes straight through the daemon's guarded
//! `WriteFile`, so a 2-line tweak never needs a terminal editor.

use std::cell::RefCell;
use std::rc::Rc;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::ClientBody;

use crate::bridge;
use crate::format::format_size;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};

/// Highlight token kind produced by [`tokenize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokKind {
    Plain,
    Keyword,
    Str,
    Comment,
    Number,
}

/// One highlighted run of text; lines are rebuilt by splitting token text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tok {
    pub kind: TokKind,
    pub text: String,
}

/// The tokenizer language for a project-relative path.
pub fn lang_for_path(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "js" | "mjs" | "cjs" => "javascript",
        "ts" | "tsx" => "typescript",
        "py" => "python",
        "kt" | "kts" => "kotlin",
        "toml" => "toml",
        "json" => "json",
        "md" | "markdown" => "markdown",
        "sh" | "bash" => "shell",
        "html" | "htm" => "html",
        "css" => "css",
        _ => "plain",
    }
}

fn keywords(lang: &str) -> &'static [&'static str] {
    match lang {
        "rust" => &[
            "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
            "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
            "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
            "type", "unsafe", "use", "where", "while",
        ],
        "javascript" | "typescript" => &[
            "async",
            "await",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "default",
            "delete",
            "do",
            "else",
            "export",
            "extends",
            "false",
            "finally",
            "for",
            "from",
            "function",
            "if",
            "import",
            "in",
            "instanceof",
            "let",
            "new",
            "null",
            "of",
            "return",
            "switch",
            "throw",
            "true",
            "try",
            "typeof",
            "undefined",
            "var",
            "void",
            "while",
            "yield",
        ],
        "python" => &[
            "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
            "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
            "in", "is", "lambda", "nonlocal", "None", "not", "or", "pass", "raise", "return",
            "True", "try", "while", "with", "yield",
        ],
        "kotlin" => &[
            "as",
            "break",
            "catch",
            "class",
            "companion",
            "constructor",
            "continue",
            "data",
            "do",
            "else",
            "false",
            "finally",
            "for",
            "fun",
            "if",
            "import",
            "in",
            "init",
            "is",
            "null",
            "object",
            "package",
            "return",
            "sealed",
            "super",
            "this",
            "throw",
            "true",
            "try",
            "typealias",
            "val",
            "var",
            "when",
            "while",
        ],
        "shell" => &[
            "case", "do", "done", "elif", "else", "esac", "fi", "for", "function", "if", "in",
            "then", "while",
        ],
        "toml" => &["false", "true"],
        "json" => &["false", "null", "true"],
        _ => &[],
    }
}

fn push_tok(toks: &mut Vec<Tok>, kind: TokKind, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = toks.last_mut() {
        if last.kind == kind {
            last.text.push_str(text);
            return;
        }
    }
    toks.push(Tok {
        kind,
        text: text.to_owned(),
    });
}

/// End index (exclusive) of the comment starting at `i`, if any: `//` line
/// comments, `/* */` blocks and HTML comments for their languages, and `#`
/// line comments for hash-comment languages.
fn comment_end(chars: &[char], i: usize, lang: &str) -> Option<usize> {
    let line_end = |from: usize| {
        let mut end = from;
        while end < chars.len() && chars[end] != '\n' {
            end += 1;
        }
        end
    };
    let slash_comments = matches!(lang, "rust" | "javascript" | "typescript" | "kotlin");
    if slash_comments && starts_with(chars, i, "//") {
        return Some(line_end(i));
    }
    let block_comments = matches!(
        lang,
        "rust" | "javascript" | "typescript" | "kotlin" | "css"
    );
    if block_comments && starts_with(chars, i, "/*") {
        let mut end = i + 2;
        while end < chars.len() && !starts_with(chars, end, "*/") {
            end += 1;
        }
        return Some((end + 2).min(chars.len()));
    }
    if lang == "html" && starts_with(chars, i, "<!--") {
        let mut end = i + 4;
        while end < chars.len() && !starts_with(chars, end, "-->") {
            end += 1;
        }
        return Some((end + 3).min(chars.len()));
    }
    let hash_comments = matches!(lang, "python" | "shell" | "toml");
    if hash_comments && chars[i] == '#' {
        return Some(line_end(i));
    }
    None
}

/// Tokenize `source` for `lang` (see [`lang_for_path`]). The token texts
/// always concatenate back to `source` exactly.
pub fn tokenize(source: &str, lang: &str) -> Vec<Tok> {
    let chars: Vec<char> = source.chars().collect();
    let words = keywords(lang);
    let mut toks: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        let at_line_start = i == 0 || chars[i - 1] == '\n';
        // Markdown headings highlight as a keyword run.
        if lang == "markdown" && at_line_start && ch == '#' {
            let start = i;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            push_tok(&mut toks, TokKind::Keyword, &slice(&chars, start, i));
            continue;
        }
        // Comments.
        if let Some(end) = comment_end(&chars, i, lang) {
            push_tok(&mut toks, TokKind::Comment, &slice(&chars, i, end));
            i = end;
            continue;
        }
        // Strings (single quotes are plain in json/markdown prose).
        let quote = string_quote(lang, &chars, i);
        if let Some(q) = quote {
            let start = i;
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                if c == '\\' && q != '\'' {
                    i += 2;
                    continue;
                }
                if c == q {
                    i += 1;
                    break;
                }
                if c == '\n' && q != '`' {
                    break;
                }
                i += 1;
            }
            push_tok(
                &mut toks,
                TokKind::Str,
                &slice(&chars, start, i.min(chars.len())),
            );
            continue;
        }
        // Numbers.
        if ch.is_ascii_digit() {
            let start = i;
            while i < chars.len() {
                let c = chars[i];
                let continues = c.is_ascii_alphanumeric()
                    || c == '_'
                    || (c == '.' && chars.get(i + 1).is_some_and(|n| n.is_ascii_digit()));
                if !continues {
                    break;
                }
                i += 1;
            }
            push_tok(&mut toks, TokKind::Number, &slice(&chars, start, i));
            continue;
        }
        // Identifiers / keywords.
        if ch.is_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            let text = slice(&chars, start, i);
            let kind = if words.contains(&text.as_str()) {
                TokKind::Keyword
            } else {
                TokKind::Plain
            };
            push_tok(&mut toks, kind, &text);
            continue;
        }
        push_tok(&mut toks, TokKind::Plain, &ch.to_string());
        i += 1;
    }
    toks
}

fn slice(chars: &[char], start: usize, end: usize) -> String {
    chars[start..end.min(chars.len())].iter().collect()
}

fn starts_with(chars: &[char], at: usize, needle: &str) -> bool {
    needle
        .chars()
        .enumerate()
        .all(|(offset, ch)| chars.get(at + offset) == Some(&ch))
}

/// The quote opening a string at `i`, if any. Rust lifetimes (`'static`)
/// are not char literals, so a lone `'` only opens a string when it really
/// closes as one (`'x'`, `'\n'`).
fn string_quote(lang: &str, chars: &[char], i: usize) -> Option<char> {
    let ch = chars[i];
    match ch {
        '"' => Some('"'),
        '\'' => {
            if lang == "json" || lang == "plain" {
                return None;
            }
            if lang == "rust" {
                let is_char = (chars.get(i + 2) == Some(&'\'') && chars.get(i + 1) != Some(&'\''))
                    || (chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\''));
                if !is_char {
                    return None;
                }
            }
            Some('\'')
        }
        '`' if matches!(
            lang,
            "javascript" | "typescript" | "kotlin" | "markdown" | "shell"
        ) =>
        {
            Some('`')
        }
        _ => None,
    }
}

/// Split tokens into display lines (newline characters dropped).
pub fn token_lines(toks: &[Tok]) -> Vec<Vec<Tok>> {
    let mut lines: Vec<Vec<Tok>> = vec![Vec::new()];
    for tok in toks {
        for (index, part) in tok.text.split('\n').enumerate() {
            if index > 0 {
                lines.push(Vec::new());
            }
            if !part.is_empty() {
                lines.last_mut().expect("line").push(Tok {
                    kind: tok.kind,
                    text: part.to_owned(),
                });
            }
        }
    }
    if lines.len() > 1 && lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

pub fn tok_class(kind: TokKind) -> &'static str {
    match kind {
        TokKind::Plain => "tok-plain",
        TokKind::Keyword => "tok-kw",
        TokKind::Str => "tok-str",
        TokKind::Comment => "tok-com",
        TokKind::Number => "tok-num",
    }
}

/// Tokenized lines remembered for one `(file, content)` key.
type LineCache = Rc<RefCell<Option<(String, Rc<Vec<Vec<Tok>>>)>>>;

/// Scroll the current search match into view once the DOM has updated.
fn scroll_current_match() {
    spawn(async move {
        TimeoutFuture::new(30).await;
        let _ = js_sys::eval(
            "(function(){var e=document.querySelector('.code-line.current');\
             if(e){e.scrollIntoView({block:'center'});}})()",
        );
    });
}

#[component]
pub fn CodeView(app: Signal<AppModel>) -> Element {
    let search = use_signal(String::new);
    let match_idx = use_signal(|| 0usize);
    let cache: LineCache = use_hook(|| Rc::new(RefCell::new(None)));
    let snapshot = app.read();
    let Some(file) = snapshot.files_file.clone() else {
        return rsx! {
            p { class: "files-empty", "No file selected." }
        };
    };
    let editing = snapshot.files_editing;
    let draft = snapshot.files_draft.clone();
    drop(snapshot);

    let query = search.read().trim().to_lowercase();
    let match_lines: Vec<usize> = if editing || query.is_empty() || file.binary {
        Vec::new()
    } else {
        file.content
            .lines()
            .enumerate()
            .filter(|(_, line)| line.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect()
    };
    let position = if match_lines.is_empty() {
        0
    } else {
        match_idx() % match_lines.len()
    };
    let current_line = match_lines.get(position).copied();
    let search_label = if query.is_empty() {
        String::new()
    } else if match_lines.is_empty() {
        "0 / 0".to_owned()
    } else {
        format!("{} / {}", position + 1, match_lines.len())
    };
    // Highlighting only matters in read mode and only depends on the loaded
    // content, so Quick Edit keystrokes never re-tokenize and read-mode
    // re-renders reuse the cached lines.
    let lines: Rc<Vec<Vec<Tok>>> = if file.binary || editing {
        Rc::new(Vec::new())
    } else {
        let key = format!(
            "{}|{}|{}",
            file.rel,
            file.content_sha256,
            file.content.len()
        );
        let cached = cache
            .borrow()
            .as_ref()
            .filter(|(cached_key, _)| *cached_key == key)
            .map(|(_, lines)| Rc::clone(lines));
        cached.unwrap_or_else(|| {
            let fresh = Rc::new(token_lines(&tokenize(
                &file.content,
                lang_for_path(&file.rel),
            )));
            *cache.borrow_mut() = Some((key, Rc::clone(&fresh)));
            fresh
        })
    };
    let size_label = format_size(file.size_bytes);
    let match_count = match_lines.len();
    let next_matches = match_lines.clone();
    let prev_matches = match_lines.clone();

    rsx! {
        div { class: "code-view-wrap",
            CodeToolbar {
                app,
                rel: file.rel.clone(),
                size_label,
                binary: file.binary,
                editing,
            }
            if file.binary {
                p { class: "files-empty", "This is no text, or it is too long to show here." }
                button {
                    class: "btn elsewhere",
                    r#type: "button",
                    onclick: {
                        let path = file.rel.clone();
                        move |_| bridge::send_body(ClientBody::OpenMade { path: path.clone() })
                    },
                    "Open in another app"
                }
            } else if editing {
                textarea {
                    class: "code-edit",
                    value: "{draft}",
                    oninput: move |event| {
                        app.write().files_draft = event.value();
                    },
                }
            } else {
                CodeBody {
                    search,
                    match_idx,
                    search_label,
                    match_count,
                    next_matches,
                    prev_matches,
                    match_lines,
                    current_line,
                    lines,
                }
            }
        }
    }
}

/// Toolbar row: back to Files, the open path/size, and the
/// Reload/Quick Edit (or Cancel/Save while editing) actions.
#[component]
fn CodeToolbar(
    app: Signal<AppModel>,
    rel: String,
    size_label: String,
    binary: bool,
    editing: bool,
) -> Element {
    let in_ubuntu = rel.starts_with('/');
    rsx! {
        div { class: "code-toolbar",
            button {
                class: "icon-btn",
                r#type: "button",
                title: "Back to files",
                onclick: move |_| app.write().close_file(),
                Icon { name: IconName::Back, size: 22 }
            }
            // A long name shows its end, and a "/" at its start would go there too.
            span { class: "code-title", {rel.trim_start_matches('/').to_owned()} }
            span { class: "code-size", "{size_label}" }
            if !binary && editing {
                if app.read().has_unsaved_edits() {
                    span { class: "code-size", "Unsaved" }
                }
                button {
                    class: "pill-btn ghost small",
                    r#type: "button",
                    onclick: move |_| {
                        let mut model = app.write();
                        model.files_editing = false;
                        if let Some(open) = &model.files_file {
                            model.files_draft = open.content.clone();
                        }
                    },
                    "Cancel"
                }
                button {
                    class: "pill-btn primary small",
                    r#type: "button",
                    onclick: move |_| app.read().save_file(),
                    "Save"
                }
            } else if !binary {
                button {
                    class: "icon-btn",
                    r#type: "button",
                    title: "Reload",
                    onclick: move |_| app.write().reload_file(),
                    Icon { name: IconName::Retry, size: 20 }
                }
                // One with a whole path is no file of the project.
                if !in_ubuntu {
                    button {
                        class: "pill-btn primary small",
                        r#type: "button",
                        onclick: move |_| app.write().files_editing = true,
                        "Edit"
                    }
                }
            }
        }
    }
}

/// Read mode: search-in-file bar (Prev/Next over `match_lines`) above the
/// highlighted, line-numbered source. The current match line is marked.
#[component]
fn CodeBody(
    mut search: Signal<String>,
    mut match_idx: Signal<usize>,
    search_label: String,
    match_count: usize,
    next_matches: Vec<usize>,
    prev_matches: Vec<usize>,
    match_lines: Vec<usize>,
    current_line: Option<usize>,
    lines: Rc<Vec<Vec<Tok>>>,
) -> Element {
    rsx! {
        div { class: "code-search",
            input {
                class: "text-input code-search-input",
                r#type: "text",
                placeholder: "Search in file",
                value: "{search}",
                oninput: move |event| {
                    search.set(event.value());
                    match_idx.set(0);
                    scroll_current_match();
                },
            }
            span { class: "code-match-count", "{search_label}" }
            button {
                class: "pill-btn ghost small",
                r#type: "button",
                disabled: match_count == 0,
                onclick: move |_| {
                    if !prev_matches.is_empty() {
                        let len = prev_matches.len();
                        let cur = match_idx() % len;
                        match_idx.set((cur + len - 1) % len);
                        scroll_current_match();
                    }
                },
                "Prev"
            }
            button {
                class: "pill-btn ghost small",
                r#type: "button",
                disabled: match_count == 0,
                onclick: move |_| {
                    if !next_matches.is_empty() {
                        match_idx.set((match_idx() + 1) % next_matches.len());
                        scroll_current_match();
                    }
                },
                "Next"
            }
        }
        div { class: "code-view",
            for (index, line) in lines.iter().enumerate() {
                div {
                    key: "{index}",
                    class: if Some(index) == current_line {
                        "code-line match current"
                    } else if match_lines.contains(&index) {
                        "code-line match"
                    } else {
                        "code-line"
                    },
                    span { class: "code-lno", "{index + 1}" }
                    span { class: "code-text",
                        if line.is_empty() {
                            " "
                        }
                        for tok in line {
                            span { class: tok_class(tok.kind), "{tok.text}" }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{lang_for_path, token_lines, tokenize, TokKind};

    #[test]
    fn tokenizer_reconstructs_source_and_classifies() {
        let source = "fn main() { // greet\n    let s = \"hi\"; let n = 42;\n}\n";
        let toks = tokenize(source, "rust");
        let joined: String = toks.iter().map(|tok| tok.text.as_str()).collect();
        assert_eq!(joined, source);
        let has = |kind: TokKind, text: &str| {
            toks.iter()
                .any(|tok| tok.kind == kind && tok.text.contains(text))
        };
        assert!(has(TokKind::Keyword, "fn"), "{toks:?}");
        assert!(has(TokKind::Keyword, "let"), "{toks:?}");
        assert!(has(TokKind::Comment, "greet"), "{toks:?}");
        assert!(has(TokKind::Str, "\"hi\""), "{toks:?}");
        assert!(has(TokKind::Number, "42"), "{toks:?}");
    }

    #[test]
    fn tokenizer_covers_python_html_and_markdown() {
        let py = tokenize("def f(): # note\n    return 'x'\n", "python");
        assert!(py
            .iter()
            .any(|t| t.kind == TokKind::Keyword && t.text == "def"));
        assert!(py
            .iter()
            .any(|t| t.kind == TokKind::Comment && t.text.contains("# note")));
        assert!(py.iter().any(|t| t.kind == TokKind::Str && t.text == "'x'"));

        let html = tokenize("<!-- c --><p title=\"t\">1</p>", "html");
        assert!(html.iter().any(|t| t.kind == TokKind::Comment));
        assert!(html
            .iter()
            .any(|t| t.kind == TokKind::Str && t.text == "\"t\""));

        let md = tokenize("# Title\nbody `code`\n", "markdown");
        assert!(md
            .iter()
            .any(|t| t.kind == TokKind::Keyword && t.text == "# Title"));
        assert!(md
            .iter()
            .any(|t| t.kind == TokKind::Str && t.text == "`code`"));

        // Rust lifetimes are not strings.
        let lifetimes = tokenize("fn f(x: &'static str) {}", "rust");
        assert!(
            !lifetimes.iter().any(|t| t.kind == TokKind::Str),
            "{lifetimes:?}"
        );
        let joined: String = lifetimes.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(joined, "fn f(x: &'static str) {}");
    }

    #[test]
    fn token_lines_split_without_losing_text() {
        let lines = token_lines(&tokenize("a\n\nb\n", "plain"));
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1].len(), 0);
        assert_eq!(lang_for_path("src/Main.kt"), "kotlin");
        assert_eq!(lang_for_path("x.rs"), "rust");
        assert_eq!(lang_for_path("Makefile"), "plain");
    }
}
