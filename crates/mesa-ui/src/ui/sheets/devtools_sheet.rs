//! Developer Tools sheet: quiet guest probe results and serialized installers.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, DevToolInfo};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::Segmented;
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn DevToolsSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    // Probe on open so a sheet mounted after boot is not stuck with stale
    // installations from the last snapshot.
    use_hook(|| bridge::send_body(ClientBody::RefreshDevTools));
    let tools: Vec<DevToolInfo> = app.read().dev_tools.clone();
    let installed = tools.iter().filter(|tool| tool.installed).count();
    let total = tools.len();
    let mut filter = use_signal(|| 0usize);
    let visible: Vec<_> = tools
        .into_iter()
        .filter(|tool| match filter() {
            1 => tool.installed,
            2 => !tool.installed,
            _ => true,
        })
        .collect();
    let notice = app.read().notice.clone();
    let log = notice.filter(|note| note.scope == "devtools");
    rsx! {
        Sheet {
            title: "Developer tools".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "devtools-sheet",
                div { class: "row devtools-head",
                    span { class: "status-badge", "{installed} / {total} installed" }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::RefreshDevTools),
                        "Refresh"
                    }
                }
                Segmented {
                    label: "Tool status".to_owned(),
                    options: vec!["All".to_owned(), "Installed".to_owned(), "Missing".to_owned()],
                    selected: filter(),
                    on_select: move |value| filter.set(value),
                }
                if let Some(note) = log {
                    details { class: "devtools-log",
                        summary { "Install log" }
                        p {
                            class: if note.ok { "status-badge ok" } else { "field-warn" },
                            "{note.text}"
                        }
                    }
                }
                if total == 0 {
                    p { class: "mcp-detail", "Ubuntu guest is not ready yet." }
                } else if visible.is_empty() {
                    p { class: "mcp-detail", role: "status",
                        if filter() == 2 { "All tools installed." } else { "No tools installed yet." }
                    }
                }
                for tool in visible {
                    DevToolRow { key: "{tool.name}", tool }
                }
            }
        }
    }
}

/// First version-like token of a probe string (`gh version 2.45.0` → `2.45.0`).
fn concise_version(raw: &str) -> String {
    raw.split_whitespace()
        .find(|token| token.chars().any(|ch| ch.is_ascii_digit()))
        .map(|token| token.trim_matches(|ch: char| !ch.is_ascii_digit() && ch != '.'))
        .unwrap_or_else(|| raw.trim())
        .chars()
        .take(24)
        .collect()
}

/// One guest tool with its status and single install/update action.
#[component]
fn DevToolRow(tool: DevToolInfo) -> Element {
    let id = tool.id.clone();
    let installed = tool.installed;
    let version = concise_version(&tool.version);
    let label = if installed { "Update" } else { "Install" };
    rsx! {
        div { class: "devtool-row",
            div { class: "devtool-text",
                strong { "{tool.name}" }
                p { class: "devtool-desc", "{tool.description}" }
                span {
                    class: if installed { "status-badge ok devtool-version" } else { "status-badge devtool-version" },
                    if tool.busy { "Checking…" }
                    else if !installed { "Missing" }
                    else if version.is_empty() { "Installed" }
                    else { "Installed · {version}" }
                }
            }
            button {
                class: "btn",
                r#type: "button",
                disabled: tool.busy,
                onclick: move |_| bridge::send_body(ClientBody::InstallDevTool { id: id.clone() }),
                "{label}"
            }
        }
    }
}
