//! Saved workflows are edited by ID. Viewing one never runs it.

use dioxus::prelude::*;
use mesa_proto::{AssistantWorkflowInfo, ClientBody};

use crate::bridge;
use crate::model::AppModel;
use crate::ui::kit::parts::{Group, Row, RowEnd};
use crate::ui::shell::nav::use_back_layer;

#[component]
pub(super) fn Workflows(app: Signal<AppModel>) -> Element {
    let mut selected = use_signal(String::new);
    let model = app.read();
    let state = &model.assistant;
    let editing = state.workflows.iter().find(|wf| wf.id == selected());
    let cancel = use_callback(move |()| selected.set(String::new()));
    use_back_layer(editing.is_some(), cancel);
    rsx! {
        if let Some(workflow) = editing {
            Editor { key: "{workflow.id}", workflow: workflow.clone(), cancel }
        } else {
            if state.workflow_saveable {
                button {
                    class: "btn primary",
                    r#type: "button",
                    onclick: move |_| bridge::send_body(ClientBody::SaveLastAssistantWorkflow {
                        name: String::new(),
                    }),
                    "Save last task as workflow"
                }
            }
            if state.workflows.is_empty() {
                p { class: "assistant-caption", "No saved workflows yet." }
            } else {
                p { class: "assistant-caption", "Choose a workflow to review its steps or rename it." }
                Group {
                    for wf in &state.workflows {
                        Row {
                            key: "{wf.id}",
                            label: wf.name.clone(),
                            sub: format!("{} steps · Used {} times", wf.steps.len(), wf.use_count),
                            end: RowEnd::Chevron,
                            on_tap: {
                                let id = wf.id.clone();
                                move |_| selected.set(id.clone())
                            },
                        }
                    }
                }
            }
        }
    }
}

fn changed_name(original: &str, draft: &str) -> bool {
    let name = draft.trim();
    !name.is_empty() && name != original && name.chars().count() <= 80
}

#[component]
fn Editor(workflow: AssistantWorkflowInfo, cancel: Callback<()>) -> Element {
    let mut name = use_signal(|| workflow.name.clone());
    let mut deleting = use_signal(|| false);
    let keep = use_callback(move |()| deleting.set(false));
    use_back_layer(deleting(), keep);
    let rename_id = workflow.id.clone();
    let delete_id = workflow.id.clone();
    rsx! {
        strong { dir: "auto", "{workflow.name}" }
        if deleting() {
            p { role: "alert", "Delete this saved workflow? This can’t be undone." }
            div { class: "assistant-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| keep.call(()),
                    "Keep"
                }
                button {
                    class: "btn danger",
                    r#type: "button",
                    onclick: move |_| {
                        bridge::send_body(ClientBody::DeleteAssistantWorkflow {
                            id: delete_id.clone(),
                        });
                        cancel.call(());
                    },
                    "Delete"
                }
            }
        } else {
            input {
                class: "assistant-name",
                r#type: "text",
                aria_label: "Workflow name",
                maxlength: "80",
                value: "{name}",
                oninput: move |event| name.set(event.value()),
            }
            div { class: "assistant-actions",
                button {
                    class: "btn",
                    r#type: "button",
                    onclick: move |_| cancel.call(()),
                    "Cancel"
                }
                button {
                    class: "btn primary",
                    r#type: "button",
                    disabled: !changed_name(&workflow.name, &name()),
                    onclick: move |_| {
                        bridge::send_body(ClientBody::RenameAssistantWorkflow {
                            id: rename_id.clone(),
                            name: name().trim().to_owned(),
                        });
                        cancel.call(());
                    },
                    "Rename"
                }
            }
            ol { class: "assistant-steps",
                for step in workflow.steps {
                    li { dir: "auto",
                        if step.label.is_empty() { "{step.kind}" } else { "{step.label}" }
                    }
                }
            }
            button {
                class: "btn danger",
                r#type: "button",
                onclick: move |_| deleting.set(true),
                "Delete workflow"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::changed_name;

    #[test]
    fn rename_requires_a_changed_nonempty_name() {
        assert!(!changed_name("Mail", "  "));
        assert!(!changed_name("Mail", " Mail "));
        assert!(!changed_name("Mail", &"a".repeat(81)));
        assert!(changed_name("Mail", " Inbox "));
    }
}
