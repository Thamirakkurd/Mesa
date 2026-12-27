//! Orchestrator runs rendered inline in the chat, like Single-mode turns.
//!
//! A run is the user's prompt bubble followed by one assistant card that
//! lists every pipeline step (Planner / Executor / Reviewer / Fixer or
//! parallel sections) with its live Markdown output. Running steps read
//! their tail from the stream signal (sections stream as ordinary
//! `StreamDelta`s keyed by section id); settled steps render their
//! persisted output. Plan approval, step edits and merge-conflict controls
//! live on the card itself; the model picker holds only the settings.

use dioxus::prelude::*;
use mesa_proto::{
    run_report_text, visible_run_text, ClientBody, SectionStatus, SectionSummary,
    SectionedRunStatus, SectionedRunSummary,
};

use crate::bridge;
use crate::chat::StreamingDoc;
use crate::model::{ActiveStreamState, AppModel};
use crate::ui::chat::composer::autosize_composer;
use crate::ui::chat::copy::{CopyButton, CopySource, SelectTextButton};
use crate::ui::chat::message::render_tail;
use crate::ui::kit::icons::{Icon, IconName};
use crate::ui::kit::pattern::Pattern;
use crate::ui::shell::overlay::Overlay;

/// Human label for a run status (`awaiting_approval` → `awaiting approval`).
fn run_status_label(status: SectionedRunStatus) -> String {
    status.as_str().replace('_', " ")
}

/// Run tag: an incomplete review reads differently from a rejected one.
fn run_tag(run: &SectionedRunSummary) -> String {
    let incomplete = run.status == SectionedRunStatus::Failed
        && run
            .merged_output
            .lines()
            .any(|line| line.starts_with(mesa_proto::REVIEW_INCOMPLETE_LABEL));
    if incomplete {
        "review incomplete".to_owned()
    } else {
        run_status_label(run.status)
    }
}

/// Share of finished steps as a whole percentage (0 with no steps).
fn percent_done(done: usize, total: usize) -> usize {
    if total == 0 {
        0
    } else {
        (done * 100 / total).min(100)
    }
}

/// One Orchestrator run as a prompt bubble plus a step-by-step card.
#[component]
pub fn OrchestratorRunRow(
    app: Signal<AppModel>,
    run: SectionedRunSummary,
    stream: Signal<ActiveStreamState>,
    overlay: Signal<Overlay>,
) -> Element {
    if run.status == SectionedRunStatus::Failed && run.sections.is_empty() {
        return rsx! { RunNotStarted { app, stream, run, overlay } };
    }
    let inline_v3 = run.prompt.trim().is_empty();
    let done = run
        .sections
        .iter()
        .filter(|row| row.status == SectionStatus::Completed)
        .count();
    let total = run.sections.len();
    let last = total.saturating_sub(1);
    let status = run_tag(&run);
    let percent = percent_done(done, total);
    let dom_id = format!("run-{}", run.id);
    let merged = run.merged_output.clone();
    let report = run_report_text(&run);
    let waiting = total == 0 && run.status == SectionedRunStatus::Running;
    let awaiting = run.status == SectionedRunStatus::AwaitingApproval;
    let rule_class = if run.status == SectionedRunStatus::Failed {
        "run-rule-fill failed"
    } else {
        "run-rule-fill"
    };
    let steps: Vec<(String, bool, SectionSummary)> = run
        .sections
        .iter()
        .enumerate()
        .map(|(index, section)| (section.id.clone(), index == last, section.clone()))
        .collect();
    rsx! {
        if !inline_v3 {
            div { id: "{dom_id}", class: "msg-row user",
                div { class: "msg-user",
                    div { class: "msg-user-bubble", "{run.prompt}" }
                    PromptCopy { app, stream, prompt: run.prompt.clone() }
                }
            }
        }
        div { id: if inline_v3 { "{dom_id}" } else { "" }, class: "msg-row assistant",
            div { class: "msg-assistant orch-run",
                if inline_v3 {
                    div { class: "orch-v3-head",
                        div { class: "orch-v3-top",
                            span { class: "orch-v3-title",
                                Icon { name: IconName::Layers, size: 15 }
                                "Orchestrator"
                            }
                            span { class: "orch-v3-meta",
                                span { class: "orch-v3-count", "{done}/{total}" }
                                span { class: "tag", "{status}" }
                            }
                        }
                        div { class: "run-rule orch-v3-rule",
                            div { class: "{rule_class}", style: "width: {percent}%" }
                        }
                    }
                } else {
                    div { class: "run-head-card",
                        div { class: "card-band",
                            Pattern { seed: run.id.clone() }
                        }
                        div { class: "run-head-row",
                            span { class: "run-head-title",
                                Icon { name: IconName::Layers, size: 18 }
                                "Orchestrator"
                            }
                            span { class: "tag", "{status}" }
                        }
                        div { class: "run-count",
                            span { class: "run-count-big", "{done}" }
                            span { class: "run-count-of", "/{total} steps" }
                        }
                        div { class: "run-rule",
                            div { class: "{rule_class}", style: "width: {percent}%" }
                        }
                    }
                }
                if waiting {
                    span { class: "caret" }
                }
                for (id, is_last, section) in steps {
                    OrchestratorStep {
                        key: "{id}",
                        app,
                        run_id: run.id.clone(),
                        section,
                        stream,
                        is_last,
                        awaiting,
                        inline_v3,
                        total_steps: total,
                    }
                }
                if !merged.is_empty() {
                    div { class: "md orch-merged",
                        MarkdownText { content: merged }
                    }
                }
                if let Some(report) = report {
                    div { class: "msg-actions",
                        CopyButton {
                            app,
                            stream,
                            source: CopySource::Text(report.clone()),
                            label: "Copy report".to_owned(),
                            what: "report".to_owned(),
                            pill: true,
                        }
                        SelectTextButton {
                            app,
                            stream,
                            source: CopySource::Text(report),
                            what: "report".to_owned(),
                        }
                    }
                }
                RunActions { run_id: run.id.clone(), status: run.status }
            }
        }
    }
}

/// What a run that could not start offers, from the daemon's reason.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StartFix {
    GetCode,
    MakeRepo,
    TryAgain,
}

fn start_fix(reason: &str) -> StartFix {
    if reason.contains("isn't downloaded yet") {
        StartFix::GetCode
    } else if reason.contains("isn't a Git repository yet") {
        StartFix::MakeRepo
    } else {
        StartFix::TryAgain
    }
}

/// The reason without the bold "could not start" lead-in.
fn start_reason(merged: &str) -> String {
    merged
        .trim()
        .trim_start_matches("**Orchestrator could not start.**")
        .trim()
        .to_owned()
}

/// A compact card for a run that never started: the reason and one fix.
#[component]
fn RunNotStarted(
    mut app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    run: SectionedRunSummary,
    mut overlay: Signal<Overlay>,
) -> Element {
    let reason = start_reason(&run.merged_output);
    let fix = start_fix(&reason);
    let prompt = run.prompt.clone();
    let (label, primary) = match fix {
        StartFix::GetCode => ("Get code", true),
        StartFix::MakeRepo => ("Make it a Git repo", true),
        StartFix::TryAgain => ("Try again", false),
    };
    rsx! {
        div { class: "msg-row user",
            div { class: "msg-user",
                div { class: "msg-user-bubble", "{run.prompt}" }
                PromptCopy { app, stream, prompt: run.prompt.clone() }
            }
        }
        div { class: "msg-row assistant",
            div { class: "msg-assistant orch-run",
                div { class: "run-head-card run-stopped",
                    div { class: "run-head-row",
                        span { class: "run-head-title",
                            Icon { name: IconName::Layers, size: 18 }
                            "Orchestrator"
                        }
                        span { class: "tag", "Not started" }
                    }
                    p { class: "run-reason", "{reason}" }
                    button {
                        class: if primary { "pill-btn primary" } else { "pill-btn" },
                        r#type: "button",
                        onclick: move |_| {
                            match fix {
                                StartFix::GetCode => overlay.set(Overlay::GetCode),
                                StartFix::MakeRepo => {
                                    let project = app.read().active_project_id.clone().unwrap_or_default();
                                    bridge::send_body(ClientBody::GitCommand {
                                        project_id: project,
                                        op: mesa_proto::GitOp::Init,
                                    });
                                }
                                StartFix::TryAgain => {}
                            }
                            // Put the prompt back so one tap on Send retries.
                            app.write().draft.clone_from(&prompt);
                            autosize_composer();
                        },
                        "{label}"
                    }
                }
            }
        }
    }
}

/// Copy / select row under a prompt bubble (run prompts and Table prompts).
#[component]
pub(crate) fn PromptCopy(
    app: Signal<AppModel>,
    stream: Signal<ActiveStreamState>,
    prompt: String,
) -> Element {
    let source = CopySource::Text(prompt);
    rsx! {
        div { class: "msg-actions",
            CopyButton {
                app,
                stream,
                source: source.clone(),
                label: "Copy prompt".to_owned(),
                what: "prompt".to_owned(),
            }
            SelectTextButton { app, stream, source, what: "prompt".to_owned() }
        }
    }
}

/// One pipeline step: status, title and model, then its Markdown output.
///
/// Running, failed and the latest step start expanded; earlier settled
/// steps collapse to their header so long runs stay readable. The open
/// state is local and seeded once, so streaming deltas and unrelated
/// `AppModel` updates never snap the user's expand/collapse.
#[component]
fn OrchestratorStep(
    app: Signal<AppModel>,
    run_id: String,
    section: SectionSummary,
    stream: Signal<ActiveStreamState>,
    is_last: bool,
    awaiting: bool,
    inline_v3: bool,
    total_steps: usize,
) -> Element {
    let running = section.status == SectionStatus::Running;
    let mut open = use_signal(|| {
        running
            || is_last
            || section.status == SectionStatus::Failed
            || (inline_v3 && total_steps <= 2)
    });
    let is_review = section.title.starts_with("Review");
    // Only running steps subscribe to the stream signal, so settled steps
    // never re-render per delta.
    let live = if running {
        stream
            .read()
            .by_id
            .get(&section.id)
            .map(|entry| entry.doc.clone())
    } else {
        None
    };
    let streaming = live.is_some();
    // Legacy Sectioned reviewers emit raw JSON; Orchestrator V3 workers always stream readable text.
    let reviewing = !inline_v3 && running && is_review;
    let shown_text = if inline_v3 {
        visible_run_text(&section.output)
    } else {
        step_visible_text(&section)
    };
    let empty = live.as_ref().map_or(section.output.is_empty(), |doc| {
        let tail = doc.tail_view();
        doc.completed.is_empty() && tail.prose_html.is_empty() && tail.open_fence.is_none()
    });
    let model = if section.model_id.is_empty() {
        section.provider_id.clone()
    } else if !section.provider_id.is_empty() && inline_v3 {
        format!("{} · {}", section.provider_id, section.model_id)
    } else {
        section.model_id.clone()
    };
    let can_copy = !running && !shown_text.trim().is_empty();
    let copy_source = CopySource::Text(shown_text.clone());
    rsx! {
        details { class: "orch-step", open: open(),
            summary {
                onclick: move |event| {
                    // Own the toggle so a re-render never resets it.
                    event.prevent_default();
                    open.set(!open());
                },
                span { class: "orch-state {section.status.as_str()}" }
                div { class: "orch-step-head",
                    span { class: "section-title", "{section.title}" }
                    if !model.is_empty() {
                        span { class: "orch-step-model", "{model}" }
                    }
                }
                span { class: "orch-step-chev",
                    Icon { name: IconName::ChevronRight, size: 14 }
                }
            }
            if !section.error.is_empty() {
                div { class: "notice err", "{section.error}" }
            }
            if running || !shown_text.trim().is_empty() || section.error.is_empty() {
                div { class: "md orch-step-body",
                    if reviewing {
                        p { class: "menu-note", "Reviewing…" }
                    } else if let Some(doc) = live {
                        {markdown_view(doc, streaming)}
                    } else if !shown_text.trim().is_empty() {
                        MarkdownText { content: shown_text }
                    } else if !running {
                        p { class: "menu-note", "No output returned." }
                    }
                    if running && empty && !reviewing {
                        span { class: "caret" }
                    }
                }
            }
            if can_copy {
                div { class: "msg-actions",
                    CopyButton {
                        app,
                        stream,
                        source: copy_source.clone(),
                        label: "Copy step".to_owned(),
                        what: "step".to_owned(),
                        pill: true,
                    }
                    SelectTextButton { app, stream, source: copy_source, what: "step".to_owned() }
                }
            }
            StepActions { run_id, section: section.clone(), awaiting }
        }
    }
}

/// Settled Markdown, parsed once per distinct `content` (memoized) so
/// unrelated re-renders never re-parse long outputs.
#[component]
pub(crate) fn MarkdownText(content: String) -> Element {
    let doc = use_memo(use_reactive!(|content| settled_doc(&content)));
    rsx! {
        {markdown_view(doc(), false)}
    }
}

/// Approve and Cancel controls under a run.
#[component]
fn RunActions(run_id: String, status: SectionedRunStatus) -> Element {
    let awaiting = status == SectionedRunStatus::AwaitingApproval;
    let cancellable = matches!(
        status,
        SectionedRunStatus::Running
            | SectionedRunStatus::Merging
            | SectionedRunStatus::AwaitingApproval
    );
    let approve_id = run_id.clone();
    rsx! {
        div { class: "msg-meta",
            if awaiting {
                button {
                    class: "pill-btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::ApproveSectionedRun {
                        run_id: approve_id.clone(),
                    }),
                    "Approve & Run"
                }
            }
            if cancellable {
                button {
                    class: "pill-btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::CancelSectionedRun {
                        run_id: run_id.clone(),
                    }),
                    "Cancel"
                }
            }
        }
    }
}

/// Edit or drop a step while the plan awaits approval, and resolve a
/// merge conflict once a step fails on one.
#[component]
fn StepActions(run_id: String, section: SectionSummary, awaiting: bool) -> Element {
    let mut editing = use_signal(|| false);
    let mut draft = use_signal(|| section.title.clone());
    // Re-seed the editor when the title changes from outside (daemon edit).
    let title = section.title.clone();
    use_effect(use_reactive!(|title| {
        if *draft.peek() != title {
            draft.set(title);
        }
    }));
    let conflict =
        section.status == SectionStatus::Failed && section.error.starts_with("merge conflict");
    if !awaiting && !conflict {
        return rsx! {};
    }
    let section_id = section.id.clone();
    let edit_run = run_id.clone();
    let edit_section = section_id.clone();
    let drop_run = run_id.clone();
    let drop_section = section_id.clone();
    rsx! {
        if awaiting {
            if editing() {
                input {
                    class: "text-input",
                    r#type: "text",
                    value: "{draft}",
                    oninput: move |event| draft.set(event.value()),
                }
            }
            div { class: "msg-meta",
                if editing() {
                    button {
                        class: "pill-btn primary",
                        r#type: "button",
                        onclick: move |_| {
                            bridge::send_body(ClientBody::EditSectionPlan {
                                run_id: edit_run.clone(),
                                section_id: edit_section.clone(),
                                title: draft.read().trim().to_owned(),
                            });
                            editing.set(false);
                        },
                        "Save step"
                    }
                } else {
                    button {
                        class: "pill-btn ghost",
                        r#type: "button",
                        onclick: move |_| editing.set(true),
                        "Edit step"
                    }
                }
                button {
                    class: "pill-btn ghost",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::DropSectionPlan {
                        run_id: drop_run.clone(),
                        section_id: drop_section.clone(),
                    }),
                    "Drop step"
                }
            }
        }
        if conflict {
            ConflictActions { run_id, section_id }
        }
    }
}

/// Retry the merge, let the AI resolve it, or drop the step.
#[component]
fn ConflictActions(run_id: String, section_id: String) -> Element {
    rsx! {
        div { class: "msg-meta",
            {conflict_button("Retry merge", "pill-btn primary", "retry", &run_id, &section_id)}
            {conflict_button("Resolve with AI", "pill-btn primary", "ai", &run_id, &section_id)}
            {conflict_button("Drop step", "pill-btn ghost", "drop", &run_id, &section_id)}
        }
    }
}

fn conflict_button(
    label: &'static str,
    class: &'static str,
    strategy: &'static str,
    run_id: &str,
    section_id: &str,
) -> Element {
    let run_id = run_id.to_owned();
    let section_id = section_id.to_owned();
    rsx! {
        button {
            class: "{class}",
            r#type: "button",
            onclick: move |_| bridge::send_body(ClientBody::ResolveSectionConflict {
                run_id: run_id.clone(),
                section_id: section_id.clone(),
                strategy: strategy.to_owned(),
            }),
            "{label}"
        }
    }
}

/// Visible, copyable text for one Orchestrator step using the same
/// legacy tool-line visibility rule as rendering and reports.
pub(crate) fn step_visible_text(section: &SectionSummary) -> String {
    if section.title.starts_with("Review") {
        if let Some(formatted) = format_review_output(&section.output) {
            return formatted;
        }
    }
    visible_run_text(&section.output)
}

/// A fully rendered document for settled text.
pub(crate) fn settled_doc(text: &str) -> StreamingDoc {
    let mut doc = StreamingDoc::default();
    doc.push(&visible_run_text(text));
    doc.finish();
    doc
}

/// Completed Markdown blocks plus, while streaming, the live tail.
pub(crate) fn markdown_view(doc: StreamingDoc, streaming: bool) -> Element {
    let tail = streaming.then(|| doc.tail_view());
    rsx! {
        for block in doc.completed {
            div { key: "{block.id}", dangerous_inner_html: "{block.html}" }
        }
        if let Some(tail) = tail {
            {render_tail(tail)}
        }
    }
}

/// Markdown for a settled Review step, from the same normalised decision
/// the runtime routes on ([`mesa_proto::parse_review`]). `None` for an
/// incomplete review: its row already carries the precise reason, and the
/// reviewer's raw reply stays visible as context.
fn format_review_output(raw: &str) -> Option<String> {
    match mesa_proto::parse_review(raw) {
        mesa_proto::ReviewOutcome::Incomplete(_) => None,
        decided => Some(decided.markdown()),
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{
        run_report_text, visible_run_text, SectionStatus, SectionSummary, SectionedRunStatus,
        SectionedRunSummary,
    };

    use super::{
        format_review_output, percent_done, run_status_label, run_tag, settled_doc, start_fix,
        start_reason, step_visible_text, StartFix,
    };
    use crate::model::{AppModel, SelectTextTarget};
    use crate::ui::chat::copy::{resolve_copy, CopySource};

    #[test]
    fn step_output_hides_raw_tool_lines() {
        let raw = "Done.\n▸ Bash {\"command\":\"ls\"} → ok\n  ▸ Edit {}\nNext.";
        assert_eq!(visible_run_text(raw), "Done.\nNext.");
    }

    #[test]
    fn legacy_step_and_report_strip_hidden_tool_args_across_render_copy_and_select() {
        let hidden = "SYNTHETIC_ORCH_ARG_731";
        let step = SectionSummary {
            id: "sec-1".to_owned(),
            run_id: "run-1".to_owned(),
            session_id: "ses-1".to_owned(),
            title: "Execute".to_owned(),
            status: SectionStatus::Completed,
            output: format!(
                "Summary line.\n▸ Bash {{\"cmd\":\"{hidden}\"}} → ok\n```text\n▸ literal code\n```"
            ),
            error: String::new(),
            provider_id: String::new(),
            model_id: String::new(),
        };
        let shown = step_visible_text(&step);
        assert!(!shown.contains(hidden), "{shown}");
        assert!(shown.contains("Summary line."));
        assert!(shown.contains("▸ literal code"));

        // Rendered HTML omits the hidden tool argument.
        let doc = settled_doc(&shown);
        let html: String = doc.completed.iter().map(|b| b.html.as_str()).collect();
        assert!(!html.contains(hidden), "{html}");
        assert!(html.contains("literal code"), "{html}");

        // Copy step and Select text both resolve the stripped text.
        let source = CopySource::Text(shown);
        let copied = resolve_copy(&AppModel::default(), None, &source).unwrap_or_default();
        assert!(!copied.contains(hidden), "{copied}");
        let selected = SelectTextTarget {
            label: "step".to_owned(),
            text: copied,
            note: None,
        };
        assert!(!selected.text.contains(hidden));

        // Merged and fallback Copy report omit the hidden argument with no duplicates.
        let merged = SectionedRunSummary {
            status: SectionedRunStatus::Completed,
            merged_output: format!("## Execute\n\nDone.\n▸ read_file {{\"p\":\"{hidden}\"}}"),
            sections: vec![step.clone()],
            ..SectionedRunSummary::default()
        };
        let merged_report = run_report_text(&merged).unwrap_or_default();
        assert!(!merged_report.contains(hidden), "{merged_report}");
        assert_eq!(merged_report.matches("## Execute").count(), 1);

        let fallback = SectionedRunSummary {
            status: SectionedRunStatus::Failed,
            sections: vec![step],
            ..SectionedRunSummary::default()
        };
        let fallback_report = run_report_text(&fallback).unwrap_or_default();
        assert!(!fallback_report.contains(hidden), "{fallback_report}");
        assert!(fallback_report.contains("Summary line."));
    }

    #[test]
    fn review_json_formats_as_markdown() {
        let pass = format_review_output(r#"{"pass": true, "issues": []}"#);
        assert_eq!(pass.as_deref(), Some("**Review: PASS**"));
        let raw = concat!(
            r#"{"pass": false, "issues": [{"#,
            r#""file": "src/a.rs", "line": 12, "detail": "missing check"}]}"#,
        );
        let fail = format_review_output(raw);
        assert_eq!(
            fail.as_deref(),
            Some("**Review: FAIL (1 issue(s))**\n- `src/a.rs:12` — missing check")
        );
    }

    #[test]
    fn display_follows_the_runtime_decision() {
        // A pass flag with a real issue is a FAIL, exactly as the runtime
        // routes it; the UI never shows PASS first.
        let flagged = r#"{"pass": true, "issues": [{"file": "a.rs", "detail": "bug"}]}"#;
        let shown = format_review_output(flagged).unwrap_or_default();
        let head = "**Review: FAIL (1 issue(s))**";
        assert!(shown.starts_with(head), "{shown}");
        // Unusable answers are never shown as PASS or FAIL.
        for raw in [
            "",
            r#"{"pass": true, "issues": [""]}"#,
            r#"{"pass": false}"#,
            r#"{"pass": true, "issues": ["#,
        ] {
            assert_eq!(format_review_output(raw), None, "{raw}");
        }
    }

    #[test]
    fn start_failures_pick_their_fix() {
        assert_eq!(
            start_fix("This project's code isn't downloaded yet. Get it."),
            StartFix::GetCode
        );
        assert_eq!(
            start_fix("This project isn't a Git repository yet. Making it one"),
            StartFix::MakeRepo
        );
        assert_eq!(
            start_fix("The Linux shell is not ready yet"),
            StartFix::TryAgain
        );
        assert_eq!(
            start_reason("**Orchestrator could not start.** Reason here."),
            "Reason here."
        );
    }

    #[test]
    fn progress_is_a_whole_percentage() {
        assert_eq!(percent_done(0, 0), 0);
        assert_eq!(percent_done(2, 5), 40);
        assert_eq!(percent_done(5, 5), 100);
    }

    #[test]
    fn incomplete_review_has_its_own_run_tag() {
        let mut run = SectionedRunSummary {
            status: SectionedRunStatus::Failed,
            merged_output: "Done.\n\nReview incomplete: no verdict".to_owned(),
            ..SectionedRunSummary::default()
        };
        assert_eq!(run_tag(&run), "review incomplete");
        run.merged_output = "Review: FAIL (1 issue(s))".to_owned();
        assert_eq!(run_tag(&run), "failed");
        run.status = SectionedRunStatus::Completed;
        assert_eq!(run_tag(&run), "completed");
    }

    #[test]
    fn run_status_label_is_human_readable() {
        assert_eq!(
            run_status_label(SectionedRunStatus::AwaitingApproval),
            "awaiting approval"
        );
        assert_eq!(run_status_label(SectionedRunStatus::Running), "running");
    }
}
