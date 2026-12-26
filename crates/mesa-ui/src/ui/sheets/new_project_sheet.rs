//! Unified `+ New project` sheet: compact menu matching the five creation
//! paths (Quick project, New project, Import ZIP, Clone Git URL, GitHub).

use dioxus::prelude::*;
use mesa_proto::{ClientBody, GitHubDeviceFlow, GitHubRepo};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{Group, Row, RowEnd};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::{use_back_layer, View};
use crate::ui::shell::overlay::Overlay;

const TEMPLATES: [&str; 4] = ["Blank", "Rust", "Android", "Web"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum NewProjectPage {
    Menu,
    Template,
    CloneUrl,
    GitHub,
}

/// The five creation paths: clean list first, tapping opens the chosen form.
#[component]
pub fn NewProjectSheet(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
) -> Element {
    let mut page = use_signal(|| NewProjectPage::Menu);
    // Android Back from a sub-page returns to the creation menu.
    let back_to_menu = use_callback(move |()| page.set(NewProjectPage::Menu));
    use_back_layer(page() != NewProjectPage::Menu, back_to_menu);
    let name = use_signal(String::new);
    let template = use_signal(|| "Blank".to_owned());
    let url = use_signal(String::new);
    let search = use_signal(String::new);
    let pat = use_signal(String::new);
    let (connected, username, repos, github_error, device_flow, flow_available) = {
        let snapshot = app.read();
        (
            snapshot.has_git_pat || !snapshot.github_username.is_empty(),
            snapshot.github_username.clone(),
            snapshot.github_repos.clone(),
            snapshot.github_error.clone(),
            snapshot.github_device_flow.clone(),
            snapshot.github_device_flow_available,
        )
    };
    let current = page();
    let title = match current {
        NewProjectPage::Menu | NewProjectPage::Template => "New project",
        NewProjectPage::CloneUrl => "Clone Git URL",
        NewProjectPage::GitHub => "GitHub",
    };
    let gh_badge = if connected && !username.is_empty() {
        format!("@{username}")
    } else {
        String::new()
    };

    rsx! {
        Sheet {
            title: title.to_owned(),
            on_close: move |_| {
                if page() == NewProjectPage::Menu {
                    overlay.set(Overlay::None);
                } else {
                    page.set(NewProjectPage::Menu);
                }
            },
            match current {
                NewProjectPage::Menu => rsx! {
                    NewProjectMenu { page, overlay, view, connected, gh_badge }
                },
                NewProjectPage::Template => rsx! {
                    TemplateSection { name, template, overlay, view }
                },
                NewProjectPage::CloneUrl => rsx! {
                    CloneUrlSection { url, overlay, view }
                },
                NewProjectPage::GitHub => rsx! {
                    GitHubSection {
                        overlay,
                        view,
                        connected,
                        username,
                        repos,
                        error: github_error,
                        device_flow,
                        device_flow_available: flow_available,
                        search,
                        pat,
                    }
                },
            }
        }
    }
}

#[component]
fn NewProjectMenu(
    mut page: Signal<NewProjectPage>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
    connected: bool,
    gh_badge: String,
) -> Element {
    rsx! {
        div { class: "kit-page",
            Group {
                Row {
                    label: "Quick project".to_owned(),
                    sub: "Start a scratch workspace".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| {
                        bridge::send_body(ClientBody::CreateQuickProject);
                        close_to_chat(&mut overlay, &mut view);
                    },
                }
                Row {
                    label: "New project".to_owned(),
                    sub: "Blank or starter template".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| page.set(NewProjectPage::Template),
                }
                Row {
                    label: "Import ZIP".to_owned(),
                    sub: "Extract a local archive".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| {
                        bridge::send_body(ClientBody::ImportProjectZip);
                        overlay.set(Overlay::None);
                    },
                }
                Row {
                    label: "Clone Git URL".to_owned(),
                    sub: "Clone a public HTTPS repository".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| page.set(NewProjectPage::CloneUrl),
                }
                Row {
                    label: "GitHub".to_owned(),
                    sub: "Browse public and private repos".to_owned(),
                    value: gh_badge,
                    end: RowEnd::Chevron,
                    on_tap: move |_| {
                        if connected {
                            bridge::send_body(ClientBody::ListGitHubRepos);
                        }
                        page.set(NewProjectPage::GitHub);
                    },
                }
            }
        }
    }
}

/// Close the sheet and land on Chat after a creation/clone action.
fn close_to_chat(overlay: &mut Signal<Overlay>, view: &mut Signal<View>) {
    overlay.set(Overlay::None);
    view.set(View::Chat);
}

/// Named project from a starter template (Blank/Rust/Android/Web).
#[component]
fn TemplateSection(
    mut name: Signal<String>,
    mut template: Signal<String>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
) -> Element {
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "New project" }
            input {
                class: "text-input",
                r#type: "text",
                placeholder: "Project name",
                value: "{name}",
                oninput: move |event| name.set(event.value()),
            }
            div { class: "level-row",
                for option in TEMPLATES {
                    button {
                        key: "{option}",
                        class: if *template.read() == option {
                            "level-pill on"
                        } else {
                            "level-pill"
                        },
                        r#type: "button",
                        onclick: move |_| template.set(option.to_owned()),
                        "{option}"
                    }
                }
            }
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| {
                    let chosen = name.read().trim().to_owned();
                    let chosen = if chosen.is_empty() {
                        "New project".to_owned()
                    } else {
                        chosen
                    };
                    bridge::send_body(ClientBody::CreateProjectTemplate {
                        name: chosen,
                        template: template.read().to_lowercase(),
                    });
                    close_to_chat(&mut overlay, &mut view);
                },
                "Create project"
            }
        }
    }
}

/// Clone a public HTTPS repository URL into a new project (full history).
#[component]
fn CloneUrlSection(
    mut url: Signal<String>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
) -> Element {
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Clone Git URL" }
            input {
                class: "text-input",
                r#type: "text",
                placeholder: "https://github.com/owner/repo.git",
                value: "{url}",
                oninput: move |event| url.set(event.value()),
            }
            div { class: "row",
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| url.set(String::new()),
                    "Cancel"
                }
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| {
                        let target = url.read().trim().to_owned();
                        if !target.is_empty() {
                            bridge::send_body(ClientBody::CloneProjectUrl { url: target });
                            close_to_chat(&mut overlay, &mut view);
                        }
                    },
                    "Clone project"
                }
            }
            p { class: "menu-note", "Full history, current branch. HTTPS only." }
        }
    }
}

/// GitHub connect (device flow / PAT) or the searchable repository picker.
#[component]
fn GitHubSection(
    overlay: Signal<Overlay>,
    view: Signal<View>,
    connected: bool,
    username: String,
    repos: Vec<GitHubRepo>,
    error: String,
    device_flow: Option<GitHubDeviceFlow>,
    device_flow_available: bool,
    search: Signal<String>,
    pat: Signal<String>,
) -> Element {
    if connected {
        rsx! { GitHubConnected { overlay, view, username, repos, search } }
    } else {
        rsx! {
            GitHubDisconnected { error, device_flow, device_flow_available, pat }
        }
    }
}

/// Connected state: searchable repository picker with a manual refresh.
#[component]
fn GitHubConnected(
    mut overlay: Signal<Overlay>,
    view: Signal<View>,
    username: String,
    repos: Vec<GitHubRepo>,
    mut search: Signal<String>,
) -> Element {
    let query = search.read().trim().to_ascii_lowercase();
    let shown: Vec<GitHubRepo> = repos
        .iter()
        .filter(|repo| query.is_empty() || repo.full_name.to_ascii_lowercase().contains(&query))
        .cloned()
        .collect();
    let total = repos.len();
    let filtered = shown.len() != total;
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "GitHub · @{username}" }
            div { class: "row",
                span { class: "menu-note",
                    if filtered {
                        "{shown.len()} of {total} repositories"
                    } else {
                        "{total} repositories"
                    }
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ListGitHubRepos),
                    "Refresh"
                }
            }
            input {
                class: "text-input",
                r#type: "text",
                placeholder: "Search repositories",
                value: "{search}",
                oninput: move |event| search.set(event.value()),
            }
            if shown.is_empty() {
                p { class: "menu-note", "No repositories yet — tap Refresh." }
            }
            for repo in shown {
                RepoRow { repo, overlay, view }
            }
            div { class: "row",
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::SetGitPat { pat: String::new() });
                    },
                    "Disconnect"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| overlay.set(Overlay::None),
                    "Close"
                }
            }
        }
    }
}

/// Disconnected state: device-flow prompt or PAT connect options.
#[component]
fn GitHubDisconnected(
    error: String,
    device_flow: Option<GitHubDeviceFlow>,
    device_flow_available: bool,
    mut pat: Signal<String>,
) -> Element {
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "GitHub" }
            p { class: "menu-note", "Connect to clone your repositories. The token stays in the Android vault." }
            if let Some(flow) = &device_flow {
                p { class: "menu-note", "Enter code {flow.user_code} at GitHub, then wait here." }
                div { class: "row",
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: {
                            let code = flow.user_code.clone();
                            move |_| bridge::copy_text(&code)
                        },
                        "Copy code"
                    }
                    button {
                        class: "btn ghost",
                        r#type: "button",
                        onclick: {
                            let target = flow.verification_url.clone();
                            move |_| {
                                bridge::send_body(ClientBody::OpenUrl { url: target.clone() })
                            }
                        },
                        "Open Browser"
                    }
                }
            } else if device_flow_available {
                button {
                    class: "btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::StartGitHubDeviceFlow),
                    "Connect with device flow"
                }
            } else {
                p { class: "menu-note",
                    "Device flow is not enabled in this build (no registered GitHub OAuth app) — connect with a PAT below."
                }
            }
            input {
                class: "text-input",
                r#type: "password",
                placeholder: "Personal access token",
                value: "{pat}",
                oninput: move |event| pat.set(event.value()),
            }
            div { class: "row",
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| {
                        let token = pat.read().trim().to_owned();
                        if !token.is_empty() {
                            bridge::send_body(ClientBody::SetGitPat { pat: token });
                            pat.set(String::new());
                            bridge::send_body(ClientBody::ListGitHubRepos);
                        }
                    },
                    "Connect with PAT"
                }
            }
            if !error.is_empty() {
                p { class: "menu-note", "{error}" }
            }
            p { class: "menu-note", "Shared with Git in Ubuntu, the CI watcher and in-app updates." }
        }
    }
}

/// One repository row: token-safe clone of the stored-token remote.
#[component]
fn RepoRow(repo: GitHubRepo, mut overlay: Signal<Overlay>, mut view: Signal<View>) -> Element {
    let icon = if repo.private { "🔒" } else { "⌗" };
    let visibility = if repo.private { "Private" } else { "Public" };
    let full_name = repo.full_name.clone();
    let clone_url = repo.clone_url.clone();
    let branch = repo.default_branch.clone();
    rsx! {
        button {
            class: "repo-row",
            r#type: "button",
            onclick: move |_| {
                bridge::send_body(ClientBody::CloneGitHubRepo {
                    full_name: full_name.clone(),
                    clone_url: clone_url.clone(),
                    default_branch: branch.clone(),
                });
                overlay.set(Overlay::None);
                view.set(View::Chat);
            },
            span { class: "repo-icon", "{icon}" }
            span { class: "repo-text",
                span { class: "repo-name", "{repo.full_name}" }
                span { class: "repo-sub", "{visibility}, {repo.default_branch}" }
            }
        }
    }
}
