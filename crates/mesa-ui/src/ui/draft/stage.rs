//! What stands in the place of the app or website as long as it does not run: what a build
//! needs, how far it is, and what went wrong.

use dioxus::prelude::*;
use mesa_proto::{
    BuildProblem, BuildStep, ClientBody, DraftWay, LiveOp, LiveStage, StepState, TestApp,
    TestAppOp, TestStage,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};

const TERMS: &str = "https://developer.android.com/studio/terms";
/// Where Android shows the app or website, below the page.
const GAP_ID: &str = "live-stage";

fn ask(op: TestAppOp) {
    bridge::send_body(ClientBody::TestApp(op));
}

fn start() {
    bridge::send_body(ClientBody::Live(LiveOp::Start));
}

#[component]
pub fn LiveGap(app: Signal<AppModel>) -> Element {
    let live = app.read().draft_live.clone().unwrap_or_default();
    let is_on = live.stage == LiveStage::On;
    use_effect(move || {
        let live = app.read().draft_live.clone();
        bridge::stage_show(live.is_some_and(|live| live.stage == LiveStage::On));
    });
    use_drop(bridge::stage_close);
    rsx! {
        div {
            class: if is_on { "draft-stage live-gap on" } else { "draft-stage live-gap" },
            id: GAP_ID,
            onmounted: move |_| {
                bridge::stage_open(GAP_ID);
                let live = app.peek().draft_live.clone();
                bridge::stage_show(live.is_some_and(|live| live.stage == LiveStage::On));
            },
            if !is_on {
                div { class: "try-app",
                    match (live.stage, live.way) {
                        (LiveStage::Starting(steps), _) if !steps.is_empty() => rsx! {
                            h2 { "Starting the website" }
                            Steps { steps }
                            p { "The first time takes a few minutes." }
                        },
                        (LiveStage::Starting(_), _) => rsx! {
                            p { class: "try-middle try-waits",
                                Icon { name: IconName::Spinner, size: 26, class: "icon-spin" }
                                "Starting the app…"
                            }
                        },
                        (LiveStage::Failed(problem), way) => rsx! {
                            Problem { app, problem, is_app: way == DraftWay::App, on_again: move |()| start() }
                        },
                        (_, DraftWay::App) => rsx! { AppStage { app } },
                        _ => rsx! { Stopped {} },
                    }
                }
            }
        }
    }
}

#[component]
fn Stopped() -> Element {
    rsx! {
        h2 { class: "try-middle", "Stopped" }
        button {
            class: "btn primary",
            r#type: "button",
            onclick: move |_| start(),
            "Start"
        }
    }
}

/// The app is not on the screen. How far is it?
#[component]
fn AppStage(app: Signal<AppModel>) -> Element {
    let TestApp {
        name,
        test_name,
        icon,
        stage,
        note,
        is_game,
    } = app.read().test_app.clone();
    match stage {
        TestStage::NoApp => rsx! { p { class: "try-middle", "This project has no Android app." } },
        TestStage::Cannot(why) => rsx! {
            h2 { "Mesa can't build this app" }
            p { "{why}" }
            Drawing { app }
        },
        TestStage::New {
            tools_mb,
            parts,
            minutes,
        } => rsx! {
            h2 { "The real app" }
            Offer { name, tools_mb, parts, minutes, is_game }
            Drawing { app }
        },
        TestStage::Building(steps) => rsx! {
            h2 { "Building {test_name}" }
            Steps { steps }
            p { "You can go on in the chat. Mesa tells you when it is ready." }
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| ask(TestAppOp::Stop),
                "Stop"
            }
        },
        TestStage::Ready | TestStage::Installing => rsx! {
            Beside { name, test_name, icon }
            Install { is_asking: stage == TestStage::Installing, note }
        },
        TestStage::Installed => rsx! { Stopped {} },
        TestStage::Failed(problem) => rsx! {
            Problem { app, problem, is_app: true, on_again: move |()| ask(TestAppOp::Build) }
        },
    }
}

/// Until the app is built, a drawing is there at once.
#[component]
fn Drawing(app: Signal<AppModel>) -> Element {
    if !app
        .read()
        .draft_live
        .as_ref()
        .is_some_and(|live| live.can_draw)
    {
        return rsx! {};
    }
    rsx! {
        button {
            class: "btn",
            r#type: "button",
            onclick: move |_| {
                bridge::send_body(ClientBody::Live(LiveOp::Way(DraftWay::Drawing)));
            },
            "Show a drawing now"
        }
    }
}

/// What will happen, before anything does.
#[component]
fn Offer(name: String, tools_mb: u32, parts: Vec<String>, minutes: u32, is_game: bool) -> Element {
    let size = match tools_mb {
        0..1000 => format!("{} MB", tools_mb.div_ceil(100) * 100),
        _ => format!("{}.{} GB", tools_mb / 1000, tools_mb % 1000 / 100),
    };
    // A recipe may take a minute or an hour. Only the last time tells.
    let is_known = minutes > 0;
    let last = match minutes {
        1 => "1 minute".to_owned(),
        minutes => format!("{minutes} minutes"),
    };
    rsx! {
        p {
            "Mesa builds {name} on this phone and installs it beside the one you use. Your real \
             app and its data stay as they are."
        }
        if !parts.is_empty() {
            p { "It does what the project does on GitHub:" }
            ol { class: "try-parts",
                for (at , part) in parts.iter().enumerate() {
                    li { key: "{at}", "{part}" }
                }
            }
        }
        if tools_mb > 0 {
            div { class: "try-fact",
                span { "The first time" }
                if parts.is_empty() {
                    span { "several minutes, about {size}" }
                } else {
                    span { "it takes long, about {size}" }
                }
            }
        }
        if is_known {
            div { class: "try-fact",
                span { "Last time" }
                span { "{last}" }
            }
        } else if parts.is_empty() {
            div { class: "try-fact",
                span { if tools_mb > 0 { "After that" } else { "Takes" } }
                span { "about a minute" }
            }
        }
        button {
            class: "btn primary",
            r#type: "button",
            onclick: move |_| ask(TestAppOp::Build),
            "Build it"
        }
        if tools_mb > 0 && !is_game {
            p { class: "try-terms",
                "This uses Google's Android SDK. By building you agree to "
                button {
                    class: "text-btn",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::OpenUrl { url: TERMS.to_owned() }),
                    "its terms"
                }
            }
        }
    }
}

#[component]
fn Steps(steps: Vec<BuildStep>) -> Element {
    rsx! {
        for step in steps {
            div { key: "{step.name}", class: step_class(step.state),
                i {
                    match step.state {
                        StepState::Done => rsx! { Icon { name: IconName::Check, size: 15 } },
                        StepState::Running => rsx! { Icon { name: IconName::Spinner, size: 15, class: "icon-spin" } },
                        StepState::Waiting => rsx! {},
                    }
                }
                div {
                    "{step.name}"
                    if !step.now.is_empty() {
                        span { class: "try-now", "{step.now}" }
                    }
                }
                if step.state != StepState::Waiting {
                    small { "{clock(step.seconds)}" }
                }
            }
            if step.state == StepState::Running && step.percent > 0 {
                div { class: "cache-track",
                    span { style: "width: {step.percent}%;" }
                }
            }
        }
    }
}

fn step_class(state: StepState) -> &'static str {
    match state {
        StepState::Done => "try-step done",
        StepState::Running => "try-step",
        StepState::Waiting => "try-step waits",
    }
}

fn clock(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The real app and the test app, as they will stand on the phone.
#[component]
fn Beside(name: String, test_name: String, icon: String) -> Element {
    rsx! {
        div { class: "try-pair",
            for (name , is_test) in [(name, false), (test_name, true)] {
                div { key: "{name}",
                    div { class: "try-icon",
                        if icon.is_empty() {
                            Icon { name: IconName::Phone, size: 30 }
                        } else {
                            img { src: "{icon}", alt: "" }
                        }
                        if is_test {
                            em { "TEST" }
                        }
                    }
                    "{name}"
                }
            }
        }
    }
}

#[component]
fn Install(is_asking: bool, note: String) -> Element {
    rsx! {
        p { class: "try-middle",
            if is_asking {
                "Android asks you now."
            } else {
                "Both stay on your phone, beside each other."
            }
        }
        if !note.is_empty() {
            p { class: "try-middle try-wrong", "{note}" }
        }
        button {
            class: "btn primary",
            r#type: "button",
            disabled: is_asking,
            onclick: move |_| ask(TestAppOp::Install),
            if is_asking {
                "Installing…"
            } else {
                "Install"
            }
        }
    }
}

#[component]
fn Problem(
    app: Signal<AppModel>,
    problem: BuildProblem,
    is_app: bool,
    on_again: EventHandler<()>,
) -> Element {
    let BuildProblem { what, lines, ours } = problem;
    let log = lines.join("\n");
    let has_log = !log.trim().is_empty();
    let is_there = app.read().test_app.stage == TestStage::Installed;
    let question = question(&what, &log, is_app);
    rsx! {
        h2 { "{what}" }
        if has_log {
            pre { class: "diff-pre try-log", "{log}" }
        }
        // No model can repair Ubuntu or the network by changing the project.
        if ours {
            p { class: "try-middle", "This is not a mistake in your project." }
        } else if has_log {
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| app.write().add_to_draft(&question),
                "Put it into the text box"
            }
        }
        button {
            class: "btn",
            r#type: "button",
            onclick: move |_| on_again.call(()),
            "Try again"
        }
        // Without Shizuku the app still runs, only not in here.
        if is_app && is_there && !has_log {
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| ask(TestAppOp::Open),
                "Open it outside of Mesa"
            }
        }
    }
}

/// What a model has to know to repair it.
pub fn question(what: &str, log: &str, is_app: bool) -> String {
    let project = if is_app { "app" } else { "website" };
    format!("The {project} of this project has a problem. {what}:\n```\n{log}\n```\nFix it.")
}

#[cfg(test)]
mod tests {
    use super::clock;

    #[test]
    fn time_reads_like_a_clock() {
        assert_eq!(clock(7), "0:07");
        assert_eq!(clock(125), "2:05");
    }
}
