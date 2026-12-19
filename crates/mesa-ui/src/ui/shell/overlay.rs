//! Transient surfaces layered above the app shell.
//!
//! Variants are the stable contract the task sheets (model, git, diff,
//! preview, skills, orchestrator, table…) mount against. Settings pages
//! and the session list live in the Menu tab, not here.

/// Mutually exclusive overlay surfaces; `None` shows the plain app shell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum Overlay {
    None,
    ModelPicker,
    AddToChat,
    Diagnostics,
    Git,
    Commit,
    Release,
    GetCode,
    McpServers,
    Skills,
    DevTools,
    Backup,
    Diff,
    Ci,
    NewProject,
    Preview,
    UiDraft,
    Steps,
    Assistant,
}
