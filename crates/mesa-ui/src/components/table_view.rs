//! Table Mode (مێزە) sheet: seat picker, chair designation, read-only and
//! cross-critique toggles, live per-seat cards per round, the Chair synthesis
//! card and its one-tap handoffs to Chat and Orchestrator Mode.
//!
//! Seat and Chair choices live on the app model (the same model list the
//! Orchestrator role pickers use), so the composer mode pill and this sheet
//! configure one and the same table.

use dioxus::prelude::*;
use mesa_proto::{
    ClientBody, TableHandoff, TableHandoffTarget, TableRunStatus, TableRunSummary,
    TableSeatSummary, TABLE_MAX_SEATS, TABLE_MIN_SEATS,
};

use super::overlay::Overlay;
use super::sheet::Sheet;
use crate::app_model::{parse_seat_value, seat_value, AppModel};
use crate::bridge;

/// Validate and dispatch one table run from the configured seats/Chair.
/// Returns the validation message to show inline when the start is refused.
fn dispatch_start(app: &Signal<AppModel>, prompt: &str) -> Result<(), String> {
    let (session_id, start) = {
        let state = app.read();
        (
            state.active_session_id.clone().unwrap_or_default(),
            state.table_start(prompt.trim().to_owned()),
        )
    };
    start.validate().map_err(str::to_owned)?;
    bridge::send_body(ClientBody::StartTableTurn { session_id, start });
    Ok(())
}

/// Table Mode setup, live runs and synthesis handoffs.
#[component]
pub fn TableSheet(mut app: Signal<AppModel>, mut overlay: Signal<Overlay>) -> Element {
    let notice = app.read().notice.clone();
    let table_notice = notice.filter(|note| note.scope == "table");
    let runs = app.read().table_runs.clone();
    // Preselect the first three models as seats (and the first as Chair) the
    // first time the model list arrives, so the sheet opens ready to run.
    let mut seeded = use_signal(|| false);
    use_effect(move || {
        if seeded() {
            return;
        }
        let options = app.read().table_seat_options();
        if options.is_empty() {
            return;
        }
        let mut state = app.write();
        if state.table_seats.is_empty() {
            state.table_seats = options
                .iter()
                .take(3)
                .filter_map(|(value, _)| parse_seat_value(value))
                .collect();
        }
        if state.table_chair.is_none() {
            state.table_chair = state.table_seats.first().cloned();
        }
        seeded.set(true);
    });
    let initial_prompt = app.read().draft.clone();
    let mut prompt = use_signal(|| initial_prompt);
    let mut error = use_signal(String::new);
    rsx! {
        Sheet {
            title: "Table Mode · مێزە".to_owned(),
            on_close: move |_| overlay.set(Overlay::None),
            div { class: "menu-group",
                div { class: "menu-group-title", "Table Mode" }
                ModeRow { app }
                if let Some(note) = table_notice {
                    span {
                        class: if note.ok { "status-badge ok" } else { "field-warn" },
                        "{note.text}"
                    }
                }
                SeatPicker { app }
                ChairPicker { app }
                TogglesGroup { app }
                PromptStart { app, prompt, error }
            }
            RunsGroup { app, runs }
        }
    }
}

/// Current composer mode plus its cycle switch (mirrors the composer pill).
#[component]
fn ModeRow(mut app: Signal<AppModel>) -> Element {
    let mode = app.read().composer_mode();
    rsx! {
        div { class: "row",
            span { class: "menu-note", "Mode: {mode.label()}" }
            button {
                class: "level-pill",
                r#type: "button",
                title: "Cycle Single → Orchestrator → Table",
                onclick: move |_| app.write().cycle_composer_mode(),
                "Switch mode"
            }
        }
    }
}

/// Toggle buttons for up to five seats, sourced from the role model list.
#[component]
fn SeatPicker(app: Signal<AppModel>) -> Element {
    let options = app.read().table_seat_options();
    let selected = app.read().table_seats.clone();
    let note = format!(
        "{} of {TABLE_MIN_SEATS}–{TABLE_MAX_SEATS} seats selected",
        selected.len()
    );
    rsx! {
        span { class: "menu-note", "Seats" }
        span { class: "menu-note", "{note}" }
        if options.is_empty() {
            p { class: "menu-note", "No usable models yet; add a key or install a harness." }
        }
        for (value, label) in options {
            {seat_option(app, value, label, selected.clone())}
        }
    }
}

/// One seat toggle row; tapping selects or deselects that model.
fn seat_option(
    mut app: Signal<AppModel>,
    value: String,
    label: String,
    selected: Vec<mesa_proto::TableSeatRef>,
) -> Element {
    let Some(seat) = parse_seat_value(&value) else {
        return rsx! {};
    };
    let on = selected.contains(&seat);
    rsx! {
        button {
            key: "{value}",
            class: if on { "seat-option on" } else { "seat-option" },
            r#type: "button",
            onclick: move |_| app.write().toggle_table_seat(seat.clone()),
            if on { "✓ " } else { "" }
            "{label}"
        }
    }
}

/// Chair designation over the same model list as the seats.
#[component]
fn ChairPicker(mut app: Signal<AppModel>) -> Element {
    let mut options = app.read().table_seat_options();
    let value = seat_value(&app.read().table_chair_ref());
    if !value.is_empty() && !options.iter().any(|(slug, _)| slug == &value) {
        options.push((value.clone(), value.clone()));
    }
    rsx! {
        label { class: "menu-note",
            "Chair"
            select {
                class: "text-input",
                value: "{value}",
                onchange: move |event| {
                    let picked = parse_seat_value(&event.value());
                    app.write().table_chair = picked;
                },
                for (slug, text) in options {
                    option { value: "{slug}", selected: slug == value, "{text}" }
                }
            }
        }
        p { class: "menu-note",
            "The Chair distills consensus, trade-offs and a recommendation after the rounds."
        }
    }
}

/// Read-only context and Round 2 cross-critique toggles.
#[component]
fn TogglesGroup(mut app: Signal<AppModel>) -> Element {
    let read_only = app.read().table_read_only_ctx;
    let cross = app.read().table_cross_critique;
    rsx! {
        ToggleRow {
            label: "Read-only workspace context".to_owned(),
            on: read_only,
            onclick: move |_| {
                let mut state = app.write();
                state.table_read_only_ctx = !state.table_read_only_ctx;
                state.table_read_only_touched = true;
            },
        }
        p { class: "menu-note",
            "On by default inside a project: every seat debates the real repo read-only."
        }
        ToggleRow {
            label: "Round 2 cross-critique".to_owned(),
            on: cross,
            onclick: move |_| {
                let mut state = app.write();
                state.table_cross_critique = !state.table_cross_critique;
            },
        }
        p { class: "menu-note",
            "Seats critique each other's anonymized Round 1 answers before the Chair rules."
        }
    }
}

/// Label plus on/off pill for one boolean setting.
#[component]
fn ToggleRow(label: String, on: bool, onclick: EventHandler<()>) -> Element {
    rsx! {
        div { class: "row",
            span { class: "menu-note", "{label}" }
            button {
                class: if on { "level-pill on" } else { "level-pill" },
                r#type: "button",
                onclick: move |_| onclick.call(()),
                if on { "On" } else { "Off" }
            }
        }
    }
}

/// Prompt field and the Start button that dispatches the configured table.
#[component]
fn PromptStart(
    mut app: Signal<AppModel>,
    mut prompt: Signal<String>,
    mut error: Signal<String>,
) -> Element {
    let running = app.read().table_running();
    rsx! {
        label { class: "menu-note",
            "Prompt"
            textarea {
                class: "text-input",
                rows: "3",
                value: "{prompt}",
                oninput: move |event| prompt.set(event.value()),
            }
        }
        if !error().is_empty() {
            span { class: "field-warn", "{error}" }
        }
        div { class: "row",
            button {
                class: "btn primary",
                r#type: "button",
                disabled: running,
                onclick: move |_| {
                    let text = prompt.read().clone();
                    match dispatch_start(&app, &text) {
                        Ok(()) => {
                            error.set(String::new());
                            prompt.set(String::new());
                            app.write().clear_draft();
                        }
                        Err(message) => error.set(message),
                    }
                },
                if running { "Table running…" } else { "Start table" }
            }
        }
        p { class: "menu-note",
            "Round 1 runs blind and parallel; seats cannot anchor on each other."
        }
    }
}

/// Recent table runs of the current session.
#[component]
fn RunsGroup(app: Signal<AppModel>, runs: Vec<TableRunSummary>) -> Element {
    rsx! {
        div { class: "menu-group",
            div { class: "menu-group-title", "Runs" }
            if runs.is_empty() {
                p { class: "menu-note", "No table runs yet." }
            }
            for run in runs {
                TableRunCard { key: "{run.id}", app, run }
            }
        }
    }
}

/// One run: status, flags, live seat cards, synthesis and cancel.
#[component]
fn TableRunCard(app: Signal<AppModel>, run: TableRunSummary) -> Element {
    let live = matches!(
        run.status,
        TableRunStatus::Running | TableRunStatus::CrossCritique | TableRunStatus::Synthesizing
    );
    let badge = match run.status {
        TableRunStatus::Completed => "status-badge ok",
        TableRunStatus::Failed | TableRunStatus::Cancelled => "status-badge fail",
        _ => "status-badge",
    };
    let run_id = run.id.clone();
    let chair_live = app.read().table_chair_live(&run.id);
    let show_synthesis = run.status == TableRunStatus::Synthesizing || !run.synthesis.is_empty();
    rsx! {
        div { class: "table-run",
            div { class: "row",
                span { class: "{badge}", "{run.status.as_str()}" }
                if run.read_only_ctx {
                    span { class: "menu-note", "read-only" }
                }
                if run.cross_critique {
                    span { class: "menu-note", "cross-critique" }
                }
                if live {
                    button {
                        class: "btn danger",
                        r#type: "button",
                        onclick: move |_| bridge::send_body(ClientBody::CancelTableRun {
                            run_id: run_id.clone(),
                        }),
                        "Cancel"
                    }
                }
            }
            p { class: "menu-note", "{run.prompt}" }
            for seat in run.seats.clone() {
                SeatCard { app, run_id: run.id.clone(), seat }
            }
            if show_synthesis {
                SynthesisCard { app, run, chair_live }
            }
        }
    }
}

/// One seat's card for its latest round, streaming live while it answers.
#[component]
fn SeatCard(app: Signal<AppModel>, run_id: String, seat: TableSeatSummary) -> Element {
    let live = app.read().table_live_text(&run_id, &seat.id, seat.round);
    let content = if live.is_empty() {
        seat.content.clone()
    } else {
        live
    };
    rsx! {
        div { class: "table-seat-card",
            div { class: "row",
                span { class: "status-badge", "{seat.label}" }
                span { class: "menu-note", "{seat.model_id} · Round {seat.round}" }
                span { class: "status-badge", "{seat.status.as_str()}" }
            }
            if !seat.error.is_empty() {
                span { class: "field-warn", "{seat.error}" }
            }
            if content.is_empty() {
                p { class: "menu-note", "Waiting…" }
            } else {
                div { class: "table-content", "{content}" }
            }
        }
    }
}

/// Chair synthesis with the one-tap handoffs to Chat and Orchestrator Mode.
#[component]
fn SynthesisCard(app: Signal<AppModel>, run: TableRunSummary, chair_live: String) -> Element {
    let content = if chair_live.is_empty() {
        run.synthesis.clone()
    } else {
        chair_live
    };
    let ready = !run.synthesis.is_empty();
    let run_for_chat = run.id.clone();
    let run_for_orch = run.id.clone();
    rsx! {
        div { class: "table-synthesis-card",
            div { class: "row",
                span { class: "status-badge ok", "Chair synthesis" }
                span { class: "menu-note", "{run.chair.model_id}" }
            }
            if content.is_empty() {
                p { class: "menu-note", "Chair is synthesizing…" }
            } else {
                div { class: "table-content", "{content}" }
            }
            div { class: "row",
                button {
                    class: "btn primary",
                    r#type: "button",
                    title: "Send the synthesis to the active chat",
                    disabled: !ready,
                    onclick: move |_| {
                        send_handoff(&run_for_chat, TableHandoffTarget::Chat, app)
                    },
                    "Send to Chat"
                }
                button {
                    class: "btn ghost",
                    r#type: "button",
                    title: "Implement the recommendation in Orchestrator Mode",
                    disabled: !ready,
                    onclick: move |_| {
                        send_handoff(&run_for_orch, TableHandoffTarget::Orchestrator, app)
                    },
                    "Send to Orchestrator"
                }
            }
        }
    }
}

/// Dispatch one synthesis handoff; Orchestrator also flips the mode pill so
/// the chat shows the run the daemon starts from the synthesis.
fn send_handoff(run_id: &str, target: TableHandoffTarget, mut app: Signal<AppModel>) {
    if target == TableHandoffTarget::Orchestrator {
        let mut state = app.write();
        state.table_mode = false;
        state.sectioned_settings.enabled = true;
        let settings = state.sectioned_settings.clone().normalized();
        drop(state);
        bridge::send_body(ClientBody::SetSectionedSettings { settings });
    }
    bridge::send_body(ClientBody::TableHandoff(TableHandoff {
        run_id: run_id.to_owned(),
        target,
    }));
}
