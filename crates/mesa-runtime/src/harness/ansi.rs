//! Pure ANSI cleanup and login-URL extraction for PTY console output.

/// Strip CSI/OSC/ESC control sequences and normalise carriage-return overwrites.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            if ch == '\r' {
                let start = out.rfind('\n').map(|index| index + 1).unwrap_or(0);
                out.truncate(start);
            } else if ch != '\0' {
                out.push(ch);
            }
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                while let Some(value) = chars.next() {
                    if ('@'..='~').contains(&value) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(value) = chars.next() {
                    if value == '\x07' {
                        break;
                    }
                    if value == '\x1b' {
                        let _ = chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => break,
        }
    }
    out
}

/// Return the first allow-listed URL token in a console line (stripping ANSI).
pub fn extract_login_url(raw: &str, prefixes: &[&str]) -> Option<String> {
    let clean = strip_ansi(raw);
    for token in clean.split_whitespace() {
        let candidate = token.trim_matches(|ch: char| {
            matches!(
                ch,
                '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | '<' | '>'
            )
        });
        if prefixes.iter().any(|prefix| candidate.starts_with(prefix)) {
            return Some(candidate.to_owned());
        }
    }
    None
}

/// Bound a single log line before it enters a control frame.
pub fn clean_line(raw: &str, limit: usize) -> Option<String> {
    let clean = strip_ansi(raw);
    let clean = clean.trim();
    if clean.is_empty() {
        return None;
    }
    let cut = clean
        .char_indices()
        .nth(limit)
        .map(|(index, _)| index)
        .unwrap_or(clean.len());
    Some(clean[..cut].to_owned())
}

#[cfg(test)]
mod tests {
    use super::{clean_line, extract_login_url, strip_ansi};

    #[test]
    fn strip_ansi_removes_csi_osc_and_cr_overwrites() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(strip_ansi("title\x1b]0;hi\x07 done"), "title done");
        assert_eq!(strip_ansi("old\rnew"), "new");
        assert_eq!(strip_ansi("a\nb\rc"), "a\nc");
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn login_urls_are_exact_prefix_matches() {
        let agy = &["https://accounts.google.com/"];
        assert_eq!(
            extract_login_url(
                "open \x1b]8;;link\x07https://accounts.google.com/o/oauth2?x=1",
                agy
            ),
            Some("https://accounts.google.com/o/oauth2?x=1".to_owned())
        );
        assert_eq!(
            extract_login_url("https://evil.example/?u=https://accounts.google.com/", agy,),
            None
        );
        assert_eq!(extract_login_url("no url here", agy), None);
    }

    #[test]
    fn clean_line_bounds_and_drops_blanks() {
        assert_eq!(clean_line("\x1b[2K   hi   ", 10).as_deref(), Some("hi"));
        assert_eq!(clean_line("   ", 10), None);
        assert_eq!(clean_line("abcdef", 3).as_deref(), Some("abc"));
    }
}
