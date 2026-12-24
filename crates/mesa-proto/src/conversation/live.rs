//! Draft UI: the app itself, or the project's own website, instead of a drawing.

use serde::{Deserialize, Serialize};

use super::{BuildProblem, BuildStep};

/// How Draft UI shows a project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftWay {
    /// The test app, on a screen of its own.
    App,
    /// The page of the project's own server.
    Site,
    #[default]
    Drawing,
}

/// What Draft UI shows, and how far that is. How the app is built stands in
/// [`super::TestApp`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftLive {
    pub way: DraftWay,
    /// Whether the project has these. The user can choose between them.
    pub has_app: bool,
    pub has_site: bool,
    /// Mesa can draw the app from its code.
    pub can_draw: bool,
    /// What the website is called.
    pub site: String,
    pub stage: LiveStage,
    /// Mesa goes through all pages now.
    pub walks: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveStage {
    #[default]
    Off,
    /// The steps of a website. An app has none.
    Starting(Vec<BuildStep>),
    On,
    /// It can't be shown, and why.
    Failed(BuildProblem),
}

/// What the user wants with the app or the website.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveOp {
    Way(DraftWay),
    /// Start it. One that runs already starts again, with the newest code.
    Start,
    Stop,
    /// Go through all pages and take a picture of each.
    Walk,
    StopWalk,
    /// Go to the page with this number.
    OpenPage(u32),
}

/// One page of the app or website.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePage {
    pub number: u32,
    pub name: String,
    /// A small picture, as base64 of a JPEG.
    pub picture: String,
}
