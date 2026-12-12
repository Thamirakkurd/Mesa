//! Inline SVG icon set: 24 px viewBox, 1.6 px stroke, round caps, `currentColor`.
//!
//! Icons are static markup strings rendered through `dangerous_inner_html`
//! (the same mechanism the Markdown renderer already uses), so nothing here
//! depends on Dioxus' SVG attribute names. The strings are compile-time
//! literals; no user text ever reaches them.
//!
//! Usage: `Icon { name: IconName::Close }` or `Icon { name: IconName::Mic, size: 22 }`.
//! Colour comes from the parent (`color` / `currentColor`), so an icon button
//! restyles through its own CSS class and never through the icon.

use dioxus::prelude::*;

/// Every icon the shell uses. Variants land across the redesign phases, so
/// the ones a phase does not use yet are intentionally allowed to be dead.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconName {
    Menu,
    Plus,
    Mic,
    VoiceWave,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Stop,
    Edit,
    More,
    Close,
    Check,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Back,
    Search,
    Filter,
    Copy,
    Share,
    Speaker,
    ThumbUp,
    ThumbDown,
    Retry,
    Terminal,
    Prompt,
    File,
    Folder,
    Code,
    GitMerge,
    Spinner,
    Chat,
    Settings,
    Trash,
    Paperclip,
    Mark,
    Phone,
    Layers,
    Table,
    Sparkle,
    Image,
    Alert,
    Download,
    Commit,
    Tag,
}

const SVG_ATTRS: &str = r#"xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false""#;

const MENU: &str = r#"<path d="M4 9h16M4 15h10"/>"#;
const PLUS: &str = r#"<path d="M12 5v14M5 12h14"/>"#;
const MIC: &str =
    r#"<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>"#;
const VOICE_WAVE: &str = r#"<path d="M4 10v4M8 7v10M12 4v16M16 8v8M20 11v2"/>"#;
const ARROW_UP: &str = r#"<path d="M12 19V5M6 11l6-6 6 6"/>"#;
const ARROW_DOWN: &str = r#"<path d="M12 5v14M6 13l6 6 6-6"/>"#;
const ARROW_LEFT: &str = r#"<path d="M19 12H5M11 6l-6 6 6 6"/>"#;
const ARROW_RIGHT: &str = r#"<path d="M5 12h14M13 6l6 6-6 6"/>"#;
const STOP: &str = r#"<rect x="7" y="7" width="10" height="10" rx="2" fill="currentColor"/>"#;
const EDIT: &str = r#"<path d="M12 5H6a2 2 0 0 0-2 2v11a2 2 0 0 0 2 2h11a2 2 0 0 0 2-2v-6"/><path d="M18.5 3.5a2.1 2.1 0 0 1 3 3L12 16l-4 1 1-4 9.5-9.5z"/>"#;
const MORE: &str = r#"<g fill="currentColor" stroke="none"><circle cx="5" cy="12" r="1.5"/><circle cx="12" cy="12" r="1.5"/><circle cx="19" cy="12" r="1.5"/></g>"#;
const CLOSE: &str = r#"<path d="M6 6l12 12M18 6L6 18"/>"#;
const CHECK: &str = r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#;
const CHEVRON_RIGHT: &str = r#"<path d="M9 6l6 6-6 6"/>"#;
const CHEVRON_DOWN: &str = r#"<path d="M6 9l6 6 6-6"/>"#;
const CHEVRON_UP: &str = r#"<path d="M6 15l6-6 6 6"/>"#;
const BACK: &str = r#"<path d="M15 6l-6 6 6 6"/>"#;
const SEARCH: &str = r#"<circle cx="11" cy="11" r="6.5"/><path d="M20 20l-4.2-4.2"/>"#;
const FILTER: &str = r#"<path d="M4 6h16M7 12h10M10 18h4"/>"#;
const COPY: &str = r#"<rect x="9" y="9" width="11" height="11" rx="2.5"/><path d="M5 15V6.5A2.5 2.5 0 0 1 7.5 4H15"/>"#;
const SHARE: &str =
    r#"<path d="M12 15V4M7.5 8.5L12 4l4.5 4.5M5 13v5a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-5"/>"#;
const SPEAKER: &str = r#"<path d="M4 10v4h3.5L12 18V6L7.5 10H4z"/><path d="M15.5 9a4 4 0 0 1 0 6M18 6.5a7.5 7.5 0 0 1 0 11"/>"#;
const THUMB_UP: &str = r#"<path d="M7 11v9H4v-9h3zM7 11l4-7a2 2 0 0 1 2 2v4h5.2a2 2 0 0 1 2 2.3l-1 6a2 2 0 0 1-2 1.7H7"/>"#;
const THUMB_DOWN: &str = r#"<path d="M7 13V4H4v9h3zM7 13l4 7a2 2 0 0 0 2-2v-4h5.2a2 2 0 0 0 2-2.3l-1-6A2 2 0 0 0 17.2 4H7"/>"#;
const RETRY: &str = r#"<path d="M20 12a8 8 0 1 1-2.6-5.9M20 4v4.5h-4.5"/>"#;
const TERMINAL: &str =
    r#"<rect x="3" y="4.5" width="18" height="15" rx="3"/><path d="M7.5 10l3 2.5-3 2.5M13 15h4"/>"#;
const PROMPT: &str = r#"<path d="M5 7l5 5-5 5M12 18h7"/>"#;
const FILE: &str =
    r#"<path d="M7 3h7l5 5v11a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM14 3v5h5"/>"#;
const FOLDER: &str =
    r#"<path d="M3 7a2 2 0 0 1 2-2h4l2 2.5h8a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/>"#;
const CODE: &str = r#"<path d="M8.5 8l-4 4 4 4M15.5 8l4 4-4 4M13.5 6l-3 12"/>"#;
const GIT_MERGE: &str = r#"<circle cx="6" cy="6" r="2.2"/><circle cx="6" cy="18" r="2.2"/><circle cx="18" cy="12" r="2.2"/><path d="M6 8.2v7.6M8.2 6C14 6 18 7 18 9.8"/>"#;
const SPINNER: &str = r#"<path d="M12 3a9 9 0 1 0 9 9"/>"#;
const CHAT: &str = r#"<path d="M5 5h14a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-6l-4.5 3.5V17H5a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2z"/>"#;
const SETTINGS: &str = r#"<path d="M4 7h8M18 7h2M4 17h2M12 17h8"/><circle cx="15" cy="7" r="2.3"/><circle cx="9" cy="17" r="2.3"/>"#;
const TRASH: &str = r#"<path d="M4 7h16M10 11v6M14 11v6M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12M9 7V4.5h6V7"/>"#;
const PAPERCLIP: &str = r#"<path d="M20 11.5l-8 8a5 5 0 0 1-7-7l8.5-8.5a3.3 3.3 0 0 1 4.7 4.7L10 17.2a1.7 1.7 0 0 1-2.4-2.4l7.6-7.6"/>"#;
const MARK: &str = r#"<path class="mk-a" d="M3 21V3h4.5l4.5 8.2v8.2L7.5 11.2V21z"/><path class="mk-c" d="M12 11.2L16.5 3H21v18h-4.5V11.2L12 19.4z"/>"#;
const PHONE: &str = r#"<rect x="7" y="3" width="10" height="18" rx="2.5"/><path d="M11 18h2"/>"#;
const LAYERS: &str =
    r#"<path d="M12 4l8 4.5-8 4.5-8-4.5z"/><path d="M4 12.5l8 4.5 8-4.5M4 16.5l8 4.5 8-4.5"/>"#;
const TABLE: &str =
    r#"<rect x="3" y="5" width="18" height="14" rx="2.5"/><path d="M3 10h18M9 10v9"/>"#;
const SPARKLE: &str = r#"<path d="M12 4l1.8 5.2L19 11l-5.2 1.8L12 18l-1.8-5.2L5 11l5.2-1.8z"/>"#;
const IMAGE: &str = r#"<rect x="3" y="4.5" width="18" height="15" rx="3"/><circle cx="9" cy="10" r="1.6"/><path d="M4 17l5-4.5 4 3.5 3-2.5 4 3.5"/>"#;
const ALERT: &str = r#"<path d="M12 4l9 16H3z"/><path d="M12 10v4M12 17v.5"/>"#;
const DOWNLOAD: &str = r#"<path d="M12 4v11M7.5 10.5L12 15l4.5-4.5M5 19h14"/>"#;
const COMMIT: &str = r#"<circle cx="12" cy="12" r="3.2"/><path d="M3 12h5.8M15.2 12H21"/>"#;
const TAG: &str = r#"<path d="M4 4h8l8 8-8 8-8-8z"/><circle cx="8.5" cy="8.5" r="1.2"/>"#;

impl IconName {
    /// The shapes inside the shared `<svg>` wrapper.
    fn body(self) -> &'static str {
        match self {
            IconName::Menu => MENU,
            IconName::Plus => PLUS,
            IconName::Mic => MIC,
            IconName::VoiceWave => VOICE_WAVE,
            IconName::ArrowUp => ARROW_UP,
            IconName::ArrowDown => ARROW_DOWN,
            IconName::ArrowLeft => ARROW_LEFT,
            IconName::ArrowRight => ARROW_RIGHT,
            IconName::Stop => STOP,
            IconName::Edit => EDIT,
            IconName::More => MORE,
            IconName::Close => CLOSE,
            IconName::Check => CHECK,
            IconName::ChevronRight => CHEVRON_RIGHT,
            IconName::ChevronDown => CHEVRON_DOWN,
            IconName::ChevronUp => CHEVRON_UP,
            IconName::Back => BACK,
            IconName::Search => SEARCH,
            IconName::Filter => FILTER,
            IconName::Copy => COPY,
            IconName::Share => SHARE,
            IconName::Speaker => SPEAKER,
            IconName::ThumbUp => THUMB_UP,
            IconName::ThumbDown => THUMB_DOWN,
            IconName::Retry => RETRY,
            IconName::Terminal => TERMINAL,
            IconName::Prompt => PROMPT,
            IconName::File => FILE,
            IconName::Folder => FOLDER,
            IconName::Code => CODE,
            IconName::GitMerge => GIT_MERGE,
            IconName::Spinner => SPINNER,
            IconName::Chat => CHAT,
            IconName::Settings => SETTINGS,
            IconName::Trash => TRASH,
            IconName::Paperclip => PAPERCLIP,
            IconName::Mark => MARK,
            IconName::Phone => PHONE,
            IconName::Layers => LAYERS,
            IconName::Table => TABLE,
            IconName::Sparkle => SPARKLE,
            IconName::Image => IMAGE,
            IconName::Alert => ALERT,
            IconName::Download => DOWNLOAD,
            IconName::Commit => COMMIT,
            IconName::Tag => TAG,
        }
    }

    /// Every variant, for the markup tests.
    #[cfg(test)]
    const ALL: [IconName; 44] = [
        IconName::Menu,
        IconName::Plus,
        IconName::Mic,
        IconName::VoiceWave,
        IconName::ArrowUp,
        IconName::ArrowDown,
        IconName::ArrowLeft,
        IconName::ArrowRight,
        IconName::Stop,
        IconName::Edit,
        IconName::More,
        IconName::Close,
        IconName::Check,
        IconName::ChevronRight,
        IconName::ChevronDown,
        IconName::ChevronUp,
        IconName::Back,
        IconName::Search,
        IconName::Filter,
        IconName::Copy,
        IconName::Share,
        IconName::Speaker,
        IconName::ThumbUp,
        IconName::ThumbDown,
        IconName::Retry,
        IconName::Terminal,
        IconName::Prompt,
        IconName::File,
        IconName::Folder,
        IconName::Code,
        IconName::GitMerge,
        IconName::Spinner,
        IconName::Chat,
        IconName::Settings,
        IconName::Trash,
        IconName::Paperclip,
        IconName::Mark,
        IconName::Phone,
        IconName::Layers,
        IconName::Table,
        IconName::Sparkle,
        IconName::Image,
        IconName::Alert,
        IconName::Download,
        IconName::Commit,
        IconName::Tag,
    ];
}

/// Full `<svg>` markup for one icon at `size` CSS pixels.
fn svg_markup(name: IconName, size: u32) -> String {
    let body = name.body();
    format!(r#"<svg width="{size}" height="{size}" {SVG_ATTRS}>{body}</svg>"#)
}

/// How a [`PaperIcon`] is cut: an ink glyph over a sage copy set a hair
/// down-right (small row and header icons), or the glyph inked on a small
/// paper tile lying on a second sheet (tab bar).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Paper {
    #[default]
    Offset,
    Tile,
}

/// A feature icon in the paper style; see [`Paper`].
#[component]
pub fn PaperIcon(
    name: IconName,
    #[props(default = 20)] size: u32,
    #[props(default)] style: Paper,
) -> Element {
    let html = svg_markup(name, size);
    match style {
        Paper::Offset => rsx! {
            span { class: "picon offset",
                span { class: "picon-back", dangerous_inner_html: "{html}" }
                span { class: "picon-front", dangerous_inner_html: "{html}" }
            }
        },
        Paper::Tile => rsx! {
            span { class: "picon tile",
                span { class: "picon-sheet under" }
                span { class: "picon-sheet" }
                span { class: "picon-front", dangerous_inner_html: "{html}" }
            }
        },
    }
}

/// One icon. `class` is appended to the wrapper (`icon`), for example
/// `icon-spin` on [`IconName::Spinner`].
#[component]
pub fn Icon(
    name: IconName,
    #[props(default = 20)] size: u32,
    #[props(default)] class: String,
) -> Element {
    let html = svg_markup(name, size);
    rsx! {
        span { class: "icon {class}", dangerous_inner_html: "{html}" }
    }
}

#[cfg(test)]
mod tests {
    use super::{svg_markup, IconName};

    #[test]
    fn every_icon_renders_one_balanced_svg() {
        for name in IconName::ALL {
            let markup = svg_markup(name, 20);
            assert!(markup.starts_with("<svg "), "{name:?}");
            assert!(markup.ends_with("</svg>"), "{name:?}");
            assert_eq!(markup.matches("<svg").count(), 1, "{name:?}");
            assert!(markup.contains("width=\"20\""), "{name:?}");
            assert!(name.body().len() > 10, "{name:?} has no shapes");
            assert_eq!(
                markup.matches('<').count(),
                markup.matches('>').count(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn icons_stay_theme_driven() {
        for name in IconName::ALL {
            let body = name.body();
            // Colour comes from `currentColor`; a literal colour here would
            // break the Light palette.
            assert!(!body.contains('#'), "{name:?} hard-codes a colour");
            assert!(!body.contains("rgb"), "{name:?} hard-codes a colour");
        }
    }
}
