//! Providers & Models sheet: non-secret provider metadata and key management.
//!
//! The key value only exists in the local password input and is sent straight
//! to the daemon's native vault; it is never persisted in this crate.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use mesa_proto::{ClientBody, HostAction, ProviderInfo};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::overlay::Overlay;
use crate::components::sheet::Sheet;

// The `.field input` rule in mesa.css has no textarea counterpart; mirror it.
const TEXTAREA_STYLE: &str = concat!(
    "width:100%;min-height:72px;padding:10px 12px;border:1px solid var(--line);",
    "border-radius:10px;background:var(--surface-2);color:var(--text);",
    "font-size:14px;resize:vertical;",
);

#[component]
pub fn SettingsSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let providers = app.read().providers.clone();
    let notice = app.read().notice.clone();
    rsx! {
        Sheet {
            title: "Providers & Models".to_string(),
            on_close: move |_| overlay.set(Overlay::None),
            p { class: "menu-group-title",
                "Keys live in AndroidKeyStore — never in SQLite or the WebView."
            }
            for info in providers {
                ProviderEditor {
                    key: "{info.config.provider_id}",
                    info,
                }
            }
            if let Some(models_notice) = notice.as_ref().filter(|n| n.scope == "models") {
                span {
                    class: if models_notice.ok { "status-badge ok" } else { "field-warn" },
                    "{models_notice.text}"
                }
            }
        }
    }
}

/// One provider card. Local drafts are seeded from the daemon's non-secret
/// config; the password input always starts empty because the key is never
/// sent back to the UI.
#[component]
pub fn ProviderEditor(info: ProviderInfo) -> Element {
    let seed_base = info.config.base_url.clone();
    let seed_model = info.config.default_model.clone();
    let seed_custom = info.config.custom_models.join("\n");
    let seed_enabled = info.config.enabled;
    let key_input = use_signal(String::new);
    let mut base_url = use_signal(move || seed_base);
    let mut default_model = use_signal(move || seed_model);
    let mut custom_models = use_signal(move || seed_custom);
    let mut enabled = use_signal(move || seed_enabled);
    let saved = use_signal(|| false);
    let warning = use_signal(|| None::<String>);

    let provider_id = info.config.provider_id.clone();
    let key_id = provider_id.clone();
    let name = info.config.display_name.clone();
    let custom = provider_id == "custom";
    let gemini = provider_id == "gemini";
    let auth_account = info.auth_account.clone();
    let oauth_available = info.oauth_available;
    let placeholder = default_base_url(&provider_id);
    let signed_in = gemini && !auth_account.is_empty();
    let configured = signed_in || info.has_api_key;
    let badge = if configured {
        "status-badge ok"
    } else {
        "status-badge"
    };
    let badge_text = if signed_in {
        "Signed in"
    } else if info.has_api_key {
        "Configured"
    } else {
        "Not set"
    };

    rsx! {
        div { class: "provider-block",
            div { class: "row",
                strong { "{name}" }
                span { class: "{badge}", "{badge_text}" }
            }
            KeyField { provider_id: key_id, configured: info.has_api_key, key_input }
            if gemini {
                GoogleAuthRow { auth_account, oauth_available }
            }
            div { class: "field",
                label { "Base URL" }
                input {
                    r#type: "url",
                    placeholder: "{placeholder}",
                    value: "{base_url()}",
                    oninput: move |event| base_url.set(event.value()),
                }
                if custom {
                    span { "Required for custom providers (OpenAI-compatible)." }
                }
            }
            div { class: "field",
                label { "Default model" }
                input {
                    r#type: "text",
                    value: "{default_model()}",
                    oninput: move |event| default_model.set(event.value()),
                }
            }
            div { class: "field",
                label { "Custom model IDs (one per line)" }
                textarea {
                    style: TEXTAREA_STYLE,
                    rows: "3",
                    placeholder: "One model id per line",
                    value: "{custom_models()}",
                    oninput: move |event| custom_models.set(event.value()),
                }
            }
            label { class: "row",
                input {
                    r#type: "checkbox",
                    checked: enabled(),
                    onchange: move |event| enabled.set(event.checked()),
                }
                "Enabled"
            }
            ProviderActions {
                is_custom: custom,
                provider_id,
                base_url,
                default_model,
                custom_models,
                enabled,
                saved,
                warning,
            }
        }
    }
}

/// Gemini sign-in row: Custom Tabs PKCE is configured by the host build.
#[component]
fn GoogleAuthRow(auth_account: String, oauth_available: bool) -> Element {
    rsx! {
        div { class: "row",
            if oauth_available {
                if auth_account.is_empty() {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(
                            ClientBody::HostAction(HostAction::StartGoogleSignIn),
                        ),
                        "Sign in with Google"
                    }
                } else {
                    span { class: "status-badge ok", "Signed in as {auth_account}" }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(
                            ClientBody::SignOutProvider {
                                provider_id: "gemini".to_owned(),
                            },
                        ),
                        "Sign out"
                    }
                }
            } else {
                span { class: "menu-group-title",
                    "Google sign-in isn't configured in this build."
                }
            }
        }
    }
}

/// Save/refresh actions and their inline validation notices.
#[component]
fn ProviderActions(
    is_custom: bool,
    provider_id: String,
    base_url: Signal<String>,
    default_model: Signal<String>,
    custom_models: Signal<String>,
    enabled: Signal<bool>,
    saved: Signal<bool>,
    mut warning: Signal<Option<String>>,
) -> Element {
    let save_id = provider_id.clone();
    let refresh_id = provider_id.clone();
    let refresh_visible = provider_id == "opencode";
    rsx! {
        div { class: "row",
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| {
                    let models: Vec<String> = custom_models
                        .read()
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect();
                    let warning_text = if enabled()
                        && default_model.read().trim().is_empty()
                        && models.iter().all(|model| model.trim().is_empty())
                    {
                        Some(
                            "Enabled, but no model is set — it won't appear in the model picker."
                                .to_owned(),
                        )
                    } else if is_custom && base_url.read().trim().is_empty() {
                        Some("Base URL is required for Custom providers.".to_owned())
                    } else {
                        None
                    };
                    warning.set(warning_text);
                    bridge::send_body(ClientBody::SaveProviderConfig {
                        provider_id: save_id.clone(),
                        base_url: base_url.read().clone(),
                        default_model: default_model.read().clone(),
                        custom_models: models,
                        enabled: enabled(),
                    });
                    flash_saved(saved);
                },
                "Save"
            }
            if saved() {
                span { class: "status-badge ok", "Saved" }
            }
        }
        if let Some(text) = warning() {
            span { class: "field-warn", "{text}" }
        }
        if refresh_visible {
            div { class: "row",
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::RefreshProviderModels {
                        provider_id: refresh_id.clone(),
                    }),
                    "Refresh models"
                }
            }
        }
    }
}

/// Password entry plus save/clear actions. The clear button only appears once
/// a key is configured, and always sends an empty value to erase it.
#[component]
fn KeyField(provider_id: String, configured: bool, mut key_input: Signal<String>) -> Element {
    let save_id = provider_id.clone();
    let clear_id = provider_id.clone();
    let gemini = provider_id == "gemini";
    rsx! {
        div { class: "field",
            label { if gemini { "API key (fallback)" } else { "API key" } }
            input {
                r#type: "password",
                autocomplete: "off",
                placeholder: "Paste API key",
                value: "{key_input()}",
                oninput: move |event| key_input.set(event.value()),
            }
            div { class: "row",
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| {
                        let secret = key_input.read().clone();
                        if !secret.is_empty() {
                            bridge::send_body(ClientBody::SetProviderApiKey {
                                provider_id: save_id.clone(),
                                api_key: secret,
                            });
                        }
                        key_input.set(String::new());
                    },
                    "Save key"
                }
                if configured {
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::SetProviderApiKey {
                            provider_id: clear_id.clone(),
                            api_key: String::new(),
                        }),
                        "Clear"
                    }
                }
            }
        }
    }
}

/// Show the confirmation note briefly, then let the sheet return to normal.
fn flash_saved(mut saved: Signal<bool>) {
    saved.set(true);
    spawn(async move {
        TimeoutFuture::new(1400).await;
        saved.set(false);
    });
}

/// Placeholder shown when a base-url field is emptied.
fn default_base_url(provider_id: &str) -> &'static str {
    match provider_id {
        "anthropic" => "https://api.anthropic.com",
        "openai" => "https://api.openai.com/v1",
        "gemini" => "https://generativelanguage.googleapis.com",
        "opencode" => "https://opencode.ai/zen/go",
        _ => "https://your-openai-compatible-endpoint/v1",
    }
}
