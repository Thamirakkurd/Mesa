//! Mobile diff sheet: bounded unified hunks with scroll confined to `<pre>`.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

#[component]
pub fn DiffSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let diff = app.read().turn_diff.clone();
    let notice = app.read().notice.clone();
    let git_notice = notice.filter(|note| note.scope == "git");
    let message_id = diff
        .as_ref()
        .map_or(String::new(), |value| value.message_id.clone());
    let has_diff = diff.is_some();
    let files = diff.map_or(Vec::new(), |value| value.files);
    rsx! {
        Sheet {
            title: "Turn diff".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "diff-sheet",
                if let Some(note) = git_notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                p { class: "diff-summary",
                    "{files.len()} files changed · review before reverting"
                }
                if !has_diff {
                    p { class: "mcp-detail", "Loading diff…" }
                }
                for file in files {
                    DiffFileView { file }
                }
                if !message_id.is_empty() {
                    button {
                        class: "btn danger",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::RevertTurnCheckpoint {
                            message_id: message_id.clone(),
                        }),
                        "Revert this turn"
                    }
                }
            }
        }
    }
}

/// One changed file with expandable unified hunks.
#[component]
fn DiffFileView(file: mesa_proto::DiffFile) -> Element {
    let summary = format!(
        "{} · +{} / -{} · {}",
        file.path, file.insertions, file.deletions, file.status
    );
    let hunks = file.hunks.clone();
    let truncated = file.truncated;
    rsx! {
        details { class: "diff-file",
            summary { "{summary}" }
            for hunk in hunks {
                pre { class: "diff-pre", "{hunk}" }
            }
            if truncated {
                p { class: "diff-truncated", "Diff truncated to keep the mobile view responsive." }
            }
        }
    }
}
