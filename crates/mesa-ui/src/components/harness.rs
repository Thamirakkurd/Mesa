//! Hosted CLI harness card: install, sign in, PTY keys and local prefs.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{ClientBody, HarnessId, HarnessInfo, HarnessKey, HarnessOp, HarnessState};

use crate::app_model::AppModel;
use crate::bridge;

fn blank(id: HarnessId) -> HarnessInfo {
    HarnessInfo {
        id,
        ..HarnessInfo::default()
    }
}

fn badge(state: HarnessState) -> &'static str {
    match state {
        HarnessState::Ready => "status-badge ok",
        HarnessState::Error => "field-warn",
        _ => "status-badge",
    }
}

fn send(id: HarnessId, op: HarnessOp) {
    bridge::send_body(ClientBody::HarnessCommand { harness: id, op });
}

/// One row inside the Providers & Models sheet.
#[component]
pub fn HarnessCard(app: Signal<AppModel>, id: HarnessId) -> Element {
    // Before the first snapshot arrives there is no persisted mode to show;
    // rendering the row with blank props would seed the select with "plan".
    let has_info = app.read().harnesses.contains_key(&id);
    let info = app
        .read()
        .harnesses
        .get(&id)
        .cloned()
        .unwrap_or_else(|| blank(id));
    let lines = app
        .read()
        .harness_log
        .iter()
        .filter(|line| line.id == id)
        .map(|line| line.line.clone())
        .collect::<Vec<_>>();
    let name = id.as_str();
    let state = info.state.as_str();
    let title = if info.version.is_empty() {
        name.to_owned()
    } else {
        format!("{name} · {}", info.version)
    };
    let signing_in = info.state == HarnessState::SigningIn;
    let has_url = !info.login_url.is_empty();
    let log = lines.join("\n");
    rsx! {
        div { class: "harness-block",
            div { class: "row",
                h3 { class: "menu-group-title", "{title}" }
                span { class: "{badge(info.state)}", "{state}" }
            }
            if !info.message.is_empty() {
                p { class: "diag-note", "{info.message}" }
            }
            HarnessActions { id, state: info.state, installed: info.installed }
            if signing_in {
                HarnessLoginControls {
                    id,
                    login_url: info.login_url.clone(),
                    has_url,
                }
            }
            if has_info {
                HarnessPrefsRow {
                    id,
                    mode: info.permission_mode.clone(),
                    initial_model: info.model_override.clone(),
                }
            }
            if !log.is_empty() {
                details { class: "harness-log",
                    summary { "Setup log" }
                    pre { class: "harness-log-pre", "{log}" }
                }
            }
        }
    }
}

#[component]
fn HarnessActions(id: HarnessId, state: HarnessState, installed: bool) -> Element {
    let signing_in = state == HarnessState::SigningIn;
    let ready = state == HarnessState::Ready;
    let sign_in_label = if id == HarnessId::Agy {
        "Sign in with Google"
    } else {
        "Sign in with Claude"
    };
    rsx! {
        div { class: "diag-actions",
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| send(id, HarnessOp::Refresh),
                "Refresh"
            }
            if !installed || state == HarnessState::Error {
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| send(id, HarnessOp::Install),
                    "Install"
                }
            }
            if installed && !ready && !signing_in {
                button {
                    class: "btn primary",
                    r#type: "button",
                    disabled: !installed,
                    onclick: move |_| send(id, HarnessOp::StartLogin),
                    "{sign_in_label}"
                }
            }
            if ready {
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| send(id, HarnessOp::SignOut),
                    "Sign out"
                }
            }
        }
    }
}

#[component]
fn HarnessLoginControls(id: HarnessId, login_url: String, has_url: bool) -> Element {
    let mut code = use_signal(String::new);
    let mut copied = use_signal(|| false);
    let copy_url = login_url.clone();
    rsx! {
        if has_url {
            div { class: "harness-signin",
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| send(id, HarnessOp::OpenLoginUrl),
                    "Open Sign-In in Browser"
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::copy_text(&copy_url);
                        copied.set(true);
                        spawn(async move {
                            TimeoutFuture::new(1200).await;
                            copied.set(false);
                        });
                    },
                    if copied() { "Copied" } else { "Copy link" }
                }
            }
        }
        div { class: "harness-keys",
            if has_url {
                input {
                    class: "input",
                    r#type: "password",
                    placeholder: "Confirmation code",
                    value: "{code}",
                    oninput: move |event| code.set(event.value()),
                }
                button {
                    class: "btn primary",
                    r#type: "button",
                    disabled: code.read().trim().is_empty(),
                    onclick: move |_| {
                        let value = code.read().trim().to_owned();
                        if !value.is_empty() {
                            send(id, HarnessOp::SubmitCode { code: value });
                            code.set(String::new());
                        }
                    },
                    "Send code"
                }
            }
            for (label, key) in [
                ("Enter", HarnessKey::Enter),
                ("◀", HarnessKey::Left),
                ("▲", HarnessKey::Up),
                ("▼", HarnessKey::Down),
                ("▶", HarnessKey::Right),
                ("Tab", HarnessKey::Tab),
                ("Esc", HarnessKey::Escape),
            ] {
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| send(id, HarnessOp::SendKey(key)),
                    "{label}"
                }
            }
            button {
                class: "btn danger",
                r#type: "button",
                onclick: move |_| send(id, HarnessOp::CancelLogin),
                "Cancel"
            }
        }
    }
}

#[component]
fn HarnessPrefsRow(id: HarnessId, mode: String, initial_model: String) -> Element {
    let mut model = use_signal(|| initial_model);
    let modes = id.permission_modes();
    let mode_hint = if id == HarnessId::Claude {
        "Scoped to the active project; may be refused when running as root."
    } else {
        ""
    };
    let save_mode = mode.clone();
    rsx! {
        div { class: "harness-prefs",
            select {
                class: "input",
                title: "permission mode",
                value: "{mode}",
                onchange: move |event| send(
                    id,
                    HarnessOp::SetPrefs {
                        permission_mode: event.value(),
                        model_override: model.read().clone(),
                    },
                ),
                option {
                    value: "",
                    selected: mode.is_empty(),
                    "CLI default"
                }
                for m in modes {
                    option {
                        value: "{m}",
                        selected: mode == *m,
                        "{m}"
                    }
                }
            }
            input {
                class: "input",
                r#type: "text",
                placeholder: "model override (optional)",
                value: "{model}",
                oninput: move |event| model.set(event.value()),
            }
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| send(
                    id,
                    HarnessOp::SetPrefs {
                        permission_mode: save_mode.clone(),
                        model_override: model.read().clone(),
                    },
                ),
                "Save prefs"
            }
        }
        if !mode_hint.is_empty() {
            p { class: "diag-note", "{mode_hint}" }
        }
    }
}
