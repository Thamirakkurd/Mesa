use super::*;

fn node(index: u32, role: &str, text: &str, cx: i32, cy: i32) -> ElementNode {
    ElementNode {
        index,
        role: role.to_owned(),
        text: text.to_owned(),
        clickable: true,
        enabled: true,
        cx,
        cy,
        width: 200,
        height: 80,
        ..ElementNode::default()
    }
}

fn indexes(screen: &CompactScreen) -> Vec<u32> {
    screen.items.iter().map(|item| item.index).collect()
}

#[test]
fn app_names_are_readable() {
    assert_eq!(app_name("com.google.android.youtube/.Home"), "youtube");
    assert_eq!(app_name("com.instagram.android/.Main"), "instagram");
    assert_eq!(app_name("com.hihonor.android.launcher/.X"), "home screen");
    assert_eq!(app_name("com.whatsapp"), "whatsapp");
    assert_eq!(app_name(""), "unknown");
}

#[test]
fn a_screen_is_listed_without_coordinates_duplicates_or_containers() {
    let mut container = node(1, "FrameLayout", "", 540, 1200);
    container.width = 1080;
    container.height = 2400;
    let mut icon = node(2, "ImageView", "", 1000, 120);
    icon.resource_id = "com.app:id/search_button".to_owned();
    let row = node(3, "LinearLayout", "Wi-Fi", 540, 400);
    let mut inner = node(4, "TextView", "Wi-Fi", 500, 400);
    inner.clickable = false;
    let mut toggle = node(5, "Switch", "Bluetooth", 540, 600);
    toggle.checked = true;
    let mut secret = node(6, "EditText", "hunter2", 540, 800);
    secret.password = true;
    let mut field = node(7, "EditText", "Say \"hi\"\n  there", 540, 1000);
    field.focused = true;
    let nameless = node(8, "ImageButton", "", 1000, 2300);
    let screen = compact_screen(
        "com.android.settings/.Main",
        &[container, icon, row, inner, toggle, secret, field, nameless],
        1080,
        2400,
    );
    assert_eq!(
        screen.text,
        "Screen: settings\n\
         - search button\n\
         - Wi-Fi\n\
         - Bluetooth [on]\n\
         - password field\n\
         - Say 'hi' there [box] [focused]\n\
         - icon, bottom right\n"
    );
    assert!(!screen.text.contains("hunter2"));
    assert_eq!(indexes(&screen), [2, 3, 5, 6, 7, 8]);
    assert_eq!(screen.text_box().map(|item| item.index), Some(7));
    assert_eq!(screen.search().map(|item| item.index), Some(2));
}

#[test]
fn a_card_is_listed_once() {
    let mut card = node(1, "ViewGroup", "", 540, 600);
    card.content_desc = format!("Drone film {} play video", "- views ".repeat(12));
    card.width = 1000;
    card.height = 400;
    let mut title = node(2, "TextView", "Drone film", 400, 700);
    title.clickable = false;
    let menu = node(3, "ImageView", "Action menu", 1000, 700);
    let screen = compact_screen("a.b/.C", &[card, title, menu], 1080, 2400);
    assert_eq!(indexes(&screen), [1, 3]);
    assert!(screen.text.lines().all(|line| line.chars().count() <= 70));
}

#[test]
fn long_screens_drop_plain_text_before_controls() {
    let mut elements = Vec::new();
    for index in 1..=80 {
        let mut item = node(
            index,
            "TextView",
            &format!("Row {index}"),
            540,
            index as i32,
        );
        item.cy = index as i32 * 100;
        item.clickable = index % 2 == 0;
        elements.push(item);
    }
    let screen = compact_screen("a.b/.C", &elements, 1080, 2400);
    let listed = indexes(&screen);
    assert_eq!(listed.len(), MAX_ITEMS);
    assert!(elements
        .iter()
        .filter(|item| item.clickable)
        .all(|item| listed.contains(&item.index)));
}

#[test]
fn the_task_is_last_so_the_screen_can_be_read_ahead() {
    let screen = compact_screen("a.b/.C", &[node(1, "Button", "Go", 1, 1)], 1080, 2400);
    let ahead = screen_prefix(&screen, "opened maps");
    let full = user_prompt(&screen, "opened maps", "go", "Done: tap Go.");
    assert!(full.starts_with(&ahead));
    assert!(ahead.ends_with("Task:"));
    assert!(full.ends_with("Write only the remaining steps."));
}

#[test]
fn items_are_found_by_name() {
    let menus = [
        node(4, "Button", "Oud solo, 2 hours", 500, 100),
        node(5, "ImageView", "Action menu", 1000, 100),
        node(6, "Button", "Oud lesson, 9 minutes", 500, 600),
        node(7, "ImageView", "Action menu", 1000, 600),
    ];
    let screen = compact_screen("a.b/.C", &menus, 1080, 2400);
    let find = |name: &str| screen.find(name).map(|item| item.index);
    assert_eq!(find("oud solo, 2 hours"), Some(4));
    assert_eq!(find("Oud less"), Some(6));
    assert_eq!(find("Oud"), None, "two items start like that");
    assert_eq!(find("Action menu"), Some(5));
    assert_eq!(find("Action menu (2)"), Some(7));
    assert_eq!(find(""), None);
}

#[test]
fn text_goes_into_a_real_box_before_a_search_field() {
    let mut elements = vec![
        node(1, "EditText", "Search contacts", 500, 100),
        node(2, "EditText", "Message", 500, 2300),
    ];
    let screen = compact_screen("a.b/.C", &elements, 1080, 2400);
    assert_eq!(screen.text_box().map(|item| item.index), Some(2));
    assert_eq!(screen.search().map(|item| item.index), Some(1));
    assert!(plan_grammar(&screen, true, "", "").contains("first ::= tap | write |"));
    elements.pop();
    let screen = compact_screen("a.b/.C", &elements, 1080, 2400);
    assert!(plan_grammar(&screen, true, "", "").contains("first ::= tap | search |"));
}

#[test]
fn the_grammar_only_allows_items_on_this_screen() {
    let nodes = [
        node(3, "Button", "Go, now", 100, 100),
        node(9, "EditText", "Go home", 100, 900),
    ];
    let screen = compact_screen("a.b/.C", &nodes, 1080, 2400);
    let grammar = plan_grammar(&screen, true, "", "");
    // "Go" alone fits both, so the model has to go on.
    assert!(
        grammar.contains(r#"tap ::= "tap " ( "\"" "Go" ", now" "\"" | "\"" "Go" " home" "\"" )"#),
        "{grammar}"
    );
    assert!(grammar.contains("{0,5}"));
    // A page that goes on may have more items than it shows.
    let mut list = node(1, "RecyclerView", "", 540, 1200);
    (list.scrollable, list.width, list.height) = (true, 1080, 2000);
    let long = compact_screen("a.b/.C", &[list, nodes[0].clone()], 1080, 2400);
    assert!(plan_grammar(&long, true, "", "").contains("| text )"));
    assert!(!plan_grammar(&CompactScreen::default(), true, "", "").contains("tap ::="));
    assert!(!plan_grammar(&screen, false, "", "").contains("tap"));
}

#[test]
fn a_switch_that_is_already_right_is_left_alone() {
    let mut switch = node(1, "Switch", "Auto brightness", 100, 100);
    switch.checked = true;
    assert!(would_undo("turn on auto brightness", &switch));
    assert!(!would_undo("turn off auto brightness", &switch));
    assert!(!would_undo("turn on wifi", &switch), "another switch");
    assert!(!would_undo("turn brightness on and wifi off", &switch));
    switch.checked = false;
    assert!(!would_undo("turn on auto brightness", &switch));
    let button = node(1, "Button", "Auto brightness", 100, 100);
    assert!(!would_undo("turn on auto brightness", &button));
}

#[test]
fn nothing_is_done_before_it_was_started() {
    for (task, question, command) in [
        ("open youtube", false, true),
        ("please turn on the wifi", false, true),
        ("can you call mom", false, true),
        ("do not allow it", false, true),
        ("tell sara i will call", false, true),
        ("tell me the time", false, false),
        ("i want to take a photo", false, true),
        ("do i need an umbrella", true, false),
        ("what did ahmed write last", true, false),
        ("is it on?", true, false),
        ("thank you", false, false),
        ("my eyes hurt", false, false),
    ] {
        assert_eq!(is_question(task), question, "{task}");
        assert_eq!(is_command(task), command, "{task}");
    }
    let mut switch = node(1, "Switch", "Bluetooth", 100, 100);
    switch.checked = true;
    let screen = compact_screen("a.b/.C", &[switch], 1080, 2400);
    assert!(may_be_done(&screen, "turn on bluetooth", ""));
    assert!(!may_be_done(&screen, "turn off bluetooth", ""));
    assert!(may_be_done(&screen, "turn off bluetooth", "Done: tap."));
    let grammar = plan_grammar(&screen, true, "turn off bluetooth", "");
    assert!(grammar.starts_with("root ::= first "), "{grammar}");
    assert!(user_prompt(&screen, "", "is it on?", "").ends_with("if the list shows it."));
}

#[test]
fn plain_tasks_can_only_begin_one_way() {
    let nodes = [
        node(1, "Button", "Instagram", 100, 100),
        node(2, "Button", "My Netflix", 100, 300),
    ];
    let screen = compact_screen("a.b/.C", &nodes, 1080, 2400);
    let start = |task: &str| plain_start(&screen, task);
    for (task, rule) in [
        ("go back", "\"key back\""),
        ("please take me home", "\"key home\""),
        ("scroll down", "scroll"),
        ("open telegram", "open"),
        ("open my calendar", "\"open calendar\""),
        ("turn on wifi", "\"open wifi settings\""),
        (
            "open instagram",
            r#"open | "tap " ( "\"" "Instagram" "\"" )"#,
        ),
    ] {
        assert_eq!(start(task).as_deref(), Some(rule), "{task}");
    }
    for task in ["open the first video", "find a home for sale near me now"] {
        assert_eq!(start(task), None, "{task}");
    }
    assert!(plan_grammar(&screen, true, "go back", "Done: x.").contains("first ::= tap |"));
}

#[test]
fn the_examples_follow_their_own_rules() {
    for example in examples(true) {
        assert!(example.user.starts_with("Screen: "), "{}", example.user);
        assert!(example.user.contains("\nTask: "), "{}", example.user);
        for line in example.reply.lines() {
            let parsed = crate::assistant::commands::parse_command_line(
                line,
                1080,
                2400,
                crate::assistant::commands::CoordSpace::Pixels,
            );
            assert!(matches!(parsed, Ok(Some(_))), "{line}");
        }
    }
    assert!(examples(false).is_empty());
}

#[test]
fn a_switch_can_show_that_a_task_is_not_finished() {
    let mut switch = node(1, "Switch", "Airplane mode", 540, 300);
    let mut other = node(2, "Switch", "Use Wi-Fi", 540, 500);
    other.checked = true;
    let wrong = |task: &str, nodes: &[ElementNode]| {
        let screen = compact_screen("com.android.settings/.Network", nodes, 1080, 2400);
        match check_switch(task, &screen) {
            SwitchCheck::Wrong(item) => Some(item.name.clone()),
            SwitchCheck::Offered { .. } => Some("offered".to_owned()),
            SwitchCheck::Missing => Some("missing".to_owned()),
            SwitchCheck::Fine => None,
        }
    };
    let page = [switch.clone(), other.clone()];
    for (task, expected) in [
        (
            "open settings and turn on airplane mode",
            Some("Airplane mode"),
        ),
        ("turn off airplane mode", None),
        ("turn off the wifi", Some("Use Wi-Fi")),
        ("turn on wifi", None),
        ("turn on bluetooth", Some("missing")),
        ("open bluetooth settings", None),
        ("bluetooth on", Some("missing")),
        ("write on my way to Omar", None),
        ("turn on airplane mode and turn off wifi", None),
        ("is airplane mode on?", None),
    ] {
        assert_eq!(wrong(task, &page).as_deref(), expected, "{task}");
    }
    switch.checked = true;
    assert_eq!(wrong("turn on airplane mode", &[switch, other]), None);
}

#[test]
fn the_page_can_show_that_the_task_is_finished() {
    let mut wifi = node(1, "Switch", "Use Wi-Fi", 500, 150);
    let mut dark = node(2, "Switch", "Dark theme, Will never turn off", 500, 250);
    (wifi.checked, dark.checked) = (false, true);
    let screen = compact_screen("com.android.settings/.Page", &[wifi, dark], 1080, 2400);
    for (task, tapped, expected) in [
        (
            "Open settings and turn on dark theme.",
            None,
            Some("Dark theme is on."),
        ),
        ("turn off wifi", None, Some("Wi-Fi is off.")),
        ("turn on wifi", None, None),
        ("turn on wifi and dark theme", None, None),
        ("turn on wifi and turn on dark theme", None, None),
        ("send Omar a message and turn on dark theme", None, None),
        ("is dark theme on?", None, None),
        (
            "open clock and go to the timer",
            Some("Timer"),
            Some("Timer is open."),
        ),
        ("open clock and go to the timer", Some("Stopwatch"), None),
        ("open clock and go to the timer", None, None),
        (
            "open my chat with Layla",
            Some("Layla, Good night, 23:10"),
            Some("Layla is open."),
        ),
        ("open the chat with Omar and say hi", Some("Omar"), None),
        (
            "open settings and show me the android version",
            Some("Android version"),
            None,
        ),
        ("go to the home screen", Some("Home"), None),
        (
            "open Bluetooth settings",
            Some("Bluetooth"),
            Some("Bluetooth is open."),
        ),
        (
            "tap on Bluetooth",
            Some("Bluetooth"),
            Some("Bluetooth is open."),
        ),
    ] {
        assert_eq!(
            reached(task, &screen, tapped, &[]).as_deref(),
            expected,
            "{task}"
        );
    }
}

#[test]
fn a_search_result_is_meant_and_not_the_search_box() {
    let nodes = [
        node(1, "EditText", "Android version", 500, 100),
        node(2, "Button", "Android version, About this phone", 500, 200),
        node(3, "Button", "Android security update, About", 500, 300),
    ];
    let screen = compact_screen("a.b/.C", &nodes, 1080, 2400);
    let found = |name: &str| screen.find(name).map(|item| item.index);
    assert_eq!(found("Android version"), Some(2));
    assert_eq!(found("Android security"), Some(3));
    assert_eq!(found("Android"), None);
}

#[test]
fn an_answer_can_say_that_the_page_has_none() {
    for answer in [
        "The list does not show the Android version.",
        "The article doesn’t mention who wrote it.",
        "The green jacket is not in the list.",
        "I do not have the android version listed.",
        "I don't have access to that.",
    ] {
        assert!(says_missing(answer), "{answer}");
    }
    for answer in [
        "Layla wrote last: Good night.",
        "It will be delivered on Friday.",
        "You do not have any new messages.",
    ] {
        assert!(!says_missing(answer), "{answer}");
    }
}

#[test]
fn only_a_follow_up_needs_the_task_before_it() {
    for task in [
        "turn it off again",
        "and the weather tomorrow?",
        "what about Omar",
        "open the other one",
        "دوبارە بیکەرەوە",
    ] {
        assert!(refers_back(task), "{task}");
    }
    for task in [
        "",
        "turn off location",
        "open settings and turn on dark theme",
        "what is the weather",
        "scroll down",
        "message Layla: I am late",
    ] {
        assert!(!refers_back(task), "{task}");
    }
}

#[test]
fn one_step_can_be_the_whole_task() {
    for (task, step, expected) in [
        ("Open the clock app.", "open clock", true),
        ("please go back", "key BACK", true),
        ("go to the home screen", "key HOME", true),
        ("scroll down", "scroll 540 1680 0 1080", true),
        ("open clock and go to the timer", "open clock", false),
        ("open settings, dark theme", "open settings", false),
        ("open the chat with Omar", "tap 540 300", false),
        ("open bluetooth settings", "open settings", false),
        ("open youtube music", "open youtube music", true),
        (
            "scroll until you see the price",
            "scroll 540 1680 0 1080",
            false,
        ),
        ("find a recipe", "open youtube", false),
        ("Next one.", "scroll 540 1680 0 1080", true),
        ("skip this video", "scroll 540 1680 0 1080", true),
        ("the next page", "tap 540 300", true),
        ("next one and like it", "scroll 540 1680 0 1080", false),
        ("pause it", "key MEDIA_PAUSE", true),
        ("make it louder", "key VOLUME_UP", true),
        ("turn the volume all the way up", "key VOLUME_UP", false),
        ("pause it and go home", "key MEDIA_PAUSE", false),
        ("lock my phone", "key SLEEP", true),
        ("go to wikipedia.org", "open wikipedia.org", true),
        (
            "open wikipedia.org and search for Erbil",
            "open wikipedia.org",
            false,
        ),
    ] {
        assert_eq!(was_everything(task, step), expected, "{task}");
    }
}

#[test]
fn a_search_is_finished_when_its_results_are_there() {
    let page = |focused: bool| {
        let mut elements = vec![node(1, "EditText", "oud music", 500, 100)];
        elements[0].focused = focused;
        elements.push(node(2, "Button", "Relaxing oud music", 500, 400));
        compact_screen("com.x.tube/.Main", &elements, 1080, 2400)
    };
    let done = |steps: &[&str]| {
        steps
            .iter()
            .map(|step| (*step).to_owned())
            .collect::<Vec<_>>()
    };
    let searched = done(&[
        "Ran open tube.",
        "Ran type \"oud music\" into \"Search\".",
        "Ran key enter.",
    ]);
    for (task, focused, expected) in [
        ("open tube and search for oud music", false, true),
        ("search for oud music", false, true),
        ("search for oud music", true, false),
        ("search for oud music and play the first one", false, false),
        ("search for the weather in Erbil", false, false),
        ("play oud music", false, false),
    ] {
        let end = reached(task, &page(focused), None, &searched);
        assert_eq!(end.is_some(), expected, "{task}: {end:?}");
    }
    assert_eq!(
        reached("search for oud music", &page(false), None, &searched[..2]),
        None
    );
}

#[test]
fn on_and_off_are_only_meant_when_something_is_turned() {
    for (task, expected) in [
        ("turn on the wifi", Some(true)),
        ("turn the wifi off", Some(false)),
        ("turn it off again", Some(false)),
        ("wifi on", Some(true)),
        ("switch off dark theme in settings", Some(false)),
        ("make the text on my phone bigger", None),
        ("set the alarm on my phone to 7", None),
        ("write on my way", None),
    ] {
        assert_eq!(wanted_state(task), expected, "{task}");
    }
}

#[test]
fn a_search_box_without_a_name_is_known_by_its_microphone() {
    let mut mic = node(3, "Button", "Voice search", 900, 100);
    mic.height = 100;
    let elements = [
        node(1, "Button", "Labs", 100, 40),
        node(2, "View", "android version 14", 500, 100),
        mic,
        node(
            4,
            "Button",
            "Android 14 is the 14th major release",
            500,
            500,
        ),
    ];
    let screen = compact_screen(
        "com.google.android.googlequicksearchbox/.A",
        &elements,
        1080,
        2400,
    );
    assert!(
        screen.text.contains("- Search: android version 14\n"),
        "{}",
        screen.text
    );
    assert_eq!(screen.search().map(|item| item.index), Some(2));
}

#[test]
fn a_task_about_the_phone_names_its_settings_page() {
    let screen = |name| compact_screen("com.x/.A", &[node(1, "Button", name, 1, 1)], 1080, 2400);
    for (shown, task, page) in [
        ("YouTube", "turn on do not disturb", Some("do not disturb")),
        ("YouTube", "turn the Wi-Fi off", Some("wifi")),
        (
            "YouTube",
            "what android version do i have",
            Some("android version"),
        ),
        ("YouTube", "how much storage is free?", Some("storage")),
        (
            "YouTube",
            "set the screen timeout to 5 minutes",
            Some("screen timeout"),
        ),
        ("Do Not Disturb", "turn on do not disturb", None),
        ("YouTube", "share my location with Omar", None),
        ("YouTube", "how much battery is left", Some("battery")),
        ("YouTube", "where is the nearest battery shop", None),
        ("YouTube", "turn on dark mode in YouTube", None),
        ("YouTube", "find bluetooth speakers", None),
    ] {
        assert_eq!(own_page(&screen(shown), task), page, "{task}");
        if let Some(page) = page {
            let name = format!("{page} settings");
            assert!(
                super::super::intents::settings_page(&name).is_some(),
                "{name}"
            );
        }
    }
}

#[test]
fn a_name_is_found_with_what_stands_behind_it() {
    let video = node(1, "Button", "Solo oud, 4 minutes - play video", 1, 1);
    let switch = node(2, "Switch", "Bluetooth", 1, 900);
    let screen = compact_screen("com.x/.A", &[video, switch], 1080, 2400);
    let lines: Vec<&str> = screen.text.lines().skip(1).collect();
    assert!(lines[0].ends_with("[video]") && lines[1].ends_with("[off]"));
    for (line, index) in lines.iter().zip([1, 2]) {
        let found = screen.find(line.trim_start_matches("- "));
        assert_eq!(found.map(|item| item.index), Some(index), "{line}");
    }
}

#[test]
fn an_address_is_opened_at_once() {
    let screen = compact_screen("com.x/.A", &[node(1, "Button", "Chrome", 1, 1)], 1080, 2400);
    for (task, address) in [
        ("open the website liquid.ai", Some("liquid.ai")),
        ("Go to Wikipedia.org.", Some("wikipedia.org")),
        ("open chrome", None),
        ("send omar the link bbc.com", None),
        ("open version 2.5", None),
        ("open report.pdf", None),
    ] {
        let grammar = plan_grammar(&screen, true, task, "");
        let first = grammar.lines().nth(1).unwrap_or_default();
        match address {
            Some(address) => assert_eq!(first, format!("first ::= \"open {address}\"")),
            None => assert!(!first.contains("\"open "), "{task}: {first}"),
        }
    }
}

#[test]
fn locking_and_screenshots_have_to_be_asked_for() {
    let screen = compact_screen("com.x/.A", &[node(1, "Button", "Photo", 1, 1)], 1080, 2400);
    let offers = |task: &str, key: &str| {
        plan_grammar(&screen, true, task, "").contains(&format!("\"{key}\""))
    };
    assert!(offers("take a screenshot", "screenshot"));
    assert!(offers("lock my phone", "lock"));
    assert!(!offers("take a photo", "screenshot") && !offers("take a photo", "lock"));
    assert!(offers("take a photo", "pause"));
}

#[test]
fn a_new_page_is_told_from_the_same_page() {
    let screen = |app: &str, names: &[&str]| {
        let nodes: Vec<ElementNode> = (1..)
            .zip(names)
            .map(|(index, name)| node(index, "Button", name, 540, 200 * index as i32))
            .collect();
        compact_screen(app, &nodes, 1080, 2400)
    };
    let chat = screen("com.chat/.A", &["Back", "Omar", "Message", "Send"]);
    let sent = screen(
        "com.chat/.A",
        &["Back", "Omar", "On my way", "Message", "Send"],
    );
    let list = screen("com.chat/.A", &["Search", "Layla", "Omar"]);
    let other = screen("com.shop/.A", &["Back", "Omar", "Message", "Send"]);
    assert!(same_page(&chat, &sent));
    assert!(!same_page(&list, &chat));
    assert!(!same_page(&chat, &other));
    assert_eq!(
        numbers("7:19 AM, 81% used").collect::<Vec<_>>(),
        ["7", "19", "81"]
    );
}

#[test]
fn the_open_tab_is_marked_and_plain_hyphens_are_used() {
    let mut tab = node(1, "FrameLayout", "Wi\u{2011}Fi", 540, 2300);
    tab.selected = true;
    let screen = compact_screen("a/.B", &[tab], 1080, 2400);
    assert_eq!(screen.text, "Screen: a\n- Wi-Fi [selected]\n");
    assert!(screen.find("Wi-Fi").is_some());
}

#[test]
fn an_empty_screen_can_only_be_left() {
    let starts = |activity: &str, expected: &str| {
        let screen = compact_screen(activity, &[], 1080, 2400);
        let grammar = plan_grammar(&screen, true, "play some music", "");
        let first = grammar.lines().find(|line| line.starts_with("first ::="));
        assert_eq!(first, Some(expected));
        screen.text
    };
    let game = r#"first ::= open | "key back" | "key home""#;
    starts("com.game/.Main", game);
    let text = starts(OWN_SHEET, "first ::= open");
    assert_eq!(text, "Screen: home screen\n(no app is open)\n");
}

#[test]
fn only_what_the_task_mentions_is_news() {
    let screen = |names: &[&str]| {
        let nodes: Vec<ElementNode> = (1..)
            .zip(names)
            .map(|(index, name)| node(index, "Button", name, 540, 200 * index as i32))
            .collect();
        compact_screen("com.android.settings/.Network", &nodes, 1080, 2400)
    };
    let early = screen(&["Internet", "SIMs", "8:05 AM"]);
    let late = screen(&["Internet", "SIMs", "Airplane mode", "8:06 AM"]);
    assert!(is_news("turn on airplane mode", &early, &late));
    assert!(!is_news("turn on airplane mode", &late, &late));
    assert!(!is_news("turn on bluetooth", &early, &late));
}

#[test]
fn a_button_can_say_that_a_switch_was_turned() {
    let page = [
        node(1, "TextView", "No location access", 540, 300),
        node(2, "Button", "Close", 540, 500),
        node(3, "Button", "Turn on location", 540, 700),
    ];
    let screen = compact_screen("com.google.android.gms/.Warning", &page, 1080, 2400);
    let ends = |task: &str| reached(task, &screen, None, &[]);
    assert_eq!(
        ends("turn off location").as_deref(),
        Some("Location is off.")
    );
    assert_eq!(ends("turn on location"), None);
    assert_eq!(ends("turn off bluetooth"), None);
    assert!(would_undo("turn off location", &page[2]));
    assert!(!would_undo("turn on location", &page[2]));
    assert!(!would_undo("turn off bluetooth", &page[2]));
    assert!(!would_undo("tap turn on location", &page[2]));
}

#[test]
fn saving_ends_a_task_that_makes_something() {
    let screen = |names: &[&str]| {
        let nodes: Vec<ElementNode> = (1..)
            .zip(names)
            .map(|(index, name)| node(index, "Button", name, 540, 200 * index as i32))
            .collect();
        compact_screen("com.android.contacts/.Main", &nodes, 1080, 2400)
    };
    let saved = screen(&["Navigate up", "Edit contact", "Omar"]);
    let open = screen(&["Omar", "Save"]);
    let done = [
        "Ran tap \"Create contact\".".to_owned(),
        "Ran type \"Omar\" into \"First name\".".to_owned(),
        "Ran tap \"Save\".".to_owned(),
    ];
    for (task, page, expected) in [
        (
            "open contacts and create a contact named Omar",
            &saved,
            true,
        ),
        ("Create a contact called Omar.", &saved, true),
        ("create a contact named Omar", &open, false),
        ("create a contact named Layla", &saved, false),
        (
            "create a contact named Omar with number 0750",
            &saved,
            false,
        ),
        ("add 0750 to Omar", &saved, false),
        ("open contacts and call Omar", &saved, false),
    ] {
        let ended = reached(task, page, Some("Save"), &done).is_some();
        assert_eq!(ended, expected, "{task}");
    }
    let mut full = done.to_vec();
    full.insert(0, "Ran type \"0750\" into \"Phone\".".to_owned());
    let task = "create a contact named Omar with the phone number 0750";
    assert!(reached(task, &saved, Some("Save"), &full).is_some());
    assert_eq!(reached("add Omar", &saved, Some("Cancel"), &done), None);
    assert_eq!(reached("add Omar", &saved, Some("Save"), &[]), None);
}

#[test]
fn a_choice_that_was_made_ends_the_task() {
    let page = |confirm: bool| {
        let times = ["1 minute", "5 minutes", "10 minutes"];
        let mut nodes: Vec<ElementNode> = (1..)
            .zip(times)
            .map(|(index, time)| {
                let mut option = node(index, "RadioButton", time, 540, 200 * index as i32);
                option.checked = time == "5 minutes";
                option
            })
            .collect();
        if confirm {
            nodes.push(node(9, "Button", "OK", 900, 2000));
        }
        compact_screen("com.android.settings/.SubSettings", &nodes, 1080, 2400)
    };
    let task = "set the screen timeout to 5 minutes";
    let chosen = |task: &str, tapped: &str, confirm: bool| {
        reached(task, &page(confirm), Some(tapped), &[]).is_some()
    };
    assert!(chosen(task, "5 minutes", false));
    assert!(chosen(
        "open settings and choose 5 minutes",
        "5 minutes",
        false
    ));
    assert!(!chosen(task, "5 minutes", true), "OK has to be pressed");
    assert!(!chosen(task, "Screen timeout", false));
    let other = "set the screen timeout to 10 minutes";
    assert!(!chosen(other, "10 minutes", false), "it was not selected");
    let more = "choose 5 minutes and lock the phone";
    assert!(!chosen(more, "5 minutes", false));
}

#[test]
fn signing_in_has_to_be_asked_for() {
    let strays =
        |task: &str, label: &str| strays_to_account(task, &node(1, "Button", label, 540, 300));
    let row = "Sign in, Sign in to your Google Account to get helpful services";
    for label in ["Sign in", "SIGN IN ANOTHER WAY", "Create account", row] {
        assert!(strays("what android version do i have", label), "{label}");
        assert!(!strays("log in to my google account", label), "{label}");
    }
    for label in ["Signal", "Design inbox", "Next"] {
        assert!(!strays("what android version do i have", label), "{label}");
    }
}

/// On YouTube's results page Mesa pressed the microphone, and then the settings of the
/// voice search, because both have "search" in their name.
#[test]
fn a_microphone_is_not_a_search_field() {
    let button = |index: u32, label: &str, id: &str| {
        let mut button = node(index, "ImageView", label, 540, 100 * index as i32);
        button.resource_id = format!("com.google.android.youtube:id/{id}");
        button
    };
    let mut query = button(2, "", "search_query");
    query.text = "latest song michael jackson".to_owned();
    let page = [
        button(1, "Navigate up", ""),
        button(3, "Clear search", "search_clear"),
        button(4, "Search with your voice", "voice_search"),
        query,
        button(5, "Voice search settings", ""),
    ];
    let screen = compact_screen("com.google.android.youtube/.Results", &page, 1080, 2400);
    assert_eq!(screen.search().map(|item| item.index), Some(2));
    let screen = compact_screen("com.google.android.youtube/.Voice", &page[..3], 1080, 2400);
    assert_eq!(screen.search(), None);

    let voice = &page[2];
    assert!(strays_to_voice("play the latest song", voice));
    assert!(!strays_to_voice("tap voice search", voice));
    assert!(!strays_to_voice("play the latest song", &page[3]));
    let record = button(1, "Voice message, double tap to record", "voice_note_btn");
    assert!(!strays_to_voice("tell Omar I am late", &record));
}

/// What YouTube really shows after a search.
#[test]
fn results_are_told_from_ads_and_from_the_words_searched_for() {
    let mut query = node(1, "TextView", "latest song michael jackson", 540, 190);
    query.resource_id = "com.google.android.youtube:id/search_query".to_owned();
    let row = |index: u32, text: &str| {
        let mut row = node(index, "ViewGroup", "", 540, 400 * index as i32);
        row.content_desc = text.to_owned();
        row
    };
    let ad = row(2, "Sponsored - Get Wonderful Videos with Just A Tap");
    let song = "Michael Jackson - Earth Song (Official Video) - 6 minutes, 45 seconds -  - \
                Michael Jackson - 596 million views - 17 years ago - play video";
    let page = [query, ad, row(3, song)];
    let screen = compact_screen("com.google.android.youtube/.Results", &page, 1080, 2400);
    assert_eq!(
        screen.text,
        "Screen: youtube\n\
         - Search: latest song michael jackson\n\
         - Sponsored - Get Wonderful Videos with Just A Tap [ad]\n\
         - Michael Jackson - Earth Song (Official Video) - 6 minutes, 4 [video]\n"
    );
    assert_eq!(screen.find("latest song michael jackson"), None);
    assert!(echoes_search(&page[0], "latest song michael jackson"));
    assert!(!echoes_search(&page[0], "Search: latest song"));
    assert!(!echoes_search(&page[2], "Earth Song"));
}

#[test]
fn the_last_app_is_known_while_only_the_assistant_is_open() {
    let idle = || compact_screen(OWN_SHEET, &[], 1080, 2400);
    let text = "Screen: home screen\n(no app is open, the last one was youtube)\n";
    assert_eq!(idle().after("youtube").text, text);
    assert_eq!(idle().after(""), idle());
    let open = compact_screen("com.shop/.Main", &[], 1080, 2400);
    assert_eq!(open.clone().after("youtube"), open);
}

/// A search box loses its label once something is written in it.
#[test]
fn a_filled_search_box_is_still_one() {
    for (id, search) in [
        ("com.android.chrome:id/url_bar", true),
        ("com.app:id/search_src_text", true),
        ("com.app:id/searchInput", true),
        ("com.app:id/message_input", false),
        ("com.app:id/search_result_title", false),
        ("com.app:id/research_text", false),
        ("", false),
    ] {
        let mut field = node(1, "EditText", "weather in Erbil", 540, 100);
        field.resource_id = id.to_owned();
        let screen = compact_screen("com.app/.Main", &[field], 1080, 2400);
        assert_eq!(screen.items[0].search, search, "{id}");
    }
}

#[test]
fn a_phone_number_has_its_own_box() {
    let mut field = node(1, "EditText", "", 540, 300);
    let fits = |text: &str, field: &ElementNode| {
        box_names(text).is_some_and(|names| is_box_called(names, field))
    };
    field.hint = "Phone (Mobile)".to_owned();
    assert!(fits("0750 123 4567", &field) && !fits("omar@mail.com", &field));
    field.hint = "Last name".to_owned();
    assert!(!fits("07501234567", &field));
    field.hint = String::new();
    field.resource_id = "com.app:id/email_input".to_owned();
    assert!(fits("omar@mail.com", &field) && !fits("07501234567", &field));
    for text in ["Sara", "7 30", "meet me @ home"] {
        assert_eq!(box_names(text), None, "{text}");
    }
}

/// With no storage in sight, a real model answered with the storage of an example.
#[test]
fn an_answer_out_of_the_examples_is_recognised() {
    assert!(repeats_example("81% used"));
    assert!(repeats_example("Your storage is 81 percent full."));
    assert!(!repeats_example("9 times 9 is 81."));
    assert!(!repeats_example("4.45 GB is free."));
    let items = [node(1, "Button", "Storage, 12 GB used", 540, 300)];
    let screen = compact_screen("com.android.settings/.Main", &items, 1080, 2400);
    assert!(screen.find("Storage, 81% used").is_some());
    assert!(screen.find("Location, On").is_none());
}

#[test]
fn a_task_can_end_on_the_home_screen() {
    let home = compact_screen("com.launcher/.Home", &[], 1080, 2400);
    let steps = |steps: &[&str]| {
        steps
            .iter()
            .map(|&step| step.to_owned())
            .collect::<Vec<_>>()
    };
    let tapped = steps(&["Ran open settings.", "Ran tap \"Sound\".", "Ran key home."]);
    let task = "turn the sound off and then go to the home screen";
    assert!(reached(task, &home, None, &tapped).is_some());
    assert!(reached(task, &home, None, &tapped[..2]).is_none());
    assert!(
        reached(task, &home, None, &tapped[2..]).is_none(),
        "too early"
    );
    assert!(reached("turn the sound off", &home, None, &tapped).is_none());
}

#[test]
fn a_task_mentions_what_it_is_about() {
    assert!(mentions("Turn on airplane mode", "Airplane mode"));
    assert!(mentions("turn on wi-fi", "WiFi, On"));
    assert!(!mentions("turn on dark theme", "Airplane mode"));
    assert!(!mentions("turn on dark theme", ""));
}

#[test]
fn a_button_is_found_under_a_word_that_means_the_same() {
    let page = [
        node(1, "Button", "Create contact", 500, 100),
        node(2, "Button", "Contacts", 500, 300),
        node(3, "Button", "Delete", 500, 500),
    ];
    let screen = compact_screen("a.contacts/.C", &page, 1080, 2400);
    let find = |name: &str| screen.find(name).map(|item| item.index);
    assert_eq!(find("Add contact"), Some(1));
    assert_eq!(find("New contact"), Some(1));
    assert_eq!(find("Delete alarm"), Some(3));
    assert_eq!(find("Delete contact"), Some(3));
    assert_eq!(find("Add label"), None, "that is something else");
    let two = [
        node(1, "Button", "Create contact", 500, 100),
        node(2, "Button", "New contact", 500, 300),
    ];
    let screen = compact_screen("a.contacts/.C", &two, 1080, 2400);
    assert!(
        screen.find("Add contact").is_none(),
        "either could be meant"
    );
}

#[test]
fn a_name_that_was_not_found_is_not_made_up_again() {
    let mut list = node(1, "RecyclerView", "", 540, 1200);
    (list.width, list.height, list.scrollable) = (1080, 1800, true);
    let page = [list, node(2, "Button", "Create contact", 500, 100)];
    let screen = compact_screen("a.contacts/.C", &page, 1080, 2400);
    assert!(screen.scrolls);
    let free = |progress: &str| {
        plan_grammar(&screen, true, "add a contact", progress)
            .lines()
            .find(|line| line.starts_with("tap ::="))
            .is_some_and(|line| line.contains("| text"))
    };
    assert!(free(""));
    assert!(!free("Could not find \"Plus\" on screen"));
}

#[test]
fn pressing_start_is_all_that_start_it_asks_for() {
    let page = |names: &[&str]| {
        let nodes: Vec<ElementNode> = names
            .iter()
            .zip(1..)
            .map(|(name, at)| node(at, "Button", name, 500, 100 * at as i32))
            .collect();
        compact_screen("a.clock/.C", &nodes, 1080, 2400)
    };
    let done = |step: &str| vec![format!("Ran tap \"{step}\".")];
    let said = |task: &str, names: &[&str], step: &str| {
        reached(task, &page(names), Some(step), &done(step))
    };
    let running = ["Stopwatch", "Pause", "Lap"];
    assert_eq!(
        said("start it", &running, "Start").as_deref(),
        Some("Pressed Start.")
    );
    assert!(said("start the stopwatch", &running, "Start").is_some());
    assert!(said("stop it", &["Stopwatch", "Start", "Reset"], "Pause").is_some());
    assert_eq!(said("start it", &running, "Stopwatch"), None);
    assert_eq!(
        said("delete it", &["Delete this?", "Cancel", "Delete"], "Delete"),
        None,
        "it only asked"
    );
    assert_eq!(
        said("start a video call with Sara", &["Sara"], "Start"),
        None
    );
    let mut tab = node(1, "Button", "Stopwatch", 500, 2300);
    tab.selected = true;
    let clock = compact_screen("a.clock/.C", &[tab], 1080, 2400);
    let task = "open the clock and show me the stopwatch";
    assert_eq!(
        reached(task, &clock, Some("Stopwatch"), &done("Stopwatch")).as_deref(),
        Some("Stopwatch is open.")
    );
}

#[test]
fn looking_for_something_changes_nothing() {
    let nothing = |task: &str, steps: &[&str]| {
        let steps: Vec<String> = steps.iter().map(|step| (*step).to_owned()).collect();
        changed_nothing(task, steps.iter())
    };
    let looked = [
        "Ran type \"07709876543\" into \"Search contacts\".",
        "Ran key enter.",
    ];
    assert!(nothing("change her number to 07709876543", &looked));
    assert!(nothing("please delete that alarm", &["Ran open clock."]));
    assert!(!nothing("what is her number", &looked));
    assert!(!nothing("search for 07709876543", &looked));
    let wrote = [
        "Ran type \"I am on my way\" into \"Message\".",
        "Ran key enter.",
    ];
    assert!(!nothing("send him that i am on my way", &wrote));
    assert!(!nothing("delete that alarm", &["Ran tap \"Delete\"."]));
    assert!(nothing("delete that alarm", &["Ran tap \"Clock\"."]));
    assert!(!nothing("change the font", &["Ran tap \"Serif\"."]));
}

#[test]
fn a_video_that_was_started_ends_the_task() {
    let player = compact_screen(
        "com.google.android.youtube/.W",
        &[node(1, "Button", "Video player", 500, 100)],
        1080,
        2400,
    );
    let label = "Michael Jackson - Earth Song (Official Video) - 6 minutes, 45 seconds - Michael";
    let step = format!("Ran play video \"{label}\".");
    let said = |task: &str, before: &[&str]| {
        let mut done: Vec<String> = before.iter().map(|step| (*step).to_owned()).collect();
        done.push(step.clone());
        reached(task, &player, Some(label), &done)
    };
    let opened = "Opened Michael Jackson - Earth Song (Official Video).";
    let search = [
        "Ran type \"michael jackson\" into \"Search YouTube\".",
        "Ran key enter.",
    ];
    assert_eq!(said("play earth song", &[]).as_deref(), Some(opened));
    assert_eq!(said("play the first video", &[]).as_deref(), Some(opened));
    let task = "open youtube, search for michael jackson and play the first one";
    assert_eq!(said(task, &search).as_deref(), Some(opened));
    assert_eq!(said(task, &[]), None, "it has not searched yet");
    assert_eq!(said("play thriller", &[]), None, "that is another one");
    assert_eq!(said("play earth song and like it", &[]), None);
    let tapped = vec![format!("Ran tap \"{label}\".")];
    assert_eq!(
        reached("open earth song", &player, Some("Earth"), &tapped),
        None
    );
}

#[test]
fn a_task_starts_in_the_app_that_holds_it() {
    let video = [
        node(1, "Button", "Earth Song", 500, 100),
        node(2, "Button", "Share", 500, 300),
    ];
    let start = |app: &str, nodes: &[ElementNode], task: &str| {
        let screen = compact_screen(app, nodes, 1080, 2400);
        let grammar = plan_grammar(&screen, true, task, "");
        let first = grammar.lines().find(|line| line.starts_with("first ::="));
        let done = grammar.contains("root ::= done |");
        (first.unwrap_or_default().to_owned(), done)
    };
    let youtube = "com.google.android.youtube/.W";
    for (task, app) in [
        ("delete that alarm", "clock"),
        ("what alarms do i have", "clock"),
        (
            "create a contact named Sara with the phone number 0750",
            "contacts",
        ),
        ("what is the phone number of Sara", "contacts"),
        ("take a selfie", "camera"),
        ("what is on my calendar tomorrow", "calendar"),
    ] {
        let expected = format!("first ::= \"open {app}\"");
        assert_eq!(start(youtube, &video, task), (expected, false), "{task}");
    }
    let clock = "com.google.android.deskclock/.DeskClock";
    let (first, _) = start(clock, &video, "delete that alarm");
    assert!(!first.contains("open clock\""));
    let sara = [node(1, "Button", "Sara, 0750 123", 500, 100)];
    let (first, done) = start("com.whatsapp/.I", &sara, "what is the phone number of Sara");
    assert!(
        done && !first.contains("open contacts\""),
        "it is right here"
    );
    let (first, _) = start(youtube, &video, "set an alarm for 7:30");
    assert_eq!(first, "first ::= alarm");
}

#[test]
fn videos_are_counted_without_ads_and_players() {
    let page = [
        node(1, "Button", "Video player", 500, 100),
        node(2, "Button", "Play video", 500, 200),
        node(
            3,
            "Button",
            "Sponsored - Get the app - play video",
            500,
            300,
        ),
        node(
            4,
            "Button",
            "1 hour of oud - 890K views - play video",
            500,
            600,
        ),
        node(
            5,
            "Button",
            "3 hours of oud - 12K views - play video",
            500,
            900,
        ),
        node(6, "Button", "Home", 500, 2300),
    ];
    let screen = compact_screen("com.google.android.youtube/.W", &page, 1080, 2400);
    let start = |task: &str| plain_start(&screen, task);
    let second = start("open the second video").unwrap();
    assert!(second.contains("12K"), "{second}");
    assert!(start("play the first one").unwrap().contains("890K"));
    assert_eq!(start("open the third video"), None);
    assert!(!screen.text.contains("Play video [video]"));
}

#[test]
fn an_empty_search_box_shows_no_results() {
    let done = [
        "Ran type \"Erbil citadel\" into \"Search here\".".to_owned(),
        "Ran key enter.".to_owned(),
    ];
    let task = "open maps and search for Erbil citadel";
    let said = |nodes: &[ElementNode]| {
        let screen = compact_screen("com.google.android.apps.maps/.M", nodes, 1080, 2400);
        reached(task, &screen, None, &done)
    };
    let empty = [
        node(1, "EditText", "Search here", 500, 100),
        node(2, "Button", "Voice search", 900, 100),
    ];
    assert_eq!(said(&empty), None);
    let found = [
        node(1, "EditText", "Search here", 500, 100),
        node(2, "Button", "Erbil Citadel, 4.6 stars", 500, 900),
    ];
    assert!(said(&found).is_some());
}

#[test]
fn it_is_spelled_out_for_switches() {
    let said = |task, earlier| spelled_out(task, earlier);
    assert_eq!(
        said("turn it off again", "turn on do not disturb").as_deref(),
        Some("turn off do not disturb")
    );
    assert_eq!(
        said("now turn it off", "please turn on airplane mode").as_deref(),
        Some("turn off airplane mode")
    );
    assert_eq!(
        said("turn that on", "switch the wifi off").as_deref(),
        Some("turn on wifi")
    );
    assert_eq!(said("turn it off again", "open youtube"), None);
    assert_eq!(
        said("turn off the wifi", "turn on bluetooth"),
        None,
        "it says what"
    );
    assert_eq!(said("open it again", "turn on bluetooth"), None);
    // What it becomes still means the same.
    assert_eq!(wanted_state("turn off do not disturb"), Some(false));
    assert!(!is_question("turn off do not disturb"));
}

#[test]
fn a_page_with_a_button_instead_of_a_switch() {
    let page = |button: &str| {
        let nodes = [
            node(1, "TextView", "Do Not Disturb", 400, 200),
            node(2, "ImageButton", "Navigate up", 80, 200),
            node(3, "Button", button, 500, 600),
            node(4, "TextView", "Notification filters", 500, 800),
        ];
        compact_screen("com.android.settings/.Modes", &nodes, 1080, 2400)
    };
    let (off, on) = (page("Turn on now"), page("Turn off"));
    let turn_on = "turn on do not disturb";
    let turn_off = "turn off do not disturb";
    let press = ["Ran tap \"Turn on now\".".to_owned()];
    assert_eq!(
        reached(turn_on, &on, Some("Turn on now"), &press).as_deref(),
        Some("Do Not Disturb is on.")
    );
    assert_eq!(
        reached(turn_off, &off, Some("Do Not Disturb"), &press).as_deref(),
        Some("Do Not Disturb is off.")
    );
    assert_eq!(reached(turn_on, &off, Some("Do Not Disturb"), &press), None);
    assert!(matches!(
        check_switch(turn_on, &off),
        SwitchCheck::Offered { button, .. } if button.index == 3
    ));
    assert_eq!(check_switch(turn_on, &on), SwitchCheck::Fine);
    assert_eq!(
        check_switch("turn on bluetooth", &off),
        SwitchCheck::Missing
    );
    let button = node(3, "Button", "Turn off", 500, 600);
    assert!(would_undo(turn_on, &button));
    assert!(!would_undo(turn_off, &button));
    assert!(!would_undo("make it louder", &button));
}

#[test]
fn a_choice_that_only_shares_small_words_is_not_the_answer() {
    assert!(!is_set("turn on dark theme", "Until you turn off", true));
    assert!(is_set("turn on dark theme", "Dark theme", true));
}

#[test]
fn a_phone_number_finds_its_box() {
    let names = box_names("07501234567").unwrap();
    let mut code = node(4, "EditText", "+1", 500, 800);
    code.resource_id = "com.google.contacts:id/value".to_owned();
    let form = [
        node(1, "EditText", "Sara", 500, 300),
        node(2, "EditText", "Last name", 500, 450),
        node(3, "EditText", "Company", 500, 600),
        code,
        node(5, "TextView", "Phone (Mobile)", 500, 900),
        node(6, "EditText", "Notes", 500, 1100),
    ];
    assert_eq!(box_called(names, &form).map(|el| el.index), Some(4));
    assert_eq!(box_called(names, &form[..3]).map(|el| el.index), None);
    // A box without any words of its own, with its name below.
    let mut bare = form.clone();
    bare[3].text.clear();
    bare[3].resource_id.clear();
    assert_eq!(box_called(names, &bare).map(|el| el.index), Some(4));
}

#[test]
fn numbers_are_pressed_on_a_pad() {
    let mut pad: Vec<ElementNode> = (0..10u32)
        .map(|digit| node(digit + 1, "Button", &digit.to_string(), 100, 100))
        .collect();
    pad[2].text = "2, ABC".to_owned();
    let keys = |text: &str, pad: &[ElementNode]| {
        keys_for(text, pad).map(|keys| keys.iter().map(|key| key.index).collect::<Vec<_>>())
    };
    assert_eq!(keys("0 20", &pad), Some(vec![1, 3, 1]));
    assert_eq!(keys("5 minutes", &pad), None);
    assert_eq!(keys("5", &pad[..9]), None, "a list of hours is not a pad");
    pad[0].password = true;
    assert_eq!(keys("5", &pad), None, "never a secret");
}

#[test]
fn non_latin_questions_and_reply_language_hints() {
    assert!(is_question("ئێستا چ دەبینیت لەسەر شاشە؟"));
    assert!(is_question("ما هذا؟"));
    assert_eq!(
        reply_language_hint("ئێستا چ دەبینیت لەسەر شاشە؟"),
        Some("Reply inside done \"...\" in Central Kurdish (Sorani, Arabic script).")
    );
    assert_eq!(
        reply_language_hint("مرحبا"),
        Some("Reply inside done \"...\" in the same language and script as Task.")
    );
    assert_eq!(reply_language_hint("open facebook"), None);
}

#[test]
fn explicit_apps_and_in_settings_route_before_chrome_fallback() {
    let idle = compact_screen(OWN_SHEET, &[], 1080, 2400);
    let first_of = |screen: &CompactScreen, task: &str| {
        plan_grammar(screen, true, task, "")
            .lines()
            .find(|line| line.starts_with("first ::="))
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(
        first_of(
            &idle,
            "Check my free storage in Settings, then write it in a new note."
        ),
        "first ::= \"open storage settings\""
    );
    assert_eq!(
        first_of(
            &idle,
            "Check my free storage in setting and then write it in a new note."
        ),
        "first ::= \"open storage settings\""
    );
    assert_eq!(
        first_of(
            &idle,
            "In Google Maps, get walking directions to Erbil Citadel."
        ),
        "first ::= \"open google maps\""
    );
    assert_eq!(
        first_of(
            &idle,
            "In Google Translate, translate good morning to French."
        ),
        "first ::= \"open google translate\""
    );
    assert_eq!(
        first_of(
            &idle,
            "Search YouTube for piano music, open the second video, then pause it."
        ),
        "first ::= \"open youtube\""
    );
    // Already in Maps: do not re-force `open google maps`.
    let maps = compact_screen(
        "com.google.android.apps.maps/.M",
        &[node(1, "EditText", "Search here", 500, 100)],
        1080,
        2400,
    );
    assert!(!first_of(
        &maps,
        "In Google Maps, get walking directions to Erbil Citadel."
    )
    .contains("\"open google maps\""));
}

#[test]
fn multi_step_video_selection_and_typed_note_meaning_work() {
    let results = compact_screen(
        "app.morphe.android.youtube/.Results",
        &[
            node(1, "Button", "Sponsored - Buy now - play video", 500, 300),
            node(
                2,
                "Button",
                "Soft Piano 1 - 10 minutes - play video",
                500,
                600,
            ),
            node(
                3,
                "Button",
                "Evening Piano 2 - 15 minutes - play video",
                500,
                900,
            ),
        ],
        1080,
        2400,
    );
    let grammar = plan_grammar(
        &results,
        true,
        "Search YouTube for piano music, open the second video, then pause it.",
        "Done: open youtube, type \"piano music\" into \"Search\", key enter.",
    );
    let first = grammar
        .lines()
        .find(|line| line.starts_with("first ::="))
        .unwrap_or_default();
    assert!(
        first.contains("\"Evening\"") && first.contains("\" 15\""),
        "{first}"
    );

    let notes = compact_screen(
        "com.hihonor.notepad/.NotePadActivity",
        &[
            node(1, "Button", "Search", 975, 239),
            node(2, "Button", "Typed note", 640, 2622),
        ],
        1280,
        2800,
    );
    assert_eq!(notes.find("New note").map(|n| n.index), Some(2));
}

#[test]
fn unfinished_reason_blocks_wrong_app_missing_write_and_unpaused_video() {
    use std::collections::HashSet;

    let chrome = compact_screen(
        "com.android.chrome/.Main",
        &[node(1, "Button", "Styra", 500, 500)],
        1080,
        2400,
    );
    let visited_chrome: HashSet<String> = ["com.android.chrome", "chrome"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let yt_task = "Search YouTube for piano music, open the second video, then pause it.";
    let reason = unfinished_reason(
        yt_task,
        "com.android.chrome/.Main",
        &chrome,
        &visited_chrome,
        ["Ran tap \"Styra\".".to_owned()].iter(),
    )
    .expect("chrome must not satisfy youtube task");
    assert!(reason.contains("open youtube"), "{reason}");

    let yt = compact_screen(
        "app.morphe.android.youtube/.Watch",
        &[node(1, "Button", "Pause", 500, 500)],
        1080,
        2400,
    );
    let visited_yt: HashSet<String> = ["app.morphe.android.youtube", "youtube"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let played = ["Ran play video \"Evening Piano 2\".".to_owned()];
    let unpaused = unfinished_reason(
        yt_task,
        "app.morphe.android.youtube/.Watch",
        &yt,
        &visited_yt,
        played.iter(),
    )
    .expect("must pause after playing");
    assert!(unpaused.contains("key pause"), "{unpaused}");
    let paused = [
        "Ran play video \"Evening Piano 2\".".to_owned(),
        "Ran key pause.".to_owned(),
    ];
    assert_eq!(
        unfinished_reason(
            yt_task,
            "app.morphe.android.youtube/.Watch",
            &yt,
            &visited_yt,
            paused.iter(),
        ),
        None
    );

    // Cross-app storage -> notes: must visit Notes and type outside search.
    let settings = compact_screen(
        "com.android.settings/.Storage",
        &[node(1, "TextView", "168.39 GB free", 500, 400)],
        1080,
        2400,
    );
    let visited_settings: HashSet<String> = ["com.android.settings", "settings"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let storage_task = "Check my free storage in Settings, then write it in a new note.";
    let need_notes = unfinished_reason(
        storage_task,
        "com.android.settings/.Storage",
        &settings,
        &visited_settings,
        ["Ran open storage settings.".to_owned()].iter(),
    )
    .expect("must open notes");
    assert!(need_notes.contains("open notes"), "{need_notes}");
    assert_eq!(
        extract_screen_notes(storage_task, &settings).as_deref(),
        Some("168.39 GB free")
    );

    // Contextual delete recognizes both exact and ASR-homophone phrasing.
    assert!(is_contextual_delete("Delete this note."));
    assert!(is_contextual_delete("Delete these nodes."));
    assert!(!is_contextual_delete("Open Notes"));
}

#[test]
fn direct_launch_requires_an_explicit_app_and_skips_the_foreground_app() {
    let home = "com.hihonor.android.launcher/.Drawer";
    assert_eq!(
        initial_launch("Please launch Calculator and enter 2", home),
        Some("calculator")
    );
    assert_eq!(
        initial_launch("Open Calculator", "com.android.calculator2/.Main"),
        None
    );
    for task in [
        "Do not open Calculator",
        "Open settings in Chrome",
        "Open YouTube Music settings",
        "Type open Calculator",
        "Open calculator.example.com",
    ] {
        assert_eq!(initial_launch(task, home), None, "{task}");
    }
    let visited = std::collections::HashSet::from(["com.android.calculator2".to_owned()]);
    assert_eq!(
        missing_launch("Open Calculator, then open Google Translate.", &visited),
        Some("google translate")
    );
    assert_eq!(
        missing_launch(
            r#"Type "hello and open Calculator, then open Settings" into the editor"#,
            &visited
        ),
        None
    );
}
