//! Shared bottom sheet: a dimming scrim plus a rounded surface with a
//! grabber, a centred title, a close button and an optional confirm button.
//!
//! Dragging the grabber down is handled once, generically, in
//! `mesa-bridge.js`; it clicks `.sheet-close`, so every dismissal path
//! (scrim tap, ✕, drag, Android Back) runs the same `on_close`.

use dioxus::prelude::*;

use crate::components::icons::{Icon, IconName};

/// How tall a sheet may grow.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SheetSize {
    /// Fits its content, up to 92% of the viewport.
    Auto,
    /// Fills 92% of the viewport (long editors).
    Full,
}

/// A bottom sheet that closes only; the common case.
#[component]
pub fn Sheet(title: String, on_close: EventHandler<()>, children: Element) -> Element {
    rsx! {
        SheetFrame {
            title,
            size: SheetSize::Auto,
            confirm: false,
            on_close,
            on_confirm: on_close,
            {children}
        }
    }
}

/// The full sheet frame. `confirm` adds a ✓ button that calls `on_confirm`.
#[component]
pub fn SheetFrame(
    title: String,
    size: SheetSize,
    confirm: bool,
    on_close: EventHandler<()>,
    on_confirm: EventHandler<()>,
    children: Element,
) -> Element {
    let class = match size {
        SheetSize::Auto => "sheet",
        SheetSize::Full => "sheet full",
    };
    rsx! {
        div {
            class: "scrim",
            onclick: move |_| on_close.call(()),
        }
        section { class: "{class}",
            div { class: "sheet-grab",
                div { class: "sheet-grabber" }
            }
            div { class: "sheet-head",
                button {
                    class: "icon-btn sheet-close",
                    r#type: "button",
                    title: "Close",
                    onclick: move |_| on_close.call(()),
                    Icon { name: IconName::Close, size: 20 }
                }
                span { class: "sheet-title", "{title}" }
                if confirm {
                    button {
                        class: "icon-btn sheet-confirm",
                        r#type: "button",
                        title: "Done",
                        onclick: move |_| on_confirm.call(()),
                        Icon { name: IconName::Check, size: 20 }
                    }
                } else {
                    span { class: "sheet-head-gap" }
                }
            }
            div { class: "sheet-body", {children} }
        }
    }
}
