//! Draft UI: the app of a project, drawn from its code.

use serde::{Deserialize, Serialize};

/// What Draft UI shows now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftView {
    /// It is closed.
    #[default]
    Closed,
    /// The code is being read.
    Reading,
    /// There is nothing to draw, and why.
    Nothing(NoDraft),
    Page(DraftPage),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoDraft {
    /// The chat belongs to no project.
    NoProject,
    /// No interface was found that Mesa can read.
    Unknown,
}

/// One drawing of the app.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftPage {
    pub html: String,
    /// What the scripts of the app are to do before it is shown, as `myMap.show ["here"]`.
    pub calls: Vec<String>,
    /// The styles and the scripts of the app, only when files have changed.
    pub look: Option<DraftLook>,
    /// Lines of the code that were not understood.
    pub unclear: Vec<String>,
}

/// What the drawing has to know about the phone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftPhone {
    /// Minutes that its clock is ahead of UTC.
    pub ahead_min: i32,
    pub dark: bool,
    /// Its screen, as large as an app sees it.
    pub wide: u16,
    pub high: u16,
}

/// What a page needs besides its own words.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftLook {
    pub styles: String,
    pub scripts: Vec<String>,
}

/// A piece of the code that draws what is on the screen.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftCode {
    pub name: String,
    pub path: String,
    pub from: u32,
    pub text: String,
}
