//! Updates card: current version, changelog, download progress and install.

use dioxus::prelude::*;
use mesa_proto::{ClientBody, UpdateStage};

use crate::bridge;
use crate::model::AppModel;

/// Every action is a non-blocking control frame.
#[component]
pub fn UpdatesCard(app: Signal<AppModel>) -> Element {
    let update = app.read().update.clone();
    let daemon_sha = app.read().daemon_sha.clone();
    let busy = matches!(
        update.stage,
        UpdateStage::Checking
            | UpdateStage::Downloading
            | UpdateStage::Verifying
            | UpdateStage::Installing
    );
    let good = matches!(update.stage, UpdateStage::Ready | UpdateStage::UpToDate);
    let badge = if good {
        "status-badge ok"
    } else {
        "status-badge"
    };
    let sha = if daemon_sha.is_empty() {
        update.current_sha.as_str()
    } else {
        daemon_sha.as_str()
    };
    let short_sha = &sha[..sha.len().min(7)];
    let hero_version = update
        .current_version_name
        .split('-')
        .next()
        .filter(|part| !part.is_empty())
        .unwrap_or(&update.current_version_name);
    let build_line = if short_sha.is_empty() {
        format!("build {}", update.current_version_code)
    } else {
        format!("build {} · {short_sha}", update.current_version_code)
    };
    let stage = update.stage.as_str();
    let latest = if update.latest_tag.is_empty() {
        String::new()
    } else {
        format!(
            "Latest: {} ({})",
            update.latest_tag, update.latest_version_code
        )
    };
    let progress = update.percent > 0;
    let download_line = if update.bytes_total > 0 {
        format!(
            "Downloading {:.1} / {:.1} MB · {}%",
            update.bytes_done as f64 / 1_048_576.0,
            update.bytes_total as f64 / 1_048_576.0,
            update.percent,
        )
    } else {
        format!(
            "{} / {} bytes · {}%",
            update.bytes_done, update.bytes_total, update.percent,
        )
    };
    let can_download = update.stage == UpdateStage::Available || update.stage == UpdateStage::Error;
    let can_install = update.stage == UpdateStage::Ready;
    rsx! {
        div { class: "diag-section",
            h3 { class: "menu-group-title", "Installed version" }
            div { class: "big-number", "{hero_version}" }
            p { class: "diag-note", "{build_line}" }
            div { class: "row",
                span { class: "{badge}", "{stage}" }
                if !latest.is_empty() {
                    span { class: "sha-badge", "{latest}" }
                }
            }
            if !update.message.is_empty() {
                p { class: "diag-note", "{update.message}" }
            }
            if !update.changelog.is_empty() {
                details { class: "changelog",
                    summary { "Changelog" }
                    pre { "{update.changelog}" }
                }
            }
            if progress {
                div { class: "update-progress",
                    div {
                        class: "update-progress-fill",
                        style: "width: {update.percent}%",
                    }
                }
                p { class: "diag-note", "{download_line}" }
            }
            div { class: "diag-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    disabled: busy,
                    onclick: move |_| bridge::send_body(ClientBody::CheckForUpdate),
                    "Check for updates"
                }
                if can_download {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::DownloadUpdate),
                        "Download"
                    }
                }
                if can_install {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::InstallUpdate),
                        "Install update"
                    }
                }
            }
        }
    }
}
