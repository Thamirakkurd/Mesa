use super::super::compact::compact_screen;
use super::super::ElementNode;
use super::*;

fn screen(app: &str, rows: &[(&str, &str, bool)]) -> CompactScreen {
    let nodes: Vec<ElementNode> = (1..)
        .zip(rows)
        .map(|(index, (role, text, checked))| ElementNode {
            index,
            role: (*role).to_owned(),
            text: (*text).to_owned(),
            checked: *checked,
            clickable: true,
            enabled: true,
            cx: 500,
            cy: 100 * index as i32,
            width: 900,
            height: 80,
            ..ElementNode::default()
        })
        .collect();
    compact_screen(app, &nodes, 1080, 2400)
}

fn commands(task: &str) -> Option<(String, Option<String>)> {
    let empty = CompactScreen::default();
    first_step(task, &empty, false).map(|plain| (plain.command, plain.rest))
}

#[test]
fn everyday_commands_need_no_model() {
    for (task, command) in [
        ("open the clock app", "open clock"),
        ("Open YouTube.", "open YouTube"),
        ("can you please open my calendar", "open calendar"),
        ("open up Google Maps", "open Google Maps"),
        ("launch spotify", "open spotify"),
        ("open bbc.com", "open bbc.com"),
        ("open the wi-fi settings", "open settings:wifi"),
        ("go back", "key back"),
        ("Go to the home screen.", "key home"),
        ("scroll down", "scroll down"),
        ("scroll up a bit", "scroll up"),
        ("turn the volume up", "key volume_up"),
        ("make it quieter", "key volume_down"),
    ] {
        assert_eq!(commands(task), Some((command.to_owned(), None)), "{task}");
    }
}

#[test]
fn a_longer_task_starts_with_its_plain_part() {
    for (task, command, rest) in [
        (
            "open settings and turn on airplane mode",
            "open settings",
            "turn on airplane mode",
        ),
        (
            "Open YouTube, then search for Kurdish music",
            "open YouTube",
            "search for Kurdish music",
        ),
        (
            "open whatsapp and tell Omar I'm late and sorry",
            "open whatsapp",
            "tell Omar I'm late and sorry",
        ),
        ("go home and open maps", "key home", "open maps"),
        (
            "open gmail and what is the newest mail?",
            "open gmail",
            "what is the newest mail?",
        ),
    ] {
        let expected = Some((command.to_owned(), Some(rest.to_owned())));
        assert_eq!(commands(task), expected, "{task}");
    }
    // The name of an app may hold an "and".
    assert_eq!(commands("open health and fitness"), None);
}

#[test]
fn anything_unclear_is_left_to_the_model() {
    for task in [
        "open the second video",
        "open the chat with Omar",
        "open it",
        "open",
        "do not open the camera",
        "scroll until you see the price",
        "go to settings",
        "what is on my screen?",
        "can i open youtube without internet?",
        "can i open youtube",
        "open the last photo i took and send it to Omar",
        "take me home with maps",
        "turn on the light",
        "start the music",
    ] {
        assert_eq!(commands(task), None, "{task}");
    }
}

#[test]
fn a_row_on_the_screen_comes_before_an_app() {
    let page = screen(
        "com.android.settings/.Settings",
        &[("TextView", "Storage", false)],
    );
    assert_eq!(first_step("open storage", &page, false), None);
    assert!(first_step("open storage", &page, true).is_some());
}

#[test]
fn a_wish_finds_its_switch() {
    let page = screen(
        "com.android.settings/.Bluetooth",
        &[
            ("Switch", "Use Bluetooth", false),
            ("TextView", "Bluetooth will turn on to pair", false),
            ("Switch", "Airplane mode", true),
        ],
    );
    for (task, name, met) in [
        ("turn on bluetooth", "Use Bluetooth", false),
        ("please turn Bluetooth off", "Use Bluetooth", true),
        ("enable flight mode", "Airplane mode", true),
        ("switch off airplane mode", "Airplane mode", false),
    ] {
        let wish = wish(task).expect(task);
        assert_eq!(wish.switch(&page).expect(task).name, name);
        assert_eq!(wish.unmet(&page).is_none(), met, "{task}");
    }
    let wish = wish("turn on bluetooth").unwrap();
    assert_eq!(wish.page, Some("settings:bluetooth"));
    assert_eq!(wish.report(&page.items[0]), "Bluetooth is on.");
}

#[test]
fn a_wish_is_the_whole_task_and_one_switch() {
    for task in [
        "turn on wifi and open youtube",
        "is bluetooth on?",
        "turn around",
        "turn on",
        "go on",
    ] {
        assert_eq!(wish(task), None, "{task}");
    }
    let page = screen(
        "a/.B",
        &[
            ("Switch", "Email notifications", false),
            ("Switch", "Push notifications", false),
        ],
    );
    let wish = wish("turn on notifications").unwrap();
    assert_eq!(wish.page, None);
    assert_eq!(wish.switch(&page), None, "either could be meant");
}
