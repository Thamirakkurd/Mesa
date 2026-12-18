//! The assistant agent (Mesa 17, `ARCHITECTURE.md` §27).
//!
//! One Rust session holds the goal, the recent turns, the apps the person put in
//! reach, a highlighted target, the current draft and a few verified results, all
//! in bounded memory. The selected model proposes one action per step; the
//! [`exec`] executor decides whether it is allowed, runs it through a
//! [`PhoneDriver`], and feeds the observed result or error back before the next
//! decision. Every rule lives in the executor, so it is the same for every
//! provider and for the native tool route and the single-action JSON route.
//!
//! The pieces are traits so each is tested through production code with fake
//! apps and a recording provider: [`PhoneDriver`] (the phone), [`AgentHost`]
//! (what the person sees and is asked) and [`AgentModel`] (the selected model).

use std::future::Future;
use std::pin::Pin;

use tokio_util::sync::CancellationToken;

pub mod driver;
pub mod exec;
pub mod model;
pub mod prompt;
pub mod report;
pub mod worker;

#[cfg(test)]
mod tests;

/// A boxed future, so the traits stay object-safe without extra crates.
pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One tappable control of an observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control {
    pub id: u32,
    pub label: String,
}

/// One text field of an observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editor {
    pub text: String,
    pub focused: bool,
}

/// One read of the foreground app. Ids mean something only in this observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenView {
    pub observation: u64,
    pub package: String,
    pub controls: Vec<Control>,
    pub text: Vec<String>,
    pub editors: Vec<Editor>,
    pub has_password: bool,
    /// A limit dropped content, so absence is not proven.
    pub truncated: bool,
}

/// Why the phone could not do what was asked. Every variant has a plain line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverError {
    /// Screen reading and input need Shizuku, and it is not connected.
    Unavailable(String),
    /// The app in front is not the one the action was bound to.
    WrongApp { expected: String, found: String },
    /// The screen could not be read completely.
    Unreadable,
    /// The phone is locked.
    Locked,
    /// Stop arrived, so nothing was sent.
    Cancelled,
    /// The input did not go through.
    Failed(String),
}

impl DriverError {
    pub fn text(&self) -> String {
        match self {
            Self::Unavailable(why) => why.clone(),
            Self::WrongApp { expected, found } => format!(
                "The app in front is {found}, not {expected}. I did nothing. Say continue if \
                 you want me to work in {found}."
            ),
            Self::Unreadable => "I could not read that screen completely.".to_owned(),
            Self::Locked => "The phone is locked, so I stopped.".to_owned(),
            Self::Cancelled => "Stopped.".to_owned(),
            Self::Failed(why) => why.clone(),
        }
    }
}

/// The phone, as the executor sees it. Every call re-checks, at dispatch, that
/// `expect` is still the foreground app on the same display, that the phone is
/// unlocked and that nothing cancelled the run. No call takes a coordinate.
pub trait PhoneDriver: Send + Sync {
    /// The foreground package, with Mesa and keyboards excluded.
    fn foreground(&self) -> Fut<'_, Result<String, DriverError>>;
    /// Read the foreground app, which must be `expect`.
    fn read<'a>(&'a self, expect: &'a str) -> Fut<'a, Result<ScreenView, DriverError>>;
    /// Tap one control of one observation.
    fn tap<'a>(
        &'a self,
        expect: &'a str,
        observation: u64,
        control: u32,
    ) -> Fut<'a, Result<(), DriverError>>;
    /// Scroll once. `down` moves the content up.
    fn scroll<'a>(
        &'a self,
        expect: &'a str,
        observation: u64,
        down: bool,
    ) -> Fut<'a, Result<(), DriverError>>;
    /// Insert text at the focused field without sending a key that could submit
    /// it. `replace` clears the field first.
    fn insert<'a>(
        &'a self,
        expect: &'a str,
        text: &'a str,
        replace: bool,
    ) -> Fut<'a, Result<(), DriverError>>;
    /// The Back key.
    fn back<'a>(&'a self, expect: &'a str) -> Fut<'a, Result<(), DriverError>>;
    /// Outline one control of one observation for the person, best effort.
    fn highlight(&self, observation: u64, control: u32) -> Fut<'_, ()>;
    /// The app the person summoned Mesa over: `(package, label)`.
    fn underlying(&self) -> Fut<'_, Option<(String, String)>>;
}

/// An app that was opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub package: String,
    pub label: String,
}

/// What the person is asked before screen text goes to a remote model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentAsk {
    pub app: String,
    pub provider: String,
    pub destination: String,
    pub data: String,
}

/// What the person sees, hears and is asked, and the other routes the agent uses.
pub trait AgentHost: Send + Sync {
    /// A short progress line, shown while a step runs.
    fn status(&self, line: &str);
    /// A result the person reads and hears.
    fn say(&self, text: &str);
    /// The next step needs the phone's screen, so the command surface should
    /// step aside and let the app underneath come to the front.
    fn need_screen(&self);
    /// Milliseconds on a clock the tests can control.
    fn now_ms(&self) -> u64;
    /// Open a named app through the verified launcher path.
    fn open<'a>(&'a self, name: &'a str) -> Fut<'a, Result<Opened, String>>;
    /// Ask for consent to send an app's screen text to a remote model.
    fn consent<'a>(&'a self, ask: &'a ConsentAsk) -> Fut<'a, bool>;
    /// Hand a coding task to the selected project and return its real result.
    fn delegate<'a>(
        &'a self,
        task: &'a str,
        cancel: &'a CancellationToken,
    ) -> Fut<'a, Result<String, String>>;
}

/// One past step of the current turn, as the model sees it next time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecord {
    pub call: String,
    pub result: String,
    /// The result is a screen observation, so only the latest is kept whole.
    pub screen: bool,
}

/// Everything the model is shown for one decision.
#[derive(Debug, Clone)]
pub struct ModelContext {
    pub memory: String,
    pub history: Vec<(mesa_core::assistant_agent::Speaker, String)>,
    pub steps: Vec<StepRecord>,
    /// Feedback for a malformed reply, shown once.
    pub correction: Option<String>,
    /// The route sends data off the phone.
    pub remote: bool,
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEnd {
    /// The model answered in place.
    Answered(String),
    /// The model asked the person a question.
    Asked(String),
    /// The task finished with a result.
    Finished(String),
    /// Stop, a limit or repeated failures ended it.
    Stopped(String),
    /// The model could not be reached or kept answering badly.
    Failed(String),
}

impl TurnEnd {
    /// The line the person reads and hears.
    pub fn text(&self) -> &str {
        match self {
            Self::Answered(text)
            | Self::Asked(text)
            | Self::Finished(text)
            | Self::Stopped(text)
            | Self::Failed(text) => text,
        }
    }
}

/// The selected model, one decision at a time.
pub trait AgentModel: Send + Sync {
    /// The next action as raw text: one JSON object. Errors are fixed lines that
    /// carry no provider text.
    fn next<'a>(
        &'a self,
        ctx: &'a ModelContext,
        cancel: &'a CancellationToken,
    ) -> Fut<'a, Result<String, String>>;
}
