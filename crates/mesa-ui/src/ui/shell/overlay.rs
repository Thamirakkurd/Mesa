//! Transient surfaces layered above the app shell.
//!
//! Variants are the stable contract the task sheets (model, git, diff,
//! preview, skills, orchestrator, table…) mount against. Settings pages
//! and the session list live in the Menu tab, not here.

/// Mutually exclusive overlay surfaces; `None` shows the plain app shell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Overlay {
    None,
    ModelPicker,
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
    /// A live block over the whole screen.
    Live,
    /// A picture of the chat over the whole screen.
    Picture,
}
