//! "Add to chat": everything the composer's + menu can attach or open,
//! in one sheet (the pop-up's **More** row).

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::bridge;
use crate::ui::kit::icons::IconName;
use crate::ui::kit::parts::{FieldLabel, Group, IconRow, RowEnd};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn AddToChatSheet(mut overlay: Signal<Overlay>) -> Element {
    rsx! {
        Sheet {
            title: "Add to chat".to_owned(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "kit-page",
                FieldLabel { text: "Attach".to_owned() }
                Group {
                    IconRow {
                        icon: IconName::Image,
                        label: "Photos and videos".to_owned(),
                        on_tap: move |_| {
                            overlay.set(Overlay::None);
                            bridge::send_body(ClientBody::PickMedia);
                        },
                    }
                    IconRow {
                        icon: IconName::File,
                        label: "Files".to_owned(),
                        on_tap: move |_| {
                            overlay.set(Overlay::None);
                            bridge::send_body(ClientBody::PickFile);
                        },
                    }
                    IconRow {
                        icon: IconName::Phone,
                        label: "Live screenshot".to_owned(),
                        sub: "Capture the screen and attach it".to_owned(),
                        on_tap: move |_| {
                            overlay.set(Overlay::None);
                            bridge::send_body(ClientBody::CaptureScreenAttachment);
                        },
                    }
                }
                div { class: "kit-spacer" }
                FieldLabel { text: "Tools".to_owned() }
                Group {
                    IconRow {
                        icon: IconName::Sparkle,
                        label: "Skills".to_owned(),
                        end: RowEnd::Chevron,
                        on_tap: move |_| overlay.set(Overlay::Skills),
                    }
                    IconRow {
                        icon: IconName::Layers,
                        label: "MCP servers".to_owned(),
                        end: RowEnd::Chevron,
                        on_tap: move |_| overlay.set(Overlay::McpServers),
                    }
                }
            }
        }
    }
}
