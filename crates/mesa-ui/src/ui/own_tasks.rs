//! What models have set up by themselves: cards below the answer that made it, a mark where a
//! model woke up, and a page with all of it.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use js_sys::Date;
use mesa_proto::{
    own_words, ClientBody, OwnRun, OwnTask, OwnTaskKind, OwnTaskState, OwnTasksOp, Trigger,
    OWN_TASK,
};
use wasm_bindgen::JsValue;

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::parts::{FieldLabel, Group, GroupNote, StepRow, SwitchRow};
use crate::ui::kit::Tile;
use crate::ui::shell::nav::{Nav, View};

const DAY_MS: u64 = 86_400_000;
const DAY_MIN: u32 = 24 * 60;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
/// How much one tap changes the limit of a day.
const LIMIT_STEP: u32 = 5;

fn ask(op: OwnTasksOp) {
    bridge::send_body(ClientBody::OwnTasks(op));
}

/// Hour and minute, day, month and the days since 1970, all where the user is.
fn clock(ms: u64) -> (String, String, i64) {
    let date = Date::new(&JsValue::from_f64(ms as f64));
    let time = format!("{:02}:{:02}", date.get_hours(), date.get_minutes());
    let month = MONTHS.get(date.get_month() as usize).copied();
    let day = format!("{} {}", date.get_date(), month.unwrap_or_default());
    let local = ms as f64 - date.get_timezone_offset() * 60_000.0;
    (time, day, (local / DAY_MS as f64).floor() as i64)
}

/// "at 08:40", "every day at 08:00", "when GitHub is done"
fn when(trigger: &Trigger, now: u64) -> String {
    if !trigger.until.is_empty() {
        return trigger.until.clone();
    }
    let (time, day, number) = clock(trigger.next_ms);
    let today = clock(now).2;
    match (trigger.check.is_empty(), trigger.every_min) {
        (false, _) => "when its check succeeds".to_owned(),
        (_, DAY_MIN) => format!("every day at {time}"),
        (_, 1..) => every(trigger.every_min, &time),
        _ if number == today => format!("at {time}"),
        _ if number == today + 1 => format!("tomorrow at {time}"),
        _ => format!("{day} at {time}"),
    }
}

fn every(minutes: u32, time: &str) -> String {
    match minutes {
        _ if minutes.is_multiple_of(DAY_MIN) => {
            format!("every {} days at {time}", minutes / DAY_MIN)
        }
        60 => "every hour".to_owned(),
        _ if minutes.is_multiple_of(60) => format!("every {} hours", minutes / 60),
        _ => format!("every {minutes} minutes"),
    }
}

/// "ends in 6 days", for what comes again.
fn ends(trigger: &Trigger, now: u64) -> Option<String> {
    let days = trigger.ends_ms.saturating_sub(now).div_ceil(DAY_MS);
    let comes_again = trigger.every_min > 0 && trigger.check.is_empty();
    comes_again.then(|| match days {
        0 | 1 => "ends today".to_owned(),
        _ => format!("ends in {days} days"),
    })
}

fn took(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds / 3600 {
        0 => format!("{}:{:02}", seconds / 60, seconds % 60),
        hours => format!("{hours}:{:02}:{:02}", seconds / 60 % 60, seconds % 60),
    }
}

/// How a task is now.
fn state(row: &OwnTask, run: &OwnRun, now: u64) -> String {
    match &row.state {
        OwnTaskState::Waiting => "waits for its turn".to_owned(),
        OwnTaskState::Held => "today's limit is reached".to_owned(),
        OwnTaskState::Running => format!("running {}", took(now.saturating_sub(run.began_ms))),
        OwnTaskState::Done => {
            format!(
                "done in {}",
                took(run.ended_ms.saturating_sub(run.began_ms))
            )
        }
        OwnTaskState::Stopped => "stopped".to_owned(),
        OwnTaskState::Failed(why) => why.clone(),
    }
}

/// How it stands, in a few words. `is_on`: the user lets models do this.
fn how_it_is(row: &OwnTask, now: u64, is_on: bool) -> String {
    match (&row.kind, &row.state) {
        (_, OwnTaskState::Waiting) if !is_on => "switched off".to_owned(),
        (OwnTaskKind::Trigger(trigger), OwnTaskState::Waiting) => when(trigger, now),
        (OwnTaskKind::Trigger(_), _) => "today's limit is reached".to_owned(),
        (OwnTaskKind::Task(run), _) => state(row, run, now),
    }
}

/// The time, each second while something is running.
fn use_now(is_running: bool) -> u64 {
    let mut now = use_signal(|| Date::now() as u64);
    use_effect(use_reactive!(|is_running| {
        now.set(Date::now() as u64);
        if is_running {
            spawn(async move {
                loop {
                    TimeoutFuture::new(1000).await;
                    now.set(Date::now() as u64);
                }
            });
        }
    }));
    now()
}

fn icon(row: &OwnTask) -> IconName {
    match row.kind {
        OwnTaskKind::Trigger(_) => IconName::Alarm,
        OwnTaskKind::Task(_) => IconName::Task,
    }
}

fn open_chat(app: Signal<AppModel>, nav: Nav, row: &OwnTask) {
    let session_id = match &row.kind {
        OwnTaskKind::Task(run) => run.runs_in.clone(),
        OwnTaskKind::Trigger(_) => row.session_id.clone(),
    };
    bridge::send_body(ClientBody::SelectSession { session_id });
    nav.select(app, View::Chat);
}

/// The button at the end: let it run now, stop it, or go to its chat.
#[component]
fn RowButtons(row: OwnTask) -> Element {
    let (stop, run) = (row.id.clone(), row.id.clone());
    let name = match row.kind {
        OwnTaskKind::Trigger(_) => IconName::Close,
        OwnTaskKind::Task(_) => IconName::Stop,
    };
    rsx! {
        if row.state == OwnTaskState::Held {
            button {
                class: "btn ghost small",
                r#type: "button",
                onclick: move |event| {
                    event.stop_propagation();
                    ask(OwnTasksOp::RunNow { id: run.clone() });
                },
                "Run"
            }
        }
        if row.is_open() {
            button {
                class: "icon-btn small",
                r#type: "button",
                title: "Stop",
                onclick: move |event| {
                    event.stop_propagation();
                    ask(OwnTasksOp::Stop { id: stop.clone() });
                },
                Icon { name, size: 20 }
            }
        } else {
            span { class: "own-go", Icon { name: IconName::ChevronRight, size: 18 } }
        }
    }
}

/// Below an answer: what it has set up.
#[component]
pub fn OwnCards(app: Signal<AppModel>, message_id: String) -> Element {
    let rows: Vec<OwnTask> = {
        let model = app.read();
        let rows = model.own_tasks.rows.iter();
        rows.filter(|row| row.message_id == message_id)
            .cloned()
            .collect()
    };
    rsx! {
        for row in rows {
            OwnCard { key: "{row.id}", app, row }
        }
    }
}

#[component]
fn OwnCard(app: Signal<AppModel>, row: OwnTask) -> Element {
    let nav = use_context::<Nav>();
    let now = use_now(row.state == OwnTaskState::Running);
    let is_task = matches!(row.kind, OwnTaskKind::Task(_));
    let words = how_it_is(&row, now, app.read().own_tasks.allowed);
    let kind = if is_task { "Task · " } else { "" };
    let to_open = row.clone();
    rsx! {
        div {
            class: if is_task { "own-card opens" } else { "own-card" },
            onclick: move |_| if is_task { open_chat(app, nav, &to_open) },
            span { class: "own-icon", Icon { name: icon(&row), size: 18 } }
            div { class: "own-words",
                strong { "{row.name}" }
                small { "{kind}{words}" }
            }
            RowButtons { row }
        }
    }
}

/// In the place of the user's words, where Mesa has given a model its own.
#[component]
pub fn OwnMark(text: String, at_ms: u64) -> Element {
    let mut opened = use_signal(|| false);
    let Some((name, what)) = own_words(&text) else {
        return rsx! {};
    };
    let time = clock(at_ms).0;
    let is_task = text.starts_with(OWN_TASK);
    let (icon, lead) = match is_task {
        true => (IconName::Task, "Task of another chat"),
        false => (IconName::Alarm, "Woke up by itself"),
    };
    rsx! {
        button {
            class: "own-mark",
            r#type: "button",
            aria_expanded: opened().to_string(),
            onclick: move |_| opened.toggle(),
            Icon { name: icon, size: 16 }
            "{lead} · {time}"
        }
        if opened() {
            div { class: "own-what",
                strong { "{name}" }
                p { "{what}" }
            }
        }
    }
}

/// How many run and wait, for the menu. `None`: there is nothing.
pub fn summary(app: &AppModel) -> Option<String> {
    let count = |is_it: fn(&OwnTaskState) -> bool| {
        let rows = app.own_tasks.rows.iter();
        rows.filter(|row| is_it(&row.state)).count()
    };
    let running = count(|state| *state == OwnTaskState::Running);
    let waiting = count(|state| matches!(state, OwnTaskState::Waiting | OwnTaskState::Held));
    match (running, waiting) {
        (0, 0) => None,
        (0, _) if !app.own_tasks.allowed => Some("Switched off".to_owned()),
        (0, _) => Some(format!("{waiting} waiting")),
        (_, 0) => Some(format!("{running} running")),
        _ => Some(format!("{running} running · {waiting} waiting")),
    }
}

/// Everything of it, and the rules for all models.
#[component]
pub fn OwnTasksPage(app: Signal<AppModel>) -> Element {
    let all = app.read().own_tasks.clone();
    let is_running = |row: &OwnTask| row.state == OwnTaskState::Running;
    let now = use_now(all.rows.iter().any(is_running));
    let (open, mut over): (Vec<_>, Vec<_>) = all.rows.into_iter().partition(OwnTask::is_open);
    let (running, waiting): (Vec<_>, Vec<_>) = open.into_iter().partition(is_running);
    over.reverse();
    let is_empty = running.is_empty() && waiting.is_empty() && over.is_empty();
    let (allowed, limit) = (all.allowed, all.per_day);
    let parts = [
        ("Running now", running),
        ("Waiting", waiting),
        ("Over", over),
    ];
    rsx! {
        div { class: "page own-page",
            if is_empty {
                GroupNote {
                    text: "Models can wake themselves up again, at a time or when something is done, and give work to a task that runs beside the chat. You see all of it here."
                        .to_owned(),
                }
            }
            for (title , rows) in parts {
                if !rows.is_empty() {
                    FieldLabel { text: title.to_owned() }
                    Group {
                        for row in rows {
                            PageRow { key: "{row.id}", app, row, now }
                        }
                    }
                }
            }
            FieldLabel { text: "For all models".to_owned() }
            Group {
                SwitchRow {
                    label: "Models may do this".to_owned(),
                    sub: match allowed {
                        true => "They decide by themselves if it helps",
                        false => "Off: nothing wakes up or begins",
                    }
                        .to_owned(),
                    on: allowed,
                    on_toggle: move |()| ask(OwnTasksOp::Allow(!allowed)),
                }
                StepRow {
                    label: "At most each day".to_owned(),
                    sub: format!("{} today. After that they wait for you.", all.used_today),
                    value: limit,
                    can_decrease: limit > LIMIT_STEP,
                    can_increase: true,
                    on_decrease: move |()| ask(OwnTasksOp::PerDay(limit - LIMIT_STEP)),
                    on_increase: move |()| ask(OwnTasksOp::PerDay(limit + LIMIT_STEP)),
                }
            }
            GroupNote {
                text: "Waking up and tasks cost tokens like your own questions. Waiting and checks cost none."
                    .to_owned(),
            }
        }
    }
}

#[component]
fn PageRow(app: Signal<AppModel>, row: OwnTask, now: u64) -> Element {
    let nav = use_context::<Nav>();
    let chat = {
        let model = app.read();
        let chat = model.sessions.iter().find(|one| one.id == row.session_id);
        chat.map(|chat| chat.title.clone())
    };
    let is_on = app.read().own_tasks.allowed;
    let mut words = vec![capital(&how_it_is(&row, now, is_on))];
    if let OwnTaskKind::Trigger(trigger) = &row.kind {
        words.extend(ends(trigger, now).filter(|_| is_on));
    }
    words.extend(chat);
    let words = words.join(" · ");
    let to_open = row.clone();
    rsx! {
        div {
            class: "kit-row",
            role: "button",
            onclick: move |_| open_chat(app, nav, &to_open),
            Tile { icon: icon(&row) }
            span { class: "kit-row-text",
                span { class: "kit-row-label", "{row.name}" }
                span { class: "kit-row-sub", "{words}" }
            }
            RowButtons { row }
        }
    }
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters
        .next()
        .map(|letter| letter.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_said_as_people_say_them() {
        assert_eq!(every(30, "08:00"), "every 30 minutes");
        assert_eq!(every(60, "08:00"), "every hour");
        assert_eq!(every(180, "08:00"), "every 3 hours");
        assert_eq!(every(2 * DAY_MIN, "08:00"), "every 2 days at 08:00");
        assert_eq!(took(80_000), "1:20");
        assert_eq!(took(3_725_000), "1:02:05");
        assert_eq!(capital("when it is done"), "When it is done");
        let trigger = Trigger {
            every_min: DAY_MIN,
            ends_ms: 6 * DAY_MS,
            ..Trigger::default()
        };
        assert_eq!(ends(&trigger, 1).as_deref(), Some("ends in 6 days"));
        assert_eq!(ends(&Trigger::default(), 1), None);
    }
}
