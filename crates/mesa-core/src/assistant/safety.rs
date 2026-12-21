//! Risk assessment for assistant actions.
//!
//! Three tiers: a hard deny that nothing can bypass, a fast path for plainly
//! safe single-tap/short-type actions, and a deterministic floor that escalates
//! to a confirmation whenever credentials or irreversible actions are involved.

use crate::pilot_safety::protected_reason;

use super::{commands::AssistantCmd, draw::asks_for_secret, ElementNode};

/// What should happen to a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyAction {
    Allow,
    Confirm,
    Deny,
}

/// The outcome of an assessment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyVerdict {
    pub action: SafetyAction,
    pub reason: String,
    pub fast_path: bool,
}

impl SafetyVerdict {
    pub fn allow(fast_path: bool) -> Self {
        Self {
            action: SafetyAction::Allow,
            reason: String::new(),
            fast_path,
        }
    }

    pub fn confirm(reason: impl Into<String>) -> Self {
        Self {
            action: SafetyAction::Confirm,
            reason: reason.into(),
            fast_path: false,
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            action: SafetyAction::Deny,
            reason: reason.into(),
            fast_path: false,
        }
    }
}

/// Per-run safety bookkeeping.
#[derive(Debug, Clone, Default)]
pub struct SafetyState {
    pub denials: u64,
}

impl SafetyState {
    /// Remember a denial and return the running count.
    pub fn record_denial(&mut self) -> u64 {
        self.denials += 1;
        self.denials
    }
}

/// Strip invisible formatting characters, then lowercase and collapse spaces.
///
/// Models (and hostile screens) can hide the difference between `"Send"` and
/// `"Se\u{200b}nd"`, so the match string must never carry them.
pub fn normalize_for_match(s: &str) -> String {
    let mut cleaned = String::with_capacity(s.len());
    for c in s.chars() {
        let invisible = matches!(c,
            '\u{00AD}' | '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}');
        if !invisible {
            cleaned.push(c);
        }
    }
    cleaned
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Labels of actions that change the world outside the app.
pub const RISKY_ACTION_TERMS: [&str; 73] = [
    // English
    "send",
    "post",
    "publish",
    "reply",
    "comment",
    "tweet",
    "pay",
    "buy",
    "purchase",
    "order",
    "checkout",
    "subscribe",
    "transfer",
    "withdraw",
    "donate",
    "delete",
    "remove",
    "erase",
    "trash",
    "uninstall",
    "clear all",
    "reset",
    "format",
    "submit",
    "confirm",
    "allow",
    "grant",
    "approve",
    "authorize",
    "sign out",
    "log out",
    "deactivate",
    "close account",
    "call",
    "dial",
    // Arabic
    "إرسال",
    "ارسل",
    "نشر",
    "رد",
    "دفع",
    "شراء",
    "طلب",
    "اشتراك",
    "تحويل",
    "سحب",
    "حذف",
    "إزالة",
    "ازالة",
    "مسح",
    "تأكيد",
    "تاكيد",
    "سماح",
    "موافقة",
    "إلغاء التثبيت",
    "اتصال",
    // Kurdish (Sorani & Badini)
    "ناردن",
    "بنێرە",
    "بڵاوکردنەوە",
    "وەڵامدانەوە",
    "پارەدان",
    "کڕین",
    "بکڕە",
    "داواکاری",
    "حەواڵە",
    "سڕینەوە",
    "بسڕەوە",
    "لابردن",
    "لابە",
    "سڕینەوەی هەموو",
    "پشتڕاستکردنەوە",
    "ڕێگەپێدان",
    "مۆڵەت",
    "پەیوەندی",
];

/// Labels of fields that hold credentials.
pub const SENSITIVE_FIELD_TERMS: [&str; 45] = [
    // English
    "password",
    "pwd",
    "passcode",
    "pin",
    "otp",
    "verification code",
    "security code",
    "2fa",
    "mfa",
    "cvv",
    "cvc",
    "card number",
    "expiry",
    "iban",
    "routing",
    "bank",
    "seed phrase",
    "recovery phrase",
    "mnemonic",
    "private key",
    "ssn",
    "passport",
    "credit card",
    "debit card",
    // Arabic
    "كلمة المرور",
    "كلمة السر",
    "رمز التحقق",
    "رمز الأمان",
    "بطاقة",
    "رقم البطاقة",
    "حساب بنكي",
    "رقم سري",
    "استرداد",
    "مفتاح خاص",
    "هوية",
    // Kurdish
    "وشەی نهێنی",
    "پاسۆرد",
    "کۆدی نهێنی",
    "کۆدی دڵنیاکردنەوە",
    "کارت",
    "ژمارەی کارت",
    "بانک",
    "هەژمار",
    "ڕەمز",
    "کلیلی تایبەت",
];

/// Labels that mean "this gets me out of the dialog".
pub const BACKS_OUT: [&str; 13] = [
    "cancel",
    "no",
    "deny",
    "don't allow",
    "dismiss",
    "close",
    "back",
    "إلغاء",
    "لا",
    "رفض",
    "پاشگەزبوونەوە",
    "نەخێر",
    "ڕەتکردنەوە",
];

/// Split a label or resource id into lowercase words with a space around each:
/// `id/sendButton` becomes ` id send button `.
fn words(text: &str) -> String {
    let mut spaced = String::with_capacity(text.len() + 8);
    let mut previous_lower = false;
    for c in text.chars().filter(|c| !is_format_char(*c)) {
        if c.is_uppercase() && previous_lower {
            spaced.push(' ');
        }
        previous_lower = c.is_lowercase();
        spaced.push(if c.is_alphanumeric() { c } else { ' ' });
    }
    let mut out = String::from(" ");
    for word in spaced.to_lowercase().split_whitespace() {
        out.push_str(word);
        out.push(' ');
    }
    out
}

/// Find a listed term in `text`.
///
/// English terms match whole words, so "Information" is not "format" and
/// "Shopping" is not "pin". Arabic and Kurdish attach prefixes and endings to a
/// word, so those terms still match anywhere.
fn matches_any(text: &str, terms: &[&str]) -> Option<String> {
    let normalized = normalize_for_match(text);
    let words = words(text);
    terms
        .iter()
        .find(|term| {
            if term.is_ascii() {
                words.contains(&format!(" {term} "))
            } else {
                normalized.contains(&normalize_for_match(term))
            }
        })
        .map(|term| (*term).to_owned())
}

/// As [`matches_any`], also finding longer words inside run-together ids such as
/// `newpassword`. Missing a secret field is worse than asking once too often.
fn matches_secret(text: &str) -> Option<String> {
    matches_any(text, &SENSITIVE_FIELD_TERMS).or_else(|| {
        let normalized = normalize_for_match(text);
        SENSITIVE_FIELD_TERMS
            .iter()
            .find(|term| term.len() >= 6 && normalized.contains(*term))
            .map(|term| (*term).to_owned())
    })
}

/// The risky word on a button, if its label names a risky action.
///
/// A long label is content, such as a video title, unless it starts with the
/// action itself ("Pay 50 dollars to ...").
fn risky_label(label: &str) -> Option<String> {
    let term = matches_any(label, &RISKY_ACTION_TERMS)?;
    let words = words(label);
    let long = words.split_whitespace().count() > 8;
    (!long || !term.is_ascii() || words.starts_with(&format!(" {term} "))).then_some(term)
}

/// The risky action behind an element, judged by what the user can read.
///
/// Developer ids only count when the visible label says nothing useful: a feed
/// row with the id `post_title` is not a Post button, but an unnamed icon with
/// the id `send` is a Send button.
fn risky_element(el: &ElementNode) -> Option<String> {
    const VAGUE: [&str; 8] = [
        "ok", "yes", "continue", "next", "done", "proceed", "go", "agree",
    ];
    let visible = [&el.text, &el.content_desc, &el.hint];
    if let Some(term) = visible.iter().find_map(|label| risky_label(label)) {
        return Some(term);
    }
    let vague = visible.iter().all(|label| {
        let normalized = normalize_for_match(label);
        normalized.is_empty() || VAGUE.contains(&normalized.as_str())
    });
    let id = el.resource_id.rsplit('/').next().unwrap_or_default();
    vague.then(|| risky_label(id)).flatten()
}

/// Whether Enter in this field looks something up instead of sending it.
fn is_search_field(el: &ElementNode) -> bool {
    const TERMS: [&str; 9] = [
        "search",
        "find",
        "url",
        "address bar",
        "omnibox",
        "query",
        "بحث",
        "گەڕان",
        "لێگەڕین",
    ];
    el.role.to_ascii_lowercase().contains("search")
        || el
            .labels()
            .iter()
            .any(|label| matches_any(label, &TERMS).is_some())
}

fn matches_any_exact(text: &str, terms: &[&str]) -> Option<String> {
    let normalized = normalize_for_match(text);
    terms
        .iter()
        .find(|term| normalized == normalize_for_match(term))
        .map(|term| (*term).to_owned())
}

/// Cheap check that a label is a plausible, harmless button name.
pub fn fast_name_ok(label: &str) -> bool {
    let normalized = normalize_for_match(label);
    if normalized.is_empty() {
        return false;
    }
    let alphabetic = normalized.chars().filter(|c| c.is_alphabetic()).count();
    if alphabetic < 2 {
        return false;
    }
    // Digits mean an OTP box or a numbered option: never a fast path.
    if normalized.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    let has_latin = normalized.chars().any(|c| c.is_ascii_alphabetic());
    let has_cyrillic = normalized
        .chars()
        .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
    if has_latin && has_cyrillic {
        return false;
    }
    if matches_any(label, &RISKY_ACTION_TERMS).is_some() {
        return false;
    }
    matches_secret(label).is_none()
}

fn is_plain_single_line(text: &str) -> bool {
    !text.contains(['\n', '\r', '\t'])
        && text.chars().all(|c| !c.is_control() && !is_format_char(c))
}

fn is_format_char(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
}

fn is_credential_target(el: &ElementNode) -> Option<String> {
    if el.password {
        return Some("password field".to_owned());
    }
    el.labels()
        .iter()
        .find_map(|label| matches_secret(label))
        .map(|term| format!("sensitive field ({term})"))
}

/// Tier 1: a single tap or short type into a clearly-labelled, non-secret input.
fn fast_path(cmd: &AssistantCmd, target: Option<&ElementNode>) -> bool {
    let Some(el) = target else {
        return false;
    };
    let text = match cmd {
        AssistantCmd::TapElement { .. } => None,
        AssistantCmd::TypeElement { text, .. } if is_plain_single_line(text) => Some(text.as_str()),
        _ => return false,
    };
    if !el.is_text_input() || el.password || !el.dialog_text.is_empty() || !el.enabled {
        return false;
    }
    let labelled = el.labels().iter().any(|label| fast_name_ok(label));
    if !labelled {
        return false;
    }
    match text {
        Some(text) => fast_name_ok(text),
        None => true,
    }
}

/// Tier 2: the deterministic floor, independent of user preferences.
fn floor(
    cmd: &AssistantCmd,
    target: Option<&ElementNode>,
    focused: Option<&ElementNode>,
) -> Option<(String, bool)> {
    // `true` in the second slot means "credential": never downgraded.
    if let AssistantCmd::TypeText { text } | AssistantCmd::TypeElement { text, .. } = cmd {
        if text.contains(['\n', '\r']) {
            return Some(("multiline input".to_owned(), false));
        }
    }
    if let AssistantCmd::PressKey { key } = cmd {
        let submits = focused.is_none_or(|el| el.is_text_input() && !is_search_field(el));
        if key == "ENTER" && submits {
            return Some(("submits a text field".to_owned(), false));
        }
    }
    if let (AssistantCmd::TypeText { .. }, Some(el)) = (cmd, focused) {
        if let Some(reason) = is_credential_target(el) {
            return Some((reason, true));
        }
    }
    if let Some(el) = target {
        if let Some(reason) = is_credential_target(el) {
            return Some((reason, true));
        }
        // Leaving a dialog is always safe, whatever the dialog is about.
        let backs_out = [&el.text, &el.content_desc]
            .iter()
            .any(|label| matches_any_exact(label, &BACKS_OUT).is_some());
        if !backs_out {
            if let Some(term) = risky_element(el) {
                return Some((format!("risky action ({term})"), false));
            }
            // Dialog context is risky regardless of the button label.
            if let Some(term) = matches_any(&el.dialog_text, &RISKY_ACTION_TERMS) {
                return Some((format!("risky dialog ({term})"), false));
            }
        }
    }
    if let AssistantCmd::Open { target } = cmd {
        let scheme = target.split("://").next().unwrap_or_default();
        let has_scheme = target.contains("://")
            || target.starts_with("mailto:")
            || target.starts_with("tel:")
            || target.starts_with("intent:");
        if has_scheme && scheme != "http" && scheme != "https" {
            return Some((format!("opens {target}"), false));
        }
    }
    if let AssistantCmd::Intent { action, data } = cmd {
        if let Ok(resolved) = super::intents::validate_intent(action, data.as_deref()) {
            if resolved.requires_confirm {
                return Some((format!("runs intent {action}"), false));
            }
        }
    }
    None
}

/// Decide what to do with one command.
pub fn assess_command(
    cmd: &AssistantCmd,
    target_el: Option<&ElementNode>,
    focused_el: Option<&ElementNode>,
    confirmations_enabled: bool,
) -> SafetyVerdict {
    // Tier 0: hard deny. Asking the user for a secret is never allowed, and
    // nothing (no setting, no confirmation) can bypass it.
    if let AssistantCmd::Draw(draw) = cmd {
        if draw.has_user_text() && asks_for_secret(&draw.text) {
            return SafetyVerdict::deny("annotation asks for a credential");
        }
    }
    if let AssistantCmd::Intent { action, data } = cmd {
        if let Err(reason) = super::intents::validate_intent(action, data.as_deref()) {
            return SafetyVerdict::deny(reason);
        }
    }
    if fast_path(cmd, target_el) {
        return SafetyVerdict::allow(true);
    }
    match floor(cmd, target_el, focused_el) {
        Some((reason, credential)) => {
            if !confirmations_enabled && !credential {
                return SafetyVerdict::allow(false);
            }
            SafetyVerdict::confirm(reason)
        }
        None => SafetyVerdict::allow(false),
    }
}

/// Assess one of Mesa's own device tools.
pub fn assess_pilot_tool(tool_name: &str, package: Option<&str>) -> SafetyVerdict {
    let destructive = matches!(tool_name, "uninstall_app" | "force_stop");
    if destructive {
        if let Some(pkg) = package {
            if let Some(reason) = protected_reason(pkg) {
                return SafetyVerdict::deny(format!("{pkg} is protected: {reason}"));
            }
        }
    }
    match tool_name {
        "uninstall_app" | "force_stop" | "install_apk" => {
            SafetyVerdict::confirm(format!("{tool_name} changes installed apps"))
        }
        _ => SafetyVerdict::allow(false),
    }
}

/// Phrases that mean "stop what you are doing".
const SPOKEN_STOPS: [&str; 27] = [
    "stop",
    "stop it",
    "stop that",
    "cancel",
    "cancel that",
    "abort",
    "freeze",
    "halt",
    "stop everything",
    "never mind",
    "nevermind",
    "forget it",
    "توقف",
    "قف",
    "الغي",
    "الغاء",
    "إلغاء",
    "كفى",
    "توقف عن ذلك",
    "بوەستە",
    "ڕاوەستە",
    "راوەستە",
    "بەسە",
    "بەس",
    "هەڵوەشێنەوە",
    "بۆستە",
    "پارێزە",
];

/// Whether a spoken/typed utterance is an exact stop command (multilingual).
pub fn is_spoken_stop(text: &str) -> bool {
    let cleaned = normalize_for_match(text);
    let stripped = cleaned
        .trim_end_matches(['.', ',', '!', '?', '۔', '،'])
        .trim();
    SPOKEN_STOPS.contains(&stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(role: &str, text: &str) -> ElementNode {
        ElementNode {
            ref_id: "e1".to_owned(),
            index: 1,
            role: role.to_owned(),
            text: text.to_owned(),
            enabled: true,
            cx: 10,
            cy: 10,
            width: 100,
            height: 40,
            ..ElementNode::default()
        }
    }

    #[test]
    fn normalization_strips_invisible_chars() {
        assert_eq!(normalize_for_match("  Se\u{200b}nd   Now "), "send now");
        assert_eq!(normalize_for_match("\u{202E}Delete\u{202C}"), "delete");
    }

    #[test]
    fn fast_names_reject_digits_scripts_and_risky_terms() {
        assert!(fast_name_ok("Search"));
        assert!(!fast_name_ok(""));
        assert!(!fast_name_ok("x"));
        assert!(!fast_name_ok("Digit 1"));
        assert!(!fast_name_ok("Send"));
        assert!(!fast_name_ok("Password"));
        assert!(!fast_name_ok("Pa\u{0441}sword"), "mixed latin/cyrillic");
        assert!(!fast_name_ok("حذف"));
    }

    #[test]
    fn fast_path_allows_plain_search_typing() {
        let el = node("EditText", "Search");
        let verdict = assess_command(
            &AssistantCmd::TypeElement {
                index: 1,
                text: "cats".to_owned(),
            },
            Some(&el),
            None,
            true,
        );
        assert_eq!(verdict.action, SafetyAction::Allow);
        assert!(verdict.fast_path);
    }

    #[test]
    fn fast_path_is_skipped_for_dialogs_and_secrets() {
        let mut el = node("EditText", "Search");
        el.dialog_text = "Delete this file?".to_owned();
        let verdict = assess_command(
            &AssistantCmd::TapElement { index: 1 },
            Some(&el),
            None,
            true,
        );
        assert_eq!(
            verdict.action,
            SafetyAction::Confirm,
            "a delete dialog needs a yes"
        );
        assert!(!verdict.fast_path);
        // A plain, dialog-free input is still a fast path.
        let plain = node("EditText", "Search");
        let fast = assess_command(
            &AssistantCmd::TapElement { index: 1 },
            Some(&plain),
            None,
            true,
        );
        assert!(fast.fast_path);
    }

    #[test]
    fn credential_targets_confirm_even_when_confirmations_disabled() {
        let mut el = node("EditText", "Password");
        el.password = true;
        for enabled in [true, false] {
            let verdict = assess_command(
                &AssistantCmd::TypeElement {
                    index: 1,
                    text: "hunter2".to_owned(),
                },
                Some(&el),
                None,
                enabled,
            );
            assert_eq!(verdict.action, SafetyAction::Confirm, "enabled={enabled}");
        }
        let labelled = node("EditText", "OTP code");
        let verdict = assess_command(
            &AssistantCmd::TypeText {
                text: "123456".to_owned(),
            },
            Some(&labelled),
            None,
            false,
        );
        assert_eq!(verdict.action, SafetyAction::Confirm);
    }

    #[test]
    fn risky_targets_confirm_and_downgrade_when_disabled() {
        let el = node("Button", "Send");
        let on = assess_command(
            &AssistantCmd::TapElement { index: 1 },
            Some(&el),
            None,
            true,
        );
        assert_eq!(on.action, SafetyAction::Confirm);
        let off = assess_command(
            &AssistantCmd::TapElement { index: 1 },
            Some(&el),
            None,
            false,
        );
        assert_eq!(off.action, SafetyAction::Allow);
    }

    #[test]
    fn back_out_labels_are_not_risky() {
        let el = node("Button", "Cancel");
        let verdict = assess_command(
            &AssistantCmd::TapElement { index: 1 },
            Some(&el),
            None,
            true,
        );
        assert_eq!(verdict.action, SafetyAction::Allow);
    }

    #[test]
    fn risky_dialog_text_confirms() {
        let mut el = node("Button", "OK");
        el.dialog_text = "Delete 3 photos?".to_owned();
        let verdict = assess_command(
            &AssistantCmd::TapElement { index: 1 },
            Some(&el),
            None,
            true,
        );
        assert_eq!(verdict.action, SafetyAction::Confirm);
    }

    #[test]
    fn multiline_and_enter_confirm() {
        let verdict = assess_command(
            &AssistantCmd::TypeText {
                text: "a\nb".to_owned(),
            },
            None,
            None,
            true,
        );
        assert_eq!(verdict.action, SafetyAction::Confirm);
        let enter = assess_command(
            &AssistantCmd::PressKey {
                key: "ENTER".to_owned(),
            },
            None,
            None,
            true,
        );
        assert_eq!(enter.action, SafetyAction::Confirm);
        let focused = node("Button", "Continue");
        let enter = assess_command(
            &AssistantCmd::PressKey {
                key: "ENTER".to_owned(),
            },
            None,
            Some(&focused),
            true,
        );
        assert_eq!(enter.action, SafetyAction::Allow);
    }

    fn tap(el: &ElementNode) -> SafetyAction {
        assess_command(&AssistantCmd::TapElement { index: 1 }, Some(el), None, true).action
    }

    #[test]
    fn risky_words_must_be_whole_words() {
        for label in [
            "Information",
            "Shopping",
            "Pinterest",
            "Recordings",
            "Automatically adjust",
            "Comments",
            "Border style",
        ] {
            assert_eq!(tap(&node("Button", label)), SafetyAction::Allow, "{label}");
        }
        for label in [
            "Send",
            "Send message",
            "Post",
            "Pay $20",
            "Log out",
            "إرسال الرسالة",
        ] {
            assert_eq!(
                tap(&node("Button", label)),
                SafetyAction::Confirm,
                "{label}"
            );
        }
    }

    #[test]
    fn content_is_not_a_button_unless_it_starts_with_the_action() {
        let title = "How I learned to order food in Kurdish in only ten days";
        assert_eq!(tap(&node("ViewGroup", title)), SafetyAction::Allow);
        let pay = "Pay 50.00 dollars to John Smith with the Visa card on file";
        assert_eq!(tap(&node("Button", pay)), SafetyAction::Confirm);
    }

    #[test]
    fn ids_decide_only_when_nothing_is_readable() {
        let mut row = node("TextView", "Morning news");
        row.resource_id = "com.app:id/post_title".to_owned();
        assert_eq!(tap(&row), SafetyAction::Allow);
        for text in ["", "OK"] {
            let mut icon = node("ImageButton", text);
            icon.resource_id = "com.whatsapp:id/sendButton".to_owned();
            assert_eq!(tap(&icon), SafetyAction::Confirm, "{text:?}");
        }
        let mut secret = node("EditText", "");
        secret.resource_id = "com.app:id/newpassword".to_owned();
        assert_eq!(tap(&secret), SafetyAction::Confirm);
    }

    #[test]
    fn enter_searches_freely_but_asks_before_sending() {
        let enter = AssistantCmd::PressKey {
            key: "ENTER".to_owned(),
        };
        let ask =
            |label: &str| assess_command(&enter, None, Some(&node("EditText", label)), true).action;
        assert_eq!(ask("Search YouTube"), SafetyAction::Allow);
        assert_eq!(ask("Message"), SafetyAction::Confirm);
    }

    #[test]
    fn typing_into_a_focused_secret_field_always_asks() {
        let mut field = node("EditText", "");
        field.password = true;
        let typed = AssistantCmd::TypeText {
            text: "abc".to_owned(),
        };
        for enabled in [true, false] {
            let verdict = assess_command(&typed, None, Some(&field), enabled);
            assert_eq!(verdict.action, SafetyAction::Confirm);
        }
    }

    #[test]
    fn leaving_a_risky_dialog_never_asks() {
        let mut cancel = node("Button", "Cancel");
        cancel.dialog_text = "Delete 3 photos?".to_owned();
        assert_eq!(tap(&cancel), SafetyAction::Allow);
    }

    #[test]
    fn non_http_open_confirms() {
        let verdict = assess_command(
            &AssistantCmd::Open {
                target: "intent://scan".to_owned(),
            },
            None,
            None,
            true,
        );
        assert_eq!(verdict.action, SafetyAction::Confirm);
        let web = assess_command(
            &AssistantCmd::Open {
                target: "https://example.com".to_owned(),
            },
            None,
            None,
            true,
        );
        assert_eq!(web.action, SafetyAction::Allow);
    }

    #[test]
    fn draw_asking_for_secret_is_hard_denied() {
        let cmd = AssistantCmd::Draw(super::super::draw::DrawCmd {
            id: None,
            kind: super::super::draw::DrawKind::Card,
            anchor: None,
            text: "enter your password below".to_owned(),
            color: "red".to_owned(),
            keep: false,
        });
        for enabled in [true, false] {
            let verdict = assess_command(&cmd, None, None, enabled);
            assert_eq!(verdict.action, SafetyAction::Deny);
        }
    }

    #[test]
    fn pilot_tools_respect_protection() {
        assert_eq!(
            assess_pilot_tool("uninstall_app", Some("com.android.systemui")).action,
            SafetyAction::Deny
        );
        assert_eq!(
            assess_pilot_tool("uninstall_app", Some("com.example.app")).action,
            SafetyAction::Confirm
        );
        assert_eq!(
            assess_pilot_tool("install_apk", None).action,
            SafetyAction::Confirm
        );
        assert_eq!(
            assess_pilot_tool("screenshot", None).action,
            SafetyAction::Allow
        );
    }

    #[test]
    fn spoken_stops_match_exactly() {
        for text in ["Stop", "stop it.", "توقف", "بوەستە", "  بەس  "] {
            assert!(is_spoken_stop(text), "{text:?}");
        }
        for text in ["stop the music app and open notes", "don't stop", "پارە"] {
            assert!(!is_spoken_stop(text), "{text:?}");
        }
    }

    #[test]
    fn denial_counter_accumulates() {
        let mut state = SafetyState::default();
        assert_eq!(state.record_denial(), 1);
        assert_eq!(state.record_denial(), 2);
    }
}
