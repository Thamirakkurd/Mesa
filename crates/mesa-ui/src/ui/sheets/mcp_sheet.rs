//! MCP Servers sheet: built-in `mesa-pilot`, registry rows and the add form.
//!
//! Secret values live only in the local password inputs until Save, are sent
//! straight to the native vault, and are never stored in this crate or echoed
//! back by a snapshot (`has_secret` is the only presence signal).

use std::collections::HashMap;

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, KlingStatus, McpEnvEntry, McpServerConfig, McpTestResult, McpTransport,
    ProjectSummary, ShizukuStatus, WebAccountStatus, AGENTS_SERVER_ID, KLING_SERVER_ID,
    REDDIT_SERVER_ID, X_SERVER_ID, YOUTUBE_SERVER_ID,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::Segmented;
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::use_back_layer;
use crate::ui::shell::overlay::Overlay;

#[component]
pub fn McpServersSheet(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let mut creating = use_signal(|| false);
    let cancel = use_callback(move |()| creating.set(false));
    use_back_layer(creating(), cancel);
    let servers = app.read().mcp_servers.clone();
    let tests = app.read().mcp_tests.clone();
    let shizuku = app.read().shizuku.clone();
    let kling_status = app.read().kling.clone();
    let web_accounts = app.read().web_accounts.clone();
    let projects = app.read().projects.clone();
    let notice = app.read().notice.clone();
    let mcp_notice = notice.filter(|notice| notice.scope == "mcp");
    let project_names: HashMap<String, String> = projects
        .iter()
        .map(|project| (project.id.clone(), project.name.clone()))
        .collect();
    let existing_names: Vec<String> = servers.iter().map(|row| row.name.clone()).collect();
    let pilot = servers
        .iter()
        .find(|row| row.is_pilot())
        .cloned()
        .unwrap_or_else(placeholder_pilot);
    let pilot_test = tests.get(&pilot.id).cloned();
    let kling = servers
        .iter()
        .find(|row| row.is_kling())
        .cloned()
        .unwrap_or_else(placeholder_kling);
    let kling_test = tests.get(&kling.id).cloned();
    let agents = servers
        .iter()
        .find(|row| row.is_agents())
        .cloned()
        .unwrap_or_else(placeholder_agents);
    let agents_test = tests.get(&agents.id).cloned();
    let orchestrator_on = app.read().sectioned_settings.enabled;
    let research_on = app.read().sectioned_settings.research_mode;
    let web_rows: Vec<_> = [
        ("reddit", "Reddit", REDDIT_SERVER_ID, "mesa-reddit"),
        ("x", "X", X_SERVER_ID, "mesa-x"),
        ("youtube", "YouTube", YOUTUBE_SERVER_ID, "mesa-youtube"),
    ]
    .into_iter()
    .map(|(site, label, id, name)| {
        let server = servers
            .iter()
            .find(|row| row.id == id)
            .cloned()
            .unwrap_or_else(|| placeholder_web_mcp(id, name, site));
        let status = web_accounts
            .get(site)
            .cloned()
            .unwrap_or_else(|| WebAccountStatus {
                site: site.to_owned(),
                ..WebAccountStatus::default()
            });
        let test = tests.get(&server.id).cloned();
        (site.to_owned(), label.to_owned(), server, status, test)
    })
    .collect();
    let rows: Vec<_> = servers
        .iter()
        .filter(|row| {
            !row.builtin
                && !row.is_pilot()
                && !row.is_kling()
                && !row.is_agents()
                && !row.is_web_research()
        })
        .map(|server| {
            let scope = scope_label(server, &project_names);
            (server.clone(), scope, tests.get(&server.id).cloned())
        })
        .collect();

    rsx! {
        Sheet {
            title: if creating() { "Add MCP server".to_owned() } else { "MCP servers".to_owned() },
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "mcp-sheet", "data-nav-depth": usize::from(creating()).to_string(),
                p { class: "mcp-note",
                    "Mesa keeps secret environment variables and headers in your device keystore and supplies them when syncing enabled servers."
                }
                if let Some(mcp_notice) = mcp_notice {
                    p {
                        class: if mcp_notice.ok { "status-badge ok" } else { "field-warn" },
                        "{mcp_notice.text}"
                    }
                }
                if creating() {
                    McpAddForm { projects, existing_names, open: creating }
                } else {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| creating.set(true),
                        "Add MCP server"
                    }
                    McpRow {
                        server: pilot,
                        scope: "Global".to_owned(),
                        shizuku: shizuku.clone(),
                        result: pilot_test,
                        builtin: true,
                    }
                    KlingMcpRow {
                        server: kling,
                        status: kling_status,
                        result: kling_test,
                    }
                    AgentsMcpRow {
                        server: agents,
                        orchestrator_on,
                        result: agents_test,
                    }
                    div { class: "menu-group",
                        div { class: "menu-group-title", "Research accounts" }
                        p { class: "mcp-note",
                            if research_on {
                                "Research mode is ON — enabled Reddit, X & YouTube tools are active in chat."
                            } else {
                                "Research mode is OFF — turn it on in Select Model to expose Reddit, X & YouTube tools (saves tokens)."
                            }
                        }
                        for (site, label, server, status, result) in web_rows {
                            WebResearchMcpRow {
                                key: "{server.id}",
                                site,
                                label,
                                server,
                                status,
                                result,
                            }
                        }
                    }
                    div { class: "menu-group",
                        div { class: "menu-group-title", "Configured" }
                        if rows.is_empty() {
                            p { class: "mcp-detail", "No extra MCP servers yet." }
                        }
                        for (server, scope, result) in rows {
                            McpRow {
                                key: "{server.id}",
                                server,
                                scope,
                                result,
                                shizuku: shizuku.clone(),
                                builtin: false,
                            }
                        }
                    }
                }
            }
        }
    }
}

/// One registry row: badges, toggle, live test and delete.
#[component]
fn McpRow(
    server: McpServerConfig,
    scope: String,
    shizuku: ShizukuStatus,
    result: Option<McpTestResult>,
    builtin: bool,
) -> Element {
    let mut deleting = use_signal(|| false);
    let cancel = use_callback(move |()| deleting.set(false));
    use_back_layer(deleting(), cancel);
    let enabled = server.enabled;
    let toggle_id = server.id.clone();
    let test_id = server.id.clone();
    let delete_id = server.id.clone();
    let transport = server.transport.label();
    let secret_count = server.secret_count();
    let test_ok = result.as_ref().is_some_and(|test| test.ok);
    let badge = result.as_ref().map(|test| {
        if test.ok {
            if test.tool_count == 1 {
                "1 tool".to_owned()
            } else {
                format!("{} tools", test.tool_count)
            }
        } else {
            "test failed".to_owned()
        }
    });
    let detail = result
        .as_ref()
        .map(|test| test.detail.clone())
        .unwrap_or_default();
    let connected = shizuku.state.connected();

    rsx! {
        div { class: "mcp-row",
            div { class: "mcp-row-head",
                span { class: "mcp-name", "{server.name}" }
                if builtin {
                    span { class: "mcp-tag", "Android Shizuku" }
                }
                span { class: "mcp-tag", "{transport}" }
                span { class: "mcp-tag scope", "{scope}" }
                if builtin {
                    span {
                        class: if connected { "status-badge ok" } else { "status-badge" },
                        "{shizuku.badge()}"
                    }
                }
                if let Some(text) = badge {
                    span {
                        class: if test_ok { "status-badge ok" } else { "status-badge warn" },
                        "{text}"
                    }
                }
            }
            div { class: "mcp-row-actions",
                label { class: "mcp-toggle",
                    input {
                        r#type: "checkbox",
                        checked: enabled,
                        onchange: move |event| bridge::send_body(ClientBody::ToggleMcpServer {
                            id: toggle_id.clone(),
                            enabled: event.checked(),
                        }),
                    }
                    if enabled { "Enabled" } else { "Disabled" }
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::TestMcpServer {
                        id: test_id.clone(),
                    }),
                    "Test"
                }
                if !builtin {
                    if deleting() {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| cancel.call(()),
                            "Keep"
                        }
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| {
                                cancel.call(());
                                bridge::send_body(ClientBody::DeleteMcpServer { id: delete_id.clone() });
                            },
                            "Confirm delete"
                        }
                    } else {
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| deleting.set(true),
                            "Delete…"
                        }
                    }
                }
                if secret_count > 0 {
                    span { class: "mcp-detail", "{secret_count} in Keystore" }
                }
            }
            if !detail.is_empty() && !test_ok {
                p { class: "mcp-detail", "{detail}" }
            }
        }
    }
}

/// Built-in Kling AI consumer row: isolated WebView sign-in, live quota and MCP toggle.
#[component]
fn KlingMcpRow(
    server: McpServerConfig,
    status: KlingStatus,
    result: Option<McpTestResult>,
) -> Element {
    let mut signing_out = use_signal(|| false);
    let cancel_sign_out = use_callback(move |()| signing_out.set(false));
    use_back_layer(signing_out(), cancel_sign_out);
    let enabled = server.enabled;
    let toggle_id = server.id.clone();
    let test_id = server.id.clone();
    let status_badge = status.badge();
    let status_class = if status.needs_attention {
        "status-badge warn"
    } else if status.oauth_connected || status.signed_in {
        "status-badge ok"
    } else {
        "status-badge"
    };
    let test_ok = result.as_ref().is_some_and(|test| test.ok);
    let test_badge = result.as_ref().map(|test| {
        if test.ok {
            if test.tool_count == 1 {
                "1 tool".to_owned()
            } else {
                format!("{} tools", test.tool_count)
            }
        } else {
            "test failed".to_owned()
        }
    });
    let test_detail = result
        .as_ref()
        .map(|test| test.detail.clone())
        .unwrap_or_default();
    let show_sign_out = status.oauth_connected || status.signed_in;
    let summary = kling_summary_line(&status);

    rsx! {
        div { class: "mcp-row",
            div { class: "mcp-row-head",
                span { class: "mcp-name", "{server.name}" }
                span { class: "mcp-tag", "Kling AI" }
                span { class: "mcp-tag", "stdio" }
                span { class: "mcp-tag scope", "Global" }
                span { class: "{status_class}", "{status_badge}" }
                if let Some(text) = test_badge {
                    span {
                        class: if test_ok { "status-badge ok" } else { "status-badge warn" },
                        "{text}"
                    }
                }
            }
            p { class: "mcp-detail", "{summary}" }
            div { class: "mcp-row-actions",
                label { class: "mcp-toggle",
                    input {
                        r#type: "checkbox",
                        checked: enabled,
                        onchange: move |event| bridge::send_body(ClientBody::ToggleMcpServer {
                            id: toggle_id.clone(),
                            enabled: event.checked(),
                        }),
                    }
                    if enabled { "Enabled" } else { "Disabled" }
                }
                if !status.oauth_connected {
                    button {
                        class: "btn primary",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ConnectKlingOAuth),
                        "Connect Kling MCP"
                    }
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::OpenKling),
                    "Open Kling"
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::RefreshKling),
                    "Refresh"
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::TestMcpServer {
                        id: test_id.clone(),
                    }),
                    "Test"
                }
                if status.captured_routes > 0 {
                    button {
                        class: "btn",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::ExportKlingTrace),
                        "Save trace ({status.captured_routes})"
                    }
                }
                if show_sign_out {
                    if signing_out() {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| cancel_sign_out.call(()),
                            "Keep"
                        }
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| {
                                cancel_sign_out.call(());
                                bridge::send_body(ClientBody::SignOutKling);
                            },
                            "Confirm sign out"
                        }
                    } else {
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| signing_out.set(true),
                            "Sign out…"
                        }
                    }
                }
            }
            if !test_detail.is_empty() && !test_ok {
                p { class: "mcp-detail", "{test_detail}" }
            }
        }
    }
}

fn kling_summary_line(status: &KlingStatus) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !status.plan.is_empty() {
        parts.push(status.plan.clone());
    }
    if !status.quota_summary.is_empty() {
        parts.push(status.quota_summary.clone());
    } else if let Some(credits) = status.credits_remaining {
        parts.push(format!("{credits} credits remaining"));
    }
    if !status.account_label.is_empty() {
        parts.push(status.account_label.clone());
    }
    if status.captured_routes > 0 {
        let noun = if status.captured_routes == 1 {
            "route"
        } else {
            "routes"
        };
        parts.push(format!("{} {noun} captured", status.captured_routes));
    }
    if parts.is_empty() {
        if !status.detail.is_empty() {
            status.detail.clone()
        } else {
            "Connect official Kling MCP (OAuth) for video, image & audio generation with consumer credits and always-ask approval."
                .to_owned()
        }
    } else {
        parts.join(" · ")
    }
}

/// Built-in Orchestrator V3 (`mesa-agents`) delegation row.
#[component]
fn AgentsMcpRow(
    server: McpServerConfig,
    orchestrator_on: bool,
    result: Option<McpTestResult>,
) -> Element {
    let enabled = server.enabled;
    let toggle_id = server.id.clone();
    let test_id = server.id.clone();
    let status_class = if enabled && orchestrator_on {
        "status-badge ok"
    } else {
        "status-badge"
    };
    let status_label = if !enabled {
        "Disabled"
    } else if orchestrator_on {
        "Active in Orchestrator"
    } else {
        "Standby (Single mode)"
    };
    let test_ok = result.as_ref().is_some_and(|test| test.ok);
    let test_badge = result.as_ref().map(|test| {
        if test.ok {
            format!("{} tools", test.tool_count)
        } else {
            "test failed".to_owned()
        }
    });
    let test_detail = result
        .as_ref()
        .map(|test| test.detail.clone())
        .unwrap_or_default();

    rsx! {
        div { class: "mcp-row",
            div { class: "mcp-row-head",
                div { class: "mcp-row-title",
                    span { class: "mcp-name", "Orchestrator V3 (mesa-agents)" }
                    span { class: "{status_class}", "{status_label}" }
                    if let Some(badge) = test_badge {
                        span {
                            class: if test_ok { "status-badge ok" } else { "status-badge warn" },
                            "{badge}"
                        }
                    }
                }
                label { class: "mcp-toggle",
                    input {
                        r#type: "checkbox",
                        checked: enabled,
                        onchange: move |_| {
                            bridge::send_body(ClientBody::ToggleMcpServer {
                                id: toggle_id.clone(),
                                enabled: !enabled,
                            });
                        },
                    }
                    if enabled { "Enabled" } else { "Disabled" }
                }
            }
            p { class: "mcp-sub",
                "Only injected when Orchestrator mode is selected in Select Model. Lets your Lead model delegate parallel research, role pipelines, or Table debates on demand."
            }
            if !test_detail.is_empty() {
                p { class: if test_ok { "mcp-sub" } else { "field-warn" }, "{test_detail}" }
            }
            div { class: "mcp-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::TestMcpServer {
                            id: test_id.clone(),
                        });
                    },
                    "Test"
                }
            }
        }
    }
}

/// Built-in Reddit, X and YouTube research row backed by an isolated WebView profile.
#[component]
fn WebResearchMcpRow(
    site: String,
    label: String,
    server: McpServerConfig,
    status: WebAccountStatus,
    result: Option<McpTestResult>,
) -> Element {
    let mut signing_out = use_signal(|| false);
    let cancel_sign_out = use_callback(move |()| signing_out.set(false));
    use_back_layer(signing_out(), cancel_sign_out);
    let enabled = server.enabled;
    let toggle_id = server.id.clone();
    let test_id = server.id.clone();
    let open_site = site.clone();
    let refresh_site = site.clone();
    let sign_out_site = site.clone();
    let guest_ready = site == "youtube";
    let status_badge = status.badge();
    let status_class = if status.needs_attention {
        "status-badge warn"
    } else if status.signed_in || guest_ready {
        "status-badge ok"
    } else {
        "status-badge"
    };
    let test_ok = result.as_ref().is_some_and(|test| test.ok);
    let test_badge = result.as_ref().map(|test| {
        if test.ok {
            if test.tool_count == 1 {
                "1 tool".to_owned()
            } else {
                format!("{} tools", test.tool_count)
            }
        } else {
            "test failed".to_owned()
        }
    });
    let test_detail = result
        .as_ref()
        .map(|test| test.detail.clone())
        .unwrap_or_default();
    let open_label = if status.signed_in || (guest_ready && !status.needs_attention) {
        format!("Open {label}")
    } else {
        "Sign in".to_owned()
    };
    let open_class = if status.signed_in || (guest_ready && !status.needs_attention) {
        "btn"
    } else {
        "btn primary"
    };
    let summary = web_research_summary(&site, &status);

    rsx! {
        div { class: "mcp-row",
            div { class: "mcp-row-head",
                span { class: "mcp-name", "{server.name}" }
                span { class: "mcp-tag", "{label}" }
                span { class: "mcp-tag", "stdio" }
                span { class: "mcp-tag scope", "Global" }
                span { class: "{status_class}", "{status_badge}" }
                if let Some(text) = test_badge {
                    span {
                        class: if test_ok { "status-badge ok" } else { "status-badge warn" },
                        "{text}"
                    }
                }
            }
            p { class: "mcp-detail", "{summary}" }
            div { class: "mcp-row-actions",
                label { class: "mcp-toggle",
                    input {
                        r#type: "checkbox",
                        checked: enabled,
                        onchange: move |event| bridge::send_body(ClientBody::ToggleMcpServer {
                            id: toggle_id.clone(),
                            enabled: event.checked(),
                        }),
                    }
                    if enabled { "Enabled" } else { "Disabled" }
                }
                button {
                    class: "{open_class}",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::OpenWebMcp {
                        site: open_site.clone(),
                    }),
                    "{open_label}"
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::RefreshWebMcp {
                        site: refresh_site.clone(),
                    }),
                    "Refresh"
                }
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::TestMcpServer {
                        id: test_id.clone(),
                    }),
                    "Test"
                }
                if status.signed_in {
                    if signing_out() {
                        button {
                            class: "btn",
                            r#type: "button",
                            onclick: move |_| cancel_sign_out.call(()),
                            "Keep"
                        }
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| {
                                cancel_sign_out.call(());
                                bridge::send_body(ClientBody::SignOutWebMcp {
                                    site: sign_out_site.clone(),
                                });
                            },
                            "Confirm sign out"
                        }
                    } else {
                        button {
                            class: "btn danger",
                            r#type: "button",
                            onclick: move |_| signing_out.set(true),
                            "Sign out…"
                        }
                    }
                }
            }
            if !test_detail.is_empty() && !test_ok {
                p { class: "mcp-detail", "{test_detail}" }
            }
        }
    }
}

fn web_research_summary(site: &str, status: &WebAccountStatus) -> String {
    if !status.detail.is_empty() {
        return status.detail.clone();
    }
    let fallback = match site {
        "reddit" => "Search subreddits, posts, comment trees and user history via Reddit WebView.",
        "x" => "Search X posts, threads, replies and profiles via your signed-in X WebView.",
        "youtube" => "Search videos, metadata, comments and transcripts (guest or signed in).",
        _ => "Isolated WebView research MCP.",
    };
    fallback.to_owned()
}

/// A separate page keeps the server form and its password fields out of the list.
///
/// Defaults to URL mode with Global scope so pasting an MCP or Hugging Face Space link is enough.
#[component]
fn McpAddForm(
    projects: Vec<ProjectSummary>,
    existing_names: Vec<String>,
    open: Signal<bool>,
) -> Element {
    let mut form = use_signal(McpFormState::default);
    let transport = form.read().transport;
    let scope = form.read().scope.clone();
    let choices = projects;

    rsx! {
        div { class: "menu-group mcp-add",
            div { class: "mcp-form",
                Segmented {
                    options: vec!["URL".to_owned(), "Command".to_owned()],
                    selected: usize::from(transport == McpTransport::Stdio),
                    label: "Transport".to_owned(),
                    on_select: move |index| {
                        let next = if index == 0 {
                            McpTransport::Http
                        } else {
                            McpTransport::Stdio
                        };
                        let mut state = form.write();
                        state.transport = next;
                        state.warning = None;
                    },
                }
                if transport == McpTransport::Http {
                    HttpFields { form }
                } else {
                    StdioFields { form }
                }
                label { class: "field",
                    span { "Scope" }
                    select {
                        value: "{scope}",
                        onchange: move |event| form.write().scope = event.value(),
                        option { value: "", "Global" }
                        for project in choices {
                            option {
                                value: "{project.id}",
                                selected: scope.as_str() == project.id.as_str(),
                                "{project.name}"
                            }
                        }
                    }
                }
                FormFooter { form, open, existing_names }
            }
        }
    }
}

/// Stdio-only name, command and argument fields plus env rows.
#[component]
fn StdioFields(mut form: Signal<McpFormState>) -> Element {
    let name = form.read().name.clone();
    let command = form.read().command.clone();
    let args = form.read().args.clone();
    rsx! {
        label { class: "field",
            span { "Name" }
            input {
                r#type: "text",
                placeholder: "filesystem",
                value: "{name}",
                oninput: move |event| form.write().name = event.value(),
            }
        }
        label { class: "field",
            span { "Command" }
            input {
                r#type: "text",
                placeholder: "/usr/local/bin/node",
                value: "{command}",
                oninput: move |event| form.write().command = event.value(),
            }
        }
        label { class: "field",
            span { "Arguments" }
            input {
                r#type: "text",
                placeholder: "-y server-filesystem",
                value: "{args}",
                oninput: move |event| form.write().args = event.value(),
            }
        }
        EntriesEditor { form, kind: EntryKind::Env }
    }
}

/// URL-first fields: paste any MCP or Hugging Face Space link; Name is optional.
#[component]
fn HttpFields(mut form: Signal<McpFormState>) -> Element {
    let url = form.read().url.clone();
    let name = form.read().name.clone();
    let resolved = normalize_url(&url);
    let show_resolved = !resolved.is_empty() && resolved != url.trim();
    let suggested = suggest_name(&url);
    let name_placeholder = if suggested.is_empty() {
        "Auto from URL".to_owned()
    } else {
        suggested
    };
    rsx! {
        label { class: "field",
            span { "URL" }
            input {
                r#type: "url",
                placeholder: "https://... or Hugging Face Space link",
                value: "{url}",
                oninput: move |event| {
                    let mut state = form.write();
                    state.url = event.value();
                    state.warning = None;
                },
            }
        }
        if show_resolved {
            p { class: "mcp-detail", "→ {resolved}" }
        }
        label { class: "field",
            span { "Name (optional)" }
            input {
                r#type: "text",
                placeholder: "{name_placeholder}",
                value: "{name}",
                oninput: move |event| form.write().name = event.value(),
            }
        }
        EntriesEditor { form, kind: EntryKind::Headers }
    }
}

/// Warning plus the Save/Cancel actions.
#[component]
fn FormFooter(
    mut form: Signal<McpFormState>,
    mut open: Signal<bool>,
    existing_names: Vec<String>,
) -> Element {
    let warning = form.read().warning.clone();
    rsx! {
        if let Some(text) = warning {
            p { class: "field-warn", "{text}" }
        }
        div { class: "mcp-row-actions",
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| save_form(form, open, &existing_names),
                "Save server"
            }
            button {
                class: "btn ghost",
                r#type: "button",
                onclick: move |_| {
                    form.write().reset();
                    open.set(false);
                },
                "Cancel"
            }
        }
    }
}

fn save_form(mut form: Signal<McpFormState>, mut open: Signal<bool>, existing_names: &[String]) {
    let state = form.read().clone();
    match build_server(&state, existing_names) {
        Ok(server) => {
            bridge::send_body(ClientBody::SaveMcpServer { server });
            form.write().reset();
            open.set(false);
        }
        Err(text) => form.write().warning = Some(text),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Env,
    Headers,
}

/// Env/header rows with the optional AndroidKeyStore password toggle.
#[component]
fn EntriesEditor(form: Signal<McpFormState>, kind: EntryKind) -> Element {
    let rows = match kind {
        EntryKind::Env => form.read().env.clone(),
        EntryKind::Headers => form.read().headers.clone(),
    };
    let title = match kind {
        EntryKind::Env => "Environment",
        EntryKind::Headers => "Headers",
    };
    rsx! {
        div { class: "mcp-entries",
            div { class: "mcp-entries-head",
                span { class: "menu-group-title", "{title}" }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| push_entry(form, kind),
                    "+ Row"
                }
            }
            for (index, row) in rows.into_iter().enumerate() {
                div { key: "{index}", class: "mcp-entry",
                    input {
                        r#type: "text",
                        placeholder: "KEY",
                        value: "{row.key}",
                        oninput: move |event| set_entry(form, kind, index, |entry| {
                            entry.key = event.value();
                        }),
                    }
                    input {
                        r#type: if row.secret { "password" } else { "text" },
                        placeholder: "value",
                        value: "{row.value}",
                        oninput: move |event| set_entry(form, kind, index, |entry| {
                            entry.value = event.value();
                        }),
                    }
                    label { class: "mcp-toggle",
                        input {
                            r#type: "checkbox",
                            checked: row.secret,
                            onchange: move |event| set_entry(form, kind, index, |entry| {
                                entry.secret = event.checked();
                            }),
                        }
                        "Keystore"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: move |_| remove_entry(form, kind, index),
                        Icon { name: IconName::Close, size: 16 }
                    }
                }
            }
        }
    }
}

fn push_entry(mut form: Signal<McpFormState>, kind: EntryKind) {
    let mut state = form.write();
    match kind {
        EntryKind::Env => state.env.push(DraftEntry::default()),
        EntryKind::Headers => state.headers.push(DraftEntry::default()),
    }
}

fn set_entry(
    mut form: Signal<McpFormState>,
    kind: EntryKind,
    index: usize,
    update: impl FnOnce(&mut DraftEntry),
) {
    let mut state = form.write();
    let entry = match kind {
        EntryKind::Env => state.env.get_mut(index),
        EntryKind::Headers => state.headers.get_mut(index),
    };
    if let Some(entry) = entry {
        update(entry);
    }
}

fn remove_entry(mut form: Signal<McpFormState>, kind: EntryKind, index: usize) {
    let mut state = form.write();
    match kind {
        EntryKind::Env => {
            if index < state.env.len() {
                state.env.remove(index);
            }
        }
        EntryKind::Headers => {
            if index < state.headers.len() {
                state.headers.remove(index);
            }
        }
    }
}

/// Editable form state; never persisted and cleared after Save.
#[derive(Clone, PartialEq, Eq)]
struct McpFormState {
    name: String,
    transport: McpTransport,
    command: String,
    args: String,
    url: String,
    scope: String,
    env: Vec<DraftEntry>,
    headers: Vec<DraftEntry>,
    warning: Option<String>,
}

impl Default for McpFormState {
    fn default() -> Self {
        Self {
            name: String::new(),
            transport: McpTransport::Http,
            command: String::new(),
            args: String::new(),
            url: String::new(),
            scope: String::new(),
            env: Vec::new(),
            headers: Vec::new(),
            warning: None,
        }
    }
}

impl McpFormState {
    /// Clear typed values, entries, warnings and any secret still in the form.
    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct DraftEntry {
    key: String,
    value: String,
    secret: bool,
}

fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    Some(&value[prefix.len()..])
}

/// Parse `huggingface.co/spaces/<owner>/<space>` (or `hf.co/spaces/...`) into `(owner, space)`.
fn hf_space_parts(raw: &str) -> Option<(&str, &str)> {
    let without_scheme = strip_prefix_ci(raw, "https://")
        .or_else(|| strip_prefix_ci(raw, "http://"))
        .unwrap_or(raw);
    let without_www = strip_prefix_ci(without_scheme, "www.").unwrap_or(without_scheme);
    let rest = strip_prefix_ci(without_www, "huggingface.co/spaces/")
        .or_else(|| strip_prefix_ci(without_www, "hf.co/spaces/"))?;
    let mut parts = rest.split(['/', '?', '#']).filter(|p| !p.is_empty());
    let owner = parts.next()?;
    let space = parts.next()?;
    Some((owner, space))
}

/// Convert a Hugging Face owner or space name to the subdomain format used by `*.hf.space`.
fn hf_slug(raw: &str) -> String {
    raw.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// Turn a pasted URL (including Hugging Face Space links) into a ready MCP HTTP URL.
fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((owner, space)) = hf_space_parts(trimmed) {
        let owner = hf_slug(owner);
        let space = hf_slug(space);
        return format!("https://{owner}-{space}.hf.space/gradio_api/mcp/");
    }
    let with_scheme = if let Some(rest) = strip_prefix_ci(trimmed, "https://") {
        format!("https://{rest}")
    } else if let Some(rest) = strip_prefix_ci(trimmed, "http://") {
        format!("http://{rest}")
    } else if trimmed.contains("://") {
        return trimmed.to_owned();
    } else if !trimmed.chars().any(char::is_whitespace) && trimmed.contains('.') {
        format!("https://{trimmed}")
    } else {
        return trimmed.to_owned();
    };
    let rest = with_scheme
        .strip_prefix("https://")
        .or_else(|| with_scheme.strip_prefix("http://"))
        .unwrap_or("");
    let clean = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = clean.split_once('/').unwrap_or((clean, ""));
    let host_lower = host.to_ascii_lowercase();
    // A bare `*.hf.space` root link points to the Gradio app; add its native MCP path.
    if host_lower.ends_with(".hf.space") && path.trim_matches('/').is_empty() {
        return format!("https://{host_lower}/gradio_api/mcp/");
    }
    with_scheme
}

fn valid_http_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !url.chars().any(char::is_whitespace)
}

/// Clean short name derived from a pasted URL when the user leaves Name blank.
fn suggest_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((_, space)) = hf_space_parts(trimmed) {
        let name = clean_name(space);
        if !name.is_empty() {
            return name;
        }
    }
    let normalized = normalize_url(trimmed);
    let Some(rest) = normalized
        .strip_prefix("https://")
        .or_else(|| normalized.strip_prefix("http://"))
    else {
        return String::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.split('@').next_back().unwrap_or("");
    let host = host_port.split(':').next().unwrap_or("");
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host.is_empty() {
        return String::new();
    }
    if host == "localhost" || host.chars().all(|ch| ch.is_ascii_digit() || ch == '.') {
        return "local-mcp".to_owned();
    }
    if let Some(sub) = host.strip_suffix(".hf.space") {
        return clean_name(sub);
    }
    let base = host.rsplit_once('.').map_or(host, |(left, _)| left);
    clean_name(base)
}

fn clean_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(40).collect()
}

fn name_exists(existing_names: &[String], candidate: &str) -> bool {
    existing_names
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(candidate))
}

/// Ensure an auto-generated server name never collides with an existing row.
fn unique_name(base: &str, existing_names: &[String]) -> String {
    let base = if base.is_empty() { "mcp-server" } else { base };
    if !name_exists(existing_names, base) {
        return base.to_owned();
    }
    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if !name_exists(existing_names, &candidate) {
            return candidate;
        }
    }
    format!("{base}-new")
}

/// Validate the form and build the wire row; secret rows go to the vault first.
fn build_server(
    state: &McpFormState,
    existing_names: &[String],
) -> Result<McpServerConfig, String> {
    let command = state.command.trim().to_owned();
    let url = normalize_url(&state.url);
    let typed_name = state.name.trim();
    let name = match state.transport {
        McpTransport::Http => {
            if !valid_http_url(&url) {
                return Err("Paste an http(s) URL.".to_owned());
            }
            if typed_name.is_empty() {
                unique_name(&suggest_name(&state.url), existing_names)
            } else if name_exists(existing_names, typed_name) {
                return Err(format!("'{typed_name}' already exists."));
            } else {
                typed_name.to_owned()
            }
        }
        McpTransport::Stdio => {
            if typed_name.is_empty() {
                return Err("Name is required.".to_owned());
            }
            if name_exists(existing_names, typed_name) {
                return Err(format!("'{typed_name}' already exists."));
            }
            if command.is_empty() {
                return Err("A stdio server needs a command.".to_owned());
            }
            typed_name.to_owned()
        }
    };
    let (env, headers) = match state.transport {
        McpTransport::Stdio => (build_entries(&state.env, &name), Vec::new()),
        McpTransport::Http => (Vec::new(), build_entries(&state.headers, &name)),
    };
    Ok(McpServerConfig {
        id: String::new(),
        name,
        transport: state.transport,
        command: if state.transport == McpTransport::Stdio {
            command
        } else {
            String::new()
        },
        args: if state.transport == McpTransport::Stdio {
            split_args(&state.args)
        } else {
            Vec::new()
        },
        url: if state.transport == McpTransport::Http {
            url
        } else {
            String::new()
        },
        env,
        headers,
        enabled: true,
        builtin: false,
        project_id: Some(state.scope.trim().to_owned()).filter(|scope| !scope.is_empty()),
    })
}

/// Send each secret straight to the vault and keep only its slot on the row.
fn build_entries(rows: &[DraftEntry], server_name: &str) -> Vec<McpEnvEntry> {
    let mut entries = Vec::new();
    for row in rows {
        let key = row.key.trim();
        if key.is_empty() {
            continue;
        }
        if row.secret {
            let value = row.value.trim();
            if value.is_empty() {
                continue;
            }
            let slot = secret_slot(server_name, key);
            bridge::send_body(ClientBody::SetMcpSecret {
                slot: slot.clone(),
                value: value.to_owned(),
            });
            entries.push(McpEnvEntry {
                key: key.to_owned(),
                value: String::new(),
                secret_slot: Some(slot),
                has_secret: true,
            });
        } else {
            entries.push(McpEnvEntry {
                key: key.to_owned(),
                value: row.value.clone(),
                secret_slot: None,
                has_secret: false,
            });
        }
    }
    entries
}

/// Stable `mcp_secret:` slot from the server name and env/header key.
fn secret_slot(server_name: &str, key: &str) -> String {
    let joined = format!("{}_{}", slug(server_name), slug(key));
    let bounded: String = joined.chars().take(64).collect();
    let suffix = bounded.trim_matches('_');
    if suffix.is_empty() {
        return "mcp_secret:value".to_owned();
    }
    format!("mcp_secret:{suffix}")
}

fn slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_owned()
}

/// Quote-aware argument splitting, so `--name "two words"` stays one arg.
fn split_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            continue;
        }
        if ch.is_whitespace() {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

fn scope_label(server: &McpServerConfig, project_names: &HashMap<String, String>) -> String {
    match server.project_id.as_deref() {
        Some(id) => project_names
            .get(id)
            .cloned()
            .unwrap_or_else(|| "Project".to_owned()),
        None => "Global".to_owned(),
    }
}

fn placeholder_pilot() -> McpServerConfig {
    McpServerConfig {
        id: "builtin-mesa-pilot".to_owned(),
        name: "mesa-pilot".to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/local/bin/mesa-pilot".to_owned(),
        builtin: true,
        enabled: false,
        ..McpServerConfig::default()
    }
}

fn placeholder_kling() -> McpServerConfig {
    McpServerConfig {
        id: KLING_SERVER_ID.to_owned(),
        name: "mesa-kling".to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/local/bin/mesa-pilot".to_owned(),
        args: vec!["kling".to_owned()],
        builtin: true,
        enabled: false,
        ..McpServerConfig::default()
    }
}

fn placeholder_agents() -> McpServerConfig {
    McpServerConfig {
        id: AGENTS_SERVER_ID.to_owned(),
        name: "mesa-agents".to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/local/bin/mesa-pilot".to_owned(),
        args: vec!["agents".to_owned()],
        builtin: true,
        enabled: true,
        ..McpServerConfig::default()
    }
}

fn placeholder_web_mcp(id: &str, name: &str, arg: &str) -> McpServerConfig {
    McpServerConfig {
        id: id.to_owned(),
        name: name.to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/local/bin/mesa-pilot".to_owned(),
        args: vec![arg.to_owned()],
        builtin: true,
        enabled: false,
        ..McpServerConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{is_mcp_secret_id, McpTransport};

    use super::{
        build_server, normalize_url, secret_slot, split_args, suggest_name, unique_name,
        McpFormState,
    };

    #[test]
    fn secret_slots_are_valid_and_bounded() {
        let slot = secret_slot("Repo Tools!", "API Token");
        assert_eq!(slot, "mcp_secret:repo_tools_api_token");
        assert!(is_mcp_secret_id(&slot));
        let long = secret_slot(&"x".repeat(120), "key");
        assert!(is_mcp_secret_id(&long));
        assert_eq!(long.len(), "mcp_secret:".len() + 64);
        assert_eq!(secret_slot("", "!!!"), "mcp_secret:value");
    }

    #[test]
    fn args_keep_quoted_groups() {
        assert_eq!(
            split_args(" -y  server \"two words\" 'x y'  "),
            vec![
                "-y".to_owned(),
                "server".to_owned(),
                "two words".to_owned(),
                "x y".to_owned(),
            ]
        );
        assert!(split_args("   ").is_empty());
        assert_eq!(split_args(r#"a\ b"#), vec!["a b".to_owned()]);
    }

    #[test]
    fn urls_and_hf_space_links_normalize_cleanly() {
        assert_eq!(
            normalize_url("https://huggingface.co/spaces/hugging-apps/trellis-2-turbo"),
            "https://hugging-apps-trellis-2-turbo.hf.space/gradio_api/mcp/"
        );
        assert_eq!(
            normalize_url("https://hf.co/spaces/hugging-apps/trellis-2-turbo"),
            "https://hugging-apps-trellis-2-turbo.hf.space/gradio_api/mcp/"
        );
        assert_eq!(
            normalize_url("huggingface.co/spaces/Prabhu007K/Hunyuan3D-2.1-Demo?tab=app"),
            "https://prabhu007k-hunyuan3d-2-1-demo.hf.space/gradio_api/mcp/"
        );
        assert_eq!(
            normalize_url("https://hugging-apps-trellis-2-turbo.hf.space/?__theme=dark"),
            "https://hugging-apps-trellis-2-turbo.hf.space/gradio_api/mcp/"
        );
        assert_eq!(
            normalize_url("https://hugging-apps-trellis-2-turbo.hf.space/gradio_api/mcp/sse"),
            "https://hugging-apps-trellis-2-turbo.hf.space/gradio_api/mcp/sse"
        );
        assert_eq!(
            normalize_url("HTTPS://trellis2.app/api/mcp"),
            "https://trellis2.app/api/mcp"
        );
        assert_eq!(
            normalize_url("trellis2.app/api/mcp"),
            "https://trellis2.app/api/mcp"
        );
        assert_eq!(
            normalize_url("http://127.0.0.1:8080/mcp"),
            "http://127.0.0.1:8080/mcp"
        );
    }

    #[test]
    fn url_only_server_derives_global_unique_name() {
        let mut form = McpFormState::default();
        assert_eq!(form.transport, McpTransport::Http);
        assert!(form.scope.is_empty());
        assert!(build_server(&form, &[]).is_err());
        form.url = "https://".to_owned();
        assert!(build_server(&form, &[]).is_err());
        form.url = "https://huggingface.co/spaces/hugging-apps/trellis-2-turbo".to_owned();
        let first = build_server(&form, &[]).unwrap();
        assert_eq!(first.name, "trellis-2-turbo");
        assert_eq!(
            first.url,
            "https://hugging-apps-trellis-2-turbo.hf.space/gradio_api/mcp/"
        );
        assert_eq!(first.project_id, None);
        let second = build_server(&form, &[first.name]).unwrap();
        assert_eq!(second.name, "trellis-2-turbo-2");
        assert_eq!(suggest_name("https://trellis2.app/api/mcp"), "trellis2");
        assert_eq!(suggest_name("http://127.0.0.1:8080/mcp"), "local-mcp");
        assert_eq!(unique_name("", &[]), "mcp-server");

        form.transport = McpTransport::Stdio;
        assert!(build_server(&form, &[]).is_err());
    }
}
