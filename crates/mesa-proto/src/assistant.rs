//! Wire vocabulary for the Android assistant (Mesa 16.1, `ARCHITECTURE.md` §26).
//!
//! Settings shows one state for the assistant: whether the floating mic is on,
//! what Android lets Mesa do for it (draw over other apps, record) and whether
//! local speech is ready. The view holds plain status only. It never holds a
//! transcript, an app name, a package list or a path.

use serde::{Deserialize, Serialize};

/// Android allows the capability.
pub const ASSISTANT_ALLOWED: &str = "allowed";
/// Android does not allow it yet. The recovery button opens the right screen.
pub const ASSISTANT_NEEDED: &str = "needed";
/// The phone has not answered yet.
pub const ASSISTANT_UNKNOWN: &str = "unknown";

/// Mesa is the user-selected Android assistant.
pub const ROLE_HELD: &str = "held";
/// Another assistant, or none, is selected.
pub const ROLE_NOT_HELD: &str = "not_held";
/// This Android version has no assistant role to ask for.
pub const ROLE_UNAVAILABLE: &str = "unavailable";

/// Recovery targets for [`crate::ClientBody::AssistantFix`].
pub const FIX_OVERLAY: &str = "overlay";
pub const FIX_MIC: &str = "mic";
pub const FIX_ROLE: &str = "role";

/// What Settings shows for the assistant. Sent after every change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantView {
    /// The user turned the floating mic on. Saved on this phone.
    pub floating_mic: bool,
    /// `ASSISTANT_*`: permission to draw the mic over other apps.
    pub overlay: String,
    /// `ASSISTANT_*`: permission to record. It is asked when the mic is tapped.
    pub mic: String,
    /// Local speech (engine and model) is ready, so a spoken command can run.
    pub speech_ready: bool,
    /// `ROLE_*`: whether Mesa is the Android assistant.
    pub role: String,
    /// One plain line that says what works now.
    pub message: String,
    /// One plain line that says what to do next. Empty when nothing is needed.
    pub fix: String,
    /// Why "Hey Mesa" wake detection is not offered. Empty when it is.
    pub wake_note: String,
}

impl Default for AssistantView {
    fn default() -> Self {
        Self {
            floating_mic: false,
            overlay: ASSISTANT_UNKNOWN.to_owned(),
            mic: ASSISTANT_UNKNOWN.to_owned(),
            speech_ready: false,
            role: ASSISTANT_UNKNOWN.to_owned(),
            message: String::new(),
            fix: String::new(),
            wake_note: String::new(),
        }
    }
}

/// The plain lines for a view. Typed commands work in every state, so the
/// message always says so and the fix names only the missing piece.
pub fn assistant_lines(view: &AssistantView) -> (String, String) {
    let message = if view.floating_mic && view.overlay == ASSISTANT_ALLOWED {
        "The floating mic is on. Tap it over any app to give a command."
    } else if view.floating_mic {
        "The floating mic is on, but Android is not letting Mesa draw it yet."
    } else {
        "The floating mic is off. Try assistant works now, and typed commands never need the mic."
    };
    let fix = if view.floating_mic && view.overlay != ASSISTANT_ALLOWED {
        "Allow Display over other apps for Mesa, then come back here."
    } else if !view.speech_ready {
        "Speaking a command needs local speech. Set it up under Voice. Typing works now."
    } else if view.mic != ASSISTANT_ALLOWED {
        "Android asks for the microphone the first time you tap the mic."
    } else {
        ""
    };
    (message.to_owned(), fix.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_view_is_off_and_unknown() {
        let view = AssistantView::default();
        assert!(!view.floating_mic);
        assert_eq!(view.overlay, ASSISTANT_UNKNOWN);
        assert_eq!(view.role, ASSISTANT_UNKNOWN);
    }

    #[test]
    fn lines_name_only_what_is_missing() {
        let mut view = AssistantView {
            floating_mic: true,
            overlay: ASSISTANT_NEEDED.to_owned(),
            ..AssistantView::default()
        };
        let (message, fix) = assistant_lines(&view);
        assert!(message.contains("not letting Mesa draw"));
        assert!(fix.contains("Display over other apps"));
        view.overlay = ASSISTANT_ALLOWED.to_owned();
        view.speech_ready = true;
        view.mic = ASSISTANT_ALLOWED.to_owned();
        let (message, fix) = assistant_lines(&view);
        assert!(message.contains("Tap it over any app"));
        assert!(fix.is_empty());
    }

    #[test]
    fn typing_is_always_offered_when_speech_is_missing() {
        let view = AssistantView::default();
        let (message, fix) = assistant_lines(&view);
        assert!(message.contains("typed commands never need the mic"));
        assert!(fix.contains("Typing works now"));
    }
}
