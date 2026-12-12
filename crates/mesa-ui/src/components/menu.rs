//! Menu tab: the one home for chats, projects, tools and settings.
//!
//! A small page stack ([`MenuRoute`]) lives in [`Nav`]: Home → Settings →
//! one Settings page. The header's back arrow, the Menu tab icon and
//! Android Back all pop it.

use dioxus::prelude::*;
use js_sys::Date;
use mesa_proto::{ClientBody, SessionSummary, UpdateStage};

use crate::app_model::AppModel;
use crate::bridge;
use crate::components::icons::{Icon, IconName};
use crate::components::kit::ListRow;
use crate::components::nav::{ActionTarget, MenuRoute, Nav, SettingsPage, View};
use crate::components::overlay::Overlay;
use crate::components::settings::SettingsPageBody;
use crate::components::telemetry::BUILD_SHA;

/// Chats shown under Recents before "Show more".
const RECENT_LIMIT: usize = 8;
const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;

#[component]
pub fn MenuTab(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let top = nav.route.read().last().copied().unwrap_or(MenuRoute::Home);
    let key = match top {
        MenuRoute::Home => "home",
        MenuRoute::Settings => "settings",
        MenuRoute::Page(page) => page.title(),
    };
    rsx! {
        div { key: "{key}", class: "menu-page",
            match top {
                MenuRoute::Home => rsx! { MenuHome { app, overlay } },
                MenuRoute::Settings => rsx! { SettingsList {} },
                MenuRoute::Page(page) => rsx! { SettingsPageBody { app, overlay, page } },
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

/// `now`, `5m`, `3h` or `2d`: how long ago a chat was touched.
fn relative_time(now_ms: u64, then_ms: u64) -> String {
    let age = now_ms.saturating_sub(then_ms);
    if age < MINUTE_MS {
        "now".to_owned()
    } else if age < HOUR_MS {
        format!("{}m", age / MINUTE_MS)
    } else if age < DAY_MS {
        format!("{}h", age / HOUR_MS)
    } else {
        format!("{}d", age / DAY_MS)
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
    let daemon_sha = app.read().daemon_sha.clone();
    rsx! {
        div { class: "page",
            MenuSearch { app }
            ProjectsGroup { app, overlay }
            RecentsGroup { app }
            ToolsGroup { overlay }
            FooterGroup { app, overlay }
            div { class: "menu-version", "ui {BUILD_SHA} · daemon {daemon_sha}" }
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
            let sub = if project.default_branch.is_empty() {
                project.root_path.clone()
            } else {
                project.default_branch.clone()
            };
            (project.id.clone(), project.name.clone(), sub)
        })
        .collect();
    let active_project = app.read().active_project_id.clone();
    let general_active = active_project.is_none();
    rsx! {
        div { class: "section-label", "Projects" }
        div { class: "group flat",
            ListRow {
                icon: IconName::Folder,
                title: "General".to_owned(),
                sub: "Chats outside any project".to_owned(),
                trailing: active_label(general_active),
                busy: false,
                active: general_active,
                on_tap: move |_| {
                    bridge::send_body(ClientBody::SelectProject {
                        project_id: String::new(),
                    });
                },
                on_long: move |_| {},
            }
            for (id, name, sub) in projects {
                {
                    let is_active = active_project.as_deref() == Some(id.as_str());
                    let tap_id = id.clone();
                    let long = (id.clone(), name.clone());
                    rsx! {
                        ListRow {
                            key: "{id}",
                            icon: IconName::Folder,
                            title: name,
                            sub,
                            trailing: active_label(is_active),
                            busy: false,
                            active: is_active,
                            on_tap: move |_| {
                                bridge::send_body(ClientBody::SelectProject {
                                    project_id: tap_id.clone(),
                                });
                            },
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
            ListRow {
                icon: IconName::Plus,
                title: "New project".to_owned(),
                sub: String::new(),
                trailing: String::new(),
                busy: false,
                active: false,
                on_tap: move |_| overlay.set(Overlay::NewProject),
                on_long: move |_| {},
            }
        }
    }
}

/// The trailing note of the selected project row.
fn active_label(active: bool) -> String {
    if active {
        "Active".to_owned()
    } else {
        String::new()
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
    let total = sessions.len();
    let limit = if show_all() { usize::MAX } else { RECENT_LIMIT };
    let (now, offset) = clock();
    let items = recent_items(&sessions, now, offset, limit);
    rsx! {
        div { class: "section-label", "Recents" }
        if items.is_empty() {
            p { class: "empty-note", "No chats yet." }
        }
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
                    }
                }
            }
        }
        if !show_all() && total > RECENT_LIMIT {
            button {
                class: "more-link",
                r#type: "button",
                onclick: move |_| show_all.set(true),
                "Show more"
            }
        }
    }
}

#[component]
fn ToolsGroup(overlay: Signal<Overlay>) -> Element {
    rsx! {
        div { class: "section-label", "Tools" }
        div { class: "group flat",
            {tool_row(overlay, IconName::Sparkle, "Skills Hub", "Install and invoke skills", Overlay::Skills)}
            {tool_row(overlay, IconName::Layers, "Orchestrator", "Planner, executor and reviewer", Overlay::Sections)}
            {tool_row(overlay, IconName::Table, "Table · مێزە", "Several models, one chair", Overlay::Table)}
            {tool_row(overlay, IconName::GitMerge, "CI Watcher", "Watch builds and releases", Overlay::Ci)}
        }
    }
}

#[component]
fn FooterGroup(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let has_update = matches!(
        app.read().update.stage,
        UpdateStage::Available | UpdateStage::Ready
    );
    let update_note = if has_update { "New build" } else { "" };
    rsx! {
        div { class: "group flat footer-group",
            ListRow {
                icon: IconName::Settings,
                title: "Settings".to_owned(),
                sub: "Providers, agent, appearance and more".to_owned(),
                trailing: String::new(),
                busy: false,
                active: false,
                on_tap: move |_| {
                    let mut route = nav.route;
                    route.write().push(MenuRoute::Settings);
                },
                on_long: move |_| {},
            }
            ListRow {
                icon: IconName::Alert,
                title: "Diagnostics".to_owned(),
                sub: "Self-test, transport and PRoot gates".to_owned(),
                trailing: String::new(),
                busy: false,
                active: false,
                on_tap: move |_| overlay.set(Overlay::Diagnostics),
                on_long: move |_| {},
            }
            ListRow {
                icon: IconName::Download,
                title: "Updates".to_owned(),
                sub: String::new(),
                trailing: update_note.to_owned(),
                busy: false,
                active: false,
                on_tap: move |_| nav.open_settings(app, SettingsPage::Updates),
                on_long: move |_| {},
            }
        }
    }
}

/// One row of the Tools group; opens its sheet.
fn tool_row(
    mut overlay: Signal<Overlay>,
    icon: IconName,
    title: &str,
    sub: &str,
    target: Overlay,
) -> Element {
    rsx! {
        ListRow {
            icon,
            title: title.to_owned(),
            sub: sub.to_owned(),
            trailing: String::new(),
            busy: false,
            active: false,
            on_tap: move |_| overlay.set(target),
            on_long: move |_| {},
        }
    }
}

/// Settings list: one row per page.
#[component]
fn SettingsList() -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        div { class: "page",
            div { class: "group flat",
                for page in SettingsPage::ALL {
                    ListRow {
                        key: "{page.title()}",
                        icon: page.icon(),
                        title: page.title().to_owned(),
                        sub: page.hint().to_owned(),
                        trailing: String::new(),
                        busy: false,
                        active: false,
                        on_tap: move |_| {
                            let mut route = nav.route;
                            route.write().push(MenuRoute::Page(page));
                        },
                        on_long: move |_| {},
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
    let searched = !app.read().search_query.is_empty();
    rsx! {
        div { class: "search-field",
            Icon { name: IconName::Search, size: 18 }
            input {
                class: "search-input",
                r#type: "text",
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
                        let q = query().trim().to_owned();
                        if !q.is_empty() {
                            bridge::send_body(ClientBody::SearchSessions { q });
                        }
                    }
                },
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

    use super::{date_bucket, recent_items, relative_time, Bucket, DAY_MS, HOUR_MS};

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
    fn relative_time_picks_the_largest_unit() {
        assert_eq!(relative_time(1_000_000, 1_000_000), "now");
        assert_eq!(relative_time(10 * 60_000, 5 * 60_000), "5m");
        assert_eq!(relative_time(5 * HOUR_MS, 2 * HOUR_MS), "3h");
        assert_eq!(relative_time(5 * DAY_MS, 2 * DAY_MS), "3d");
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
