//! The words of a web page that another app shared with Mesa.
//!
//! A link alone is of little use: most models cannot open it, and some then make up what it
//! says. So the page is read here, without its menus and scripts, and attached as text.

use std::net::IpAddr;
use std::time::Duration;

use reqwest::{header, Client, Url};

/// A page is given up after this time, and after this much of it was read.
const PATIENCE: Duration = Duration::from_secs(15);
const MOST_BYTES: usize = 3 * 1024 * 1024;
/// Fewer words than this are no article, but the frame of a page that a script fills.
const LEAST_WORDS: usize = 25;
const BROWSER: &str = "Mozilla/5.0 (Linux; Android 16) AppleWebKit/537.36 \
                       (KHTML, like Gecko) Chrome/143.0.0.0 Mobile Safari/537.36";

/// What was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub title: String,
    pub text: String,
}

/// The first web address in a shared text, and what else stands there.
pub fn link_in(text: &str) -> Option<(Url, String)> {
    let word = text
        .split_whitespace()
        .find(|word| word.starts_with("https://") || word.starts_with("http://"))?;
    let url = Url::parse(word.trim_end_matches(['.', ',', ')', '"', '”'])).ok()?;
    let rest = text.replacen(word, " ", 1);
    let rest = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    Some((url, rest.trim_matches(['"', '“', '”', ' ']).to_owned()))
}

/// The name of the site, without the `www.`.
pub fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

/// Whether the address is out on the web, and not on this phone or in the home network.
fn is_public(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_matches(['[', ']']);
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified())
        }
        Ok(IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            !(ip.is_loopback()
                || ip.is_unspecified()
                || first & 0xfe00 == 0xfc00
                || first & 0xffc0 == 0xfe80
                || ip.to_ipv4_mapped().is_some())
        }
        Err(_) => host.contains('.') && !host.ends_with(".local") && !host.ends_with(".localhost"),
    }
}

/// Read the page at `url`.
pub async fn read(url: Url) -> Result<Page, String> {
    if !is_public(&url) {
        return Err("not on the web".to_owned());
    }
    let next = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 8 || !is_public(attempt.url()) {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    let client = Client::builder()
        .timeout(PATIENCE)
        .redirect(next)
        .user_agent(BROWSER)
        .build()
        .map_err(|err| err.to_string())?;
    let mut answer = client
        .get(url)
        .header(header::ACCEPT, "text/html,text/plain;q=0.9")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| err.without_url().to_string())?;
    let kind = answer.headers().get(header::CONTENT_TYPE);
    let kind = kind
        .and_then(|kind| kind.to_str().ok())
        .unwrap_or("text/html");
    let is_html = kind.contains("html");
    if !is_html && !kind.starts_with("text/") {
        return Err(format!("not a page but {kind}"));
    }
    let mut bytes = Vec::new();
    while let Some(part) = answer
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        bytes.extend_from_slice(&part);
        if bytes.len() > MOST_BYTES {
            break;
        }
    }
    let source = String::from_utf8_lossy(&bytes);
    let page = if is_html {
        words_of_html(&source)
    } else {
        Page {
            title: String::new(),
            text: source.into_owned(),
        }
    };
    if page.text.split_whitespace().count() < LEAST_WORDS {
        return Err("no text in it".to_owned());
    }
    Ok(page)
}

/// Parts of a page that say nothing about its subject.
const SKIPPED: [&str; 15] = [
    "script", "style", "noscript", "svg", "template", "title", "nav", "footer", "form", "iframe",
    "button", "select", "aside", "dialog", "menu",
];
/// A new line begins before and after these.
const LINES: [&str; 22] = [
    "p",
    "div",
    "br",
    "li",
    "ul",
    "ol",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "tr",
    "table",
    "section",
    "article",
    "main",
    "header",
    "blockquote",
    "pre",
    "figcaption",
    "dd",
];

fn words_of_html(html: &str) -> Page {
    let whole = text_of(html);
    // The article alone, if the page says where it is.
    let inner = ["article", "main"].iter().find_map(|name| {
        let start = find_tag(html, name)?;
        let end = html.to_ascii_lowercase().rfind(&format!("</{name}"))?;
        let text = text_of(html.get(start..end)?);
        (text.len() > 400).then_some(text)
    });
    Page {
        title: title_of(html),
        text: inner.unwrap_or(whole),
    }
}

/// Where the first `<name` begins.
fn find_tag(html: &str, name: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(at) = lower[from..].find(&open) {
        let after = from + at + open.len();
        if lower[after..].starts_with(|c: char| c == '>' || c.is_ascii_whitespace()) {
            return Some(from + at);
        }
        from = after;
    }
    None
}

fn title_of(html: &str) -> String {
    let Some(start) = find_tag(html, "title") else {
        return String::new();
    };
    let inner = html[start..].split_once('>').map_or("", |(_, rest)| rest);
    let inner = inner.split('<').next().unwrap_or_default();
    decode(inner)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn text_of(html: &str) -> String {
    // The same length as `html`, so that a place in one is that place in the other.
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut at = 0;
    while let Some(open) = html[at..].find('<').map(|open| at + open) {
        push_words(&mut out, &html[at..open]);
        if lower[open..].starts_with("<!--") {
            at = lower[open..]
                .find("-->")
                .map_or(html.len(), |end| open + end + 3);
            continue;
        }
        let Some(close) = html[open..].find('>').map(|close| open + close) else {
            at = html.len();
            break;
        };
        let tag = &lower[open + 1..close];
        let closing = tag.starts_with('/');
        let name = tag.trim_start_matches('/');
        let name = name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default();
        at = close + 1;
        if !closing && !tag.ends_with('/') && SKIPPED.contains(&name) {
            at = after_end(&lower, at, name);
        } else if LINES.contains(&name) {
            new_line(&mut out);
            if name == "li" && !closing {
                out.push_str("- ");
            }
        }
    }
    push_words(&mut out, &html[at..]);
    let lines = out.lines().map(str::trim);
    let lines = lines.filter(|line| !line.is_empty() && *line != "-");
    lines.collect::<Vec<_>>().join("\n")
}

/// Where the element `name` ends that was opened before `at`, with others of its kind in it.
fn after_end(lower: &str, mut at: usize, name: &str) -> usize {
    let (open, close) = (format!("<{name}"), format!("</{name}"));
    let mut depth = 1;
    while depth > 0 {
        let Some(end) = lower[at..].find(&close).map(|end| at + end) else {
            return lower.len();
        };
        // Scripts hold text that only looks like tags.
        if !matches!(name, "script" | "style") {
            depth += lower[at..end].matches(&open).count();
        }
        depth -= 1;
        at = end + close.len();
    }
    lower[at..]
        .find('>')
        .map_or(lower.len(), |end| at + end + 1)
}

fn new_line(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn push_words(out: &mut String, raw: &str) {
    let text = decode(raw);
    if text.starts_with(char::is_whitespace) && !out.ends_with([' ', '\n']) && !out.is_empty() {
        out.push(' ');
    }
    let mut first = true;
    for word in text.split_whitespace() {
        if !first {
            out.push(' ');
        }
        out.push_str(word);
        first = false;
    }
    if !first && text.ends_with(char::is_whitespace) {
        out.push(' ');
    }
}

/// `&amp;` and the like as the letters they stand for.
fn decode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.char_indices().take(12).find(|(_, c)| *c == ';');
        let Some((end, _)) = end else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        match letter(&rest[1..end]) {
            Some(found) => {
                out.push(found);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn letter(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let hex = number.strip_prefix(['x', 'X']);
        let code = hex.map_or_else(
            || number.parse().ok(),
            |hex| u32::from_str_radix(hex, 16).ok(),
        );
        return char::from_u32(code?);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "mdash" => '—',
        "ndash" => '–',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "copy" => '©',
        "eacute" => 'é',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{host_of, is_public, link_in, words_of_html};
    use reqwest::Url;

    #[test]
    fn a_shared_text_gives_its_link_and_the_rest() {
        let (url, rest) = link_in("The old bridge\nhttps://www.news.example/a?b=1.").expect("link");
        assert_eq!(url.as_str(), "https://www.news.example/a?b=1");
        assert_eq!(
            (host_of(&url).as_str(), rest.as_str()),
            ("news.example", "The old bridge")
        );
        let (_, rest) = link_in("“Good read” https://a.example/x").expect("link");
        assert_eq!(rest, "Good read");
        assert!(link_in("no link here, only http").is_none());
    }

    #[test]
    fn pages_of_this_phone_and_the_home_are_not_read() {
        let public = |url: &str| is_public(&Url::parse(url).expect("url"));
        assert!(public("https://news.example/a"));
        assert!(public("http://93.184.216.34/"));
        for home in [
            "http://127.0.0.1:8080/",
            "http://localhost/",
            "http://192.168.1.1/",
            "http://10.0.0.5/",
            "http://169.254.169.254/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://printer.local/",
            "http://router/",
        ] {
            assert!(!public(home), "{home}");
        }
    }

    #[test]
    fn a_page_becomes_its_article() {
        let words = "The stone bridge is open to walkers from Saturday. ".repeat(12);
        let html = format!(
            "<!doctype html><html><head><title>Old bridge &amp; river\n| News</title>\
             <style>p {{ color: red }}</style></head><body><nav><nav>x</nav>Menu</nav>\
             <article class=a><h1>It opens&nbsp;again</h1><p>{words}</p><script>if (a<b) x()</script>\
             <ul><li>Cars <b>wait</b>.</li><li>Walkers&#39; way</li></ul><!-- <p>no</p> -->\
             </article><footer>Imprint</footer></body></html>"
        );
        let page = words_of_html(&html);
        assert_eq!(page.title, "Old bridge & river | News");
        assert!(
            page.text.starts_with("It opens again\nThe stone bridge"),
            "{}",
            page.text
        );
        assert!(
            page.text.ends_with("- Cars wait.\n- Walkers' way"),
            "{}",
            page.text
        );
        for no in ["Menu", "Imprint", "color", "x()", "no"] {
            assert!(!page.text.contains(no), "{no} in {}", page.text);
        }
    }

    #[test]
    fn a_broken_page_does_no_harm() {
        for html in [
            "",
            "<",
            "<p",
            "a < b",
            "<script>",
            "<article>é",
            "&#xffffffff; &é;",
            "<é>x",
            "<nav>é</nav",
        ] {
            let _ = words_of_html(html);
        }
        assert_eq!(words_of_html("a &unknown; b").text, "a &unknown; b");
    }
}
