//! Backup & Restore sheet: local archive list, SAF export and gated restore.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::bridge;
use crate::format::format_size;
use crate::model::AppModel;
use crate::ui::kit::parts::{FieldLabel, Group, Row};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::use_back_layer;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn BackupSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    // Request the authoritative list on open; the Refresh button stays for
    // exports made from another surface.
    use_hook(|| bridge::send_body(ClientBody::ListBackups));
    let mut pending = use_signal(String::new);
    let files = app.read().backups.clone();
    let report = app.read().restore_report.clone();
    let notice = app.read().notice.clone();
    let backup_notice = notice.filter(|note| note.scope == "backup");
    let cancel = use_callback(move |()| pending.set(String::new()));
    let confirming = files.iter().any(|file| file.path == pending());
    use_back_layer(confirming, cancel);
    rsx! {
        Sheet {
            title: "Backup & Restore".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "backup-sheet",
                p { class: "backup-note",
                    "Keys and tokens stay in your device keystore. Enter them again on a new device."
                }
                if let Some(note) = backup_notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                if let Some(result) = report {
                    p { class: "status-badge ok",
                        "Restored {result.sessions} sessions and {result.skills} skills"
                    }
                }
                Group {
                    Row {
                        label: "Export backup".to_owned(),
                        sub: "Create a local archive".to_owned(),
                        on_tap: move |_| bridge::send_body(ClientBody::ExportBackup),
                    }
                    Row {
                        label: "Choose a backup file…".to_owned(),
                        sub: "Open the Android file picker".to_owned(),
                        on_tap: move |_| bridge::send_body(ClientBody::PickBackupFile),
                    }
                }
                div { class: "backup-actions",
                    FieldLabel { text: "On this device".to_owned() }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ListBackups),
                        "Refresh"
                    }
                }
                if files.is_empty() {
                    p { class: "mcp-detail", "No local backups yet." }
                }
                for file in files {
                    BackupRow { key: "{file.path}", file, pending }
                }
            }
        }
    }
}

/// One local archive with Save Copy and a two-tap restore confirmation.
#[component]
fn BackupRow(file: mesa_proto::BackupFile, mut pending: Signal<String>) -> Element {
    let path = file.path.clone();
    let save_path = path.clone();
    let name = file.name.clone();
    let size = file.size_bytes;
    rsx! {
        div { class: "backup-row",
            div { class: "backup-text",
                strong { "{name}" }
                p { class: "backup-meta", "{format_size(size)} · stored locally" }
            }
            if pending() == path {
                div { class: "backup-confirm", role: "alert",
                    p { class: "field-warn", "Replace current data with “{name}”?" }
                    div { class: "row",
                        button {
                            class: "btn ghost",
                            r#type: "button",
                            onclick: move |_| pending.set(String::new()),
                            "Cancel"
                        }
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| {
                                if pending() == path {
                                    pending.set(String::new());
                                    bridge::send_body(ClientBody::RestoreBackup { path: path.clone() });
                                }
                            },
                            "Confirm restore"
                        }
                    }
                }
            } else {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::SaveBackupCopy {
                        path: save_path.clone(),
                    }),
                    "Save copy"
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| pending.set(path.clone()),
                    "Restore…"
                }
            }
        }
    }
}
