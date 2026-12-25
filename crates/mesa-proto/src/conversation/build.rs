//! The app of a project as a real app on the phone, beside the one that the user has already.

use serde::{Deserialize, Serialize};

/// The test app of the project that is open.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestApp {
    /// What the app is called, and what its test app is called.
    pub name: String,
    pub test_name: String,
    /// Its icon as a picture address. It may be empty.
    pub icon: String,
    pub stage: TestStage,
    /// What the user should know now, such as why Android did not install it.
    pub note: String,
    /// A game made with Godot. Nothing of Google is needed to build it.
    pub is_game: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestStage {
    /// The project has no app that can run on a phone.
    #[default]
    NoApp,
    /// It can be built.
    New {
        /// Tools of so many megabytes come first; 0 when all are there.
        tools_mb: u32,
        /// The parts of the project's own recipe for GitHub, if Mesa follows it.
        parts: Vec<String>,
        /// How long it took last time; 0 when that is not known.
        minutes: u32,
    },
    /// It can't be built, and why.
    Cannot(String),
    Building(Vec<BuildStep>),
    /// It waits for the user, who has to allow every new app.
    Ready,
    Installing,
    Installed,
    Failed(BuildProblem),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildStep {
    pub name: String,
    pub state: StepState,
    pub seconds: u32,
    /// What it does now, such as "Gradle 8.9".
    pub now: String,
    /// How much of it is done, of 100. 0 when that is not known.
    pub percent: u8,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepState {
    #[default]
    Waiting,
    Running,
    Done,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildProblem {
    pub what: String,
    /// What the tools said about it, the first mistakes first.
    pub lines: Vec<String>,
    /// It is not in the project: a tool of Mesa or Ubuntu does not work, or a download.
    pub ours: bool,
}

/// What the user wants with the test app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestAppOp {
    /// Say how it is now.
    Look,
    Build,
    Stop,
    Install,
    Open,
    /// Delete what only building needs. It is downloaded again next time.
    RemoveTools,
}
