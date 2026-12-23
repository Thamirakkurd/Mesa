//! How much of a subscription is used: the 5 hours and the week.

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use js_sys::Date;
use mesa_proto::{ClientBody, HarnessId, HarnessOp, HarnessState, PlanLimit, PlanUsage};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::shell::nav::{Nav, View};

const MINUTE_MS: u64 = 60_000;
const DAY_MS: u64 = 24 * 60 * MINUTE_MS;

/// "18:05" today, "Mon 09:00" later on.
fn clock(at_ms: u64) -> String {
    let at = Date::new(&(at_ms as f64).into());
    let time = format!("{:02}:{:02}", at.get_hours(), at.get_minutes());
    if at.to_date_string() == Date::new_0().to_date_string() {
        return time;
    }
    let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    format!("{} {time}", days[at.get_day() as usize % 7])
}

/// The plans of the installed CLIs, above what the keys cost.
#[component]
pub fn PlanCards(app: Signal<AppModel>) -> Element {
    let info = |id: HarnessId| app.read().harnesses.get(&id).cloned();
    let signed_in =
        |id: HarnessId| info(id).filter(|cli| cli.installed && cli.state == HarnessState::Ready);
    // What is on the screen is never older than a minute.
    use_hook(|| {
        let known = info(HarnessId::Claude).map_or(0, |cli| cli.plan.at_ms);
        if known + MINUTE_MS < Date::now() as u64 {
            read_plan();
        }
    });
    let claude = signed_in(HarnessId::Claude);
    let agy = signed_in(HarnessId::Agy).is_some();
    rsx! {
        if let Some(claude) = claude {
            ClaudePlan { plan: claude.plan }
        }
        if agy {
            AgyPlan { app }
        }
    }
}

fn read_plan() {
    bridge::send_body(ClientBody::HarnessCommand {
        harness: HarnessId::Claude,
        op: HarnessOp::ReadPlan,
    });
}

#[component]
fn ClaudePlan(plan: PlanUsage) -> Element {
    let note = if plan.reading {
        "Asking Claude…".to_owned()
    } else if !plan.problem.is_empty() {
        plan.problem.clone()
    } else if plan.limits.is_empty() {
        "Claude is signed in with a key. It has no plan.".to_owned()
    } else {
        format!("As Claude said it at {}", clock(plan.at_ms))
    };
    rsx! {
        section { class: "usage-overview",
            div { class: "plan-head",
                h3 { class: "menu-group-title", "Claude plan" }
                button {
                    class: "text-btn",
                    r#type: "button",
                    disabled: plan.reading,
                    onclick: move |_| read_plan(),
                    "Refresh"
                }
            }
            for limit in plan.limits {
                PlanRow { key: "{limit.key}", limit }
            }
            span { class: "assistant-caption", role: "status", "{note}" }
        }
    }
}

#[component]
fn PlanRow(limit: PlanLimit) -> Element {
    let now = Date::now() as u64;
    let used = limit.used(now);
    let again = match limit.resets_at_ms {
        0 => String::new(),
        at if at <= now => "Starts with your next message".to_owned(),
        at if at < now + 7 * DAY_MS => format!("Starts again at {}", clock(at)),
        at => format!("Starts again in {} days", (at - now) / DAY_MS),
    };
    let class = if used >= 80 {
        "cache-track nearly"
    } else {
        "cache-track"
    };
    rsx! {
        div { class: "plan-row",
            div { class: "usage-cache",
                span { "{limit.name()}" }
                strong { "{used}% used" }
            }
            div { class: "{class}", aria_hidden: "true",
                span { style: "width: {used}%;" }
            }
            if !again.is_empty() {
                span { class: "assistant-caption", "{again}" }
            }
        }
    }
}

/// Google tells its own programs only, and lets no app ask them. The user may.
#[component]
fn AgyPlan(app: Signal<AppModel>) -> Element {
    let nav = use_context::<Nav>();
    rsx! {
        section { class: "usage-overview",
            h3 { class: "menu-group-title", "Antigravity plan" }
            span { class: "assistant-caption",
                "Google lets no other app read this. Its own command shows it: Mesa types it in the Terminal, and you press Enter."
            }
            button {
                class: "btn",
                r#type: "button",
                onclick: move |_| {
                    nav.select(app, View::Terminal);
                    spawn(async move {
                        // Opening the Terminal can start its shell again.
                        TimeoutFuture::new(700).await;
                        bridge::type_in_shell("agy usage");
                    });
                },
                "Open in Terminal"
            }
        }
    }
}
