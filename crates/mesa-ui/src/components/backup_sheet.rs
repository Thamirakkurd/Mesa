//! Backup & Restore sheet: local archive list, SAF export and gated restore.

use dioxus::prelude::*;
use mesa_proto::ClientBody;

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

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
    let chosen = pending();
    rsx! {
        Sheet {
            title: "Backup & Restore".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "backup-sheet",
                p { class: "backup-note",
                    "Keys and PATs stay in AndroidKeyStore; re-enter them on a new device."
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
                div { class: "row backup-actions",
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ExportBackup),
                        "Export Backup"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ListBackups),
                        "Refresh"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::PickBackupFile),
                        "Pick file…"
                    }
                }
                if files.is_empty() {
                    p { class: "mcp-detail", "No local backups yet." }
                }
                for file in files {
                    BackupRow { file, pending }
                }
                if !chosen.is_empty() {
                    div { class: "backup-confirm",
                        p { class: "field-warn", "Replace current data with this backup?" }
                        div { class: "row",
                            button {
                                class: "btn danger",
                                r#type: "button",
                                onclick: move |_| {
                                    let path = pending();
                                    pending.set(String::new());
                                    bridge::send_body(ClientBody::RestoreBackup { path });
                                },
                                "Confirm restore"
                            }
                            button {
                                class: "btn ghost",
                                r#type: "button",
                                onclick: move |_| pending.set(String::new()),
                                "Cancel"
                            }
                        }
                    }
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
                "Restore"
            }
        }
    }
}

/// Human-readable archive size for the compact row label.
fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MB", bytes / (1024 * 1024))
    } else if bytes >= 1024 {
        format!("{} KB", bytes / 1024)
    } else {
        format!("{bytes} B")
    }
}
