//! Storage & memory: what Mesa takes of the phone, and giving some of it back.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{ClientBody, ResourcePart, StorageReport, TestAppOp};

use crate::bridge;
use crate::format::{memory_size, plain_size};
use crate::model::AppModel;
use crate::ui::kit::parts::{ActionRow, FieldLabel, Group, GroupNote};

/// How often the page looks at the memory while it is open.
const LOOK_AGAIN_MS: u32 = 3000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Room {
    Memory,
    Storage,
}

impl Room {
    /// The two are counted differently.
    fn size(self, bytes: u64) -> String {
        match self {
            Self::Memory => memory_size(bytes),
            Self::Storage => plain_size(bytes),
        }
    }
}

#[component]
pub fn StoragePage(app: Signal<AppModel>) -> Element {
    use_effect(move || bridge::send_body(ClientBody::Storage { clean: false }));
    use_future(move || async move {
        loop {
            bridge::send_body(ClientBody::Resources { free: false });
            TimeoutFuture::new(LOOK_AGAIN_MS).await;
        }
    });
    let model = app.read();
    let (now, stored) = (&model.resources, &model.storage);
    let counting = stored.busy && stored.parts.is_empty();
    let memory = now.in_memory.iter().map(|part| part.bytes).sum::<u64>();
    let storage = stored.parts.iter().map(|part| part.bytes).sum::<u64>() + stored.leftovers;
    let mut tools = stored.parts.iter();
    let has_tools = tools.any(|part| part.name == StorageReport::BUILD_TOOLS);
    let left = match (stored.busy, stored.leftovers) {
        (true, _) => "Counting…".to_owned(),
        _ if !stored.note.is_empty() => stored.note.clone(),
        (_, 0) => "Nothing to clean up".to_owned(),
        (_, bytes) => format!("{} that nothing needs any more", plain_size(bytes)),
    };
    rsx! {
        FieldLabel { text: "Memory".to_owned() }
        Taken {
            mesa: memory,
            free: now.memory_free,
            total: now.memory_total,
            counting: false,
            of: Room::Memory,
        }
        Group {
            Parts { parts: now.in_memory.clone(), of: Room::Memory }
            ActionRow {
                label: "Free memory",
                sub: if now.can_free {
                    "Takes out what you are not using. It loads again when you need it.".to_owned()
                } else {
                    "Everything that is in memory is in use".to_owned()
                },
                action: "Free up",
                disabled: !now.can_free,
                on_tap: move |()| bridge::send_body(ClientBody::Resources { free: true }),
            }
        }
        GroupNote {
            text: "An unused model leaves the memory by itself, and sooner when the phone runs out of it.".to_owned(),
        }
        FieldLabel { text: "Storage".to_owned() }
        Taken {
            mesa: storage,
            free: now.storage_free,
            total: now.storage_total,
            counting,
            of: Room::Storage,
        }
        Group {
            Parts { parts: stored.parts.clone(), of: Room::Storage }
            ActionRow {
                label: "Left behind by installs",
                sub: left,
                action: "Clean up",
                disabled: stored.busy || stored.leftovers == 0,
                on_tap: move |()| bridge::send_body(ClientBody::Storage { clean: true }),
            }
            if has_tools {
                ActionRow {
                    label: StorageReport::BUILD_TOOLS,
                    sub: "Mesa downloads them again when you build an app".to_owned(),
                    action: "Remove",
                    disabled: stored.busy,
                    on_tap: move |()| bridge::send_body(ClientBody::TestApp(TestAppOp::RemoveTools)),
                }
            }
        }
        GroupNote {
            text: "Mesa also cleans up after each install. Models, chats and projects are never touched.".to_owned(),
        }
    }
}

/// How much of the phone is Mesa's, how much is other apps', and how much is free.
#[component]
fn Taken(mesa: u64, free: u64, total: u64, counting: bool, of: Room) -> Element {
    let percent = |bytes: u64| (bytes as f64 * 100.0 / total.max(1) as f64).min(100.0);
    let others = total.saturating_sub(free + mesa);
    rsx! {
        section { class: "usage-overview taken",
            div { class: "taken-words",
                strong { class: "taken-mesa",
                    if counting { "…" } else { "{of.size(mesa)}" }
                }
                span { "used by Mesa" }
            }
            div { class: "cache-track taken-track", aria_hidden: "true",
                span { style: "width: {percent(mesa):.1}%;" }
                span { class: "others", style: "width: {percent(others):.1}%;" }
            }
            if total > 0 {
                p { class: "taken-free", "{of.size(free)} of {of.size(total)} are free on this phone" }
            }
        }
    }
}

#[component]
fn Parts(parts: Vec<ResourcePart>, of: Room) -> Element {
    // Less than this would show as 0 MB.
    let parts = parts.into_iter().filter(|part| part.bytes >= 500_000);
    rsx! {
        for part in parts {
            div { class: "kit-row static", key: "{part.name}",
                div { class: "kit-row-text",
                    span { class: "kit-row-label", "{part.name}" }
                    if !part.about.is_empty() {
                        span { class: "kit-row-sub", "{part.about}" }
                    }
                }
                span { class: "kit-row-value", "{of.size(part.bytes)}" }
            }
        }
    }
}

/// How much is free, where something can be downloaded.
#[component]
pub fn FreeStorage(app: Signal<AppModel>) -> Element {
    use_effect(move || bridge::send_body(ClientBody::Resources { free: false }));
    let free = app.read().resources.storage_free;
    rsx! {
        if free > 0 {
            GroupNote { text: format!("{} are free on this phone.", plain_size(free)) }
        }
    }
}
