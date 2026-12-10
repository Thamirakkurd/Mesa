//! Transient surfaces layered above the app shell.
//!
//! Variants are the stable contract the drawer, settings and diagnostics
//! sheets mount against.

/// Mutually exclusive overlay surfaces; `None` shows the plain app shell.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum Overlay {
    None,
    Drawer,
    ModelPicker,
    Settings,
    Diagnostics,
    Git,
    McpServers,
    Skills,
    DevTools,
    Backup,
    Diff,
    Ci,
    Sections,
    Table,
    NewProject,
    Preview,
}
