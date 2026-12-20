//! MCP Servers sheet: built-in `mesa-pilot`, registry rows and the add form.
//!
//! Secret values live only in the local password inputs until Save, are sent
//! straight to the native vault, and are never stored in this crate or echoed
//! back by a snapshot (`has_secret` is the only presence signal).

use std::collections::HashMap;

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, McpEnvEntry, McpServerConfig, McpTestResult, McpTransport, ProjectSummary,
    ShizukuStatus,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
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
    let projects = app.read().projects.clone();
    let active_project = app.read().active_project_id.clone();
    let notice = app.read().notice.clone();
    let mcp_notice = notice.filter(|notice| notice.scope == "mcp");
    let project_names: HashMap<String, String> = projects
        .iter()
        .map(|project| (project.id.clone(), project.name.clone()))
        .collect();
    let existing_names: Vec<String> = servers.iter().map(|row| row.name.clone()).collect();
    let pilot = servers
        .iter()
        .find(|row| row.builtin)
        .cloned()
        .unwrap_or_else(placeholder_pilot);
    let pilot_test = tests.get(&pilot.id).cloned();
    let rows: Vec<_> = servers
        .iter()
        .filter(|row| !row.builtin)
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
                    "Mesa keeps secret environment variables and headers in AndroidKeyStore and supplies them when syncing enabled servers."
                }
                if let Some(mcp_notice) = mcp_notice {
                    p {
                        class: if mcp_notice.ok { "status-badge ok" } else { "field-warn" },
                        "{mcp_notice.text}"
                    }
                }
                if creating() {
                    McpAddForm { active_project, projects, existing_names, open: creating }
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
            format!("{} tools", test.tool_count)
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

/// A separate page keeps the server form and its password fields out of the list.
#[component]
fn McpAddForm(
    active_project: Option<String>,
    projects: Vec<ProjectSummary>,
    existing_names: Vec<String>,
    open: Signal<bool>,
) -> Element {
    let mut form = use_signal({
        let scope = active_project.unwrap_or_default();
        move || McpFormState {
            scope,
            ..McpFormState::default()
        }
    });
    let transport = form.read().transport;
    let transport_label = transport.as_str();
    let name = form.read().name.clone();
    let scope = form.read().scope.clone();
    let choices = projects;

    rsx! {
        div { class: "menu-group mcp-add",
            div { class: "mcp-form",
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
                    span { "Transport" }
                    select {
                        value: "{transport_label}",
                        onchange: move |event| {
                            form.write().transport =
                                McpTransport::parse(&event.value()).unwrap_or_default();
                        },
                        option { value: "stdio", "stdio" }
                        option { value: "http", "http" }
                    }
                }
                if transport == McpTransport::Stdio {
                    StdioFields { form }
                } else {
                    HttpFields { form }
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

/// Stdio-only command and argument fields plus env rows.
#[component]
fn StdioFields(mut form: Signal<McpFormState>) -> Element {
    let command = form.read().command.clone();
    let args = form.read().args.clone();
    rsx! {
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

/// HTTP-only URL field plus header rows.
#[component]
fn HttpFields(mut form: Signal<McpFormState>) -> Element {
    let url = form.read().url.clone();
    rsx! {
        label { class: "field",
            span { "URL" }
            input {
                r#type: "url",
                placeholder: "https://mcp.example.test/rpc",
                value: "{url}",
                oninput: move |event| form.write().url = event.value(),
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
#[derive(Clone, Default, PartialEq, Eq)]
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

impl McpFormState {
    /// Clear typed values, entries, warnings and any secret still in the form.
    fn reset(&mut self) {
        self.name.clear();
        self.command.clear();
        self.args.clear();
        self.url.clear();
        self.env.clear();
        self.headers.clear();
        self.warning = None;
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct DraftEntry {
    key: String,
    value: String,
    secret: bool,
}

/// Validate the form and build the wire row; secret rows go to the vault first.
fn build_server(
    state: &McpFormState,
    existing_names: &[String],
) -> Result<McpServerConfig, String> {
    let name = state.name.trim().to_owned();
    if name.is_empty() {
        return Err("Name is required.".to_owned());
    }
    if existing_names
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&name))
    {
        return Err(format!("'{name}' already exists."));
    }
    let command = state.command.trim().to_owned();
    let url = state.url.trim().to_owned();
    let (env, headers) = match state.transport {
        McpTransport::Stdio => {
            if command.is_empty() {
                return Err("A stdio server needs a command.".to_owned());
            }
            (build_entries(&state.env, &name), Vec::new())
        }
        McpTransport::Http => {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err("An HTTP server needs an http(s) URL.".to_owned());
            }
            (Vec::new(), build_entries(&state.headers, &name))
        }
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

#[cfg(test)]
mod tests {
    use mesa_proto::is_mcp_secret_id;

    use super::{secret_slot, split_args};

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
}
