//! Pure ANSI cleanup for PTY console output.

/// Strip CSI/OSC/ESC control sequences and normalise carriage-return overwrites.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            if ch == '\r' {
                // CRLF is a line ending, not an overwrite: drop the CR and let
                // the following LF be pushed normally.
                if chars.peek().copied() != Some('\n') {
                    let start = out.rfind('\n').map(|index| index + 1).unwrap_or(0);
                    out.truncate(start);
                }
            } else if ch != '\0' {
                out.push(ch);
            }
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for value in chars.by_ref() {
                    if ('@'..='~').contains(&value) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                for value in chars.by_ref() {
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
    use super::{clean_line, strip_ansi};

    #[test]
    fn strip_ansi_removes_csi_osc_and_cr_overwrites() {
        assert_eq!(strip_ansi("\x1b[31mred\x1b[0m"), "red");
        assert_eq!(strip_ansi("title\x1b]0;hi\x07 done"), "title done");
        assert_eq!(strip_ansi("old\rnew"), "new");
        assert_eq!(strip_ansi("a\nb\rc"), "a\nc");
        assert_eq!(strip_ansi("plain"), "plain");
    }

    #[test]
    fn strip_ansi_keeps_crlf_line_endings() {
        assert_eq!(strip_ansi("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(
            strip_ansi("\x1b[1mfirst\x1b[0m\r\nsecond\r\n"),
            "first\nsecond\n"
        );
    }

    #[test]
    fn clean_line_bounds_and_drops_blanks() {
        assert_eq!(clean_line("\x1b[2K   hi   ", 10).as_deref(), Some("hi"));
        assert_eq!(clean_line("   ", 10), None);
        assert_eq!(clean_line("abcdef", 3).as_deref(), Some("abc"));
    }
}
