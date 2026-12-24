//! What models have set up by themselves: triggers that wake them, and tasks that run beside
//! a chat.

use serde::{Deserialize, Serialize};

/// Everything of it, and the rules for all models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnTasks {
    /// Models may do this. Whether they do is up to them.
    pub allowed: bool,
    /// How often a day models may wake up or start a task without asking.
    pub per_day: u32,
    pub used_today: u32,
    pub rows: Vec<OwnTask>,
}

impl OwnTasks {
    pub const PER_DAY: u32 = 20;
}

impl Default for OwnTasks {
    fn default() -> Self {
        Self {
            allowed: true,
            per_day: Self::PER_DAY,
            used_today: 0,
            rows: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnTask {
    pub id: String,
    pub name: String,
    /// What the model told itself to do.
    pub what: String,
    /// The chat that it belongs to, and the answer in which it was made.
    pub session_id: String,
    pub message_id: String,
    pub kind: OwnTaskKind,
    pub state: OwnTaskState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnTaskKind {
    Trigger(Trigger),
    Task(OwnRun),
}

impl Default for OwnTaskKind {
    fn default() -> Self {
        Self::Task(OwnRun::default())
    }
}

/// When a model wakes up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trigger {
    pub next_ms: u64,
    /// Minutes until it comes again. 0: only once.
    pub every_min: u32,
    /// The last moment for one that comes again.
    pub ends_ms: u64,
    /// A command that Mesa runs each time, without a model. The model wakes up only when it
    /// succeeds. Empty: always.
    pub check: String,
    /// What the check waits for, in the model's words: "when GitHub is done".
    pub until: String,
}

/// Work in a chat of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnRun {
    /// That chat.
    pub runs_in: String,
    pub began_ms: u64,
    /// 0 while it runs.
    pub ended_ms: u64,
    /// The model that started it goes on when this is done.
    pub wakes: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnTaskState {
    #[default]
    Waiting,
    /// Today's limit is reached. The user can let it run.
    Held,
    Running,
    Done,
    Stopped,
    Failed(String),
}

impl OwnTask {
    /// It still has something before it.
    pub fn is_open(&self) -> bool {
        use OwnTaskState::{Held, Running, Waiting};
        matches!(self.state, Waiting | Held | Running)
    }
}

/// What the user does with them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OwnTasksOp {
    Stop {
        id: String,
    },
    /// Do now what waits, also beyond today's limit.
    RunNow {
        id: String,
    },
    Allow(bool),
    PerDay(u32),
}

/// How the words begin that Mesa gives a model in the place of the user.
pub const WOKE_UP: &str = "[Woke up: ";
pub const OWN_TASK: &str = "[Task: ";

/// The name and the rest of such words. `None`: the user has written them.
pub fn own_words(text: &str) -> Option<(&str, &str)> {
    let rest = text
        .strip_prefix(WOKE_UP)
        .or_else(|| text.strip_prefix(OWN_TASK))?;
    rest.split_once("]\n")
}
