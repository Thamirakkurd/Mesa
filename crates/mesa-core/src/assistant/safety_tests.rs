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
