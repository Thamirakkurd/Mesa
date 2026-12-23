//! The list of the work, above the text box, while a model works on something with several
//! steps. The model keeps it with its own tool; what the user moves is said to the model.

use dioxus::prelude::*;
use js_sys::Reflect;
use mesa_proto::{MessageRole, ToolCallDelta};
use wasm_bindgen::{prelude::Closure, JsCast, JsValue};

use crate::model::{ActiveStreamState, AppModel};
use crate::ui::chat::composer::say_now;
use crate::ui::chat::step_facts::{Progress, Step, TaskChange};
use crate::ui::kit::icons::{Icon, IconName};

/// One entry of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    /// The model's own name for it, or its words.
    id: String,
    text: String,
    /// What it says while this is being done.
    doing: String,
    progress: Progress,
    /// It came after the user's newest words.
    new: bool,
}

/// Something in the chat, the oldest first.
pub enum Event<'a> {
    UserSpoke,
    Call(&'a ToolCallDelta),
}

/// The newest list, out of everything that happened in the chat.
pub fn work_list<'a>(events: impl Iterator<Item = Event<'a>>) -> Vec<Work> {
    let mut list: Vec<Work> = Vec::new();
    let mut before: Vec<String> = Vec::new();
    for event in events {
        let call = match event {
            Event::UserSpoke => {
                before = list.iter().map(|work| work.id.clone()).collect();
                continue;
            }
            Event::Call(call) => call,
        };
        let step = Step::of(call);
        let plan = step.plan();
        if !plan.is_empty() {
            let work = |(progress, text): (Progress, String)| Work {
                id: text.clone(),
                doing: text.clone(),
                text,
                progress,
                new: false,
            };
            list = plan.into_iter().map(work).collect();
        }
        match step.task() {
            Some(TaskChange::New { id, text, doing }) => {
                // What was finished before belongs to other work.
                if list.iter().all(|work| work.progress == Progress::Done) {
                    list.clear();
                }
                list.push(Work {
                    doing: doing.unwrap_or_else(|| text.clone()),
                    id,
                    text,
                    progress: Progress::Later,
                    new: false,
                });
            }
            Some(TaskChange::Gone { id }) => list.retain(|work| work.id != id),
            Some(TaskChange::Changed { id, text, progress }) => {
                if let Some(work) = list.iter_mut().find(|work| work.id == id) {
                    if let Some(text) = text {
                        work.doing.clone_from(&text);
                        work.text = text;
                    }
                    work.progress = progress.unwrap_or(work.progress);
                }
            }
            None => {}
        }
    }
    for work in &mut list {
        work.new = !before.is_empty() && !before.contains(&work.id);
    }
    list
}

/// The list of the open chat, with the steps of the answer that is being written.
fn list_of(app: &AppModel, stream: &ActiveStreamState) -> Vec<Work> {
    let events = app.messages.iter().flat_map(|view| {
        let live = stream.by_id.get(&view.msg.id);
        let calls = live.map_or(&view.msg.tool_trace, |live| &live.tool_trace);
        let spoke = (view.msg.role == MessageRole::User).then_some(Event::UserSpoke);
        spoke.into_iter().chain(calls.iter().map(Event::Call))
    });
    work_list(events)
}

/// What the user wants when a step was dragged to another place.
fn moved(list: &[Work], from: usize, to: usize) -> Option<String> {
    let text = &list.get(from)?.text;
    let mut rest: Vec<&Work> = list.iter().collect();
    rest.remove(from);
    let open = |work: &&&Work| work.progress != Progress::Done;
    // What is done or running stays where it is.
    let next = rest.iter().skip(to).find(open);
    match next {
        Some(next) if next.progress == Progress::Later => {
            Some(format!("Do “{text}” before “{}”.", next.text))
        }
        Some(_) => Some(format!("Do “{text}” next.")),
        None => Some(format!("Do “{text}” last.")),
    }
}

/// `mesa-motion.js` tells here which row was dropped where.
fn install_drop_handler(app: Signal<AppModel>, list: Memo<Vec<Work>>) {
    use_hook(move || {
        let callback = Closure::wrap(Box::new(move |from: usize, to: usize| {
            if from == to {
                return;
            }
            if let Some(words) = moved(&list.peek(), from, to) {
                say_now(app, &words);
            }
        }) as Box<dyn FnMut(usize, usize)>);
        let _ = Reflect::set(
            &js_sys::global(),
            &JsValue::from_str("onMesaWorkMoved"),
            callback.as_ref().unchecked_ref(),
        );
        callback.forget();
    });
}

#[component]
pub fn WorkListCard(app: Signal<AppModel>, stream: Signal<ActiveStreamState>) -> Element {
    let list = use_memo(move || list_of(&app.read(), &stream.read()));
    install_drop_handler(app, list);
    let mut open = use_signal(|| false);
    let list = list();
    let done = list.iter().filter(|w| w.progress == Progress::Done).count();
    let running = list.iter().find(|work| work.progress == Progress::Now);
    let next = list.iter().find(|work| work.progress == Progress::Later);
    let Some(now) = running.or(next) else {
        return rsx! {};
    };
    let count = list.len();
    let part = 100 * done / count;
    rsx! {
        div { class: if open() { "work-list open" } else { "work-list" },
            button {
                class: "work-head",
                r#type: "button",
                aria_expanded: open().to_string(),
                onclick: move |_| open.toggle(),
                Ring { part, turns: true }
                span { class: "work-now", "{now.doing}" }
                span { class: "work-count", "{done} of {count}" }
                Icon { name: IconName::ChevronDown, size: 18 }
            }
            if open() {
                div { class: "work-rows",
                    for work in list {
                        WorkRow { key: "{work.id}", work }
                    }
                }
            }
        }
    }
}

#[component]
fn WorkRow(work: Work) -> Element {
    let class = match work.progress {
        Progress::Done => "work-row done",
        Progress::Now => "work-row now",
        Progress::Later => "work-row later",
    };
    rsx! {
        div { class: "{class}",
            match work.progress {
                Progress::Done => rsx! {
                    span { class: "work-mark",
                        Icon { name: IconName::Check, size: 15 }
                    }
                },
                Progress::Now => rsx! { Ring { part: 30, turns: true } },
                Progress::Later => rsx! { span { class: "work-mark" } },
            }
            span { class: "work-text", "{work.text}" }
            if work.new {
                span { class: "work-new", "New" }
            }
            if work.progress == Progress::Later {
                span { class: "work-grip", title: "Move",
                    Icon { name: IconName::Menu, size: 18 }
                }
            }
        }
    }
}

/// How much is done, as a ring.
#[component]
fn Ring(part: usize, turns: bool) -> Element {
    // A ring that is almost empty would look like nothing.
    let part = part.clamp(8, 100);
    rsx! {
        svg {
            class: if turns { "work-ring turns" } else { "work-ring" },
            width: "26",
            height: "26",
            view_box: "0 0 26 26",
            "aria-hidden": "true",
            circle { cx: "13", cy: "13", r: "10" }
            circle {
                class: "part",
                cx: "13",
                cy: "13",
                r: "10",
                "pathLength": "100",
                "stroke-dasharray": "{part} 100",
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, arguments: &str, result: &str) -> ToolCallDelta {
        ToolCallDelta {
            id: String::new(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
            result: Some(result.to_owned()),
            failed: false,
        }
    }

    fn shown(list: &[Work]) -> Vec<(&str, Progress, bool)> {
        list.iter()
            .map(|work| (work.text.as_str(), work.progress, work.new))
            .collect()
    }

    #[test]
    fn the_newest_plan_counts_and_later_wishes_are_new() {
        let first = call(
            "update_steps",
            r#"{"steps":[{"step":"Find it","status":"completed"},{"step":"Test it","status":"in_progress"}]}"#,
            "OK",
        );
        let second = call(
            "TodoWrite",
            r#"{"todos":[{"content":"Find it","status":"completed"},{"content":"Shorten it","status":"pending"},{"content":"Test it","status":"in_progress"}]}"#,
            "OK",
        );
        let events = [
            Event::UserSpoke,
            Event::Call(&first),
            Event::UserSpoke,
            Event::Call(&second),
        ];
        let list = work_list(events.into_iter());
        assert_eq!(
            shown(&list),
            [
                ("Find it", Progress::Done, false),
                ("Shorten it", Progress::Later, true),
                ("Test it", Progress::Now, false),
            ]
        );
    }

    #[test]
    fn single_tasks_make_a_list_too() {
        let created = |n: usize, text: &str| {
            call(
                "TaskCreate",
                &format!(r#"{{"subject":"{text}","description":"d","activeForm":"Doing {text}"}}"#),
                &format!("Task #{n} created successfully: {text}"),
            )
        };
        let update = |json: &str| call("TaskUpdate", json, "Updated task");
        let calls = [
            created(1, "old"),
            update(r#"{"taskId":"1","status":"completed"}"#),
            created(2, "left"),
            created(3, "right"),
            created(4, "up"),
            update(r#"{"taskId":"2","status":"in_progress"}"#),
            update(r#"{"taskId":"3","status":"deleted"}"#),
            update(r#"{"taskId":"4","subject":"down"}"#),
        ];
        let list = work_list(calls.iter().map(Event::Call));
        assert_eq!(
            shown(&list),
            [
                ("left", Progress::Now, false),
                ("down", Progress::Later, false)
            ]
        );
        assert_eq!(list[0].doing, "Doing left");
    }

    #[test]
    fn a_dragged_step_is_said_in_words() {
        let work = |text: &str, progress| Work {
            id: text.to_owned(),
            text: text.to_owned(),
            doing: text.to_owned(),
            progress,
            new: false,
        };
        let list = [
            work("a", Progress::Done),
            work("b", Progress::Now),
            work("c", Progress::Later),
            work("d", Progress::Later),
        ];
        let said = |from, to| moved(&list, from, to);
        assert_eq!(said(3, 2).as_deref(), Some("Do “d” before “c”."));
        assert_eq!(said(3, 0).as_deref(), Some("Do “d” next."));
        assert_eq!(said(2, 3).as_deref(), Some("Do “c” last."));
        assert_eq!(said(9, 0), None);
    }
}
