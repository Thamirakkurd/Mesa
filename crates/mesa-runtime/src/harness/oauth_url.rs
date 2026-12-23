//! Pure extraction of one-time OAuth authorization URLs from PTY output.
//!
//! This module performs no I/O: it only scans bytes already read from the
//! guest PTY. Tokens are never parsed, relayed or stored — only the browser
//! authorization URL is handed to the host.

use super::ansi::strip_ansi;

/// Longest URL we are willing to hand to the browser.
const MAX_URL_LEN: usize = 4096;
/// Ring-buffer cap for accumulated raw PTY text.
const SCAN_LIMIT: usize = 64 * 1024;

/// Characters permitted inside a URL after ANSI and frame cleanup.
fn is_url_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(ch)
}

/// Box-drawing and block elements used by the CLIs' help panels.
fn is_frame_char(ch: char) -> bool {
    ('\u{2500}'..='\u{259F}').contains(&ch)
}

/// Strip surrounding whitespace and box frames without touching the URL body.
fn trim_frame(line: &str) -> &str {
    line.trim_matches(|ch: char| ch.is_whitespace() || is_frame_char(ch))
}

/// Collect OSC-8 hyperlink URIs from raw terminal bytes, in arrival order.
///
/// This must run *before* [`strip_ansi`], which discards OSC payloads. A
/// sequence without its BEL/ST terminator is incomplete and yields nothing so
/// that a later `push` can retry with the missing bytes.
fn osc8_urls(raw: &str) -> Vec<String> {
    const OPEN: &str = "\x1b]8;";
    let mut urls = Vec::new();
    let mut search = 0usize;
    while let Some(rel) = raw[search..].find(OPEN) {
        let params_at = search + rel + OPEN.len();
        let after_open = &raw[params_at..];
        let Some(semi) = after_open.find(';') else {
            if let Some(bad) = after_open.bytes().position(|b| b == 0x07 || b == 0x1b) {
                search = params_at + bad + 1;
                continue;
            }
            break;
        };
        let params = &after_open[..semi];
        if let Some(bad) = params.bytes().position(|b| b == 0x07 || b == 0x1b) {
            search = params_at + bad + 1;
            continue;
        }
        let uri_at = params_at + semi + 1;
        let uri_area = &raw[uri_at..];
        let (end, skip) = match (uri_area.find('\x07'), uri_area.find("\x1b\\")) {
            (Some(bel), Some(st)) if bel <= st => (bel, 1),
            (Some(_), Some(st)) => (st, 2),
            (Some(bel), None) => (bel, 1),
            (None, Some(st)) => (st, 2),
            (None, None) => break,
        };
        let uri = &uri_area[..end];
        if !uri.is_empty() && uri.starts_with("https://") {
            urls.push(uri.to_owned());
        }
        search = uri_at + end + skip;
    }
    urls
}

/// Validate one candidate without normalising it: `Url::parse` would
/// percent-encode characters and invalidate an OAuth signature.
fn validate_login_url(candidate: &str, prefixes: &[&str]) -> Option<String> {
    let candidate = candidate.trim_end_matches(['.', ',']);
    if candidate.is_empty()
        || candidate.len() > MAX_URL_LEN
        || !prefixes.iter().any(|prefix| candidate.starts_with(prefix))
    {
        return None;
    }
    let parsed = reqwest::Url::parse(candidate).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    Some(candidate.to_owned())
}

/// Byte offset of the earliest allowed prefix that starts a URL token.
fn prefix_pos(line: &str, prefixes: &[&str]) -> Option<usize> {
    let pos = prefixes
        .iter()
        .filter_map(|prefix| line.find(prefix))
        .min()?;
    let prev = line[..pos].chars().next_back();
    let boundary = pos == 0 || prev.is_some_and(|ch| !is_url_char(ch));
    boundary.then_some(pos)
}

/// Stitch an OAuth URL that a CLI hard-wrapped across several PTY rows.
///
/// Only lines before the final element of the `'\n'` split are complete; the
/// final element is the line currently being typed and never terminates a URL.
/// `old` is the one of the last try and does not count.
fn stitch_wrapped_url(clean: &str, prefixes: &[&str], old: Option<&str>) -> Option<String> {
    let lines: Vec<&str> = clean.split('\n').collect();
    let complete = lines.len().saturating_sub(1);
    for (index, line) in lines[..complete].iter().enumerate() {
        let trimmed = trim_frame(line);
        let Some(pos) = prefix_pos(trimmed, prefixes) else {
            continue;
        };
        let tail = &trimmed[pos..];
        let head_len: usize = tail
            .chars()
            .take_while(|ch| is_url_char(*ch))
            .map(char::len_utf8)
            .sum();
        if head_len < tail.len() {
            match validate_login_url(&tail[..head_len], prefixes) {
                Some(url) if Some(url.as_str()) == old => continue,
                found => return found,
            }
        }
        let mut candidate = String::from(tail);
        let mut cursor = index + 1;
        let ends = loop {
            if cursor >= complete {
                // No complete terminator yet — the wrapped URL is still arriving.
                return None;
            }
            let next = trim_frame(lines[cursor]);
            if next.is_empty() || !next.chars().all(is_url_char) {
                break validate_login_url(&candidate, prefixes);
            }
            candidate.push_str(next);
            cursor += 1;
        };
        match ends {
            Some(url) if Some(url.as_str()) == old => continue,
            found => return found,
        }
    }
    None
}

/// Accumulates PTY chunks until one valid OAuth URL has been observed.
pub struct LoginUrlScanner {
    prefixes: &'static [&'static str],
    raw: String,
    found: bool,
    /// The address of the last try.
    last: Option<String>,
}

impl LoginUrlScanner {
    pub fn new(prefixes: &'static [&'static str]) -> Self {
        Self {
            prefixes,
            raw: String::new(),
            found: false,
            last: None,
        }
    }

    /// Look for a new address: after a wrong code the CLI starts again with another one.
    pub fn look_again(&mut self) {
        self.raw.clear();
        self.found = false;
    }

    /// Feed one decoded chunk, returning the first valid URL at most once.
    pub fn push(&mut self, chunk: &str) -> Option<String> {
        if self.found {
            return None;
        }
        let url = self.scan(chunk)?;
        self.found = true;
        self.last = Some(url.clone());
        Some(url)
    }

    fn scan(&mut self, chunk: &str) -> Option<String> {
        self.raw.push_str(chunk);
        if self.raw.len() > SCAN_LIMIT {
            let mut cut = self.raw.len() - SCAN_LIMIT;
            while !self.raw.is_char_boundary(cut) {
                cut += 1;
            }
            self.raw.drain(..cut);
        }
        let old = self.last.as_deref();
        let linked = osc8_urls(&self.raw);
        let mut linked = linked
            .iter()
            .filter_map(|uri| validate_login_url(uri, self.prefixes))
            .filter(|url| Some(url.as_str()) != old);
        linked
            .next()
            .or_else(|| stitch_wrapped_url(&strip_ansi(&self.raw), self.prefixes, old))
    }
}

#[cfg(test)]
mod tests {
    use super::{osc8_urls, stitch_wrapped_url, validate_login_url, LoginUrlScanner, MAX_URL_LEN};

    const AGY: &[&str] = &["https://accounts.google.com/"];
    const CLAUDE: &[&str] = &["https://claude.ai/", "https://console.anthropic.com/"];

    #[test]
    fn osc8_links_yield_exact_https_urls() {
        let url = "https://accounts.google.com/o/oauth2/auth?x=1&y=2";
        let bel = concat!(
            "\x1b]8;;https://accounts.google.com/o/oauth2/auth?x=1&y=2\x07",
            "Click here to authenticate",
            "\x1b]8;;\x07",
        );
        let found = osc8_urls(bel);
        assert_eq!(found, vec![url.to_owned()]);
        assert_eq!(validate_login_url(&found[0], AGY).as_deref(), Some(url));

        let st = concat!(
            "\x1b]8;;https://accounts.google.com/o/oauth2/auth?x=1&y=2\x1b\\",
            "Click here to authenticate",
            "\x1b]8;;\x1b\\",
        );
        assert_eq!(osc8_urls(st), vec![url.to_owned()]);
    }

    #[test]
    fn incomplete_osc8_waits_for_its_terminator() {
        let mut scanner = LoginUrlScanner::new(AGY);
        assert_eq!(
            scanner.push("\x1b]8;;https://accounts.google.com/o/oauth2"),
            None
        );
        assert_eq!(
            scanner.push("?x=1\x07").as_deref(),
            Some("https://accounts.google.com/o/oauth2?x=1")
        );
    }

    #[test]
    fn wrapped_google_url_stitches_exactly() {
        let url = format!(
            "https://accounts.google.com/o/oauth2/auth?client_id={}&scope=openid",
            "a".repeat(430)
        );
        assert!((480..=520).contains(&url.len()));
        let rows: Vec<&str> = url
            .as_bytes()
            .chunks(80)
            .map(|row| std::str::from_utf8(row).unwrap())
            .collect();
        let mut raw = String::new();
        for row in &rows {
            raw.push_str(&format!("\x1b[1m{row}\x1b[0m\r\n"));
        }
        raw.push_str("\r\n\r\nSelect login method:");

        let mut scanner = LoginUrlScanner::new(AGY);
        assert_eq!(scanner.push(&raw).as_deref(), Some(url.as_str()));
    }

    #[test]
    fn boxed_claude_url_stitches_exactly() {
        let url = "https://claude.ai/oauth/authorize?code=true&client_id=abc&state=9876543210";
        let cuts = [0, 30, 60, url.len()];
        let mut raw = String::from("╭────────────────╮\r\n");
        for pair in cuts.windows(2) {
            raw.push_str(&format!("│ {} │\r\n", &url[pair[0]..pair[1]]));
        }
        raw.push_str("╰────────────────╯\r\n\r\n");

        let mut scanner = LoginUrlScanner::new(CLAUDE);
        assert_eq!(scanner.push(&raw).as_deref(), Some(url));
    }

    #[test]
    fn scanner_waits_for_a_complete_line_before_stitching() {
        let url = "https://accounts.google.com/o/oauth2/auth?client_id=longvalue&scope=email";
        let mut scanner = LoginUrlScanner::new(AGY);
        assert_eq!(
            scanner.push(&format!("{}\r\n{}\r\n", &url[..30], &url[30..60])),
            None
        );
        assert_eq!(
            scanner
                .push(&format!("{}\r\n\r\nSelect login method:", &url[60..]))
                .as_deref(),
            Some(url)
        );
    }

    #[test]
    fn a_second_try_has_a_new_address() {
        let address = |state: &str| {
            format!("https://claude.ai/oauth/authorize?code=true&client_id=abc&state={state}")
        };
        let mut scanner = LoginUrlScanner::new(CLAUDE);
        let first = format!("{}\r\n\r\nPaste code here\r\n", address("one"));
        assert_eq!(scanner.push(&first), Some(address("one")));
        assert_eq!(scanner.push(&address("two")), None);
        scanner.look_again();
        // The old screen is drawn once more, then the CLI starts again.
        assert_eq!(scanner.push(&first), None);
        let second = format!("{}\r\n\r\nPaste code here\r\n", address("two"));
        assert_eq!(scanner.push(&second), Some(address("two")));
    }

    #[test]
    fn rejects_embedded_prefixes_and_non_https_schemes() {
        let evil = "https://evil.example/?u=https://accounts.google.com/o/oauth2";
        assert_eq!(validate_login_url(evil, AGY), None);
        assert_eq!(stitch_wrapped_url(&format!("{evil}\n\n"), AGY, None), None);
        assert_eq!(
            validate_login_url(
                "http://accounts.google.com/o/oauth2",
                &["http://accounts.google.com/"]
            ),
            None
        );
    }

    #[test]
    fn oversized_candidates_are_rejected() {
        let candidate = format!("https://accounts.google.com/{}", "a".repeat(MAX_URL_LEN));
        assert_eq!(validate_login_url(&candidate, AGY), None);
    }
}
