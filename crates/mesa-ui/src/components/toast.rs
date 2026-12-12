//! Completion toasts above the composer. A `use_effect` watches app
//! state transitions (CI build ready, mesa-pilot APK installed,
//! Orchestrator run merged, Table synthesis ready, Local GGUF download
//! complete) against a memoised previous snapshot and slides a compact
//! pill in. The pill auto-dismisses after 4s, swipes away horizontally
//! (local pointer handlers, parent marked `data-no-swipe`), and on tap
//! jumps to the result via view or overlay.

use dioxus::prelude::*;
use mesa_proto::{
    SectionedRunStatus, ShizukuState, TableRunStatus, UpdateStage,
};

use crate::app_model::AppModel;
use crate::components::header::View;
use crate::components::overlay::Overlay;

/// A result the toast can jump to on tap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastAction {
    /// Files view (where the built APK lands).
    Files,
    /// Pilot overview.
    Pilot,
    /// Sections sheet (Orchestrator runs).
    Sections,
    /// Table sheet (Table runs).
    Table,
    /// Local LLM status/diagnostics.
    Local,
}

/// One toast event raised by a state transition.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToastEvent {
    icon: &'static str,
    title: &'static str,
    status: String,
    action: ToastAction,
}

/// Memoised previous state used for transition detection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Snapshot {
    update_stage: UpdateStage,
    ci_top_id: Option<String>,
    ci_top_failed: bool,
    pilot_state: ShizukuState,
    sectioned_top_id: Option<String>,
    sectioned_top_status: Option<SectionedRunStatus>,
    table_top_id: Option<String>,
    table_top_status: Option<TableRunStatus>,
    local_model: Option<String>,
    local_ready: bool,
}

impl Snapshot {
    fn of(app: &AppModel) -> Snapshot {
        let top_ci = app.ci.runs.first();
        let top_sectioned = app.sectioned_runs.first();
        let top_table = app.table_runs.first();
        Snapshot {
            update_stage: app.update.stage,
            ci_top_id: top_ci.map(|run| run.id.clone()),
            ci_top_failed: top_ci.is_some_and(|run| run.failed),
            pilot_state: app.shizuku.state,
            sectioned_top_id: top_sectioned.map(|run| run.id.clone()),
            sectioned_top_status: top_sectioned.map(|run| run.status),
            table_top_id: top_table.map(|run| run.id.clone()),
            table_top_status: top_table.map(|run| run.status),
            local_model: (!app.local_llm.model.is_empty()).then(|| app.local_llm.model.clone()),
            local_ready: app.local_llm.installed && app.local_llm.progress >= 100,
        }
    }
}

/// Pure transition detection: diff two snapshots into at most one toast
/// per source. A new finished run toasts; an unchanged state toasts
/// nothing (no spam on every frame). The CD update "Ready" stage covers
/// the CI build-ready signal when the daemon reports it.
pub fn detect_transitions(previous: &Snapshot, current: &Snapshot) -> Vec<ToastEvent> {
    let mut out: Vec<ToastEvent> = Vec::new();
    if current.update_stage == UpdateStage::Ready && previous.update_stage != UpdateStage::Ready {
        out.push(ToastEvent {
            icon: "✓",
            title: "Update ready",
            status: "New build is ready to install".to_owned(),
            action: ToastAction::Files,
        });
    }
    if current.ci_top_id.is_some()
        && current.ci_top_id != previous.ci_top_id
        && !current.ci_top_failed
    {
        out.push(ToastEvent {
            icon: "✓",
            title: "CI build ready",
            status: format!(
                "Build {} finished successfully",
                current.ci_top_id.as_deref().unwrap_or_default()
            ),
            action: ToastAction::Files,
        });
    }
    if current.pilot_state == ShizukuState::Connected
        && previous.pilot_state != ShizukuState::Connected
    {
        out.push(ToastEvent {
            icon: "✓",
            title: "mesa-pilot connected",
            status: "Pilot APK is installed on device".to_owned(),
            action: ToastAction::Pilot,
        });
    }
    if current.sectioned_top_id.is_some()
        && current.sectioned_top_id != previous.sectioned_top_id
        && current.sectioned_top_status == Some(SectionedRunStatus::Completed)
    {
        out.push(ToastEvent {
            icon: "✓",
            title: "Orchestrator run merged",
            status: "Run finished — merged result is ready".to_owned(),
            action: ToastAction::Sections,
        });
    }
    if current.table_top_id.is_some()
        && current.table_top_id != previous.table_top_id
        && current.table_top_status == Some(TableRunStatus::Completed)
    {
        out.push(ToastEvent {
            icon: "✓",
            title: "Table synthesis ready",
            status: "Synthesis finished — chair answer is ready".to_owned(),
            action: ToastAction::Table,
        });
    }
    if current.local_ready && !previous.local_ready {
        let model = current.local_model.as_deref().unwrap_or("Local model");
        out.push(ToastEvent {
            icon: "✓",
            title: "Local GGUF ready",
            status: format!("{model} download complete"),
            action: ToastAction::Local,
        });
    }
    out
}

#[component]
pub fn CompletionToasts(
    app: Signal<AppModel>,
    mut overlay: Signal<Overlay>,
    mut view: Signal<View>,
) -> Element {
    let mut snapshot = use_signal(|| Snapshot {
        update_stage: UpdateStage::Idle,
        ci_top_id: None,
        ci_top_failed: false,
        pilot_state: ShizukuState::Unknown,
        sectioned_top_id: None,
        sectioned_top_status: None,
        table_top_id: None,
        table_top_status: None,
        local_model: None,
        local_ready: false,
    });
    let mut toast: Signal<Option<ToastEvent>> = use_signal(|| None);
    let mut drag_start = use_signal(|| None::<f64>);
    let mut drag_x = use_signal(|| 0.0f64);

    use_effect(move || {
        let current = Snapshot::of(&app.read());
        let events = detect_transitions(&snapshot(), &current);
        snapshot.set(current);
        if let Some(event) = events.into_iter().next() {
            toast.set(Some(event));
        }
    });

    // Auto-dismiss after 4s.
    use_future(move || async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
            if toast().is_some() {
                toast.set(None);
            }
        }
    });

    let Some(event) = toast() else {
        return rsx! {};
    };
    rsx! {
        div { class: "toast-wrap", "data-no-swipe": "true",
            div {
                class: "toast-pill press",
                role: "status",
                "aria-live": "polite",
                style: "transform: translateX({drag_x()}px)",
                onpointerdown: move |event| {
                    let point = event.coordinates().client();
                    drag_start.set(Some(point.x));
                },
                onpointermove: move |event| {
                    if let Some(start_x) = drag_start() {
                        let point = event.coordinates().client();
                        drag_x.set(point.x - start_x);
                    }
                },
                onpointerup: move |_| {
                    if drag_x().abs() > 96.0 {
                        toast.set(None);
                    }
                    drag_start.set(None);
                    drag_x.set(0.0);
                },
                onclick: move |_| {
                    match event.action {
                        ToastAction::Files => view.set(View::Files),
                        ToastAction::Pilot => overlay.set(Overlay::Pilot),
                        ToastAction::Sections => overlay.set(Overlay::Sections),
                        ToastAction::Table => overlay.set(Overlay::Table),
                        ToastAction::Local => overlay.set(Overlay::Local),
                    }
                    toast.set(None);
                },
                span { class: "toast-icon", "{event.icon}" }
                span { class: "toast-copy",
                    span { class: "toast-title", "{event.title}" }
                    span { class: "toast-status", "{event.status}" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{detect_transitions, Snapshot, ToastAction};
    use mesa_proto::{SectionedRunStatus, ShizukuState, TableRunStatus, UpdateStage};

    fn base() -> Snapshot {
        Snapshot {
            update_stage: UpdateStage::Idle,
            ci_top_id: None,
            ci_top_failed: false,
            pilot_state: ShizukuState::Unknown,
            sectioned_top_id: None,
            sectioned_top_status: None,
            table_top_id: None,
            table_top_status: None,
            local_model: None,
            local_ready: false,
        }
    }

    #[test]
    fn unchanged_snapshot_toasts_nothing() {
        let snap = base();
        assert!(detect_transitions(&snap, &snap).is_empty());
    }

    #[test]
    fn ci_success_toasts_once_per_new_run() {
        let mut previous = base();
        previous.ci_top_id = Some("42".to_owned());
        let mut current = previous.clone();
        // Same run finishing again: no toast (id unchanged guards spam).
        let events = detect_transitions(&previous, &current);
        assert!(events.is_empty());

        current.ci_top_id = Some("43".to_owned());
        let events = detect_transitions(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "CI build ready");
        assert_eq!(events[0].action, ToastAction::Files);

        // A failed run never toasts.
        let mut failed = previous.clone();
        failed.ci_top_id = Some("44".to_owned());
        failed.ci_top_failed = true;
        assert!(detect_transitions(&previous, &failed).is_empty());
    }

    #[test]
    fn pilot_and_local_toast_on_transition() {
        let previous = base();
        let mut current = base();
        current.pilot_state = ShizukuState::Connected;
        current.local_model = Some("qwen2.5-7b.gguf".to_owned());
        current.local_ready = true;
        let events = detect_transitions(&previous, &current);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].action, ToastAction::Pilot);
        assert_eq!(events[1].action, ToastAction::Local);
        assert!(detect_transitions(&current, &current).is_empty());
    }

    #[test]
    fn finished_runs_toast_only_when_completed() {
        let previous = base();
        let mut current = base();
        current.sectioned_top_id = Some("run-1".to_owned());
        current.sectioned_top_status = Some(SectionedRunStatus::Completed);
        current.table_top_id = Some("table-1".to_owned());
        current.table_top_status = Some(TableRunStatus::Completed);
        let events = detect_transitions(&previous, &current);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].action, ToastAction::Sections);
        assert_eq!(events[1].action, ToastAction::Table);

        let mut running = base();
        running.sectioned_top_id = Some("run-2".to_owned());
        running.sectioned_top_status = Some(SectionedRunStatus::Running);
        assert!(detect_transitions(&previous, &running).is_empty());
    }

    #[test]
    fn update_ready_toasts_once() {
        let previous = base();
        let mut current = base();
        current.update_stage = UpdateStage::Ready;
        let events = detect_transitions(&previous, &current);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].title, "Update ready");
        assert!(detect_transitions(&current, &current).is_empty());
    }
}
