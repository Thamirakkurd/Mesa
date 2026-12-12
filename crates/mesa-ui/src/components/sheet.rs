//! Generic modal surface: a dismissing scrim plus a full-height sheet.

use dioxus::prelude::*;

use crate::components::icons::{Icon, IconName};

/// A bottom-up sheet with an opaque head and a scrollable body.
///
/// Both the scrim and the head's close button call `on_close`, so a tap
/// outside the content or the explicit ✕ dismiss the surface identically.
#[component]
pub fn Sheet(title: String, on_close: EventHandler<()>, children: Element) -> Element {
    rsx! {
        div {
            class: "scrim",
            onclick: move |_| on_close.call(()),
        }
        section { class: "sheet",
            div { class: "sheet-head",
                span { "{title}" }
                button {
                    class: "icon-btn",
                    r#type: "button",
                    title: "Close",
                    onclick: move |_| on_close.call(()),
                    Icon { name: IconName::Close, size: 20 }
                }
            }
            div { class: "sheet-body", {children} }
        }
    }
}
