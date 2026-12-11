//! Local preview sheet: detected loopback ports, a URL/port field, the
//! Mobile/Desktop viewport toggle and the streamed console drawer.
//!
//! URLs are normalized with the shared pure validator (loopback `http://`
//! only) before `OpenPreview` reaches the daemon, which re-validates and
//! hands `<url>\t<desktop:0|1>` to the host `PreviewActivity` shim.

use dioxus::prelude::*;
use mesa_proto::{normalize_preview_url, ClientBody};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

/// Send one validated `OpenPreview`; returns false when the URL is rejected.
fn request_open(mut app: Signal<AppModel>, raw_url: &str, desktop: bool) -> bool {
    let Some(url) = normalize_preview_url(&expand_input(raw_url)) else {
        return false;
    };
    app.write().preview_console.clear();
    bridge::send_body(ClientBody::OpenPreview { url, desktop });
    true
}

/// Accept a bare port (`5173`), a bare authority (`localhost:5173`) or a full
/// URL; strict validation still happens in [`normalize_preview_url`].
fn expand_input(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        format!("http://127.0.0.1:{trimmed}/")
    } else if trimmed.starts_with("localhost:") || trimmed.starts_with("127.0.0.1:") {
        format!("http://{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

#[component]
pub fn PreviewSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let mut url_input = use_signal(String::new);
    let mut desktop = use_signal(|| false);
    let mut show_console = use_signal(|| false);
    let mut error = use_signal(String::new);
    let ports = app.read().local_ports.clone();
    let console_lines = app.read().preview_console.clone();
    let notice = app
        .read()
        .notice
        .clone()
        .filter(|note| note.scope == "preview");
    let is_desktop = desktop();
    let console_text = console_lines.join("\n");

    rsx! {
        Sheet {
            title: "Local preview".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "preview-sheet",
                if let Some(note) = notice {
                    p {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                if !error().is_empty() {
                    p { class: "field-warn", "{error}" }
                }
                div { class: "preview-head-row",
                    span { class: "menu-group-title", "Detected ports" }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ListLocalPorts),
                        "Refresh"
                    }
                }
                if ports.is_empty() {
                    p { class: "menu-note",
                        "No loopback listeners detected. Start a dev server \
                         in Terminal, then Refresh."
                    }
                } else {
                    div { class: "preview-ports",
                        for port in ports {
                            button {
                                key: "port-{port}",
                                class: "preview-port-chip",
                                r#type: "button",
                                onclick: move |_| {
                                    let url = format!("http://127.0.0.1:{port}/");
                                    if request_open(app, &url, desktop()) {
                                        error.set(String::new());
                                    } else {
                                        error.set("That port could not be opened.".to_owned());
                                    }
                                },
                                "127.0.0.1:{port}"
                            }
                        }
                    }
                }
                div { class: "preview-open-row",
                    input {
                        class: "text-input preview-url",
                        r#type: "text",
                        placeholder: "http://127.0.0.1:5173/ or 5173",
                        value: "{url_input}",
                        oninput: move |event| url_input.set(event.value()),
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| desktop.set(!desktop()),
                        if is_desktop { "Desktop" } else { "Mobile" }
                    }
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| {
                            if request_open(app, &url_input.read().clone(), desktop()) {
                                error.set(String::new());
                            } else {
                                error.set(
                                    "Use http://127.0.0.1:<port>/, \
                                     http://localhost:<port>/, or a port number."
                                        .to_owned(),
                                );
                            }
                        },
                        "Open"
                    }
                }
                button {
                    class: "preview-console-toggle",
                    r#type: "button",
                    onclick: move |_| show_console.set(!show_console()),
                    if show_console() {
                        "▾ Console ({console_lines.len()})"
                    } else {
                        "▸ Console ({console_lines.len()})"
                    }
                }
                if show_console() {
                    if console_lines.is_empty() {
                        p { class: "menu-note", "No console lines yet — open a preview first." }
                    } else {
                        pre { class: "preview-console", "{console_text}" }
                    }
                }
            }
        }
    }
}
