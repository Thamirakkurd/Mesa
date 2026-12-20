//! Menu tab: the one home for chats, projects, tools and settings.
//!
//! A small page stack ([`MenuRoute`]) lives in [`Nav`]: Home → Settings →
//! one Settings page. The header's back arrow, the Menu tab icon and
//! Android Back all pop it.

use dioxus::prelude::*;
use js_sys::Date;
use mesa_proto::{ClientBody, SessionSummary};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{Group, Row, RowEnd, SwitchRow};
use crate::ui::kit::pattern::Pattern;
use crate::ui::kit::{ListRow, Press};
use crate::ui::menu::settings::SettingsPageBody;
use crate::ui::shell::nav::{ActionTarget, MenuRoute, Nav, SettingsPage, View};
use crate::ui::shell::overlay::Overlay;

/// Chats shown under Recents before "Show more".
const RECENT_LIMIT: usize = 8;
const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 86_400_000;

#[component]
pub fn MenuTab(app: Signal<AppModel>, overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let top = nav.route.read().last().copied().unwrap_or(MenuRoute::Home);
    // The scroller is the shell's `.menu-pane`, which outlives the keyed page
    // below: reset it whenever the route stack changes so a sub-page's scroll
    // offset never bleeds into the Settings home on Back.
    let route = nav.route;
    use_effect(move || {
        let _depth = route.read().len();
        reset_menu_scroll();
    });
    let key = match top {
        MenuRoute::Home => "home",
        MenuRoute::Settings => "settings",
        MenuRoute::Page(page) => page.title(),
    };
    rsx! {
        div { key: "{key}", class: "menu-page",
            match top {
                MenuRoute::Home => rsx! { MenuHome { app, overlay } },
                MenuRoute::Settings => rsx! { SettingsList { overlay } },
                MenuRoute::Page(page) => rsx! { SettingsPageBody { app, overlay, page } },
            }
        }
    }
}

/// Scroll the Menu pane back to the top.
fn reset_menu_scroll() {
    let _ = js_sys::eval(
        "(function(){var e=document.querySelector('.menu-pane');if(e){e.scrollTop=0;}})()",
    );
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
    let version = app.read().update.current_version_name.clone();
    let version = version.split('-').next().unwrap_or("").to_owned();
    rsx! {
        div { class: "page", style: "padding: 0;",
            AssistantShortcut { app, overlay }
            MenuSearch { app }
            ProjectsGroup { app, overlay }
            RecentsGroup { app }
            div { class: "section-label", "Tools" }
            ToolsGroup { overlay }
            div { class: "menu-version", "Mesa {version}" }
        }
    }
}

#[component]
fn AssistantShortcut(app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let model = app.read();
    let assistant = &model.assistant;
    let summary = assistant.menu_summary();
    let tone = if assistant.confirm.is_some() {
        "tone-butter"
    } else {
        "tone-sage"
    };
    rsx! {
        button {
            class: "assistant-shortcut {tone} paper-press",
            r#type: "button",
            onclick: move |_| overlay.set(Overlay::Assistant),
            span { class: "assistant-shortcut-copy",
                strong {
                    if assistant.status.running {
                        span { class: "assistant-live-dot" }
                    }
                    "Mesa Assistant"
                }
                span { "{summary}" }
            }
            Pattern { seed: "Skydive".to_owned() }
            Icon { name: IconName::ChevronRight, size: 18 }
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
        div { class: "section-label", "Projects" }
        div { class: "projects-row",
        ProjectCard {
            name: "General".to_owned(),
            branch: String::new(),
            active: general_active,
            tone: 0,
            on_open: move |_| open_project(app, nav, ""),
            on_long: move |_| {},
        }
        for (index, (id, name, branch)) in projects.into_iter().enumerate() {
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
                        tone: index + 1,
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

/// Card colour class for the nth project: sage, clay, sand, repeating.
fn project_tone(index: usize) -> &'static str {
    ["tone-sage", "tone-clay", "tone-sand"][index % 3]
}

/// One project as a colour card with its own pattern, branch tag and Open.
#[component]
pub(crate) fn ProjectCard(
    name: String,
    branch: String,
    active: bool,
    tone: usize,
    on_open: EventHandler<()>,
    on_long: EventHandler<()>,
) -> Element {
    let class = format!("project-card {}", project_tone(tone));
    rsx! {
        Press {
            class,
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
    let total = sessions.len();
    let limit = if show_all() { usize::MAX } else { RECENT_LIMIT };
    let (now, offset) = clock();
    let items = recent_items(&sessions, now, offset, limit);
    rsx! {
        div { class: "section-label", "Recents" }
        if items.is_empty() {
            p { class: "empty-note", "No chats yet." }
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
                        ListRow {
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
fn ToolsGroup(mut overlay: Signal<Overlay>) -> Element {
    rsx! {
        Group {
            Row {
                label: "Skills".to_owned(),
                end: RowEnd::Chevron,
                on_tap: move |_| overlay.set(Overlay::Skills),
            }
            Row {
                label: "MCP servers".to_owned(),
                end: RowEnd::Chevron,
                on_tap: move |_| overlay.set(Overlay::McpServers),
            }
            Row {
                label: "CI Watcher".to_owned(),
                end: RowEnd::Chevron,
                on_tap: move |_| overlay.set(Overlay::Ci),
            }
        }
    }
}

/// localStorage key for the developer switch at the end of Settings.
const DEV_PREF: &str = "mesa.developer";

/// Paper colours the Settings cards cycle through.
const SETTINGS_TONES: [&str; 5] = [
    "tone-sage",
    "tone-butter",
    "tone-sky",
    "tone-clay",
    "tone-lilac",
];

/// Settings list: one row per page, then the developer switch; Diagnostics
/// shows only while that switch is on.
#[component]
fn SettingsList(mut overlay: Signal<Overlay>) -> Element {
    let nav = use_context::<Nav>();
    let mut developer = use_signal(|| bridge::pref(DEV_PREF).as_deref() == Some("1"));
    rsx! {
        div { class: "page", style: "padding: 0;",
            for (index, page) in SettingsPage::ALL.into_iter().enumerate() {
                div {
                    key: "{page.title()}",
                    class: "settings-card {SETTINGS_TONES[index % SETTINGS_TONES.len()]}",
                    ListRow {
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
            div { class: "section-label", "Developer" }
            Group {
                SwitchRow {
                    label: "Developer tools".to_owned(),
                    sub: "Diagnostics and device tests".to_owned(),
                    on: developer(),
                    on_toggle: move |_| {
                        let value = !developer();
                        developer.set(value);
                        bridge::set_pref(DEV_PREF, if value { "1" } else { "0" });
                    },
                }
                if developer() {
                    Row {
                        label: "Diagnostics".to_owned(),
                        end: RowEnd::Chevron,
                        on_tap: move |_| overlay.set(Overlay::Diagnostics),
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
