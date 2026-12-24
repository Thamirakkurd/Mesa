//! Debounce-friendly first-run wizard state machine for the hosted CLIs.
//!
//! Login PTYs repaint whole screens, so callers feed the latest replacement
//! frame (see [`super::screen::VirtualScreen`]) and this module decides, at
//! most once per step, which harmless key to send. It is pure and synchronous:
//! no I/O, no async runtime, no credential handling.

use std::hash::{Hash, Hasher};

use mesa_proto::HarnessId;

const ENTER: &[u8] = b"\r";
const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";
const RIGHT: &[u8] = b"\x1b[C";
const TAB: &[u8] = b"\t";

/// Cursor glyphs used by Ink/bubbletea to mark the highlighted option.
const MARKERS: [char; 6] = ['>', '❯', '›', '▸', '▶', '→'];
const DONE_PREFIXES: [&str; 6] = ["done", "confirm", "finish", "submit", "next", "continue"];
const BACK_PREFIXES: [&str; 3] = ["previous", "back", "cancel"];
const DONE_HINT: &str = "Move to Done/Confirm with ▶ or Tab, then Enter";
const TRUST_HINT: &str = "Select “Yes, I trust this folder” with ▲/▼, then Enter";

/// A recognised first-run prompt, in the order it normally appears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    Theme,
    Terms,
    Telemetry,
    LoginMethod,
    Trust,
    Continue,
}

/// One reply to feed into the login PTY, a UI hint, or a completed login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardAction {
    Send {
        bytes: &'static [u8],
        note: &'static str,
    },
    Hint(&'static str),
    Complete,
}

/// Per-login state. Every prompt answers once; navigation keys are bounded.
pub struct WizardAdvancer {
    id: HarnessId,
    done: Vec<WizardStep>,
    nav_attempts: [u8; 6],
    /// How many of them moved away from "Previous".
    away_from_back: [u8; 6],
    hinted: Vec<WizardStep>,
    continue_fired: u8,
    last_continue_frame: u64,
}

impl WizardAdvancer {
    pub fn new(id: HarnessId) -> Self {
        Self {
            id,
            done: Vec::new(),
            nav_attempts: [0; 6],
            away_from_back: [0; 6],
            hinted: Vec::new(),
            continue_fired: 0,
            last_continue_frame: 0,
        }
    }

    /// Decide the next reply for one (already repainted) frame.
    pub fn step(&mut self, frame: &str) -> Option<WizardAction> {
        let lower = frame.to_ascii_lowercase();
        let Some(step) = detect_step(self.id, &lower) else {
            return self.complete(&lower);
        };
        if step == WizardStep::Continue {
            return self.continue_step(frame);
        }
        if self.done.contains(&step) {
            // The answered prompt may still sit in scrollback above the new
            // chat footer; check for a completion needle before bailing out.
            return self.complete(&lower);
        }
        let marked = marked_option(&lower, first_line_of(self.id, step, &lower));
        let highlight = marked.as_deref().map(trim_highlight);
        self.answer(step, highlight.as_deref(), marked.as_deref())
    }

    /// True when a prompt this session has not answered is on screen.
    pub fn prompt_visible(&self, frame: &str) -> bool {
        let lower = frame.to_ascii_lowercase();
        detect_step(self.id, &lower).is_some_and(|step| !self.done.contains(&step))
    }

    /// Route a freshly detected step to its per-step reply rule.
    fn answer(
        &mut self,
        step: WizardStep,
        highlight: Option<&str>,
        marked: Option<&str>,
    ) -> Option<WizardAction> {
        match step {
            WizardStep::Theme => self.once(step, ENTER, "Accepted the default theme"),
            WizardStep::LoginMethod => self.login_method(highlight, marked),
            WizardStep::Trust => self.trust(highlight),
            WizardStep::Terms | WizardStep::Telemetry => self.confirm_done(step, highlight),
            WizardStep::Continue => None,
        }
    }

    /// Confirm a step once, then retire it for the rest of the login.
    fn once(
        &mut self,
        step: WizardStep,
        bytes: &'static [u8],
        note: &'static str,
    ) -> Option<WizardAction> {
        self.done.push(step);
        Some(WizardAction::Send { bytes, note })
    }

    /// Confirm only when the default account itself is highlighted, not merely
    /// because option `1.` appears somewhere else in the menu's scrollback.
    fn login_method(
        &mut self,
        highlight: Option<&str>,
        marked: Option<&str>,
    ) -> Option<WizardAction> {
        let default_method = highlight
            .is_none_or(|text| text.contains("google oauth") || text.contains("claude account"));
        let first_option = marked.is_some_and(|line| {
            line.trim_start_matches(['[', ']', '(', ' '])
                .starts_with("1.")
        });
        if default_method || first_option {
            return self.once(WizardStep::LoginMethod, ENTER, "Confirmed default login");
        }
        if let Some(action) = self.nudge(WizardStep::LoginMethod, UP, 4, "Moved up") {
            return Some(action);
        }
        self.hint_once(
            WizardStep::LoginMethod,
            "Select the default sign-in method with ▲, then Enter",
        )
    }

    /// Trust the folder only when `Yes` is actually highlighted.
    fn trust(&mut self, highlight: Option<&str>) -> Option<WizardAction> {
        match highlight {
            Some(text) if text.starts_with("yes") => {
                self.once(WizardStep::Trust, ENTER, "Trusted this folder")
            }
            Some(text) if text.starts_with("no") => {
                self.nudge(WizardStep::Trust, UP, 4, "Moved up toward Yes")
            }
            _ => self.hint_once(WizardStep::Trust, TRUST_HINT),
        }
    }

    /// Terms and telemetry must land on Done/Confirm before ENTER is safe.
    fn confirm_done(&mut self, step: WizardStep, highlight: Option<&str>) -> Option<WizardAction> {
        let Some(text) = highlight else {
            return self.hint_once(step, DONE_HINT);
        };
        if DONE_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
            return self.once(step, ENTER, "Confirmed Done/Confirm");
        }
        let index = index_of(step);
        if self.nav_attempts[index] >= 6 {
            return self.hint_once(step, DONE_HINT);
        }
        // `> Previous` loops backwards: move away from it, never confirm it. "Done" mostly
        // stands right of it.
        let bytes = if BACK_PREFIXES.iter().any(|prefix| text.starts_with(prefix)) {
            let nth = self.away_from_back[index];
            self.away_from_back[index] += 1;
            [RIGHT, TAB, DOWN][nth as usize % 3]
        } else {
            let nth = self.nav_attempts[index] - self.away_from_back[index];
            [DOWN, TAB, RIGHT][nth as usize % 3]
        };
        self.nav_attempts[index] += 1;
        Some(WizardAction::Send {
            bytes,
            note: "Moved toward Done/Confirm",
        })
    }

    /// Send at most `limit` navigation keys for one step.
    fn nudge(
        &mut self,
        step: WizardStep,
        bytes: &'static [u8],
        limit: u8,
        note: &'static str,
    ) -> Option<WizardAction> {
        let index = index_of(step);
        if self.nav_attempts[index] >= limit {
            return None;
        }
        self.nav_attempts[index] += 1;
        Some(WizardAction::Send { bytes, note })
    }

    /// Emit one hint per stuck step, never a stream of duplicate hints.
    fn hint_once(&mut self, step: WizardStep, hint: &'static str) -> Option<WizardAction> {
        if self.hinted.contains(&step) {
            return None;
        }
        self.hinted.push(step);
        Some(WizardAction::Hint(hint))
    }

    /// Continue may be pressed a few times, but not repeatedly for one frame.
    fn continue_step(&mut self, frame: &str) -> Option<WizardAction> {
        if self.continue_fired >= 3 {
            return None;
        }
        let hash = frame_hash(frame);
        if self.continue_fired > 0 && hash == self.last_continue_frame {
            return None;
        }
        self.continue_fired += 1;
        self.last_continue_frame = hash;
        Some(WizardAction::Send {
            bytes: ENTER,
            note: "Pressed Enter to continue",
        })
    }

    /// A complete frame means the chat prompt has replaced the wizard.
    fn complete(&self, lower: &str) -> Option<WizardAction> {
        complete_needles(self.id)
            .iter()
            .any(|needle| lower.contains(*needle))
            .then_some(WizardAction::Complete)
    }
}

type Needles = &'static [(WizardStep, &'static [&'static str])];

const AGY_NEEDLES: Needles = &[
    (
        WizardStep::Theme,
        &["choose your color scheme", "color scheme"],
    ),
    (WizardStep::Terms, &["terms of service", "data use"]),
    (
        WizardStep::Telemetry,
        &["help improve antigravity", "usage statistics", "telemetry"],
    ),
    (
        WizardStep::LoginMethod,
        &["select login method", "google oauth"],
    ),
    (
        WizardStep::Trust,
        &[
            "do you trust the contents of this project",
            "trust this folder",
        ],
    ),
    (WizardStep::Continue, &["press enter to continue"]),
];

const CLAUDE_NEEDLES: Needles = &[
    (WizardStep::Theme, &["choose the text style", "dark mode"]),
    (
        WizardStep::LoginMethod,
        &["select login method", "claude account with subscription"],
    ),
    (
        WizardStep::Trust,
        &["do you trust the files in this folder", "do you trust"],
    ),
    (WizardStep::Continue, &["press enter to continue"]),
];

fn needles_for(id: HarnessId) -> Needles {
    match id {
        HarnessId::Agy => AGY_NEEDLES,
        HarnessId::Claude => CLAUDE_NEEDLES,
        // DeepSeek auth is a vault API key, and Codex only waits for the browser.
        HarnessId::Deepseek | HarnessId::Codex => &[],
    }
}

fn complete_needles(id: HarnessId) -> &'static [&'static str] {
    match id {
        HarnessId::Agy => &["type your message", "gemini-", "? for shortcuts"],
        HarnessId::Claude => &["? for shortcuts"],
        HarnessId::Deepseek | HarnessId::Codex => &[],
    }
}

/// The most recently printed prompt wins when several are in one frame.
fn detect_step(id: HarnessId, lower: &str) -> Option<WizardStep> {
    let mut best: Option<(WizardStep, usize)> = None;
    for (step, needles) in needles_for(id) {
        for needle in *needles {
            if let Some(pos) = lower.rfind(*needle) {
                if best.is_none_or(|(_, best_pos)| pos > best_pos) {
                    best = Some((*step, pos));
                }
            }
        }
    }
    best.map(|(step, _)| step)
}

/// Where the prompt of `step` begins. Its words can come again below its options, as in a
/// list of links.
fn first_line_of(id: HarnessId, step: WizardStep, lower: &str) -> usize {
    let needles = needles_for(id).iter().filter(|(one, _)| *one == step);
    let places = needles.flat_map(|(_, needles)| *needles);
    let first = places.filter_map(|needle| lower.find(needle)).min();
    first.map_or(0, |pos| line_at(lower, pos))
}

fn index_of(step: WizardStep) -> usize {
    match step {
        WizardStep::Theme => 0,
        WizardStep::Terms => 1,
        WizardStep::Telemetry => 2,
        WizardStep::LoginMethod => 3,
        WizardStep::Trust => 4,
        WizardStep::Continue => 5,
    }
}

fn line_at(frame: &str, pos: usize) -> usize {
    frame[..pos].bytes().filter(|byte| *byte == b'\n').count()
}

/// Raw text after the last marked option, from the prompt line downwards.
/// Numbering is kept so option `1.` can be told apart from option `2.`.
fn marked_option(frame_lower: &str, from_line: usize) -> Option<String> {
    let mut result = None;
    for line in frame_lower.lines().skip(from_line) {
        for (index, ch) in line.char_indices() {
            if !MARKERS.contains(&ch) || !valid_marker(line, index, ch) {
                continue;
            }
            let after = index + ch.len_utf8() + 1;
            result = Some(line[after..].trim().to_owned());
        }
    }
    result
}

/// A marker counts only at a line start or after whitespace, `[` or `(`, and
/// must be followed by a space so arrows in prose are ignored.
fn valid_marker(line: &str, index: usize, ch: char) -> bool {
    let before = line[..index].chars().next_back();
    let allowed = before.is_none_or(|prev| prev.is_whitespace() || matches!(prev, '[' | '('));
    allowed && line[index + ch.len_utf8()..].starts_with(' ')
}

/// Drop `[`, `]`, `(`, spaces and `N.` numbering from a highlighted label.
fn trim_highlight(text: &str) -> String {
    let stripped = text.trim_start_matches(['[', ']', '(', ' ']);
    let digits = stripped.bytes().take_while(u8::is_ascii_digit).count();
    let numbered = digits > 0 && stripped.as_bytes().get(digits) == Some(&b'.');
    if numbered {
        return stripped[digits + 1..]
            .trim_start_matches(['[', ']', '(', ' '])
            .to_owned();
    }
    stripped.to_owned()
}

fn frame_hash(frame: &str) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    frame.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use mesa_proto::HarnessId;

    use super::{WizardAction, WizardAdvancer, DOWN, ENTER, RIGHT, TAB, UP};

    fn assert_key(action: Option<WizardAction>, bytes: &'static [u8]) {
        match action {
            Some(WizardAction::Send { bytes: sent, note }) => {
                assert_eq!(sent, bytes, "unexpected key");
                assert!(!note.is_empty());
            }
            other => panic!("expected Send({bytes:?}), got {other:?}"),
        }
    }

    #[test]
    fn agy_1_5_27_full_wizard_sequence() {
        let mut advancer = WizardAdvancer::new(HarnessId::Agy);

        // 1. Colour scheme confirms once.
        let theme = "Choose your color scheme:\n> Dark\n  Light";
        assert_key(advancer.step(theme), ENTER);
        assert!(!advancer.prompt_visible(theme));

        // 2. A repeated repaint of the same step does nothing.
        assert_eq!(advancer.step(theme), None);

        // 3. `> Previous  Confirm` must never be confirmed.
        let previous = "Terms of Service & Data Use\n> Previous  Confirm";
        assert_key(advancer.step(previous), RIGHT);

        // 4. Once Confirm is highlighted, Enter is safe.
        let confirm = "Terms of Service & Data Use\n  Previous  > Confirm";
        assert_key(advancer.step(confirm), ENTER);

        // 5. The default Google OAuth login method is accepted.
        let login = "Select login method:\n> 1. Google OAuth\n  2. Use Gemini API key";
        assert_key(advancer.step(login), ENTER);

        // 6. Trust is accepted only while `Yes` is highlighted.
        let trust =
            "Do you trust the contents of this project?\n> Yes, I trust this folder\n  No, exit";
        assert_key(advancer.step(trust), ENTER);

        // 7. A telemetry checkbox is not a Done button: move down.
        let checkbox = "> [x] Yes, I agree to help improve Antigravity CLI\n  [Previous] [Done]";
        assert_key(advancer.step(checkbox), DOWN);

        // 8. `[Done]` highlighted: confirm.
        let done = "  [x] Yes, I agree to help improve Antigravity CLI\n  [Previous] > [Done]";
        assert_key(advancer.step(done), ENTER);

        // 9. The chat prompt replaces the wizard.
        let chat = "> Type your message or @path/to/file\n gemini-3-pro";
        assert_eq!(advancer.step(chat), Some(WizardAction::Complete));
    }

    /// The words "Terms of Service" stand once more below the options.
    #[test]
    fn agy_1_6_3_terms_with_links_below() {
        let mut advancer = WizardAdvancer::new(HarnessId::Agy);
        let screen = |choice: &str, buttons: &str| {
            format!(
                "Terms of Service & Data Use\n\nAI coding agents are known to have risks.\n\
                 --------------------\n\n {choice} Yes, I agree to help improve Antigravity CLI by\n\
                 \x20     allowing Google to collect data, subject to the Google Antigravity CLI\n\
                 \x20     Terms of Service and Google Privacy Policy.\n\n      Links:\n\
                 \x20     - Terms of Service: https://antigravity.google/terms\n\
                 \x20     - Privacy Policy: https://policies.google.com/privacy\n\n\
                 {buttons}\n\n  ↑/↓ Navigate · enter Toggle"
            )
        };
        let first = screen("> [ ]", "    [Previous]      [Done]");
        assert_key(advancer.step(&first), DOWN);
        let back = screen("  [ ]", "  > [Previous]      [Done]");
        assert_key(advancer.step(&back), RIGHT);
        let done = screen("  [ ]", "    [Previous]    > [Done]");
        assert_key(advancer.step(&done), ENTER);
        assert!(!advancer.prompt_visible(&done));

        let trust = "Accessing workspace:\n/root\nDo you trust the contents of this project?\n\
                     > Yes, I trust this folder\n  No, exit";
        assert_key(advancer.step(trust), ENTER);
        let chat = "Antigravity CLI 1.6.3\n\n> \n? for shortcuts      Gemini Neon · high";
        assert_eq!(advancer.step(chat), Some(WizardAction::Complete));
    }

    #[test]
    fn login_method_option_two_is_not_confirmed() {
        let mut advancer = WizardAdvancer::new(HarnessId::Agy);
        // Option `1.` is present in scrollback, but option `2.` is highlighted.
        let frame = "Select login method:\n  1. Google OAuth\n> 2. Use Gemini API key";
        assert_key(advancer.step(frame), UP);
        assert_key(advancer.step(frame), UP);
        assert!(advancer.prompt_visible(frame));
    }

    #[test]
    fn previous_is_never_confirmed() {
        let mut advancer = WizardAdvancer::new(HarnessId::Agy);
        let frame = "Terms of Service & Data Use\n> Previous  Confirm";
        let mut hints = 0;
        for index in 0..20 {
            let action = advancer.step(frame);
            if let Some(WizardAction::Send { bytes, .. }) = action {
                assert_ne!(bytes, ENTER, "iteration {index}");
            }
            if matches!(action, Some(WizardAction::Hint(_))) {
                hints += 1;
            }
            assert!(advancer.prompt_visible(frame));
        }
        assert_eq!(hints, 1);
        let mut fresh = WizardAdvancer::new(HarnessId::Agy);
        assert_key(fresh.step(frame), RIGHT);
        assert_key(fresh.step(frame), TAB);
        assert_key(fresh.step(frame), DOWN);
    }

    #[test]
    fn trust_no_exit_moves_up_never_enters() {
        let mut advancer = WizardAdvancer::new(HarnessId::Agy);
        let frame = "Do you trust the contents of this project?\n> No, exit";
        for index in 0..6 {
            let action = advancer.step(frame);
            if index < 4 {
                assert_key(action, UP);
            } else {
                assert_eq!(action, None);
            }
            assert!(advancer.prompt_visible(frame));
        }
    }

    #[test]
    fn claude_theme_login_trust_continue_and_complete() {
        let mut advancer = WizardAdvancer::new(HarnessId::Claude);
        assert_key(advancer.step("? Choose the text style\n> Dark mode"), ENTER);
        assert_key(
            advancer.step("Select login method:\n> 1. Claude account with subscription"),
            ENTER,
        );
        assert_key(
            advancer.step("Do you trust the files in this folder?\n> Yes, I trust this folder"),
            ENTER,
        );

        let continue_frame = "Press Enter to continue";
        assert_key(advancer.step(continue_frame), ENTER);
        assert_eq!(advancer.step(continue_frame), None);
        assert_key(advancer.step("Press Enter to continue · step two"), ENTER);
        assert_key(advancer.step("Press Enter to continue · step three"), ENTER);
        assert_eq!(advancer.step("Press Enter to continue · step four"), None);

        assert_eq!(
            advancer.step("? for shortcuts"),
            Some(WizardAction::Complete)
        );
    }

    #[test]
    fn unrelated_output_is_ignored() {
        let mut advancer = WizardAdvancer::new(HarnessId::Agy);
        for frame in ["", "npm install complete\n$ ", "downloading update 42%"] {
            assert_eq!(advancer.step(frame), None);
            assert!(!advancer.prompt_visible(frame));
        }
    }
}
