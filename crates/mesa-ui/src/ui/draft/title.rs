//! The name of Draft UI with what it shows, and the menu below it.

use dioxus::prelude::*;
use mesa_proto::{
    BuildStep, ClientBody, DraftLive, DraftWay, LiveOp, LiveStage, StepState, TestApp, TestAppOp,
    TestStage,
};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::shell::nav::use_back_layer;

/// How much of a build is done, of 100. Getting the tools and installing are not counted.
fn progress(steps: &[BuildStep]) -> u32 {
    let parts = steps.get(1..steps.len().saturating_sub(1)).unwrap_or(&[]);
    let done = parts.iter().map(|step| match step.state {
        StepState::Done => 100,
        StepState::Running => u32::from(step.percent),
        StepState::Waiting => 0,
    });
    (done.sum::<u32>() / parts.len().max(1) as u32).min(99)
}

/// What is shown, in a few words.
fn about(live: &DraftLive, app: &TestApp) -> String {
    let name = match app.name.as_str() {
        "" => &live.site,
        name => name,
    };
    match live.way {
        DraftWay::App => format!("{name}, real app"),
        DraftWay::Site => format!("{}, website", live.site),
        DraftWay::Drawing => format!("{name}, drawing"),
    }
}

#[component]
pub fn DraftTitle(
    app: Signal<AppModel>,
    menu: Signal<bool>,
    on_close: EventHandler<()>,
) -> Element {
    let state = app.read();
    let Some(live) = state.draft_live.clone() else {
        return rsx! {
            div { class: "head-title live-title",
                CloseButton { on_close }
                span { class: "head-title-main", "Draft UI" }
            }
        };
    };
    // While the app is built, that matters most.
    let built = match &state.test_app.stage {
        TestStage::Building(steps) if live.way == DraftWay::App => Some(progress(steps)),
        _ => None,
    };
    let about = about(&live, &state.test_app);
    rsx! {
        div { class: "head-title live-title draft-title",
            CloseButton { on_close }
            button {
                class: "draft-name",
                r#type: "button",
                title: "Choose what you see",
                aria_expanded: menu().to_string(),
                onclick: move |_| menu.toggle(),
                span { class: "head-title-text",
                    span { class: "head-title-main", "Draft UI" }
                    if let Some(percent) = built {
                        span { class: "head-sub draft-builds",
                            i { style: "--done: {percent}%;" }
                            if percent > 0 {
                                "Building, {percent}%"
                            } else {
                                "Building"
                            }
                        }
                    } else {
                        span { class: "head-sub", "{about}" }
                    }
                }
                span { class: "head-chev", Icon { name: IconName::ChevronDown, size: 20 } }
            }
        }
    }
}

#[component]
fn CloseButton(on_close: EventHandler<()>) -> Element {
    rsx! {
        button {
            class: "icon-btn",
            r#type: "button",
            title: "Close",
            onclick: move |_| on_close.call(()),
            Icon { name: IconName::Close, size: 24 }
        }
    }
}

/// What Draft UI can show, and what can be done with it.
#[component]
pub fn WayMenu(app: Signal<AppModel>, open: Signal<bool>) -> Element {
    let live = app.read().draft_live.clone().unwrap_or_default();
    let builds = matches!(app.read().test_app.stage, TestStage::Building(_));
    let close = use_callback(move |()| open.set(false));
    use_back_layer(true, close);
    let ask = use_callback(move |body: ClientBody| {
        open.set(false);
        bridge::send_body(body);
    });
    let ways = [
        (
            live.has_app,
            DraftWay::App,
            IconName::Phone,
            "Real app",
            "The app itself, all pages",
        ),
        (
            live.has_site,
            DraftWay::Site,
            IconName::Globe,
            "Website",
            "Its own server, all pages",
        ),
        (
            live.can_draw || live.way == DraftWay::Drawing,
            DraftWay::Drawing,
            IconName::Edit,
            "Drawing",
            "At once, without a build",
        ),
    ];
    let now = live.way;
    let runs = matches!(live.stage, LiveStage::On | LiveStage::Starting(_));
    let stop = match now {
        DraftWay::App => "Stop the app",
        _ => "Stop the website",
    };
    rsx! {
        div { class: "pop-scrim", onclick: move |_| close.call(()) }
        div { class: "popover top-left draft-menu", role: "menu",
            for (_ , way , icon , name , what) in ways.into_iter().filter(|(is_there, ..)| *is_there) {
                button {
                    key: "{name}",
                    class: if way == now { "draft-row on" } else { "draft-row" },
                    r#type: "button",
                    role: "menuitemradio",
                    aria_checked: (way == now).to_string(),
                    onclick: move |_| ask.call(ClientBody::Live(LiveOp::Way(way))),
                    Icon { name: icon, size: 22 }
                    span { class: "draft-words",
                        "{name}"
                        small { "{what}" }
                    }
                    if way == now {
                        Icon { name: IconName::Check, size: 20 }
                    }
                }
            }
            if now != DraftWay::Drawing {
                hr {}
                button {
                    class: "draft-row",
                    r#type: "button",
                    onclick: move |_| ask.call(ClientBody::Live(LiveOp::Start)),
                    Icon { name: IconName::Retry, size: 22 }
                    span { class: "draft-words", "Start again" }
                }
                if builds {
                    button {
                        class: "draft-row",
                        r#type: "button",
                        onclick: move |_| ask.call(ClientBody::TestApp(TestAppOp::Stop)),
                        Icon { name: IconName::Stop, size: 22 }
                        span { class: "draft-words", "Stop building" }
                    }
                }
                if runs {
                    button {
                        class: "draft-row",
                        r#type: "button",
                        onclick: move |_| ask.call(ClientBody::Live(LiveOp::Stop)),
                        Icon { name: IconName::Stop, size: 22 }
                        span { class: "draft-words", "{stop}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(all: &[(StepState, u8)]) -> Vec<BuildStep> {
        let step = |(state, percent): &(StepState, u8)| BuildStep {
            state: *state,
            percent: *percent,
            ..BuildStep::default()
        };
        all.iter().map(step).collect()
    }

    #[test]
    fn a_build_counts_the_parts_of_the_project() {
        use StepState::{Done, Running, Waiting};
        let one = [(Done, 0), (Running, 62), (Waiting, 0)];
        assert_eq!(progress(&steps(&one)), 62);
        let two = [(Done, 0), (Done, 0), (Running, 50), (Waiting, 0)];
        assert_eq!(progress(&steps(&two)), 75);
        assert_eq!(progress(&steps(&[(Running, 90), (Waiting, 0)])), 0);
        assert_eq!(progress(&[]), 0);
        let last = [(Done, 0), (Done, 0), (Running, 0)];
        assert_eq!(progress(&steps(&last)), 99);
    }

    #[test]
    fn the_name_says_what_one_sees() {
        let app = TestApp {
            name: "LocalSend".to_owned(),
            ..TestApp::default()
        };
        let live = |way| DraftLive {
            way,
            site: "admin".to_owned(),
            ..DraftLive::default()
        };
        assert_eq!(about(&live(DraftWay::App), &app), "LocalSend, real app");
        assert_eq!(about(&live(DraftWay::Site), &app), "admin, website");
        let nothing = TestApp::default();
        assert_eq!(about(&live(DraftWay::Drawing), &nothing), "admin, drawing");
    }
}
