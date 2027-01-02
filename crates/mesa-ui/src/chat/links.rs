//! What an answer names: addresses, files of the phone, and the pictures and videos among them.

use mesa_proto::{local_file, made_kind, Asset, MadeKind};
use pulldown_cmark::{Event, Tag, TagEnd};

use super::blocks::escape_html;
use crate::format::format_size;

/// Turns the links and pictures of one part of an answer into what Mesa shows there.
#[derive(Default)]
pub(super) struct Links {
    /// Closing markup for each open link. Unsupported URLs keep just their words.
    open: Vec<String>,
    /// The picture that is being read, and the words for it.
    picture: Option<(String, MadeKind, String)>,
    shown: Vec<String>,
    /// Named in the text: they come below it.
    waiting: Vec<(String, MadeKind)>,
}

impl Links {
    pub(super) fn is_open(&self) -> bool {
        !self.open.is_empty()
    }

    /// Write what stands for `event`, or give it back.
    pub(super) fn turn<'a>(
        &mut self,
        event: Event<'a>,
        out: &mut Vec<Event<'a>>,
    ) -> Option<Event<'a>> {
        if self.picture.is_some() {
            self.read_picture(event, out);
            return None;
        }
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                let path = local_file(&dest_url);
                match path.and_then(|path| shown_kind(&path).map(|kind| (path, kind))) {
                    Some((path, kind)) => self.picture = Some((path, kind, String::new())),
                    // The page loads nothing from the network, so this one is a link.
                    None => self.start(&dest_url, out),
                }
            }
            Event::Start(Tag::Link { dest_url, .. }) => self.start(&dest_url, out),
            Event::End(TagEnd::Image | TagEnd::Link) => {
                if let Some(end) = self.open.pop().filter(|end| !end.is_empty()) {
                    out.push(Event::Html(end.into()));
                }
            }
            Event::Code(text) if !self.is_open() => {
                if is_own_server(&text) {
                    let address = escape_html(&text);
                    let html = format!("<a href=\"{address}\"><code>{address}</code></a>");
                    out.push(Event::Html(html.into()));
                    return None;
                }
                // A whole path means this file. A short name can be about anything.
                if text.starts_with(['/', '~']) {
                    self.names(&text);
                }
                return Some(Event::Code(text));
            }
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_)) => {
                out.push(event);
                self.below(out);
            }
            Event::End(TagEnd::Item) => {
                self.below(out);
                return Some(event);
            }
            other => return Some(other),
        }
        None
    }

    /// Put the pictures and videos there that the text above has named.
    pub(super) fn below(&mut self, out: &mut Vec<Event<'_>>) {
        for (path, kind) in self.waiting.drain(..) {
            out.push(Event::Html(made_html(&path, "", kind, false).into()));
        }
    }

    fn read_picture(&mut self, event: Event<'_>, out: &mut Vec<Event<'_>>) {
        match event {
            Event::Text(text) | Event::Code(text) => {
                if let Some((_, _, words)) = &mut self.picture {
                    words.push_str(&text);
                }
            }
            Event::End(TagEnd::Image) => {
                if let Some((path, kind, words)) = self.picture.take() {
                    out.push(Event::Html(made_html(&path, &words, kind, true).into()));
                    self.waiting.retain(|(one, _)| *one != path);
                    self.shown.push(path);
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, dest: &str, out: &mut Vec<Event<'_>>) {
        self.names(dest);
        if let Some((start, end)) = link_html(dest) {
            self.open.push(end);
            out.push(Event::Html(start.into()));
        } else {
            self.open.push(String::new());
        }
    }

    /// Each picture and video shows once, however often it is named.
    fn names(&mut self, link: &str) {
        let Some(path) = local_file(link) else {
            return;
        };
        if let Some(kind) = shown_kind(&path) {
            if !self.shown.contains(&path) {
                self.shown.push(path.clone());
                self.waiting.push((path, kind));
            }
        }
    }
}

/// What an answer shows by itself. A sound loads on a tap.
fn shown_kind(path: &str) -> Option<MadeKind> {
    let (_, kind) = made_kind(path)?;
    (kind != MadeKind::Sound).then_some(kind)
}

/// One picture, model or sound among all of a project, with its name and what is known of it.
pub fn asset_html(asset: &Asset) -> String {
    let file = asset.path.rsplit('/').next().unwrap_or(&asset.path);
    let name = file.rsplit_once('.').map_or(file, |(name, _)| name);
    let Some((_, kind)) = made_kind(&asset.path) else {
        return String::new();
    };
    let shown = made_html(&asset.path, name, kind, true);
    if kind != MadeKind::Model {
        return shown;
    }
    // `mesa-made.js` writes there how many triangles it has.
    let size = format_size(asset.size_bytes);
    let name = escape_html(name);
    format!("{shown}<b>{name}</b><small class=\"asset-facts\">{size}</small>")
}

/// `mesa-made.js` puts the picture, the video or the model there. `sure`: the answer shows it, and does not
/// only name it. So its words stay when the file is gone.
fn made_html(path: &str, words: &str, kind: MadeKind, sure: bool) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let words = escape_html(if words.is_empty() { file } else { words });
    let kind = match kind {
        MadeKind::Picture => "picture",
        MadeKind::Video => "video",
        MadeKind::Model => "model",
        MadeKind::Sound => "sound",
    };
    format!(
        "<span class=\"made\" role=\"button\" aria-label=\"{words}\" data-kind=\"{kind}\" \
         data-file=\"{}\"{}><span class=\"made-name\">{words}</span></span>",
        escape_html(path),
        if sure { " data-sure=\"1\"" } else { "" },
    )
}

/// An address opens outside, a file in Mesa. `None`: it leads nowhere, or would run something.
fn link_html(dest: &str) -> Option<(String, String)> {
    let lower = dest.to_ascii_lowercase();
    let outside = ["https://", "http://", "mailto:"];
    if outside.iter().any(|scheme| lower.starts_with(scheme)) {
        return Some((format!("<a href=\"{}\">", escape_html(dest)), "</a>".into()));
    }
    let path = local_file(dest)?;
    let button = format!(
        "<button type=\"button\" class=\"file-link\" data-file=\"{}\"",
        escape_html(&path)
    );
    // Only audio and downloadable archives/packages get an action card.
    // Code, text and previewed media stay plain inline links in prose.
    let (primary, other, label) = if is_download_file(&path) {
        ("data-action=\"save\"", "open", "Open")
    } else if matches!(made_kind(&path), Some((_, MadeKind::Sound))) {
        ("data-kind=\"sound\" aria-pressed=\"false\"", "save", "Save")
    } else {
        return Some((format!("{button}>"), "</button>".into()));
    };
    let file = escape_html(path.rsplit('/').next()?);
    Some((
        format!("<span class=\"file-actions\">{button} {primary}><span class=\"file-label\">"),
        format!(
            "<span class=\"file-name\">{file}</span></span></button>\
             {button} data-action=\"{other}\" aria-label=\"{label} {file}\">{label}</button></span>"
        ),
    ))
}

/// Archives and standalone downloadable files that warrant a Download/Open card.
fn is_download_file(path: &str) -> bool {
    let Some((_, ext)) = path.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "7z"
            | "rar"
            | "zst"
            | "apk"
            | "pdf"
            | "docx"
            | "xlsx"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "epub"
    )
}

/// The address of something that runs on the phone itself.
fn is_own_server(text: &str) -> bool {
    let own = ["http://localhost:", "http://127.0.0.1:"];
    own.iter().any(|start| text.starts_with(start)) && !text.contains(char::is_whitespace)
}
