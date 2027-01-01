//! Production chat viewport: replayed turns, older-page loading and auto-stick.
//!
//! The scroller and the scroll pill are siblings inside `.chat-pane`, so the JS
//! bridge can mark the parent `data-scrolled-up` and CSS reveals the pill.

use std::rc::Rc;

use dioxus::prelude::*;
use js_sys::Date;
use mesa_proto::{
    ClientBody, SectionedRunSummary, SessionSummary, TableRunSummary, TurnCheckpointSummary,
};

use crate::bridge;
use crate::format::relative_time;
use crate::model::{ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::message::{Extras, MessageRow};
use crate::ui::chat::orchestrator_run::OrchestratorRunRow;
use crate::ui::chat::table_run::TableRunRow;
use crate::ui::chat::waiting::WaitingWords;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::ListRow;
use crate::ui::shell::nav::{ActionTarget, Nav, Popup, SettingsPage};
use crate::ui::shell::overlay::Overlay;

const SCROLLER_ID: &str = "chat-scroller";

#[component]
pub fn ChatPane(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
) -> Element {
    let nav = use_context::<Nav>();
    // The app changes with each letter that is typed. This says whether the chat did.
    let shown = use_memo(move || Shown::of(&app.read(), Date::now() as u64));
    // What makes the column longer without being one of its rows.
    let beside = use_memo(move || {
        let state = app.read();
        (
            state.queue.len(),
            state.sent_files.len(),
            state.own_tasks.rows.len(),
            state.scroll_target.clone(),
        )
    });
    use_effect(move || {
        // Reading the rows and the live tail lengths re-pins the scroller
        // after each coalesced delta while the user has not scrolled away.
        // Live tails now live in the stream signal; reading it here (effect
        // scope only) re-runs this pin per delta without re-rendering the
        // pane or any settled row.
        let _live_tails = stream
            .read()
            .by_id
            .iter()
            .map(|(id, entry)| (id.clone(), entry.content.len(), entry.thinking.len()))
            .collect::<Vec<_>>();
        // Orchestrator runs render inline too: a new step or merged output
        // re-pins the scroller like a new message would.
        let _rows = shown.read();
        // While another tab was open, nothing could be scrolled.
        let _tab = (nav.view)();
        let jump = beside.read().3.clone().map(|(session, id)| {
            let state = app.peek();
            let active = state.active_session_id.as_deref() == Some(session.as_str());
            let found = state.messages.iter().any(|view| view.msg.id == id);
            let first = state.messages.first().map(|view| view.msg.id.clone());
            (id, active, found, state.has_more, first)
        });
        if let Some((id, true, found, has_more, first)) = jump {
            if found {
                if bridge::scroll_to_message(&format!("msg-{id}")) {
                    app.write().scroll_target = None;
                }
                return;
            }
            // Target sits on an older page: request the next page (each
            // answer re-runs this effect, so paging converges to the row
            // or to the end of history, which clears the target).
            if has_more {
                if let Some(before) = first {
                    let session_id = app.peek().active_session_id.clone().unwrap_or_default();
                    bridge::send_body(ClientBody::LoadOlderMessages {
                        session_id,
                        before_message_id: before,
                    });
                }
                return;
            }
            app.write().scroll_target = None;
        }
        bridge::chat_after_render(SCROLLER_ID);
    });

    let Shown {
        rows,
        first_id,
        has_more,
        keyed,
        session_id,
    } = shown();
    use_effect(use_reactive!(|session_id| {
        if !session_id.is_empty() {
            bridge::send_body(ClientBody::ShowFiles { session_id });
        }
    }));
    let depth = usize::from(!session_id.is_empty());
    let scope = format!("chat:{session_id}/");

    rsx! {
        div { id: "{SCROLLER_ID}", class: "chat-scroller", "data-nav-depth": "{depth}",
            "data-made-scope": scope,
            div { class: "chat-column",
                if has_more {
                    button {
                        class: "load-more",
                        r#type: "button",
                        onclick: move |_| {
                            if let Some(before) = first_id.clone() {
                                bridge::send_body(ClientBody::LoadOlderMessages {
                                    session_id: session_id.clone(),
                                    before_message_id: before,
                                });
                            }
                        },
                        "Load earlier messages",
                    }
                }
                if rows.is_empty() {
                    EmptyState { keyed, app }
                } else {
                    for (id, item) in rows.into_iter().map(|item| (item.key(), item)) {
                        ChatItemRow { key: "{id}", app, stream, item, overlay }
                    }
                }
                WaitingWords { app }
            }
        }
        button {
            class: "scroll-pill",
            r#type: "button",
            title: "Scroll to latest",
            aria_hidden: "true",
            "tabindex": "-1",
            onclick: move |_| bridge::scroll_chat_to_bottom(SCROLLER_ID),
            Icon { name: IconName::ArrowDown, size: 22 }
        }
    }
}

/// What the chat pane itself shows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    rows: Vec<ChatItem>,
    /// The oldest message that is loaded.
    first_id: Option<String>,
    has_more: bool,
    keyed: bool,
    session_id: String,
}

impl Shown {
    fn of(state: &AppModel, now: u64) -> Self {
        Self {
            rows: chat_items(state, now),
            first_id: state.messages.first().map(|view| view.msg.id.clone()),
            has_more: state.has_more,
            keyed: state.providers.iter().any(|provider| provider.has_api_key)
                || state.harnesses.values().any(|info| info.accepts_turns()),
            session_id: state.active_session_id.clone().unwrap_or_default(),
        }
    }
}

/// One row of the chat column: a persisted message or an inline
/// Orchestrator run (whose steps never become chat messages).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChatItem {
    Message {
        view: Rc<MessageView>,
        checkpoint: Option<TurnCheckpointSummary>,
        extras: Extras,
        is_last: bool,
    },
    Run(SectionedRunSummary),
    Table(TableRunSummary),
}

impl ChatItem {
    /// Stable Dioxus key; run ids and message ids never collide.
    fn key(&self) -> String {
        match self {
            Self::Message { view, .. } => view.msg.id.clone(),
            Self::Run(run) => format!("run-{}", run.id),
            Self::Table(run) => format!("table-{}", run.id),
        }
    }

    fn created_at_ms(&self) -> u64 {
        match self {
            Self::Message { view, .. } => view.msg.created_at_ms,
            Self::Run(run) => run.created_at_ms,
            Self::Table(run) => run.created_at_ms,
        }
    }
}

/// Messages of the active session interleaved by time with its
/// Orchestrator runs. While older message pages are still unloaded, runs
/// older than the first loaded message are held back so they never
/// float above the history gap.
fn chat_items(state: &AppModel, now: u64) -> Vec<ChatItem> {
    let active = state.active_session_id.as_deref().unwrap_or_default();
    let floor = if state.has_more {
        state
            .messages
            .first()
            .map_or(0, |view| view.msg.created_at_ms)
    } else {
        0
    };
    let mut items: Vec<ChatItem> = state
        .messages
        .iter()
        .map(|view| ChatItem::Message {
            view: view.clone(),
            checkpoint: state
                .checkpoints
                .iter()
                .find(|row| row.message_id == view.msg.id)
                .cloned(),
            extras: Extras::of(state, view),
            is_last: false,
        })
        .collect();
    items.extend(
        state
            .sectioned_runs
            .iter()
            .filter(|run| !active.is_empty() && run.session_id == active)
            .filter(|run| run.created_at_ms >= floor)
            .cloned()
            .map(ChatItem::Run),
    );
    items.extend(
        state
            .table_runs
            .iter()
            .filter(|run| !active.is_empty() && run.session_id == active)
            .filter(|run| run.created_at_ms >= floor)
            .cloned()
            .map(ChatItem::Table),
    );
    // Stable sort: equal timestamps keep messages before runs.
    items.sort_by_key(ChatItem::created_at_ms);
    if let Some(ChatItem::Message {
        view,
        extras,
        is_last,
        ..
    }) = items.last_mut()
    {
        extras.add_plan(state, view, now);
        *is_last = true;
    }
    items
}

/// Dispatch one chat item to its row component.
#[component]
fn ChatItemRow(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    item: ChatItem,
    overlay: Signal<Overlay>,
) -> Element {
    match item {
        ChatItem::Message {
            view,
            checkpoint,
            extras,
            is_last,
        } => rsx! {
            MessageRow { app, stream, view, overlay, checkpoint, extras, is_last }
        },
        ChatItem::Run(run) => rsx! {
            OrchestratorRunRow { app, run, stream, overlay }
        },
        ChatItem::Table(run) => rsx! {
            TableRunRow { app, run, stream }
        },
    }
}

/// The greeting for the local hour.
fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        17..=21 => "Good evening",
        _ => "Hello, night owl",
    }
}

/// The home page: a big greeting on the landscape with the project under it, and the latest
/// chats of this project on one glass panel above the composer.
#[component]
fn EmptyState(keyed: bool, app: Signal<AppModel>) -> Element {
    const RECENT: usize = 3;
    let nav = use_context::<Nav>();
    let hello = greeting(Date::new_0().get_hours());
    let (hello, name) = hello.split_once(", ").unwrap_or((hello, ""));
    let shown = use_memo(move || {
        let state = app.read();
        let mut recent = state.visible_sessions();
        recent.sort_by_key(|session| std::cmp::Reverse(session.updated_at_ms));
        recent.truncate(RECENT);
        (state.active_project_name(), recent)
    });
    let (project, recent) = shown();
    // How long ago that was is told anew when the user comes back to this tab.
    let _tab = (nav.view)();
    let now = Date::now() as u64;
    rsx! {
        div { class: "empty-state",
            h1 { class: "empty-greeting home-rise",
                "{hello}"
                if !name.is_empty() {
                    ","
                    br {}
                    "{name}"
                }
            }
            button {
                class: "chip glass project-chip home-rise",
                style: "--n: 1",
                r#type: "button",
                title: "Choose the project for this chat",
                onclick: move |_| {
                    let mut layer = nav.popup;
                    layer.set(Popup::Projects);
                },
                Icon { name: IconName::Folder, size: 18 }
                span { class: "chip-label", "{project}" }
                Icon { name: IconName::ChevronDown, size: 16 }
            }
            if !keyed {
                button {
                    class: "pill-btn primary home-rise",
                    style: "--n: 2",
                    r#type: "button",
                    onclick: move |_| nav.open_settings(app, SettingsPage::Providers),
                    "Add an API key"
                }
            }
            if !recent.is_empty() {
                div { class: "home-card home-rise", style: "--n: 3",
                    for session in recent {
                        RecentRow { key: "{session.id}", session, now }
                    }
                }
            }
        }
    }
}

/// One of the latest chats: tap opens it, a long press offers more.
#[component]
fn RecentRow(session: SessionSummary, now: u64) -> Element {
    let nav = use_context::<Nav>();
    let id = session.id.clone();
    let title = session.title.clone();
    rsx! {
        ListRow {
            icon: IconName::Chat,
            title: session.title.clone(),
            sub: String::new(),
            trailing: relative_time(now, session.updated_at_ms),
            busy: false,
            active: false,
            on_tap: move |_| bridge::send_body(ClientBody::SelectSession {
                session_id: session.id.clone(),
            }),
            on_long: move |_| {
                let mut action = nav.action;
                action.set(Some(ActionTarget::Session {
                    id: id.clone(),
                    title: title.clone(),
                }));
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use mesa_proto::{ChatMessage, MessageRole, MessageStatus, MessageUsage, SectionedRunSummary};

    use super::{chat_items, greeting, ChatItem, Shown};
    use crate::chat::StreamingDoc;
    use crate::model::{AppModel, MessageView};

    fn view(id: &str, at: u64) -> Rc<MessageView> {
        Rc::new(MessageView {
            msg: ChatMessage {
                id: id.to_owned(),
                session_id: "s1".to_owned(),
                role: MessageRole::User,
                content: "hi".to_owned(),
                thinking: String::new(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: at,
                attachment_names: Vec::new(),
                tool_trace: Vec::new(),
                thinking_steps: Vec::new(),
                tool_places: Vec::new(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            },
            doc: StreamingDoc::default(),
            tool_capped: false,
            tool_marks: Vec::new(),
        })
    }

    fn run(id: &str, session: &str, at: u64) -> SectionedRunSummary {
        SectionedRunSummary {
            id: id.to_owned(),
            session_id: session.to_owned(),
            prompt: "do it".to_owned(),
            created_at_ms: at,
            ..SectionedRunSummary::default()
        }
    }

    #[test]
    fn greeting_follows_the_hour() {
        assert_eq!(greeting(5), "Good morning");
        assert_eq!(greeting(11), "Good morning");
        assert_eq!(greeting(12), "Good afternoon");
        assert_eq!(greeting(17), "Good evening");
        assert_eq!(greeting(21), "Good evening");
        assert_eq!(greeting(22), "Hello, night owl");
        assert_eq!(greeting(4), "Hello, night owl");
    }

    /// Each letter that is typed changes the app, but must not copy or draw the chat again.
    #[test]
    fn typing_leaves_the_chat_as_it_is() {
        let mut model = AppModel {
            active_session_id: Some("s1".to_owned()),
            messages: vec![view("m1", 10), view("m2", 30)],
            ..AppModel::default()
        };
        let before = Shown::of(&model, 0);
        model.draft.push('a');
        assert_eq!(Shown::of(&model, 0), before);
        let same = |shown: &Shown, at: usize| match (&shown.rows[at], &before.rows[at]) {
            (ChatItem::Message { view: now, .. }, ChatItem::Message { view: old, .. }) => {
                Rc::ptr_eq(now, old)
            }
            _ => false,
        };
        assert!(same(&Shown::of(&model, 0), 0) && same(&Shown::of(&model, 0), 1));

        // What does change is another row, and the ones beside it are still the same.
        model.apply_message_usage(MessageUsage {
            message_id: "m2".to_owned(),
            session_id: "s1".to_owned(),
            output_tokens: 7,
            ..MessageUsage::default()
        });
        let after = Shown::of(&model, 0);
        assert_ne!(after, before);
        assert!(same(&after, 0) && !same(&after, 1));
    }

    #[test]
    fn runs_interleave_by_time_for_the_active_session_only() {
        let model = AppModel {
            active_session_id: Some("s1".to_owned()),
            messages: vec![view("m1", 10), view("m2", 30)],
            sectioned_runs: vec![run("r1", "s1", 20), run("r2", "other", 25)],
            ..AppModel::default()
        };
        let keys: Vec<String> = chat_items(&model, 0).iter().map(ChatItem::key).collect();
        assert_eq!(keys, ["m1", "run-r1", "m2"]);
    }

    #[test]
    fn last_flag_only_on_a_trailing_message() {
        let model = AppModel {
            active_session_id: Some("s1".to_owned()),
            messages: vec![view("m1", 10)],
            sectioned_runs: vec![run("r1", "s1", 20)],
            ..AppModel::default()
        };
        let items = chat_items(&model, 0);
        assert!(matches!(
            items.first(),
            Some(ChatItem::Message { is_last: false, .. })
        ));
        assert!(matches!(items.last(), Some(ChatItem::Run(_))));
    }

    #[test]
    fn runs_before_an_unloaded_page_are_held_back() {
        let model = AppModel {
            active_session_id: Some("s1".to_owned()),
            messages: vec![view("m5", 50)],
            sectioned_runs: vec![run("old", "s1", 5), run("new", "s1", 60)],
            has_more: true,
            ..AppModel::default()
        };
        let keys: Vec<String> = chat_items(&model, 0).iter().map(ChatItem::key).collect();
        assert_eq!(keys, ["m5", "run-new"]);
    }
}
