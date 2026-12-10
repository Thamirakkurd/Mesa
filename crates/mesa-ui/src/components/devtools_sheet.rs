//! Developer Tools sheet: quiet guest probe results and serialized installers.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, DevToolInfo};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

#[component]
pub fn DevToolsSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    // Probe on open so a sheet mounted after boot is not stuck with stale
    // installations from the last snapshot.
    use_hook(|| bridge::send_body(ClientBody::RefreshDevTools));
    let tools: Vec<DevToolInfo> = app.read().dev_tools.clone();
    let installed = tools.iter().filter(|tool| tool.installed).count();
    let total = tools.len();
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
                if let Some(note) = log {
                    details { class: "devtools-log",
                        summary { "Install log" }
                        p {
                            class: if note.ok { "status-badge ok" } else { "field-warn" },
                            "{note.text}"
                        }
                    }
                }
                if tools.is_empty() {
                    p { class: "mcp-detail", "Ubuntu guest is not ready yet." }
                }
                for tool in tools {
                    DevToolRow { tool }
                }
            }
        }
    }
}

/// One guest tool with its status and single install/update action.
#[component]
fn DevToolRow(tool: DevToolInfo) -> Element {
    let id = tool.id.clone();
    let installed = tool.installed;
    let label = if installed { "Update" } else { "Install" };
    rsx! {
        div { class: "devtool-row",
            div { class: "devtool-text",
                strong { "{tool.name}" }
                p { class: "devtool-desc", "{tool.description}" }
            }
            if tool.busy {
                span { class: "status-badge", "Checking" }
            } else if installed {
                span { class: "status-badge ok", "{tool.version}" }
            } else {
                span { class: "status-badge", "Missing" }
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
