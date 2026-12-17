//! Production chat viewport: replayed turns, older-page loading and auto-stick.
//!
//! The scroller and the scroll pill are siblings inside `.chat-pane`, so the JS
//! bridge can mark the parent `data-scrolled-up` and CSS reveals the pill.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use dioxus::prelude::*;
use js_sys::Date;
use mesa_proto::{ClientBody, SectionedRunSummary, TableRunSummary, TurnCheckpointSummary};

use crate::bridge;
use crate::model::{ActiveStreamState, AppModel, MessageView};
use crate::ui::chat::message::MessageRow;
use crate::ui::chat::orchestrator_run::OrchestratorRunRow;
use crate::ui::chat::table_run::TableRunRow;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::{Nav, Popup, SettingsPage};
use crate::ui::shell::overlay::Overlay;

const SCROLLER_ID: &str = "chat-scroller";

#[component]
pub fn ChatPane(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
) -> Element {
    // Settled rows from the previous render; a plain cell, not a signal, so
    // building the rows never writes reactive state during render.
    let cache = use_hook(|| Rc::new(RefCell::new(RowCache::default())));
    use_effect(move || {
        // Reading the stream signal re-pins the scroller after each coalesced
        // delta while the user has not scrolled away. Only the subscription is
        // needed here; the live text itself is not gathered.
        drop(stream.read());
        let jump = {
            // Reading the app signal re-pins after new messages, Orchestrator
            // steps and Table text, and re-runs the search jump below.
            let state = app.read();
            state.scroll_target.clone().map(|(session, id)| {
                let active = state.active_session_id.as_deref() == Some(session.as_str());
                let found = state.messages.iter().any(|view| view.msg.id == id);
                let first = state.messages.first().map(|view| view.msg.id.clone());
                (session, id, active, found, state.has_more, first)
            })
        };
        if let Some((_, id, true, found, has_more, first)) = jump {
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
                    let session_id = app.read().active_session_id.clone().unwrap_or_default();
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

    let state = app.read();
    let has_more = state.has_more;
    let keyed = state.providers.iter().any(|provider| provider.has_api_key)
        || state.harnesses.values().any(|info| info.accepts_turns());
    let session_id = state.active_session_id.clone().unwrap_or_default();
    let first_id = state.messages.first().map(|view| view.msg.id.clone());
    let rows = chat_items(&state, &mut cache.borrow_mut());
    drop(state);

    rsx! {
        div { id: "{SCROLLER_ID}", class: "chat-scroller",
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
            }
        }
        button {
            class: "scroll-pill",
            r#type: "button",
            title: "Scroll to latest",
            onclick: move |_| bridge::scroll_chat_to_bottom(SCROLLER_ID),
            Icon { name: IconName::ArrowDown, size: 16 }
        }
    }
}

/// One row of the chat column: a persisted message or an inline
/// Orchestrator run (whose steps never become chat messages).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChatItem {
    Message {
        /// Shared with the pane's row cache; cloning an item copies no text.
        view: Arc<MessageView>,
        checkpoint: Option<TurnCheckpointSummary>,
        is_last: bool,
    },
    Run(SectionedRunSummary),
    Table(TableRunSummary),
}

/// Message rows built by the previous render, keyed by message id. Each
/// render rebuilds it from the rows it actually shows, so a row for a
/// replaced message or a switched session is released with it.
#[derive(Debug, Default)]
struct RowCache {
    views: HashMap<String, Arc<MessageView>>,
    ordering: Ordering,
}

/// One lightweight order entry: `(created_at_ms, rank, source index)`.
type OrderKey = (u64, u8, usize);

/// The order of the last build: the keys it was built from and the sorted
/// result. The sorted result is reused while the keys are unchanged, so a
/// render whose messages, runs and tables did not change sorts nothing.
#[derive(Debug, Default)]
struct Ordering {
    keys: Vec<OrderKey>,
    sorted: Vec<OrderKey>,
}

/// Work counters for [`chat_items`]. Compiled for tests only: production
/// builds keep no counting state and the increments are no-ops.
pub(crate) mod counters {
    #[cfg(test)]
    use std::cell::Cell;

    #[cfg(test)]
    thread_local! {
        static LOOKUPS: Cell<usize> = const { Cell::new(0) };
        static SORTS: Cell<usize> = const { Cell::new(0) };
        static HEAVY_COPIES: Cell<usize> = const { Cell::new(0) };
    }

    /// What one or more `chat_items` calls did since the last [`reset`].
    #[cfg(test)]
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    pub struct Counts {
        pub lookups: usize,
        pub sorts: usize,
        pub heavy_copies: usize,
    }

    #[cfg(test)]
    pub fn reset() {
        LOOKUPS.with(|cell| cell.set(0));
        SORTS.with(|cell| cell.set(0));
        HEAVY_COPIES.with(|cell| cell.set(0));
    }

    #[cfg(test)]
    pub fn read() -> Counts {
        Counts {
            lookups: LOOKUPS.with(Cell::get),
            sorts: SORTS.with(Cell::get),
            heavy_copies: HEAVY_COPIES.with(Cell::get),
        }
    }

    /// One per-message checkpoint probe.
    #[cfg(test)]
    pub fn lookup() {
        LOOKUPS.with(|cell| cell.set(cell.get() + 1));
    }
    #[cfg(not(test))]
    pub fn lookup() {}

    /// One sort of the lightweight order (skipped when already ordered).
    #[cfg(test)]
    pub fn sort() {
        SORTS.with(|cell| cell.set(cell.get() + 1));
    }
    #[cfg(not(test))]
    pub fn sort() {}

    /// One full `MessageView` copy (a row that changed or is new).
    #[cfg(test)]
    pub fn heavy_copy() {
        HEAVY_COPIES.with(|cell| cell.set(cell.get() + 1));
    }
    #[cfg(not(test))]
    pub fn heavy_copy() {}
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
}

/// Messages of the active session interleaved by time with its
/// Orchestrator runs. While older message pages are still unloaded, runs
/// older than the first loaded message are held back so they never
/// float above the history gap.
fn chat_items(state: &AppModel, cache: &mut RowCache) -> Vec<ChatItem> {
    let active = state.active_session_id.as_deref().unwrap_or_default();
    let floor = if state.has_more {
        state
            .messages
            .first()
            .map_or(0, |view| view.msg.created_at_ms)
    } else {
        0
    };
    let in_chat = |session: &str, at: u64| !active.is_empty() && session == active && at >= floor;
    // Checkpoints by message id in one pass; the first row for an id wins.
    let mut checkpoints: HashMap<&str, &TurnCheckpointSummary> =
        HashMap::with_capacity(state.checkpoints.len());
    for row in &state.checkpoints {
        checkpoints.entry(row.message_id.as_str()).or_insert(row);
    }
    // Lightweight entries (time, rank, source index) are ordered, not the
    // rows. Rank 0 messages, 1 Orchestrator runs, 2 Table runs: equal
    // timestamps keep that order, and a stable sort keeps source order
    // within each kind. Inputs may arrive unsorted.
    let mut keys: Vec<OrderKey> = Vec::with_capacity(state.messages.len());
    keys.extend(
        state
            .messages
            .iter()
            .enumerate()
            .map(|(index, view)| (view.msg.created_at_ms, 0, index)),
    );
    keys.extend(
        state
            .sectioned_runs
            .iter()
            .enumerate()
            .filter(|(_, run)| in_chat(&run.session_id, run.created_at_ms))
            .map(|(index, run)| (run.created_at_ms, 1, index)),
    );
    keys.extend(
        state
            .table_runs
            .iter()
            .enumerate()
            .filter(|(_, run)| in_chat(&run.session_id, run.created_at_ms))
            .map(|(index, run)| (run.created_at_ms, 2, index)),
    );
    retain_order(&mut cache.ordering, keys);
    let previous = std::mem::take(&mut cache.views);
    let mut views: HashMap<String, Arc<MessageView>> = HashMap::with_capacity(state.messages.len());
    let mut items: Vec<ChatItem> = Vec::with_capacity(cache.ordering.sorted.len());
    for &(_, rank, index) in &cache.ordering.sorted {
        let item = match rank {
            0 => {
                let view = &state.messages[index];
                counters::lookup();
                // Reuse the previous row when its message is unchanged; a
                // same-id edit with the same length still differs and is copied.
                let shared = match previous.get(&view.msg.id) {
                    Some(prior) if **prior == *view => Arc::clone(prior),
                    _ => {
                        counters::heavy_copy();
                        Arc::new(view.clone())
                    }
                };
                views.insert(view.msg.id.clone(), Arc::clone(&shared));
                ChatItem::Message {
                    view: shared,
                    checkpoint: checkpoints
                        .get(view.msg.id.as_str())
                        .map(|row| (*row).clone()),
                    is_last: false,
                }
            }
            1 => ChatItem::Run(state.sectioned_runs[index].clone()),
            _ => ChatItem::Table(state.table_runs[index].clone()),
        };
        items.push(item);
    }
    cache.views = views;
    // Only a trailing message is the last one (a run may end the column).
    if let Some(ChatItem::Message { is_last, .. }) = items.last_mut() {
        *is_last = true;
    }
    items
}

/// Brings `ordering` up to date with `keys`. Unchanged keys keep the sorted
/// order they were sorted into; otherwise the keys are sorted once (skipped
/// when they already are in order).
fn retain_order(ordering: &mut Ordering, keys: Vec<OrderKey>) {
    if ordering.keys == keys {
        return;
    }
    let mut sorted = keys.clone();
    if !is_ordered(&sorted) {
        counters::sort();
        sorted.sort_by_key(|&(at, rank, _)| (at, rank));
    }
    ordering.keys = keys;
    ordering.sorted = sorted;
}

/// Whether the lightweight order is already sorted by (time, rank).
fn is_ordered(order: &[OrderKey]) -> bool {
    order
        .windows(2)
        .all(|pair| (pair[0].0, pair[0].1) <= (pair[1].0, pair[1].1))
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
            is_last,
        } => rsx! {
            MessageRow { app, stream, view, overlay, checkpoint, is_last }
        },
        ChatItem::Run(run) => rsx! {
            OrchestratorRunRow { app, run, stream, overlay }
        },
        ChatItem::Table(run) => rsx! {
            TableRunRow { app, run, stream }
        },
    }
}

/// The serif greeting for the local hour.
fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        17..=21 => "Good evening",
        _ => "Hello, night owl",
    }
}

/// A new chat: a big left-aligned greeting with the project chip, and the
/// two latest chats of this project above the composer.
#[component]
fn EmptyState(keyed: bool, app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    let hello = greeting(Date::new_0().get_hours());
    let (first, second) = hello.split_once(", ").unwrap_or((hello, ""));
    let project = app.read().active_project_name();
    let mut recent = app.read().visible_sessions();
    recent.sort_by(|a, b| b.updated_at_ms.cmp(&a.updated_at_ms));
    recent.truncate(2);
    rsx! {
        div { class: "empty-state",
            h1 { class: "empty-greeting",
                if second.is_empty() {
                    "{first}"
                } else {
                    "{first},"
                    br {}
                    "{second}"
                }
            }
            button {
                class: "tag project-chip",
                r#type: "button",
                title: "Choose the project for this chat",
                onclick: move |_| {
                    let mut layer = nav.popup;
                    layer.set(Popup::Projects);
                },
                "{project}"
                Icon { name: IconName::ChevronDown, size: 12 }
            }
            if !keyed {
                button {
                    class: "pill-btn",
                    r#type: "button",
                    onclick: move |_| nav.open_settings(app, SettingsPage::Providers),
                    "Add an API key"
                }
            }
            if !recent.is_empty() {
                div { class: "pickup",
                    div { class: "pickup-label", "Pick up again" }
                    div { class: "pickup-cards",
                        for (index, session) in recent.into_iter().enumerate() {
                            {
                                let id = session.id.clone();
                                let class = if index == 0 {
                                    "pickup-card tone-sage"
                                } else {
                                    "pickup-card tone-clay"
                                };
                                rsx! {
                                    button {
                                        key: "{session.id}",
                                        class,
                                        r#type: "button",
                                        onclick: move |_| bridge::send_body(ClientBody::SelectSession {
                                            session_id: id.clone(),
                                        }),
                                        span { class: "pickup-title", "{session.title}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{ChatMessage, MessageRole, MessageStatus, SectionedRunSummary};

    use std::sync::Arc;

    use mesa_proto::{TableRunSummary, TurnCheckpointSummary};

    use super::{chat_items, counters, greeting, ChatItem, RowCache};
    use crate::chat::StreamingDoc;
    use crate::model::{AppModel, MessageView};

    fn view(id: &str, at: u64) -> MessageView {
        MessageView {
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
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            },
            doc: StreamingDoc::default(),
            tool_capped: false,
            tool_marks: Vec::new(),
            live_trace: None,
        }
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

    fn table(id: &str, session: &str, at: u64) -> TableRunSummary {
        TableRunSummary {
            id: id.to_owned(),
            session_id: session.to_owned(),
            created_at_ms: at,
            ..TableRunSummary::default()
        }
    }

    fn checkpoint(message: &str, files: u32, reverted: bool) -> TurnCheckpointSummary {
        TurnCheckpointSummary {
            message_id: message.to_owned(),
            session_id: "s1".to_owned(),
            files_changed: files,
            insertions: 3,
            deletions: 1,
            reverted,
            ..TurnCheckpointSummary::default()
        }
    }

    /// Messages with repeated, out-of-order timestamps, runs and Table runs
    /// that tie with them, a foreign-session run, checkpoints that are
    /// missing, reverted and duplicated, and an optional older-page floor.
    fn busy_model(count: usize, has_more: bool) -> AppModel {
        let span = (count / 2 + 1) as u64;
        let messages = (0..count)
            .map(|i| view(&format!("m{i}"), (i as u64 * 37) % span + 5))
            .collect();
        let sectioned_runs = (0..count / 10)
            .map(|i| {
                let session = if i % 4 == 3 { "other" } else { "s1" };
                run(&format!("r{i}"), session, (i as u64 * 53) % span)
            })
            .collect();
        let table_runs = (0..count / 20)
            .map(|i| table(&format!("t{i}"), "s1", (i as u64 * 29) % span))
            .collect();
        let checkpoints = (0..count)
            .filter(|i| i % 3 == 0)
            .flat_map(|i| {
                let id = format!("m{i}");
                let mut rows = vec![checkpoint(&id, (i % 5) as u32 + 1, i % 7 == 0)];
                if i % 30 == 0 {
                    // A duplicate row for the same message: the first one wins.
                    rows.push(checkpoint(&id, 99, false));
                }
                rows
            })
            .collect();
        AppModel {
            active_session_id: Some("s1".to_owned()),
            messages,
            sectioned_runs,
            table_runs,
            checkpoints,
            has_more,
            ..AppModel::default()
        }
    }

    type Row = (String, bool, Option<TurnCheckpointSummary>);

    fn rows_of(items: &[ChatItem]) -> Vec<Row> {
        items
            .iter()
            .map(|item| match item {
                ChatItem::Message {
                    checkpoint,
                    is_last,
                    ..
                } => (item.key(), *is_last, checkpoint.clone()),
                ChatItem::Run(_) | ChatItem::Table(_) => (item.key(), false, None),
            })
            .collect()
    }

    /// Test-only reference: the plain scan-and-sort the production index must
    /// agree with on keys, checkpoints and the trailing-message flag.
    fn reference_rows(model: &AppModel) -> Vec<Row> {
        let active = model.active_session_id.clone().unwrap_or_default();
        let floor = if model.has_more {
            model
                .messages
                .first()
                .map_or(0, |view| view.msg.created_at_ms)
        } else {
            0
        };
        let mut timed: Vec<(u64, Row)> = Vec::new();
        for view in &model.messages {
            let checkpoint = model
                .checkpoints
                .iter()
                .find(|row| row.message_id == view.msg.id)
                .cloned();
            timed.push((
                view.msg.created_at_ms,
                (view.msg.id.clone(), false, checkpoint),
            ));
        }
        for run in &model.sectioned_runs {
            if !active.is_empty() && run.session_id == active && run.created_at_ms >= floor {
                timed.push((run.created_at_ms, (format!("run-{}", run.id), false, None)));
            }
        }
        for run in &model.table_runs {
            if !active.is_empty() && run.session_id == active && run.created_at_ms >= floor {
                timed.push((
                    run.created_at_ms,
                    (format!("table-{}", run.id), false, None),
                ));
            }
        }
        // Stable: messages, then runs, then tables at equal times.
        timed.sort_by_key(|(at, _)| *at);
        let mut rows: Vec<Row> = timed.into_iter().map(|(_, row)| row).collect();
        if let Some(last) = rows.last_mut() {
            if !last.0.starts_with("run-") && !last.0.starts_with("table-") {
                last.1 = true;
            }
        }
        rows
    }

    fn message_content(items: &[ChatItem], id: &str) -> Option<String> {
        items.iter().find_map(|item| match item {
            ChatItem::Message { view, .. } if view.msg.id == id => Some(view.msg.content.clone()),
            _ => None,
        })
    }

    #[test]
    fn index_matches_the_reference_scan_at_every_size() {
        for count in [10, 100, 500] {
            for has_more in [false, true] {
                let model = busy_model(count, has_more);
                counters::reset();
                let items = chat_items(&model, &mut RowCache::default());
                assert_eq!(
                    rows_of(&items),
                    reference_rows(&model),
                    "count {count} has_more {has_more}"
                );
                // One checkpoint probe per message, never one per checkpoint.
                assert_eq!(counters::read().lookups, count);
            }
        }
    }

    #[test]
    fn ordered_input_is_not_resorted_and_unordered_input_sorts_once() {
        let mut model = busy_model(100, false);
        model.messages.sort_by_key(|view| view.msg.created_at_ms);
        model.sectioned_runs.clear();
        model.table_runs.clear();
        counters::reset();
        let _ = chat_items(&model, &mut RowCache::default());
        assert_eq!(counters::read().sorts, 0);
        model.messages.reverse();
        counters::reset();
        let _ = chat_items(&model, &mut RowCache::default());
        assert_eq!(counters::read().sorts, 1);
    }

    /// One warm cache, unsorted messages with Orchestrator and Table runs:
    /// the first build sorts once, and an unrelated update (a setting, or a
    /// checkpoint that moves no row) sorts nothing and matches the reference.
    #[test]
    fn warm_cache_keeps_the_order_across_unrelated_updates() {
        let mut model = busy_model(100, false);
        let mut cache = RowCache::default();
        counters::reset();
        let _ = chat_items(&model, &mut cache);
        assert_eq!(counters::read().sorts, 1);
        model.usage_footer_enabled = !model.usage_footer_enabled;
        model.apply_checkpoint(checkpoint("m3", 7, false));
        counters::reset();
        let items = chat_items(&model, &mut cache);
        assert_eq!(counters::read().sorts, 0);
        assert_eq!(rows_of(&items), reference_rows(&model));
        counters::reset();
        let _ = chat_items(&model, &mut cache);
        assert_eq!(counters::read().sorts, 0);
    }

    /// Every change that moves rows (a timestamp, a reorder, a prepended
    /// page, a filtered kind, a session switch, a lifted paging floor)
    /// re-sorts at most once, matches the reference, then settles to zero.
    #[test]
    fn moved_inputs_resort_once_and_match_the_reference() {
        fn check(model: &AppModel, cache: &mut RowCache, what: &str) {
            counters::reset();
            let items = chat_items(model, cache);
            assert!(counters::read().sorts <= 1, "{what}");
            assert_eq!(rows_of(&items), reference_rows(model), "{what}");
            counters::reset();
            let _ = chat_items(model, cache);
            assert_eq!(counters::read().sorts, 0, "{what}: warm repeat");
        }
        let mut model = busy_model(100, true);
        let mut cache = RowCache::default();
        check(&model, &mut cache, "first build");
        model.messages[5].msg.created_at_ms = 999;
        check(&model, &mut cache, "a timestamp moved");
        model.messages.reverse();
        check(&model, &mut cache, "messages reordered");
        model.messages.insert(0, view("older", 1));
        check(&model, &mut cache, "an older page prepended");
        model.sectioned_runs.clear();
        check(&model, &mut cache, "runs filtered out");
        model.active_session_id = Some("other".to_owned());
        check(&model, &mut cache, "session switched");
        model.active_session_id = Some("s1".to_owned());
        model.has_more = false;
        check(&model, &mut cache, "paging floor lifted");
    }

    #[test]
    fn unrelated_setting_change_copies_no_message() {
        let mut model = busy_model(100, false);
        let mut cache = RowCache::default();
        let first = chat_items(&model, &mut cache);
        counters::reset();
        model.usage_footer_enabled = !model.usage_footer_enabled;
        let second = chat_items(&model, &mut cache);
        assert_eq!(counters::read().heavy_copies, 0);
        assert_eq!(rows_of(&first), rows_of(&second));
        for (before, after) in first.iter().zip(&second) {
            if let (ChatItem::Message { view: a, .. }, ChatItem::Message { view: b, .. }) =
                (before, after)
            {
                assert!(Arc::ptr_eq(a, b));
            }
        }
    }

    #[test]
    fn same_id_edit_with_equal_length_still_appears() {
        let mut model = busy_model(10, false);
        let mut cache = RowCache::default();
        let _ = chat_items(&model, &mut cache);
        // `view()` writes "hi"; "yo" has the same length and timestamp.
        model.messages[3].msg.content = "yo".to_owned();
        counters::reset();
        let items = chat_items(&model, &mut cache);
        assert_eq!(counters::read().heavy_copies, 1);
        assert_eq!(message_content(&items, "m3").as_deref(), Some("yo"));
    }

    #[test]
    fn session_switch_releases_the_old_rows() {
        let mut model = busy_model(50, false);
        let mut cache = RowCache::default();
        let _ = chat_items(&model, &mut cache);
        assert_eq!(cache.views.len(), 50);
        model.active_session_id = Some("s2".to_owned());
        model.messages = (0..3).map(|i| view(&format!("n{i}"), i)).collect();
        let items = chat_items(&model, &mut cache);
        assert_eq!(items.len(), 3);
        assert_eq!(cache.views.len(), 3);
        assert!(!cache.views.contains_key("m1"));
    }

    #[test]
    fn changed_checkpoint_updates_its_pill_without_copying_the_message() {
        let mut model = busy_model(30, false);
        let mut cache = RowCache::default();
        let _ = chat_items(&model, &mut cache);
        model.apply_checkpoint(checkpoint("m3", 7, false));
        counters::reset();
        let items = chat_items(&model, &mut cache);
        assert_eq!(counters::read().heavy_copies, 0);
        let files = items.iter().find_map(|item| match item {
            ChatItem::Message {
                view, checkpoint, ..
            } if view.msg.id == "m3" => checkpoint.as_ref().map(|row| row.files_changed),
            _ => None,
        });
        assert_eq!(files, Some(7));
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

    #[test]
    fn runs_interleave_by_time_for_the_active_session_only() {
        let model = AppModel {
            active_session_id: Some("s1".to_owned()),
            messages: vec![view("m1", 10), view("m2", 30)],
            sectioned_runs: vec![run("r1", "s1", 20), run("r2", "other", 25)],
            ..AppModel::default()
        };
        let keys: Vec<String> = chat_items(&model, &mut RowCache::default())
            .iter()
            .map(ChatItem::key)
            .collect();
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
        let items = chat_items(&model, &mut RowCache::default());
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
        let keys: Vec<String> = chat_items(&model, &mut RowCache::default())
            .iter()
            .map(ChatItem::key)
            .collect();
        assert_eq!(keys, ["m5", "run-new"]);
    }
}
