//! Lightweight line-tracking Kotlin lexer for `@Composable` scanning.

/// A source line paired with its 1-based line number.
#[derive(Debug, Clone)]
pub struct SourceLine<'a> {
    pub line_no: usize,
    pub text: &'a str,
}

/// Split Kotlin source into 1-based [`SourceLine`] records, stripping `//` comments.
pub fn lex_lines(src: &str) -> Vec<SourceLine<'_>> {
    src.lines()
        .enumerate()
        .map(|(i, raw)| {
            let text = strip_line_comment(raw).trim();
            SourceLine {
                line_no: i + 1,
                text,
            }
        })
        .collect()
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_str = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' && (i == 0 || bytes[i - 1] != b'\\') {
            in_str = !in_str;
        } else if !in_str && i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}
