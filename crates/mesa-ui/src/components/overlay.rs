//! Transient surfaces layered above the app shell.
//!
//! Only `ModelPicker` is mounted in this section; the other variants are the
//! stable contract the drawer, settings and diagnostics sheets mount against.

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
}
