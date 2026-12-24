//! How much of a subscription is used: the 5 hours and the week.

use dioxus::prelude::*;
use js_sys::Date;
use mesa_proto::{ClientBody, HarnessId, HarnessOp, HarnessState, PlanLimit, PlanUsage};

use crate::bridge;
use crate::model::AppModel;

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
    let app_now = app.read();
    let ready = HarnessId::ALL.into_iter().filter_map(|id| {
        let cli = app_now.harnesses.get(&id)?;
        // One that was signed out by itself stays, and says so.
        let shown = cli.state == HarnessState::Ready || !cli.plan.problem.is_empty();
        (id.tells_plan() && cli.installed && shown).then(|| (id, cli.plan.clone()))
    });
    let ready: Vec<(HarnessId, PlanUsage)> = ready.collect();
    rsx! {
        for (id, plan) in ready {
            PlanCard { key: "{id.name()}", id, plan }
        }
    }
}

fn read_plan(harness: HarnessId) {
    bridge::send_body(ClientBody::HarnessCommand {
        harness,
        op: HarnessOp::ReadPlan,
    });
}

/// The plan of a CLI.
#[component]
fn PlanCard(id: HarnessId, plan: PlanUsage) -> Element {
    // What is on the screen is never older than a minute.
    use_hook(|| {
        if plan.at_ms + MINUTE_MS < Date::now() as u64 {
            read_plan(id);
        }
    });
    // It is a plan of Claude, not of one of its programs.
    let name = id.name().trim_end_matches(" Code");
    let note = if plan.reading {
        format!("Asking {name}…")
    } else if !plan.problem.is_empty() {
        plan.problem.clone()
    } else if plan.limits.is_empty() {
        format!("{name} is signed in with a key. It has no plan.")
    } else {
        format!("{name} said this at {}", clock(plan.at_ms))
    };
    let mut groups: Vec<(String, Vec<PlanLimit>)> = Vec::new();
    for limit in plan.limits {
        match groups.last_mut() {
            Some((group, limits)) if *group == limit.group => limits.push(limit),
            _ => groups.push((limit.group.clone(), vec![limit])),
        }
    }
    rsx! {
        section { class: "usage-overview",
            div { class: "plan-head",
                h3 { class: "menu-group-title", "{name} plan" }
                button {
                    class: "text-btn",
                    r#type: "button",
                    disabled: plan.reading,
                    onclick: move |_| read_plan(id),
                    "Refresh"
                }
            }
            for (group, limits) in groups {
                if !group.is_empty() {
                    strong { key: "{group}", class: "plan-group", "{group}" }
                }
                for limit in limits {
                    PlanRow { key: "{group} {limit.key}", limit }
                }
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
