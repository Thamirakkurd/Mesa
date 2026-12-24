//! "Try it as a real app": Mesa builds the project on this phone and installs it beside the app
//! that the user has already.

use dioxus::prelude::*;
use mesa_proto::{BuildProblem, BuildStep, ClientBody, StepState, TestApp, TestAppOp, TestStage};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::sheet::Sheet;
use crate::ui::shell::nav::use_back_layer;

const TERMS: &str = "https://developer.android.com/studio/terms";

fn ask(op: TestAppOp) {
    bridge::send_body(ClientBody::TestApp(op));
}

/// Beside the button for the code. There is none for a project without an Android app.
#[component]
pub fn TestAppButton(app: Signal<AppModel>, open: Signal<bool>) -> Element {
    let stage = app.read().test_app.stage.clone();
    let (icon, class) = match stage {
        TestStage::NoApp => return rsx! {},
        TestStage::Building(_) => (IconName::Spinner, "icon-spin"),
        _ => (IconName::TryApp, ""),
    };
    let waits = matches!(stage, TestStage::Ready | TestStage::Failed(_));
    rsx! {
        button {
            class: if waits { "icon-btn try-btn waits" } else { "icon-btn try-btn" },
            r#type: "button",
            title: "Try it as a real app",
            onclick: move |_| open.set(true),
            Icon { name: icon, size: 22, class }
        }
    }
}

#[component]
pub fn TestAppSheet(app: Signal<AppModel>, open: Signal<bool>) -> Element {
    let close = use_callback(move |()| open.set(false));
    use_back_layer(true, close);
    let test_app = app.read().test_app.clone();
    let TestApp {
        name,
        test_name,
        icon,
        stage,
        note,
    } = test_app;
    let title = match &stage {
        TestStage::Building(_) => format!("Building {test_name}"),
        TestStage::Ready | TestStage::Installing => "Ready".to_owned(),
        TestStage::Installed => "Installed".to_owned(),
        TestStage::Failed(_) => "Not built".to_owned(),
        _ => "Try it as a real app".to_owned(),
    };
    rsx! {
        Sheet { title, on_close: close,
            div { class: "try-app",
                match stage {
                    TestStage::NoApp => rsx! { p { "This project has no Android app." } },
                    TestStage::Cannot(why) => rsx! { p { "{why}" } },
                    TestStage::New { tools_mb, parts, minutes } => rsx! {
                        Offer { name, tools_mb, parts, minutes }
                    },
                    TestStage::Building(steps) => rsx! { Steps { steps } },
                    stage @ (TestStage::Ready | TestStage::Installing | TestStage::Installed) => rsx! {
                        Beside { name, test_name, icon }
                        Result { stage, note }
                    },
                    TestStage::Failed(problem) => rsx! { Problem { app, open, problem } },
                }
            }
        }
    }
}

/// What will happen, before anything does.
#[component]
fn Offer(name: String, tools_mb: u32, parts: Vec<String>, minutes: u32) -> Element {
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
            "Build the test app"
        }
        if tools_mb > 0 {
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
        p { "You can go on in the chat. Mesa tells you when it is ready." }
        button {
            class: "btn",
            r#type: "button",
            onclick: move |_| ask(TestAppOp::Stop),
            "Stop"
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
fn Result(stage: TestStage, note: String) -> Element {
    let (words, button, op) = match stage {
        TestStage::Installing => ("Android asks you now.", "Installing…", TestAppOp::Look),
        TestStage::Installed => ("Both are on your phone now.", "Open", TestAppOp::Open),
        _ => (
            "Both stay on your phone, beside each other.",
            "Install",
            TestAppOp::Install,
        ),
    };
    rsx! {
        p { class: "try-middle", "{words}" }
        if !note.is_empty() {
            p { class: "try-middle try-wrong", "{note}" }
        }
        button {
            class: "btn primary",
            r#type: "button",
            disabled: op == TestAppOp::Look,
            onclick: move |_| ask(op),
            "{button}"
        }
        button {
            class: "btn",
            r#type: "button",
            disabled: op == TestAppOp::Look,
            onclick: move |_| ask(TestAppOp::Build),
            "Build it again"
        }
    }
}

#[component]
fn Problem(app: Signal<AppModel>, open: Signal<bool>, problem: BuildProblem) -> Element {
    let BuildProblem { what, lines } = problem;
    let log = lines.join("\n");
    let question =
        format!("The app of this project does not build. {what}:\n```\n{log}\n```\nFix it.");
    rsx! {
        p { "{what}." }
        if !lines.is_empty() {
            pre { class: "diff-pre try-log", "{log}" }
            button {
                class: "btn primary",
                r#type: "button",
                onclick: move |_| {
                    app.write().add_to_draft(&question);
                    open.set(false);
                },
                "Put it into the chat"
            }
        }
        button {
            class: "btn",
            r#type: "button",
            onclick: move |_| ask(TestAppOp::Build),
            "Try again"
        }
    }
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
