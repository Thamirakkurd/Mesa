//! Wire vocabulary for the Pilot Live session (Settings → Phone control → Live
//! session): the phase the pill and Settings show, and the view both render.
//!
//! The view carries plain status text only. It never holds screen text, a
//! control label taken from the screen, a coordinate or model output: the steps
//! are the reviewed plan the person approved, and the check is the text they
//! typed.

use serde::{Deserialize, Serialize};

/// Where the session is. Each phase has its own pill buttons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PilotSessionPhase {
    /// Not running.
    #[default]
    Idle,
    /// Waiting for the person to switch apps and press Use this app.
    WaitingForApp,
    /// Waiting for consent before a remote planner sees anything.
    WaitingForConsent,
    /// One planner request is in flight, for a reviewed plan.
    Planning,
    /// The reviewed plan is on the pill, waiting for Run.
    Review,
    /// A reviewed task is running.
    Running,
    /// Paused. Nothing is sent until Resume and a fresh read.
    Paused,
    /// The planner proposed a step outside the reviewed plan.
    NeedsApproval,
    /// A task finished or stopped. The follow-up is offered when a check exists.
    Finished,
    /// The session ended.
    Ended,
    /// Hands-free: waiting for the spoken task after Use this app. Appended last.
    Listening,
    /// Hands-free: the microphone is being started. Nothing is heard or sent yet.
    /// Appended last.
    Preparing,
    /// Hands-free: one bounded utterance is being transcribed. Nothing is sent
    /// until a correction is checked and a new Run is pressed. Appended last.
    Transcribing,
}

/// What Settings and the pill show. `run_id` binds every press to this session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotSessionView {
    /// Session identity. Presses carrying another id are ignored.
    pub run_id: String,
    pub phase: PilotSessionPhase,
    /// One short line of status, in plain text.
    pub message: String,
    /// The bound app's package, empty before Use this app.
    pub app: String,
    /// The planner route as a short label, such as "On this phone".
    pub route: String,
    /// The consent question, empty unless one is waiting.
    pub consent: String,
    /// The reviewed steps, as text, in order.
    pub steps: Vec<String>,
    /// The visible-text check, empty when there is none.
    pub check: String,
    /// The single-use id for the buttons this view shows. Every phase change
    /// mints a new one; a press carrying any other id, or an id already used,
    /// is dropped. `stop` never needs it. Appended last, so older field order
    /// is unchanged.
    pub press_id: String,
    /// Readiness rows for Settings, in display order. Refreshed on every view.
    pub readiness: Vec<PilotReadiness>,
    /// The last transcript taken for this run, as plain text and capped. Empty
    /// until one is heard. Appended last, so older field order is unchanged.
    pub heard: String,
}

/// One readiness item for Settings: what is checked, whether it is ready, and
/// the one-line fix when it is not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PilotReadiness {
    /// Short name, such as "Shizuku" or "Speech model".
    pub item: String,
    pub ready: bool,
    /// The fix, as plain text. Empty when the item is ready.
    pub fix: String,
}

#[cfg(test)]
mod tests {
    use super::{PilotSessionPhase, PilotSessionView};

    #[test]
    fn the_default_view_is_idle_and_empty() {
        let view = PilotSessionView::default();
        assert_eq!(view.phase, PilotSessionPhase::Idle);
        assert!(view.run_id.is_empty());
        assert!(view.steps.is_empty());
    }
}
