//! Inline SVG icon set: 24 px viewBox, 2 px stroke, round caps, `currentColor`.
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

/// The assistant's own shape, a circle with nine soft corners, on a 100 by 100 field. The
/// floating pill (`AssistantShape.kt`) draws the same one.
pub const VOICE_SHAPE: &str = r#"<svg viewBox="0 0 100 100" aria-hidden="true"><path d="M95.0 50.0L94.0 53.8L91.4 57.3L88.6 60.3L86.8 63.4L86.2 66.9L86.4 71.0L86.2 75.3L84.5 78.9L81.2 81.2L77.0 82.2L72.9 82.7L69.6 83.9L66.9 86.2L64.4 89.5L61.4 92.6L57.8 94.3L53.8 94.0L50.0 92.1L46.5 89.8L43.2 88.5L39.7 88.6L35.6 89.5L31.3 90.0L27.5 89.0L24.7 86.2L23.0 82.2L21.7 78.3L20.0 75.1L17.3 72.9L13.6 71.0L10.0 68.7L7.7 65.4L7.4 61.4L8.6 57.3L10.2 53.5L10.9 50.0L10.2 46.5L8.6 42.7L7.4 38.6L7.7 34.6L10.0 31.3L13.6 29.0L17.3 27.1L20.0 24.9L21.7 21.7L23.0 17.8L24.7 13.8L27.5 11.0L31.3 10.0L35.6 10.5L39.7 11.4L43.2 11.5L46.5 10.2L50.0 7.9L53.8 6.0L57.8 5.7L61.4 7.4L64.4 10.5L66.9 13.8L69.6 16.1L72.9 17.3L77.0 17.8L81.2 18.8L84.5 21.1L86.2 24.7L86.4 29.0L86.2 33.1L86.8 36.6L88.6 39.7L91.4 42.7L94.0 46.2Z"/></svg>"#;

/// Every icon the shell uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconName {
    Menu,
    Plus,
    Mic,
    VoiceWave,
    ArrowUp,
    ArrowDown,
    Stop,
    Edit,
    More,
    Close,
    Check,
    ChevronRight,
    ChevronDown,
    Back,
    Search,
    Copy,
    SelectText,
    Share,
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
    Mark,
    Phone,
    /// All pages of an app.
    Pages,
    Globe,
    Alarm,
    /// Work beside the chat.
    Task,
    Layers,
    Table,
    Sparkle,
    Image,
    Alert,
    Download,
    Commit,
    Tag,
    Chart,
    Chip,
    Drop,
    Drive,
    Link,
    Layout,
    Undo,
    Trash,
    /// Into another folder.
    Move,
    Cube,
    Note,
    Map,
}

const LAYOUT: &str =
    r#"<rect x="4" y="4" width="16" height="16" rx="3"/><path d="M4 9.5h16M10 9.5V20"/>"#;
const UNDO: &str =
    r#"<path d="M8.500 13.500L4 9l4.500-4.500M4 9h10.500a5.500 5.500 0 0 1 0 11H12"/>"#;
const TRASH: &str = r#"<path d="M5 7h14M10 7V5a1 1 0 0 1 1-1h2a1 1 0 0 1 1 1v2M7 7l.8 11a2 2 0 0 0 2 2h4.400a2 2 0 0 0 2-2L17 7"/>"#;
const MOVE: &str = r#"<path d="M4 17V7a2 2 0 0 1 2-2h3.500l2 2.500H18a2 2 0 0 1 2 2V17a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2zM9 13.200h6M12.700 10.900l2.300 2.300-2.300 2.300"/>"#;
const CUBE: &str =
    r#"<path d="M12 3l8 4.500v9L12 21l-8-4.500v-9z"/><path d="M4 7.500l8 4.500 8-4.500M12 12v9"/>"#;
const NOTE: &str = r#"<circle cx="7.500" cy="17.500" r="2.500"/><circle cx="17" cy="15.500" r="2.500"/><path d="M10 17.500V6l9.500-2v11.500"/>"#;
const MAP: &str =
    r#"<path d="M9 5L3.500 7v12L9 17l6 2 5.500-2V5L15 7z"/><path d="M9 5v12M15 7v12"/>"#;
const CHART: &str = r#"<path d="M5 20v-8M12 20V4M19 20v-5"/>"#;
const CHIP: &str = r#"<rect x="7" y="7" width="10" height="10" rx="2.5"/><path d="M10 3.5V7M14 3.5V7M10 17v3.5M14 17v3.5M3.5 10H7M3.5 14H7M17 10h3.5M17 14h3.5"/>"#;
const LINK: &str = r#"<path d="M10 14a4 4 0 0 0 5.700 0l3-3a4 4 0 0 0-5.700-5.700l-1 1M14 10a4 4 0 0 0-5.700 0l-3 3a4 4 0 0 0 5.700 5.700l1-1"/>"#;
const DRIVE: &str = r#"<rect x="3.500" y="13" width="17" height="7" rx="2.5"/><path d="M4.500 13l2.300-7.300A2.500 2.500 0 0 1 9.200 4h5.600a2.500 2.500 0 0 1 2.400 1.700L19.500 13M16.500 16.500h.01"/>"#;
const DROP: &str = r#"<path d="M12 3.5c3.600 4 6 7 6 10a6 6 0 0 1-12 0c0-3 2.400-6 6-10z"/><path d="M12 16.500a3 3 0 0 0 3-3"/>"#;
const SVG_ATTRS: &str = r#"xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" focusable="false""#;

const MENU: &str = r#"<path d="M4 9h16M4 15h10"/>"#;
const PLUS: &str = r#"<path d="M12 5v14M5 12h14"/>"#;
const MIC: &str =
    r#"<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5 11a7 7 0 0 0 14 0M12 18v3"/>"#;
const VOICE_WAVE: &str = r#"<path d="M4 10v4M8 7v10M12 4v16M16 8v8M20 11v2"/>"#;
const ARROW_UP: &str = r#"<path d="M12 19V5M6 11l6-6 6 6"/>"#;
const ARROW_DOWN: &str = r#"<path d="M12 5v14M6 13l6 6 6-6"/>"#;

const STOP: &str = r#"<rect x="7" y="7" width="10" height="10" rx="2" fill="currentColor"/>"#;
const EDIT: &str = r#"<path d="M12 5H6a2 2 0 0 0-2 2v11a2 2 0 0 0 2 2h11a2 2 0 0 0 2-2v-6"/><path d="M18.5 3.5a2.1 2.1 0 0 1 3 3L12 16l-4 1 1-4 9.5-9.5z"/>"#;
const MORE: &str = r#"<g fill="currentColor" stroke="none"><circle cx="5" cy="12" r="1.5"/><circle cx="12" cy="12" r="1.5"/><circle cx="19" cy="12" r="1.5"/></g>"#;
const CLOSE: &str = r#"<path d="M6 6l12 12M18 6L6 18"/>"#;
const CHECK: &str = r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#;
const CHEVRON_RIGHT: &str = r#"<path d="M9 6l6 6-6 6"/>"#;
const CHEVRON_DOWN: &str = r#"<path d="M6 9l6 6 6-6"/>"#;

const BACK: &str = r#"<path d="M15 6l-6 6 6 6"/>"#;
const SEARCH: &str = r#"<circle cx="11" cy="11" r="6.5"/><path d="M20 20l-4.2-4.2"/>"#;

const COPY: &str = r#"<rect x="9" y="9" width="11" height="11" rx="2.5"/><path d="M5 15V6.5A2.5 2.5 0 0 1 7.5 4H15"/>"#;
const SELECT_TEXT: &str = r#"<path d="M5 7h6M5 12h4M5 17h6M15.5 5h4M17.5 5v14M15.5 19h4"/>"#;
const SHARE: &str =
    r#"<path d="M12 15V4M7.5 8.5L12 4l4.5 4.5M5 13v5a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-5"/>"#;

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

const MARK: &str = r#"<path class="mk-a" d="M3 21V3h4.5l4.5 8.2v8.2L7.5 11.2V21z"/><path class="mk-c" d="M12 11.2L16.5 3H21v18h-4.5V11.2L12 19.4z"/>"#;
const PHONE: &str = r#"<rect x="7" y="3" width="10" height="18" rx="2.5"/><path d="M11 18h2"/>"#;
const PAGES: &str = r#"<rect x="4" y="4" width="6.500" height="7.500" rx="1.800"/><rect x="13.500" y="4" width="6.500" height="7.500" rx="1.800"/><rect x="4" y="14.500" width="6.500" height="5.500" rx="1.800"/><rect x="13.500" y="14.500" width="6.500" height="5.500" rx="1.800"/>"#;
const GLOBE: &str = r#"<circle cx="12" cy="12" r="8.500"/><path d="M3.500 12h17M12 3.500c2.700 2.600 3.800 5.400 3.800 8.500s-1.100 5.900-3.800 8.500c-2.700-2.600-3.800-5.400-3.800-8.500s1.100-5.900 3.800-8.500z"/>"#;
const ALARM: &str =
    r#"<circle cx="12" cy="13" r="7"/><path d="M12 9.5V13l2.5 1.5M5 4.5l-2 2M19 4.5l2 2"/>"#;
const TASK: &str = r#"<rect x="4" y="4" width="13" height="13" rx="3"/><path d="M20.5 8.5v8a4 4 0 0 1-4 4h-8M7.5 10.7l2.2 2.2 3.8-4.2"/>"#;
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
            IconName::Stop => STOP,
            IconName::Edit => EDIT,
            IconName::More => MORE,
            IconName::Close => CLOSE,
            IconName::Check => CHECK,
            IconName::ChevronRight => CHEVRON_RIGHT,
            IconName::ChevronDown => CHEVRON_DOWN,
            IconName::Back => BACK,
            IconName::Search => SEARCH,
            IconName::Copy => COPY,
            IconName::SelectText => SELECT_TEXT,
            IconName::Share => SHARE,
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
            IconName::Mark => MARK,
            IconName::Phone => PHONE,
            IconName::Pages => PAGES,
            IconName::Globe => GLOBE,
            IconName::Alarm => ALARM,
            IconName::Task => TASK,
            IconName::Layers => LAYERS,
            IconName::Table => TABLE,
            IconName::Sparkle => SPARKLE,
            IconName::Image => IMAGE,
            IconName::Alert => ALERT,
            IconName::Download => DOWNLOAD,
            IconName::Commit => COMMIT,
            IconName::Tag => TAG,
            IconName::Chart => CHART,
            IconName::Chip => CHIP,
            IconName::Drop => DROP,
            IconName::Drive => DRIVE,
            IconName::Link => LINK,
            IconName::Layout => LAYOUT,
            IconName::Undo => UNDO,
            IconName::Trash => TRASH,
            IconName::Move => MOVE,
            IconName::Cube => CUBE,
            IconName::Note => NOTE,
            IconName::Map => MAP,
        }
    }

    /// Every variant, for the markup tests.
    #[cfg(test)]
    const ALL: [IconName; 54] = [
        IconName::Cube,
        IconName::Note,
        IconName::Map,
        IconName::Trash,
        IconName::Move,
        IconName::Link,
        IconName::Layout,
        IconName::Undo,
        IconName::Chart,
        IconName::Chip,
        IconName::Drop,
        IconName::Drive,
        IconName::Menu,
        IconName::Plus,
        IconName::Mic,
        IconName::VoiceWave,
        IconName::ArrowUp,
        IconName::ArrowDown,
        IconName::Stop,
        IconName::Edit,
        IconName::More,
        IconName::Close,
        IconName::Check,
        IconName::ChevronRight,
        IconName::ChevronDown,
        IconName::Back,
        IconName::Search,
        IconName::Copy,
        IconName::SelectText,
        IconName::Share,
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
        IconName::Mark,
        IconName::Phone,
        IconName::Pages,
        IconName::Globe,
        IconName::Alarm,
        IconName::Task,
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
