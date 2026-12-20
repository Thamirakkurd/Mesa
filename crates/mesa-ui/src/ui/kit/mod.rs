//! Small shared building blocks: anchored popovers, action sheets, rows,
//! chips, a long-press wrapper and the toast bar.
//!
//! Every transient surface in the shell comes from here or from
//! [`crate::ui::kit::sheet`], so a style change lands everywhere at once.

pub mod icons;
pub mod parts;
pub mod pattern;
pub mod sheet;
pub mod stack;

use dioxus::html::InteractionLocation;
use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::{Nav, View};
use crate::ui::shell::overlay::Overlay;

/// Long-press threshold for rows and the Chat tab.
const LONG_PRESS_MS: u32 = 450;
/// Pointer travel (CSS px) after which a press counts as a scroll.
const LONG_PRESS_SLOP_PX: f64 = 10.0;
/// Scrim taps are ignored this long after a layer opens, so the finger
/// that triggered a long press cannot dismiss the layer it just opened.
const ARM_MS: u32 = 350;
/// Success toasts disappear on their own after this long.
const TOAST_MS: u32 = 4000;

/// A signal that flips to `true` shortly after mount.
fn use_armed() -> Signal<bool> {
    let mut armed = use_signal(|| false);
    use_hook(move || {
        spawn(async move {
            TimeoutFuture::new(ARM_MS).await;
            armed.set(true);
        });
    });
    armed
}

/// Where a popover sits on screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PopAnchor {
    TopLeft,
    TopRight,
    AboveDock,
}

/// The paper colour of a pop-up: its front, or the sheet peeking out behind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Butter,
    Sky,
    Sage,
    Clay,
    Lilac,
}

impl Tone {
    /// The CSS suffix: `tone-<name>` on the front, `back-<name>` behind it.
    fn name(self) -> &'static str {
        match self {
            Self::Butter => "butter",
            Self::Sky => "sky",
            Self::Sage => "sage",
            Self::Clay => "clay",
            Self::Lilac => "lilac",
        }
    }
}

/// The pattern drawn across the top band of a pop-up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Band {
    Stripes,
    Dots,
    Lines,
}

impl Band {
    fn name(self) -> &'static str {
        match self {
            Self::Stripes => "stripes",
            Self::Dots => "dots",
            Self::Lines => "lines",
        }
    }
}

/// A floating pop-up: a coloured front paper with a patterned title band over
/// a second sheet of another colour, a dimming scrim behind both.
#[component]
pub fn Popover(
    anchor: PopAnchor,
    tone: Tone,
    back: Tone,
    band: Band,
    title: String,
    on_close: EventHandler<()>,
    children: Element,
) -> Element {
    let armed = use_armed();
    let place = match anchor {
        PopAnchor::TopLeft => "top-left",
        PopAnchor::TopRight => "top-right",
        PopAnchor::AboveDock => "above-dock",
    };
    let class = format!("popover {place} tone-{}", tone.name());
    let back_class = format!("pop-back back-{}", back.name());
    let band_class = format!("pop-band band-{}", band.name());
    rsx! {
        div {
            class: "pop-scrim",
            onclick: move |_| {
                if armed() {
                    on_close.call(());
                }
            },
        }
        div { class: "{class}", role: "menu",
            span { class: "{back_class}" }
            div { class: "pop-front",
                div { class: "{band_class}",
                    span { class: "pop-title", "{title}" }
                }
                div { class: "pop-body", {children} }
            }
        }
    }
}

/// A gap that splits a pop-up card into groups.
#[component]
pub fn PopGap() -> Element {
    rsx! { div { class: "pop-gap" } }
}

/// A compact bottom sheet of grouped actions plus a Cancel row.
#[component]
pub fn ActionSheet(title: String, on_close: EventHandler<()>, children: Element) -> Element {
    let armed = use_armed();
    rsx! {
        div {
            class: "scrim action-scrim",
            onclick: move |_| {
                if armed() {
                    on_close.call(());
                }
            },
        }
        section { class: "action-sheet tone-sky",
            div { class: "action-stack",
                span { class: "pop-back back-sage" }
                div { class: "pop-front",
                    div { class: "pop-band band-stripes",
                        span { class: "pop-title", "{title}" }
                    }
                    div { class: "group", {children} }
                }
            }
            button {
                class: "action-cancel",
                r#type: "button",
                onclick: move |_| on_close.call(()),
                "Cancel"
            }
        }
    }
}

/// One action in a popover or action sheet.
#[component]
pub fn ActionRow(label: String, danger: bool, on_tap: EventHandler<()>) -> Element {
    let class = if danger {
        "group-row danger"
    } else {
        "group-row"
    };
    rsx! {
        button {
            class: "{class}",
            r#type: "button",
            onclick: move |_| on_tap.call(()),
            span { class: "group-label", "{label}" }
        }
    }
}

/// A tap target with an extra long-press action. A long press suppresses
/// the click that follows it.
#[component]
pub fn Press(
    class: String,
    label: String,
    on_tap: EventHandler<()>,
    on_long: EventHandler<()>,
    children: Element,
) -> Element {
    let mut press_id = use_signal(|| 0u64);
    let mut fired = use_signal(|| false);
    let mut origin = use_signal(|| (0.0_f64, 0.0_f64));
    rsx! {
        div {
            class: "{class} press paper-press",
            role: "button",
            aria_label: "{label}",
            oncontextmenu: move |event| event.prevent_default(),
            onpointerdown: move |event| {
                let point = event.client_coordinates();
                origin.set((point.x, point.y));
                fired.set(false);
                let id = press_id() + 1;
                press_id.set(id);
                spawn(async move {
                    TimeoutFuture::new(LONG_PRESS_MS).await;
                    if press_id() == id {
                        fired.set(true);
                        bridge::haptic("long");
                        on_long.call(());
                    }
                });
            },
            // A drag past the slop is a scroll, not a long press.
            onpointermove: move |event| {
                let point = event.client_coordinates();
                let (x, y) = origin();
                if (point.x - x).abs() > LONG_PRESS_SLOP_PX
                    || (point.y - y).abs() > LONG_PRESS_SLOP_PX
                {
                    press_id.set(press_id() + 1);
                    origin.set((point.x, point.y));
                }
            },
            onpointerup: move |_| press_id.set(press_id() + 1),
            onpointercancel: move |_| press_id.set(press_id() + 1),
            onpointerleave: move |_| press_id.set(press_id() + 1),
            onclick: move |_| {
                if fired() {
                    fired.set(false);
                } else {
                    on_tap.call(());
                }
            },
            {children}
        }
    }
}

/// An unboxed list row: icon, title, muted subtitle and a trailing note.
#[component]
pub fn ListRow(
    title: String,
    sub: String,
    trailing: String,
    busy: bool,
    active: bool,
    on_tap: EventHandler<()>,
    on_long: EventHandler<()>,
) -> Element {
    let class = if active {
        "list-row active"
    } else {
        "list-row"
    };
    rsx! {
        Press {
            class: class.to_string(),
            label: title.clone(),
            on_tap,
            on_long,
            span { class: "list-text",
                span { class: "list-title", "{title}" }
                if !sub.is_empty() {
                    span { class: "list-sub", "{sub}" }
                }
            }
            if busy {
                span { class: "list-trailing", Icon { name: IconName::Spinner, size: 16, class: "icon-spin" } }
            } else if !trailing.is_empty() {
                span { class: "list-trailing", "{trailing}" }
            }
        }
    }
}

/// A small pill button; `on` marks the current choice.
#[component]
pub fn Chip(label: String, on: bool, on_tap: EventHandler<()>) -> Element {
    let class = if on { "chip on" } else { "chip" };
    rsx! {
        button {
            class: "{class}",
            r#type: "button",
            onclick: move |_| on_tap.call(()),
            "{label}"
        }
    }
}

/// One toast pill: an icon, a title and an optional muted second line.
#[component]
pub fn ToastBar(
    icon: IconName,
    title: String,
    kicker: String,
    danger: bool,
    on_tap: EventHandler<()>,
) -> Element {
    let class = if danger { "toast danger" } else { "toast" };
    rsx! {
        button {
            class: "{class}",
            r#type: "button",
            onclick: move |_| on_tap.call(()),
            Icon { name: icon, size: 20 }
            span { class: "toast-text",
                span { class: "toast-title", "{title}" }
                if !kicker.is_empty() {
                    span { class: "toast-kicker", "{kicker}" }
                }
            }
        }
    }
}

/// Notice scopes that surface as a toast on every tab.
fn toast_scope(scope: &str) -> bool {
    matches!(
        scope,
        "composer"
            | "sections"
            | "table"
            | "files"
            | "voice"
            | "projects"
            | "sessions"
            | "export"
            | "harness"
            | "local_llm"
            | "git"
    )
}

/// Whether a notice of this scope belongs on the tab the person is on:
/// Files notices stay on Files, chat-run notices on Chat.
fn belongs_to_tab(scope: &str, view: View) -> bool {
    match scope {
        "files" => view == View::Files,
        "composer" | "sections" | "table" | "voice" => view == View::Chat,
        _ => true,
    }
}

/// Whether the sheet for this scope is open and already prints the notice.
fn shown_inline(scope: &str, overlay: Overlay) -> bool {
    matches!(
        (scope, overlay),
        ("table" | "sections", Overlay::ModelPicker)
            | (
                "git",
                Overlay::Git | Overlay::Diff | Overlay::Commit | Overlay::Release
            )
    )
}

/// Routes `AppModel.notice` to a toast. Success notices fade after
/// [`TOAST_MS`]; errors stay until tapped.
#[component]
pub fn NoticeToast(mut app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    use_effect(move || {
        let current = app.read().notice.clone();
        let Some(notice) = current else { return };
        if !notice.ok || !toast_scope(&notice.scope) {
            return;
        }
        spawn(async move {
            TimeoutFuture::new(TOAST_MS).await;
            let same = app.peek().notice.as_ref() == Some(&notice);
            if same {
                app.write().notice = None;
            }
        });
    });
    let current = app.read().notice.clone();
    let Some(notice) = current else {
        return rsx! {};
    };
    let view = use_context::<Nav>().view;
    if !toast_scope(&notice.scope)
        || shown_inline(&notice.scope, overlay())
        // Tab affinity only quiets success notices; an error is never
        // dropped just because it was raised under another tab's scope.
        || (notice.ok && !belongs_to_tab(&notice.scope, view()))
    {
        return rsx! {};
    }
    let icon = if notice.ok {
        IconName::Check
    } else {
        IconName::Alert
    };
    rsx! {
        ToastBar {
            icon,
            title: notice.text.clone(),
            kicker: String::new(),
            danger: !notice.ok,
            on_tap: move |_| app.write().notice = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{belongs_to_tab, shown_inline, toast_scope};
    use crate::ui::shell::nav::View;
    use crate::ui::shell::overlay::Overlay;

    #[test]
    fn notices_stay_on_their_own_tab() {
        assert!(belongs_to_tab("files", View::Files));
        assert!(!belongs_to_tab("files", View::Chat));
        assert!(belongs_to_tab("composer", View::Chat));
        assert!(!belongs_to_tab("composer", View::Menu));
    }

    #[test]
    fn only_shell_scopes_become_toasts() {
        for scope in [
            "composer",
            "sections",
            "table",
            "files",
            "voice",
            "projects",
            "sessions",
            "export",
            "harness",
            "local_llm",
            "git",
        ] {
            assert!(toast_scope(scope), "{scope}");
        }
        for scope in ["models", "mcp", "ci", "backup", "skills"] {
            assert!(!toast_scope(scope), "{scope}");
        }
    }

    #[test]
    fn open_sheets_keep_their_own_inline_notice() {
        assert!(shown_inline("table", Overlay::ModelPicker));
        assert!(shown_inline("sections", Overlay::ModelPicker));
        assert!(!shown_inline("table", Overlay::None));
        assert!(!shown_inline("composer", Overlay::ModelPicker));
        assert!(shown_inline("git", Overlay::Diff));
        assert!(!shown_inline("git", Overlay::None));
        assert!(belongs_to_tab("voice", View::Chat));
        assert!(!belongs_to_tab("voice", View::Terminal));
    }
}
