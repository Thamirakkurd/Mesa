//! Game mode: Mesa plays the game that is open, all by itself, until it is told to stop.
//!
//! Nobody is asked anything meanwhile. What would need a yes is left out instead.

use std::collections::HashSet;

use super::commands::{parse_command_line, AssistantCmd, CoordSpace};
use super::safety::{
    assess_command, matched_risks, normalize_for_match, SafetyAction, SafetyVerdict,
};
use super::ElementNode;

/// What the buttons of games say, too: "Submit" an answer, "Call" in a round of cards.
const USUAL_IN_GAMES: [&str; 6] = ["submit", "confirm", "call", "reply", "format", "تأكيد"];
/// The keys that a game may need. All others lead out of it.
const KEYS: [&str; 7] = [
    "BACK",
    "ENTER",
    "DEL",
    "DPAD_UP",
    "DPAD_DOWN",
    "DPAD_LEFT",
    "DPAD_RIGHT",
];
/// Words that may stand around the wish and say nothing more about it.
const AROUND: [&str; 24] = [
    "please", "can", "could", "you", "i", "want", "to", "now", "ok", "okay", "hey", "mesa", "just",
    "and", "the", "this", "that", "a", "my", "for", "me", "it", "with", "on",
];

fn wish(text: &str) -> String {
    let text = normalize_for_match(text);
    let words = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && !AROUND.contains(word));
    words.collect::<Vec<_>>().join(" ")
}

/// "Start the game mode", "play this game for me". Not "play music": that is a task.
pub fn starts(text: &str) -> bool {
    [
        "game mode",
        "gamemode",
        "start game mode",
        "start gamemode",
        "turn game mode",
        "game mode start",
        "enable game mode",
        "play game",
        "start playing",
        "start playing game",
        "keep playing",
        "play yourself",
        "play game yourself",
    ]
    .contains(&wish(text).as_str())
}

/// What ends it, besides a plain "stop".
pub fn stops(text: &str) -> bool {
    [
        "stop playing",
        "stop playing game",
        "stop game",
        "stop game mode",
        "stop gamemode",
        "end game mode",
        "exit game mode",
        "turn off game mode",
        "turn game mode off",
        "game mode off",
        "disable game mode",
    ]
    .contains(&wish(text).as_str())
}

/// One line of the model, with the places of the picture turned into those of the screen.
/// The model says them in thousandths, since it may see the picture in another size.
pub fn read_move(line: &str, width: i32, height: i32) -> Result<Option<AssistantCmd>, String> {
    let line = line.trim().trim_start_matches(['-', '*', '•', '`']).trim();
    let cmd = parse_command_line(line, width, height, CoordSpace::Norm1000)?;
    let Some(cmd) = cmd else { return Ok(None) };
    let known = match &cmd {
        AssistantCmd::PressKey { key } => KEYS.contains(&key.as_str()),
        AssistantCmd::Open { .. }
        | AssistantCmd::Intent { .. }
        | AssistantCmd::Clock(_)
        | AssistantCmd::Search { .. }
        | AssistantCmd::Draw(_)
        | AssistantCmd::Inspect { .. }
        | AssistantCmd::Done { .. } => false,
        _ => true,
    };
    if known {
        Ok(Some(cmd))
    } else {
        Err("this leads out of the game".to_owned())
    }
}

/// Whether these words on the screen forbid what Mesa does: "Fair play: no AI or outside
/// help". Then others play there and rely on it.
pub fn forbids_ai(text: &str) -> bool {
    const PLAIN: [&str; 8] = [
        "outside help",
        "no artificial intelligence",
        "ai is not allowed",
        "ai not allowed",
        "ai is forbidden",
        "bots are not allowed",
        "bots not allowed",
        "use of ai",
    ];
    const SHORT: [&str; 4] = ["no ai", "no bots", "no bot", "no automation"];
    // "No AI" alone may only praise the drawings of a game.
    const RULE: [&str; 8] = [
        "fair", "help", "cheat", "cheating", "allowed", "rules", "banned", "ban",
    ];
    let words: Vec<String> = normalize_for_match(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    let said = format!(" {} ", words.join(" "));
    let has = |term: &&str| said.contains(&format!(" {term} "));
    let any = |terms: &[&str]| terms.iter().any(has);
    any(&PLAIN) || (any(&SHORT) && any(&RULE))
}

/// What a label says about the page. A clock that runs and a score that counts are the same
/// words all the time, so numbers only matter on buttons: "28", "2.7 K".
fn words(element: &ElementNode) -> impl Iterator<Item = String> + '_ {
    const NAME: usize = 3;
    let labels = [&element.text, &element.content_desc];
    labels.into_iter().filter_map(|label| {
        let letters = |c: &char| c.is_alphabetic() || c.is_whitespace();
        let text: String = label.chars().filter(letters).collect();
        let text = normalize_for_match(&text);
        if text.chars().count() >= NAME {
            return Some(text);
        }
        let label = normalize_for_match(label);
        (element.clickable && !label.is_empty()).then_some(label)
    })
}

/// Whether the game has gone on since `seen`, to the next question or another page. A flag
/// that turns or a clock that runs is not enough for that.
pub fn has_gone_on(seen: &[ElementNode], now: &[ElementNode]) -> bool {
    const SENTENCE: usize = 3;
    // A page that cannot be read for a moment says nothing.
    if now.is_empty() {
        return false;
    }
    let now: HashSet<String> = now.iter().flat_map(words).collect();
    let gone: HashSet<String> = seen
        .iter()
        .flat_map(words)
        .filter(|words| !now.contains(words))
        .collect();
    let is_sentence = |words: &String| words.split(' ').count() >= SENTENCE;
    gone.len() > 1 || gone.iter().any(is_sentence)
}

/// Whether something else is now where `seen` was: another answer in the same place.
pub fn is_replaced(seen: &ElementNode, now: Option<&ElementNode>) -> bool {
    let before: Vec<String> = words(seen).collect();
    let now: Vec<String> = now.into_iter().flat_map(words).collect();
    !before.is_empty() && before != now
}

/// The site that is open in a browser, from the name that browsers give to their address bar.
pub fn site(elements: &[ElementNode]) -> Option<String> {
    let is_bar = |element: &&ElementNode| {
        let name = element.resource_id.rsplit('/').next().unwrap_or_default();
        name.contains("url") || name.contains("location_bar")
    };
    let address = normalize_for_match(&elements.iter().find(is_bar)?.text);
    let address = address.rsplit("://").next()?;
    let host = address.split(['/', '?', '#', ' ']).next()?;
    let host = host.trim_start_matches("www.");
    host.contains('.').then(|| host.to_owned())
}

/// Whether Mesa may do this while it plays. It never asks: what needs a yes is not done.
pub fn assess(
    cmd: &AssistantCmd,
    target: Option<&ElementNode>,
    focused: Option<&ElementNode>,
) -> SafetyVerdict {
    let verdict = assess_command(cmd, target, focused, true);
    if verdict.action != SafetyAction::Confirm {
        return verdict;
    }
    let is_enter = matches!(cmd, AssistantCmd::PressKey { key } if key == "ENTER");
    let is_usual = match target {
        Some(element) => {
            let risks = matched_risks(element);
            !risks.is_empty() && risks.iter().all(|risk| USUAL_IN_GAMES.contains(risk))
        }
        // An answer is typed and sent off. Only a secret must not be.
        None => is_enter && focused.is_none_or(|box_| !box_.password),
    };
    if is_usual {
        return SafetyVerdict::allow(false);
    }
    SafetyVerdict::deny(format!(
        "{}. While it plays, Mesa never buys, sends, deletes or signs in. Go on without it",
        verdict.reason
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(text: &str) -> ElementNode {
        ElementNode {
            index: 1,
            text: text.to_owned(),
            clickable: true,
            enabled: true,
            ..ElementNode::default()
        }
    }

    fn may_press(text: &str) -> bool {
        let tap = AssistantCmd::TapElement { index: 1 };
        assess(&tap, Some(&button(text)), None).action == SafetyAction::Allow
    }

    #[test]
    fn it_is_started_and_stopped_in_plain_words() {
        for text in [
            "Start the game mode",
            "start game mode, please",
            "Game mode.",
            "Play this game for me",
            "Mesa, start playing",
        ] {
            assert!(starts(text), "{text}");
        }
        for text in ["play music", "play the next song", "open a game", "stop"] {
            assert!(!starts(text), "{text}");
        }
        assert!(stops("Stop the game mode") && stops("stop playing"));
        assert!(!stops("start the game mode"));
    }

    #[test]
    fn it_never_buys_or_deletes_and_never_asks() {
        for text in [
            "Submit",
            "Play again",
            "Call",
            "Confirm",
            "Next question",
            "B",
        ] {
            assert!(may_press(text), "{text}");
        }
        for text in [
            "Buy 100 coins",
            "Delete my progress",
            "Sign in",
            "Confirm purchase",
        ] {
            assert!(!may_press(text), "{text}");
        }
        let mut secret = button("Password");
        "android.widget.EditText".clone_into(&mut secret.role);
        secret.password = true;
        let typed = AssistantCmd::TypeText {
            text: "1234".to_owned(),
        };
        assert_eq!(
            assess(&typed, None, Some(&secret)).action,
            SafetyAction::Deny
        );
        let enter = AssistantCmd::PressKey {
            key: "ENTER".to_owned(),
        };
        assert_eq!(assess(&enter, None, None).action, SafetyAction::Allow);
        assert_eq!(
            assess(&enter, None, Some(&secret)).action,
            SafetyAction::Deny
        );
    }

    #[test]
    fn a_game_that_forbids_ai_is_recognised() {
        for text in [
            "Fair play: no AI or outside help. If you leave the page, it counts as wrong.",
            "Bots are not allowed in ranked matches",
            "No bots! Cheating gets you banned.",
        ] {
            assert!(forbids_ai(text), "{text}");
        }
        for text in [
            "Play against the AI",
            "Play without AI hints",
            "No air left",
            "All art made by hand, no AI",
            "Need help?",
            "Hard AI",
        ] {
            assert!(!forbids_ai(text), "{text}");
        }
    }

    fn page(texts: &[&str], buttons: &[&str]) -> Vec<ElementNode> {
        let text = |text: &&str| ElementNode {
            clickable: false,
            ..button(text)
        };
        let buttons = buttons.iter().map(|text| button(text));
        texts.iter().map(text).chain(buttons).collect()
    }

    #[test]
    fn the_next_question_is_told_from_a_clock_that_runs() {
        let quiz = |number: &str, question: &str, clock: &str, answers: &[&str]| {
            let mut buttons = vec!["GG", "Nice one!"];
            buttons.extend(answers);
            page(&[number, question, clock], &buttons)
        };
        let cities = ["Paris", "Rome", "Oslo", "Bern"];
        let seen = quiz("Question 1 of 5", "Which city is in Italy?", "10", &cities);
        let same = quiz("Question 1 of 5", "Which city is in Italy?", "7", &cities);
        assert!(!has_gone_on(&seen, &same));
        let mut result = same.clone();
        result[6].text = "Rome +138 +135".to_owned();
        result.extend(page(&["You took 2.4 seconds"], &[]));
        assert!(!has_gone_on(&seen, &result), "the answer is shown");
        assert!(!has_gone_on(&seen, &[]));

        let next = quiz("Question 2 of 5", "Which sea is salty?", "10", &cities);
        assert!(has_gone_on(&seen, &next), "only the question is new");
        let sums = |question, answers: &[&str]| page(&[question, "10"], answers);
        let before = sums("3 + 4", &["7", "8", "2.7 K"]);
        assert!(has_gone_on(&before, &sums("5 + 6", &["11", "12", "3.1 K"])));

        // What moves by itself: a flag, and the prices in a game about money.
        let lobby = |flag, coins| page(&[flag, "Global rankings"], &["Play", coins]);
        let seen = lobby("China", "Upgrade 120");
        assert!(!has_gone_on(&seen, &lobby("Japan", "Upgrade 135")));
    }

    #[test]
    fn another_answer_in_the_same_place_is_noticed() {
        let paris = button("Paris");
        assert!(is_replaced(&paris, Some(&button("Oslo"))) && is_replaced(&paris, None));
        assert!(!is_replaced(
            &button("Skip in 3"),
            Some(&button("Skip in 2"))
        ));
        assert!(!is_replaced(&button(""), Some(&button("Oslo"))));
    }

    #[test]
    fn a_browser_tells_which_site_is_open() {
        let bar = |name: &str, text: &str| {
            let mut bar = button(text);
            name.clone_into(&mut bar.resource_id);
            [button("Home"), bar]
        };
        let chrome = "com.android.chrome:id/url_bar";
        let quiz = Some("quiz.example".to_owned());
        assert_eq!(
            site(&bar(chrome, "https://www.Quiz.example/play?a=1")),
            quiz
        );
        assert_eq!(
            site(&bar("a.b:id/location_bar_edit_text", "quiz.example")),
            quiz
        );
        assert_eq!(site(&bar(chrome, "Search or type web address")), None);
        assert_eq!(site(&bar("a.b:id/title", "quiz.example")), None);
    }

    #[test]
    fn moves_are_told_in_thousandths_and_stay_in_the_game() {
        let read = |line| read_move(line, 1200, 2600);
        assert_eq!(
            read("- tap 500 250"),
            Ok(Some(AssistantCmd::Tap { x: 600, y: 650 }))
        );
        assert!(matches!(
            read("tap #3"),
            Ok(Some(AssistantCmd::TapElement { index: 3 }))
        ));
        assert!(matches!(read("key BACK"), Ok(Some(_))));
        for line in ["open youtube", "key HOME", "done \"I won\""] {
            assert!(read(line).is_err(), "{line}");
        }
    }
}
