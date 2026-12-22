//! Cuts what somebody says into the things they want, while they are still speaking.
//!
//! "Open YouTube and search for cats and play the first one": YouTube can open as soon
//! as "and search" is heard. Only a new command ends the one before it. The "and" in
//! "rock and roll" does not, and neither does one inside a message to somebody.

/// A command that can follow "and" or "then".
const STARTS: [&str; 45] = [
    "open",
    "launch",
    "play",
    "search",
    "find",
    "look",
    "share",
    "send",
    "tap",
    "click",
    "press",
    "go",
    "scroll",
    "swipe",
    "turn",
    "switch",
    "set",
    "start",
    "stop",
    "pause",
    "close",
    "call",
    "show",
    "tell",
    "text",
    "message",
    "write",
    "type",
    "select",
    "choose",
    "pick",
    "copy",
    "paste",
    "save",
    "download",
    "install",
    "like",
    "subscribe",
    "take",
    "mute",
    "unmute",
    "delete",
    "remove",
    "add",
    "read",
];

/// After one of these comes something to write or remember, with any "and" in it.
const DICTATES: [&str; 12] = [
    "tell", "text", "write", "send", "message", "type", "reply", "answer", "say", "note", "remind",
    "ask",
];

/// These steer a task that is running, or take back what was said.
const STEERS: [&str; 11] = [
    "stop", "wait", "hold", "pause", "no", "actually", "instead", "cancel", "continue", "resume",
    "remember",
];

/// Politeness in front of a command.
const POLITE: [&str; 10] = [
    "please", "can", "could", "would", "you", "hey", "ok", "okay", "just", "now",
];

/// What was already passed on of the sentence that is being spoken.
#[derive(Debug, Default)]
pub struct Flow {
    /// Words passed on. The recognizer may still change their commas and capitals.
    given: usize,
}

impl Flow {
    /// Whether a part of this sentence is already being done.
    pub fn started(&self) -> bool {
        self.given > 0
    }

    /// The commands in `heard` that are complete now, and not passed on yet.
    pub fn complete(&mut self, heard: &str) -> Vec<String> {
        let words: Vec<&str> = heard.split_whitespace().collect();
        let mut commands = Vec::new();
        if words.first().is_none_or(|word| is_one_of(word, &STEERS)) {
            return commands;
        }
        while let Some((end, next)) = words.get(self.given..).and_then(first_command) {
            commands.push(join(&words[self.given..self.given + end]));
            self.given += next;
        }
        commands
    }

    /// The sentence is over: what is left of it. The next one starts from its beginning.
    pub fn rest(&mut self, sentence: &str) -> String {
        let given = std::mem::take(&mut self.given);
        let words: Vec<&str> = sentence.split_whitespace().skip(given).collect();
        join(&words)
    }
}

/// The rest of "and search for cats": it goes on with the last command after a pause, and
/// does not replace it.
pub fn continues(sentence: &str) -> Option<&str> {
    let mut rest = sentence.trim_start();
    let whole = rest;
    while let Some((word, after)) = rest.split_once(char::is_whitespace) {
        if !is_one_of(word, &["and", "then", "also"]) {
            break;
        }
        rest = after.trim_start();
    }
    (rest.len() < whole.len() && !rest.is_empty()).then_some(rest)
}

/// The app in "open YouTube", when that is all that was said so far and `reply`, which the
/// model gave to it, opens exactly this one. Opening it takes nothing away, so it need
/// not wait for the end of the sentence.
pub fn opens_now(heard: &str, reply: &str) -> Option<String> {
    let words: Vec<String> = heard.split_whitespace().map(plain).collect();
    let mut words = words
        .iter()
        .map(String::as_str)
        .skip_while(|word| POLITE.contains(word));
    if !matches!(words.next(), Some("open" | "launch")) {
        return None;
    }
    let letters = |text: &str| -> String {
        let letters = text.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let said: String = words
        .filter(|word| !["the", "my", "app", "please"].contains(word))
        .map(letters)
        .collect();
    let app = reply.trim().lines().next()?.strip_prefix("open ")?.trim();
    (!said.is_empty() && letters(app) == said).then(|| app.to_owned())
}

/// Whether `task` begins with what was already `done` early, and then ends or goes on to
/// something else. "Open YouTube Music" does not begin with "open YouTube".
pub fn begins_with(task: &str, done: &str) -> bool {
    let done: Vec<String> = done.split_whitespace().map(plain).collect();
    let task: Vec<&str> = task.split_whitespace().collect();
    if done.is_empty() || task.len() < done.len() {
        return false;
    }
    let (start, after) = task.split_at(done.len());
    let same = start
        .iter()
        .zip(&done)
        .all(|(word, done)| plain(word) == *done);
    let ended = start
        .last()
        .is_some_and(|word| word.ends_with([',', '.', ';']));
    same && (ended
        || after
            .first()
            .is_none_or(|word| is_one_of(word, &["and", "then"])))
}

fn plain(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

fn is_one_of(word: &str, list: &[&str]) -> bool {
    list.contains(&plain(word).as_str())
}

fn join(words: &[&str]) -> String {
    let text = words.join(" ");
    text.trim_end_matches([',', '.', ';', ' ']).to_owned()
}

/// Where the first command ends and where the next one begins, once that is certain.
fn first_command(words: &[&str]) -> Option<(usize, usize)> {
    let begin = words.iter().position(|word| !is_one_of(word, &POLITE))?;
    if is_one_of(words[begin], &DICTATES) {
        return None;
    }
    (begin + 1..words.len()).find_map(|end| {
        let mut next = end;
        while words
            .get(next)
            .is_some_and(|word| is_one_of(word, &["and", "then", "after", "that", "also"]))
        {
            next += 1;
        }
        let linked = next > end && is_one_of(words[end], &["and", "then"]);
        let comma = words[end - 1].ends_with([',', '.', ';']);
        ((linked || comma) && starts_command(&words[next..])).then_some((end, next))
    })
}

/// Whether a new command begins here. The word after its verb has to be there: the last
/// word may still grow, from "play" to "playlists".
fn starts_command(words: &[&str]) -> bool {
    let [verb, after, ..] = words else {
        return false;
    };
    let after = plain(after);
    is_one_of(verb, &STARTS)
        && match plain(verb).as_str() {
            // "Set an alarm and call it work" is one wish.
            "call" => after != "it",
            "go" => ["to", "back", "home", "up", "down"].contains(&after.as_str()),
            "look" => after == "for",
            // "Stop and go", "start and stop": a verb needs something to act on.
            _ => !["and", "or"].contains(&after.as_str()),
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything passed on while a sentence grows word by word, and what is left.
    fn speak(sentence: &str) -> (Vec<String>, String) {
        let mut flow = Flow::default();
        let mut commands = Vec::new();
        let ends = sentence.match_indices(' ').map(|(at, _)| at);
        for end in ends.chain([sentence.len()]) {
            commands.extend(flow.complete(&sentence[..end]));
        }
        let rest = flow.rest(sentence);
        assert!(!flow.started());
        (commands, rest)
    }

    #[test]
    fn a_long_wish_is_done_step_by_step_while_it_is_spoken() {
        let (commands, rest) = speak(
            "Open YouTube and search for the latest song by Michael Jackson and share that one \
             to my friend on the Messenger.",
        );
        let expected = [
            "Open YouTube",
            "search for the latest song by Michael Jackson",
        ];
        assert_eq!(commands, expected);
        assert_eq!(rest, "share that one to my friend on the Messenger");
    }

    #[test]
    fn a_command_is_passed_on_as_soon_as_the_next_one_begins() {
        let mut flow = Flow::default();
        assert!(flow.complete("Open YouTube").is_empty());
        assert!(flow.complete("Open YouTube and").is_empty());
        assert!(flow.complete("Open YouTube and search").is_empty());
        let heard = "Open YouTube, and search for";
        assert_eq!(flow.complete(heard), ["Open YouTube"]);
        assert!(flow.complete(heard).is_empty(), "only once");
        assert!(flow.started());
        assert_eq!(
            flow.rest("Open YouTube and search for cats."),
            "search for cats"
        );
    }

    #[test]
    fn commas_and_then_separate_commands_too() {
        let (commands, rest) = speak("Open settings, turn on bluetooth, then go back home");
        assert_eq!(commands, ["Open settings", "turn on bluetooth"]);
        assert_eq!(rest, "go back home");
        let (commands, rest) = speak("please open the clock and then start a timer");
        assert_eq!(commands, ["please open the clock"]);
        assert_eq!(rest, "start a timer");
    }

    #[test]
    fn a_sentence_can_go_on_after_a_pause() {
        assert_eq!(continues("And search for cats."), Some("search for cats."));
        assert_eq!(continues("and then go back"), Some("go back"));
        for sentence in ["Search for cats and dogs", "and", "Android settings", ""] {
            assert_eq!(continues(sentence), None, "{sentence}");
        }
    }

    #[test]
    fn an_app_opens_before_the_sentence_is_over() {
        let app = |heard: &str, reply: &str| opens_now(heard, reply);
        assert_eq!(
            app("Open YouTube", "open youtube").as_deref(),
            Some("youtube")
        );
        let reply = "open YouTube\ndone \"YouTube is open.\"";
        assert_eq!(
            app("please open YouTube.", reply).as_deref(),
            Some("YouTube")
        );
        assert_eq!(
            app("Open the clock app", "open clock").as_deref(),
            Some("clock")
        );
        for (heard, reply) in [
            ("Open You", "open youtube"),
            ("Open YouTube and", "open youtube"),
            ("Open YouTube Music", "open youtube"),
            ("Open the second video", "tap \"Earth Song\""),
            ("Play YouTube", "open youtube"),
            ("Open", "open youtube"),
        ] {
            assert_eq!(app(heard, reply), None, "{heard}");
        }
    }

    #[test]
    fn what_was_opened_early_counts_only_for_the_same_app() {
        for task in [
            "Open YouTube.",
            "open youtube and search for cats",
            "Open YouTube, search for cats",
        ] {
            assert!(begins_with(task, "Open YouTube"), "{task}");
        }
        for task in ["Open YouTube Music", "Open", "Close YouTube", ""] {
            assert!(!begins_with(task, "Open YouTube"), "{task}");
        }
    }

    #[test]
    fn an_and_inside_a_wish_stays_there() {
        for sentence in [
            "Search for rock and roll",
            "Turn off wifi and bluetooth",
            "Search for videos and playlists by Queen",
            "Tell Omar that I am late and open the door for him",
            "Set an alarm for 7 30 and call it work",
            "Play Tom and Jerry",
            "Actually, open Maps and search for Erbil",
            "Open YouTube",
        ] {
            assert_eq!(speak(sentence), (Vec::new(), sentence.to_owned()));
        }
    }
}
