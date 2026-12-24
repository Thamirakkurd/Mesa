//! Menu tab: the one home for chats, projects, tools and settings.
//!
//! Each page in the MenuRoute stack owns its scroll position. Header and
//! Android Back pop a single page. Tapping the selected Menu tab goes home.

use dioxus::prelude::*;
use js_sys::Date;
use mesa_proto::{ClientBody, SessionSummary};

use crate::bridge;
use crate::format::relative_time;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{Group, Row, RowEnd, SwitchRow};
use crate::ui::kit::pattern::Pattern;
use crate::ui::kit::stack::use_page_stack;
use crate::ui::kit::{ListRow, Press};
use crate::ui::menu::cli::CliPage;
use crate::ui::menu::settings::{ProviderEditor, SettingsPageBody};
use crate::ui::own_tasks::{self, OwnTasksPage};
use crate::ui::shell::nav::{ActionTarget, MenuRoute, Nav, SettingsPage, View};
use crate::ui::shell::overlay::Overlay;

/// Chats shown under Recents before "Show more".
const RECENT_LIMIT: usize = 8;
const DAY_MS: u64 = 86_400_000;

#[component]
pub fn MenuTab(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let layers = use_page_stack((nav.route)());
    rsx! {
        for layer in layers {
            div {
                key: "{layer.page:?}",
                class: "menu-page stack-page {layer.class}",
                "data-destination": layer.page.destination(),
                aria_hidden: (!layer.active).to_string(),
                "inert": if !layer.active { "" },
                {match layer.page.clone() {
                    MenuRoute::Home => rsx! { MenuHome { app, overlay } },
                    MenuRoute::Projects => rsx! { ProjectList { app, overlay } },
                    MenuRoute::Tools => rsx! { ToolsGroup { app, overlay } },
                    MenuRoute::OwnTasks => rsx! { OwnTasksPage { app } },
                    MenuRoute::Settings => rsx! { SettingsList { overlay } },
                    MenuRoute::Page(page) => rsx! { SettingsPageBody { app, page } },
                    MenuRoute::Provider(id) => rsx! {
                        div { class: "page settings-sheet",
                            if let Some(info) = app.read().providers.iter().find(|p| p.config.provider_id == id) {
                                ProviderEditor { info: info.clone() }
                            } else {
                                p { class: "empty-note", "This provider is no longer available." }
                            }
                        }
                    },
                    MenuRoute::Cli(id, part) => rsx! { CliPage { app, id, part } },
                }}
            }
        }
    }
}

/// Date group a chat falls under in Recents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Today,
    Yesterday,
    ThisWeek,
    Older,
}

impl Bucket {
    fn label(self) -> &'static str {
        match self {
            Bucket::Today => "Today",
            Bucket::Yesterday => "Yesterday",
            Bucket::ThisWeek => "This week",
            Bucket::Older => "Older",
        }
    }
}

/// Local calendar day number of a timestamp; `offset_min` is the value of
/// `Date.getTimezoneOffset()` (minutes west of UTC).
fn day_index(ms: u64, offset_min: i64) -> i64 {
    let local = i64::try_from(ms).unwrap_or(i64::MAX) - offset_min * 60_000;
    local.div_euclid(DAY_MS as i64)
}

/// Which Recents group a chat last touched at `then_ms` belongs to.
fn date_bucket(now_ms: u64, then_ms: u64, offset_min: i64) -> Bucket {
    let age = day_index(now_ms, offset_min) - day_index(then_ms, offset_min);
    match age {
        i64::MIN..=0 => Bucket::Today,
        1 => Bucket::Yesterday,
        2..=6 => Bucket::ThisWeek,
        _ => Bucket::Older,
    }
}

/// One Recents row, with a group header when the date bucket changes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RecentItem {
    header: Option<&'static str>,
    session: SessionSummary,
    when: String,
}

/// Newest-first rows (at most `limit`) with date-group headers.
fn recent_items(
    sessions: &[SessionSummary],
    now_ms: u64,
    offset_min: i64,
    limit: usize,
) -> Vec<RecentItem> {
    let mut sorted: Vec<&SessionSummary> = sessions.iter().collect();
    sorted.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    let mut previous: Option<Bucket> = None;
    let mut items = Vec::new();
    for session in sorted.into_iter().take(limit) {
        let bucket = date_bucket(now_ms, session.updated_at_ms, offset_min);
        let header = (previous != Some(bucket)).then(|| bucket.label());
        previous = Some(bucket);
        items.push(RecentItem {
            header,
            session: session.clone(),
            when: relative_time(now_ms, session.updated_at_ms),
        });
    }
    items
}

/// Milliseconds since the epoch and the local UTC offset, from the browser.
fn clock() -> (u64, i64) {
    let now = Date::now() as u64;
    let offset = Date::new_0().get_timezone_offset() as i64;
    (now, offset)
}

#[component]
fn MenuHome(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let version = app.read().update.current_version_name.clone();
    let version = version.split('-').next().unwrap_or("").to_owned();
    rsx! {
        div { class: "page",
            AssistantShortcut { app, overlay }
            MenuSearch { app }
            OwnTasksRow { app }
            ProjectsGroup { app, overlay }
            RecentsGroup { app }
            div { class: "menu-version", "Mesa {version}" }
        }
    }
}

/// Only while something of it is running or waiting.
#[component]
fn OwnTasksRow(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let Some(value) = own_tasks::summary(&app.read()) else {
        return rsx! {};
    };
    rsx! {
        Group { class: "own-row",
            Row {
                icon: IconName::Alarm,
                label: "Tasks and triggers".to_owned(),
                sub: value,
                end: RowEnd::Chevron,
                on_tap: move |_| nav.push(MenuRoute::OwnTasks),
            }
        }
    }
}

#[component]
fn AssistantShortcut(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let model = app.read();
    let assistant = &model.assistant;
    let summary = assistant.menu_summary();
    let state = if assistant.confirm.is_some() {
        "Review needed"
    } else if assistant.status.running {
        "In session"
    } else {
        ""
    };
    let art = use_hook(|| bridge::scene_art("", "card"));
    rsx! {
        button {
            class: "assistant-shortcut",
            r#type: "button",
            onclick: move |_| overlay.set(Overlay::Assistant),
            span { class: "shortcut-art", aria_hidden: "true", dangerous_inner_html: "{art}" }
            span { class: "assistant-shortcut-copy",
                if !state.is_empty() {
                    span { class: "assistant-state",
                        span { class: "assistant-live-dot" }
                        "{state}"
                    }
                }
                strong { "Mesa Assistant" }
                span { class: "shortcut-caption", "{summary}" }
            }
            Icon { name: IconName::ChevronRight, size: 22 }
        }
    }
}

/// Tap targets for actions that also have a long-press shortcut on Home.
#[component]
fn MoreActions(target: ActionTarget, label: String) -> Element {
    let nav = use_context::<Nav>();
    let mut action = nav.action;
    rsx! {
        button {
            class: "icon-btn menu-more",
            aria_label: "Actions for {label}",
            r#type: "button",
            onclick: move |_| action.set(Some(target.clone())),
            Icon { name: IconName::More, size: 21 }
        }
    }
}

#[component]
fn ProjectList(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let mut query = use_signal(String::new);
    let model = app.read();
    let needle = query.read().trim().to_lowercase();
    let projects: Vec<_> = model
        .projects
        .iter()
        .filter(|p| {
            p.name.to_lowercase().contains(&needle)
                || p.default_branch.to_lowercase().contains(&needle)
        })
        .collect();
    rsx! {
        div { class: "page menu-index",
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| overlay.set(Overlay::NewProject),
                "New project"
            }
            input {
                class: "menu-filter",
                r#type: "search",
                aria_label: "Filter projects by name or branch",
                placeholder: "Find a project or branch",
                value: "{query}",
                oninput: move |event| query.set(event.value()),
            }
            if projects.is_empty() && !"general".contains(&needle) {
                p { class: "empty-note", role: "status", "No matching projects." }
            }
            Group {
                if "general".contains(&needle) {
                    Row {
                        icon: IconName::Folder,
                        label: "General".to_owned(),
                        sub: "Start a chat without a project".to_owned(),
                        end: if model.active_project_id.is_none() { RowEnd::Check } else { RowEnd::None },
                        on_tap: move |_| open_project(app, nav, ""),
                    }
                }
                for project in projects {
                    div { key: "{project.id}", class: "menu-action-row",
                        Row {
                            icon: IconName::Folder,
                            label: project.name.clone(),
                            sub: project.default_branch.clone(),
                            end: if model.active_project_id.as_ref() == Some(&project.id) {
                                RowEnd::Check
                            } else {
                                RowEnd::None
                            },
                            on_tap: {
                                let id = project.id.clone();
                                move |_| open_project(app, nav, &id)
                            },
                        }
                        MoreActions {
                            target: ActionTarget::Project { id: project.id.clone(), name: project.name.clone() },
                            label: project.name.clone(),
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ProjectsGroup(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let projects: Vec<(String, String, String)> = app
        .read()
        .projects
        .iter()
        .map(|project| {
            (
                project.id.clone(),
                project.name.clone(),
                project.default_branch.clone(),
            )
        })
        .collect();
    let active_project = app.read().active_project_id.clone();
    let general_active = active_project.is_none();
    rsx! {
        div { class: "projects-heading",
            span { "Projects" }
            button {
                r#type: "button",
                onclick: move |_| nav.push(MenuRoute::Projects),
                "View all"
                Icon { name: IconName::ChevronRight, size: 14 }
            }
        }
        div { class: "projects-row",
        ProjectCard {
            name: "General".to_owned(),
            branch: String::new(),
            active: general_active,
            on_open: move |_| open_project(app, nav, ""),
            on_long: move |_| {},
        }
        for (id, name, branch) in projects {
            {
                let is_active = active_project.as_deref() == Some(id.as_str());
                let open_id = id.clone();
                let long = (id.clone(), name.clone());
                rsx! {
                    ProjectCard {
                        key: "{id}",
                        name,
                        branch,
                        active: is_active,
                        on_open: move |_| open_project(app, nav, &open_id),
                        on_long: move |_| {
                            let mut action = nav.action;
                            action.set(Some(ActionTarget::Project {
                                id: long.0.clone(),
                                name: long.1.clone(),
                            }));
                        },
                    }
                }
            }
        }
        button {
            class: "project-card project-new",
            r#type: "button",
            onclick: move |_| overlay.set(Overlay::NewProject),
            Icon { name: IconName::Plus, size: 26 }
            span { "New project" }
        }
        }
    }
}

/// Make `project_id` the active project ("" is General) and start a fresh
/// chat in it on the Chat tab.
fn open_project(app: Signal<AppModel>, nav: Nav, project_id: &str) {
    let model = app.read();
    model.switch_project(project_id);
    if model.active_project_id.as_deref().unwrap_or("") == project_id {
        bridge::send_body(ClientBody::SelectSession {
            session_id: String::new(),
        });
    }
    drop(model);
    nav.select(app, View::Chat);
}

/// One project as a card with its own small landscape, branch tag and Open.
#[component]
pub(crate) fn ProjectCard(
    name: String,
    branch: String,
    active: bool,
    on_open: EventHandler<()>,
    on_long: EventHandler<()>,
) -> Element {
    rsx! {
        Press {
            class: "project-card".to_owned(),
            label: name.clone(),
            on_tap: on_open,
            on_long,
            div { class: "card-band",
                Pattern { seed: name.clone() }
            }
            div { class: "project-body",
                span { class: "project-name", "{name}" }
                div { class: "project-meta",
                    if !branch.is_empty() {
                        span { class: "tag", "{branch}" }
                    }
                    if active {
                        span { class: "tag quiet", "Active" }
                    }
                    span { class: "project-open", "Open \u{2192}" }
                }
            }
        }
    }
}

#[component]
fn RecentsGroup(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let mut show_all = use_signal(|| false);
    let (sessions, active_session, generating) = {
        let model = app.read();
        (
            model.visible_sessions(),
            model.active_session_id.clone(),
            model.is_generating(),
        )
    };
    let elsewhere = app.read().sessions.len() > sessions.len();
    let total = sessions.len();
    let limit = if show_all() { usize::MAX } else { RECENT_LIMIT };
    let (now, offset) = clock();
    let items = recent_items(&sessions, now, offset, limit);
    rsx! {
        div { class: "recents-heading",
            span { "Recents" }
            if total > 0 {
                span { class: "recents-count", "{total}" }
            }
        }
        if items.is_empty() {
            p { class: "empty-note",
                if elsewhere {
                    "No chats in this project yet. Open another project to see its chats."
                } else {
                    "No chats yet."
                }
            }
        }
        div { class: "kit-group recents-paper",
        for item in items {
            {
                let session = item.session.clone();
                let is_active = active_session.as_deref() == Some(session.id.as_str());
                let tap_id = session.id.clone();
                let long = (session.id.clone(), session.title.clone());
                rsx! {
                    div { key: "{session.id}", class: "recent-item",
                        if let Some(header) = item.header {
                            div { class: "date-label", "{header}" }
                        }
                        div { class: "menu-action-row",
                            ListRow {
                                icon: IconName::Chat,
                                title: session.title.clone(),
                                sub: item.when.clone(),
                                trailing: String::new(),
                                busy: generating && is_active,
                                active: is_active,
                                on_tap: move |_| {
                                    bridge::send_body(ClientBody::SelectSession {
                                        session_id: tap_id.clone(),
                                    });
                                    nav.select(app, View::Chat);
                                },
                                on_long: move |_| {
                                    let mut action = nav.action;
                                    action.set(Some(ActionTarget::Session {
                                        id: long.0.clone(),
                                        title: long.1.clone(),
                                    }));
                                },
                            }
                            MoreActions {
                                target: ActionTarget::Session {
                                    id: session.id.clone(),
                                    title: session.title.clone(),
                                },
                                label: session.title.clone(),
                            }
                        }
                    }
                }
            }
        }
        }
        if total > RECENT_LIMIT {
            button {
                class: "more-link",
                r#type: "button",
                aria_expanded: show_all().to_string(),
                onclick: move |_| show_all.set(!show_all()),
                if show_all() { "Show less" } else { "Show all {total} chats" }
            }
        }
    }
}

#[component]
fn ToolsGroup(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let model = app.read();
    let watching = model.ci.watching;
    let mcp = model.enabled_mcp_count();
    let skills = model.skills.iter().filter(|row| row.enabled).count();
    let installed = model.dev_tools.iter().filter(|row| row.installed).count();
    let total = model.dev_tools.len();
    let own = own_tasks::summary(&model);
    rsx! {
        div { class: "page menu-index",
            div { class: "section-label", "Extend Mesa" }
            Group {
                Row {
                    icon: IconName::Alarm,
                    label: "Tasks and triggers".to_owned(),
                    sub: own.unwrap_or_else(|| "What models set up by themselves".to_owned()),
                    end: RowEnd::Chevron,
                    on_tap: move |_| nav.push(MenuRoute::OwnTasks),
                }
                Row {
                    icon: IconName::Sparkle,
                    label: "Skills Hub".to_owned(),
                    value: format!("{skills} active"),
                    end: RowEnd::Chevron,
                    on_tap: move |_| overlay.set(Overlay::Skills),
                }
                Row {
                    icon: IconName::Layers,
                    label: "MCP servers".to_owned(),
                    value: format!("{mcp} active"),
                    end: RowEnd::Chevron,
                    on_tap: move |_| overlay.set(Overlay::McpServers),
                }
            }
            div { class: "section-label", "Development" }
            Group {
                Row {
                    icon: IconName::Terminal,
                    label: "Developer tools".to_owned(),
                    value: format!("{installed} / {total} installed"),
                    end: RowEnd::Chevron,
                    on_tap: move |_| overlay.set(Overlay::DevTools),
                }
                Row {
                    icon: IconName::GitMerge,
                    label: "CI Watcher".to_owned(),
                    sub: if watching { "Watching GitHub Actions".to_owned() } else { "Track a repository’s builds".to_owned() },
                    end: RowEnd::Chevron,
                    on_tap: move |_| overlay.set(Overlay::Ci),
                }
            }
            div { class: "section-label", "Data" }
            Group {
                Row {
                    icon: IconName::Download,
                    label: "Backup & Restore".to_owned(),
                    sub: "Export or restore a local archive".to_owned(),
                    end: RowEnd::Chevron,
                    on_tap: move |_| overlay.set(Overlay::Backup),
                }
            }
        }
    }
}

/// localStorage key for the developer switch at the end of Settings.
const DEV_PREF: &str = "mesa.developer";

/// Settings list: one row per page, then the developer switch; Diagnostics
/// shows only while that switch is on.
#[component]
fn SettingsList(mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let mut query = use_signal(String::new);
    let needle = query.read().trim().to_lowercase();
    let pages: Vec<_> = SettingsPage::ALL
        .into_iter()
        .chain(
            SettingsPage::DETAILS
                .into_iter()
                .filter(|_| !needle.is_empty()),
        )
        .filter(|page| page.matches(&needle))
        .collect();
    let show_dev = "developer diagnostics device tests".contains(&needle);
    let mut developer = use_signal(|| bridge::pref(DEV_PREF).as_deref() == Some("1"));
    rsx! {
        div { class: "page menu-index",
            input {
                class: "menu-filter",
                r#type: "search",
                aria_label: "Search settings",
                placeholder: "Find a setting",
                value: "{query}",
                oninput: move |event| query.set(event.value()),
            }
            if pages.is_empty() && !show_dev {
                p { class: "empty-note", role: "status", "No matching settings." }
            }
            Group { class: "settings-index".to_owned(),
                for page in pages {
                    Row {
                        key: "{page.title()}",
                        icon: page.icon(),
                        label: page.title().to_owned(),
                        sub: page.hint().to_owned(),
                        end: RowEnd::Chevron,
                        on_tap: move |_| nav.push(MenuRoute::Page(page)),
                    }
                }
            }
            if show_dev {
                div { class: "section-label", "Developer" }
                Group {
                    SwitchRow {
                        label: "Show diagnostics".to_owned(),
                        sub: "Device tests and performance".to_owned(),
                        on: developer(),
                        on_toggle: move |_| {
                            let value = !developer();
                            developer.set(value);
                            bridge::set_pref(DEV_PREF, if value { "1" } else { "0" });
                        },
                    }
                    if developer() {
                        Row {
                    icon: IconName::Chart,
                    label: "Diagnostics".to_owned(),
                            end: RowEnd::Chevron,
                            on_tap: move |_| overlay.set(Overlay::Diagnostics),
                        }
                    }
                }
            }
        }
    }
}

/// Message search: Enter runs it, a hit jumps the chat to that message.
#[component]
fn MenuSearch(mut app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let mut query = use_signal(String::new);
    let search = use_callback(move |()| {
        let q = query().trim().to_owned();
        if !q.is_empty() {
            bridge::send_body(ClientBody::SearchSessions { q });
        }
    });
    // Results can arrive after an edit or a clear. Only display current hits.
    let searched =
        !query.read().trim().is_empty() && app.read().search_query == query.read().trim();
    let hits: Vec<(String, String, String, String)> = app
        .read()
        .search_hits
        .iter()
        .map(|hit| {
            (
                hit.session_id.clone(),
                hit.message_id.clone(),
                hit.title.clone(),
                hit.snippet.clone(),
            )
        })
        .collect();
    rsx! {
        div { class: "search-field chat-search",
            button {
                class: "icon-btn",
                r#type: "button",
                aria_label: "Search chats",
                disabled: query.read().trim().is_empty(),
                onclick: move |_| search.call(()),
                Icon { name: IconName::Search, size: 18 }
            }
            input {
                class: "search-input",
                aria_label: "Search chat messages",
                // `search`, not `text`: `.page input[type="text"]` would paint a
                // second (beige) fill inside the pill.
                r#type: "search",
                placeholder: "Search chats",
                value: "{query}",
                oninput: move |event| {
                    let text = event.value();
                    if text.trim().is_empty() {
                        app.write().search_query.clear();
                    }
                    query.set(text);
                },
                onkeydown: move |event| {
                    if event.key() == Key::Enter {
                        search.call(());
                    }
                },
            }
            if !query.read().is_empty() {
                button {
                    class: "icon-btn",
                    r#type: "button",
                    aria_label: "Clear chat search",
                    onclick: move |_| {
                        query.set(String::new());
                        app.write().search_query.clear();
                    },
                    Icon { name: IconName::Close, size: 18 }
                }
            }
        }
        if searched {
            if hits.is_empty() {
                div { class: "search-empty", "No matches" }
            }
            for (session_id, message_id, title, snippet) in hits {
                button {
                    key: "{message_id}",
                    class: "search-hit",
                    r#type: "button",
                    onclick: move |_| {
                        app.write().jump_to_message(&session_id, &message_id);
                        bridge::send_body(ClientBody::SelectSession {
                            session_id: session_id.clone(),
                        });
                        nav.select(app, View::Chat);
                    },
                    span { class: "search-hit-title", "{title}" }
                    span { class: "search-snippet", "{snippet}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{SessionSummary, ThinkingLevel};

    use super::{date_bucket, recent_items, Bucket, DAY_MS};

    const HOUR_MS: u64 = 3_600_000;

    fn session(id: &str, updated_at_ms: u64) -> SessionSummary {
        SessionSummary {
            id: id.to_owned(),
            title: id.to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::default(),
            created_at_ms: updated_at_ms,
            updated_at_ms,
            project_id: None,
        }
    }

    #[test]
    fn buckets_follow_local_calendar_days() {
        let now = 40 * DAY_MS + 12 * HOUR_MS;
        assert_eq!(date_bucket(now, now - HOUR_MS, 0), Bucket::Today);
        assert_eq!(date_bucket(now, now - 13 * HOUR_MS, 0), Bucket::Yesterday);
        assert_eq!(date_bucket(now, now - 3 * DAY_MS, 0), Bucket::ThisWeek);
        assert_eq!(date_bucket(now, now - 9 * DAY_MS, 0), Bucket::Older);
        // A timestamp from the future never lands in an older group.
        assert_eq!(date_bucket(now, now + DAY_MS, 0), Bucket::Today);
    }

    #[test]
    fn timezone_offset_moves_the_midnight_boundary() {
        // 23:30 UTC the day before is already "today" at UTC+3 (offset -180).
        let now = 40 * DAY_MS + HOUR_MS;
        let then = 40 * DAY_MS - HOUR_MS / 2;
        assert_eq!(date_bucket(now, then, 0), Bucket::Yesterday);
        assert_eq!(date_bucket(now, then, -180), Bucket::Today);
    }

    #[test]
    fn recents_are_newest_first_with_one_header_per_group() {
        let now = 40 * DAY_MS + 12 * HOUR_MS;
        let rows = [
            session("old", now - 20 * DAY_MS),
            session("new", now - HOUR_MS),
            session("newer", now - 60_000),
            session("yday", now - 13 * HOUR_MS),
        ];
        let items = recent_items(&rows, now, 0, 10);
        let ids: Vec<&str> = items.iter().map(|item| item.session.id.as_str()).collect();
        assert_eq!(ids, ["newer", "new", "yday", "old"]);
        let headers: Vec<Option<&str>> = items.iter().map(|item| item.header).collect();
        assert_eq!(
            headers,
            [Some("Today"), None, Some("Yesterday"), Some("Older")]
        );
        assert_eq!(recent_items(&rows, now, 0, 2).len(), 2);
    }
}
