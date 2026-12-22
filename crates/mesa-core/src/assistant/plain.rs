//! Tasks that need no model.
//!
//! "Open YouTube", "go back" and "turn on Bluetooth" leave nothing to think about. A
//! phone answers them at once by itself, while a model would first have to read the
//! screen. The same goes for the beginning of "open YouTube and search for cats".
//!
//! Everything here must be certain. When in doubt it returns `None`, and the model
//! decides.

use super::compact::{is_command, is_question, CompactScreen, Named, ON_SCREEN, POLITE};

/// What can be done right away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plain {
    /// One command line.
    pub command: String,
    /// What it did, for the user. Empty if that is obvious.
    pub said: String,
    /// What is left of the task after it.
    pub rest: Option<String>,
}

/// Longest app name, in words.
const MAX_NAME: usize = 4;

/// The words of a task, lowercase, next to how the user wrote them.
fn split(task: &str) -> Vec<(String, &str)> {
    task.split_whitespace()
        .map(|raw| {
            let edge = |c: char| !c.is_alphanumeric();
            (raw.trim_matches(edge).to_lowercase(), raw)
        })
        .filter(|(word, _)| !word.is_empty())
        .collect()
}

/// The first step of this task, if it is certain. `at_home` means that the app in front
/// has nothing to do with the task, such as the home screen.
pub fn first_step(task: &str, screen: &CompactScreen, at_home: bool) -> Option<Plain> {
    let whole = split(task);
    let polite = |(word, _): &(String, &str)| POLITE.contains(&word.as_str());
    let start = whole.iter().position(|word| !polite(word))?;
    let (now, rest) = cut(&whole[start..]);
    // "Can I open the camera at night", "do not open the camera"
    let beginning = &whole[..start + now.len()];
    let raw: Vec<&str> = beginning.iter().map(|(_, raw)| *raw).collect();
    if is_question(&raw.join(" ")) || beginning.iter().any(|(word, _)| word == "not") {
        return None;
    }
    let words: Vec<&str> = now.iter().map(|(word, _)| word.as_str()).collect();
    let step = |command: &str| Plain {
        command: command.to_owned(),
        said: String::new(),
        rest: rest.clone(),
    };
    match words[..] {
        ["back"] | ["go" | "step", "back"] => return Some(step("key back")),
        ["home"]
        | ["go", "home"]
        | ["go", "to", "home"]
        | ["go", "to", "the", "home", "screen"]
        | ["go", "to", "home", "screen"]
        | ["home", "screen"] => return Some(step("key home")),
        ["scroll"] | ["scroll", "down"] | ["scroll", "down", "a", "bit" | "little"] => {
            return Some(step("scroll down"))
        }
        ["scroll", "up"] | ["scroll", "up", "a", "bit" | "little"] => {
            return Some(step("scroll up"))
        }
        ["volume", "up"]
        | ["turn", "up", "the", "volume"]
        | ["turn", "the", "volume", "up"]
        | ["turn" | "make", "it", "up" | "louder"] => return Some(step("key volume_up")),
        ["volume", "down"]
        | ["turn", "down", "the", "volume"]
        | ["turn", "the", "volume", "down"]
        | ["turn" | "make", "it", "down" | "quieter"] => return Some(step("key volume_down")),
        ["open" | "launch", ..] => {}
        _ => return None,
    }
    let mut name = &now[1..];
    while let [(word, _), tail @ ..] = name {
        if !["up", "the", "my"].contains(&word.as_str()) {
            break;
        }
        name = tail;
    }
    if let [head @ .., (word, _)] = name {
        if ["app", "application"].contains(&word.as_str()) && !head.is_empty() {
            name = head;
        }
    }
    let unclear = |(word, _): &(String, &str)| {
        const LINKS: [&str; 12] = [
            "in", "on", "with", "from", "to", "for", "of", "about", "by", "and", "a", "an",
        ];
        LINKS.contains(&word.as_str()) || ON_SCREEN.contains(&word.as_str())
    };
    if name.is_empty() || name.len() > MAX_NAME || name.iter().any(unclear) {
        return None;
    }
    // "open storage" on a settings page means the row, not an app.
    let wanted: Vec<&str> = name.iter().map(|(word, _)| word.as_str()).collect();
    let shown = |item: &Named| {
        split(&item.name)
            .iter()
            .any(|(word, _)| word.len() > 2 && wanted.contains(&word.as_str()))
    };
    if !at_home && screen.items.iter().any(shown) {
        return None;
    }
    let written: Vec<&str> = name
        .iter()
        .map(|(_, raw)| raw.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect();
    let app = written.join(" ");
    if let [head @ .., "settings" | "setting"] = &wanted[..] {
        if let Some(page) = page_of(&squeeze(&head.concat())) {
            return Some(Plain {
                command: format!("open {page}"),
                said: format!("Opened {app}."),
                rest,
            });
        }
    }
    Some(Plain {
        command: format!("open {app}"),
        said: format!("Opened {app}."),
        rest,
    })
}

/// Cut "open YouTube and search for cats" into its first step and the rest.
fn cut<'a, 'b>(all: &'a [(String, &'b str)]) -> (&'a [(String, &'b str)], Option<String>) {
    for (at, (word, raw)) in all.iter().enumerate() {
        let joins = ["and", "then"].contains(&word.as_str());
        if !joins && !raw.ends_with(',') {
            continue;
        }
        let end = if joins { at } else { at + 1 };
        let tail: Vec<&str> = all[at + 1..]
            .iter()
            .skip_while(|(word, _)| ["and", "then"].contains(&word.as_str()))
            .map(|(_, raw)| *raw)
            .collect();
        let tail = tail.join(" ");
        // "Health and Fitness" is one name.
        if end > 0 && (is_command(&tail) || is_question(&tail)) {
            return (&all[..end], Some(tail));
        }
    }
    (all, None)
}

/// "Turn on Bluetooth": which switch, and how it should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wish {
    pub on: bool,
    /// The user's word for it, first, and other names for the same thing.
    names: Vec<String>,
    /// The settings page that has it, as something to open.
    pub page: Option<&'static str>,
}

/// Switches that Android keeps on a page of its own, under all their names.
const PAGES: [(&str, &[&str]); 6] = [
    ("settings:wifi", &["wifi", "wlan"]),
    ("settings:bluetooth", &["bluetooth"]),
    (
        "settings:network",
        &["airplanemode", "flightmode", "aeroplanemode", "airplane"],
    ),
    (
        "settings:location",
        &["location", "gps", "locationservices"],
    ),
    (
        "settings:battery",
        &["batterysaver", "powersaving", "powersavingmode"],
    ),
    ("settings:display", &["darkmode", "darktheme"]),
];

/// Letters and digits only, so that "Wi-Fi" is "wifi".
fn squeeze(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn page_of(name: &str) -> Option<&'static str> {
    let page = PAGES.iter().find(|(_, names)| names.contains(&name));
    page.map(|(page, _)| *page)
}

/// Whether the whole task is to turn one thing on or off.
pub fn wish(task: &str) -> Option<Wish> {
    if is_question(task) || cut(&split(task)).1.is_some() {
        return None;
    }
    let all = split(task);
    let words: Vec<&str> = all
        .iter()
        .map(|(word, _)| word.as_str())
        .skip_while(|word| POLITE.contains(word) && *word != "not")
        .collect();
    let (on, name) = match words[..] {
        ["turn" | "switch", "on", ref name @ ..] | ["enable" | "activate", ref name @ ..] => {
            (true, name)
        }
        ["turn" | "switch", "off", ref name @ ..] | ["disable" | "deactivate", ref name @ ..] => {
            (false, name)
        }
        ["turn" | "switch", ref name @ .., "on"] => (true, name),
        ["turn" | "switch", ref name @ .., "off"] => (false, name),
        _ => return None,
    };
    let name: Vec<&str> = name
        .iter()
        .copied()
        .filter(|word| !["the", "my", "please", "now"].contains(word))
        .collect();
    let name = squeeze(&name.concat());
    if name.len() < 3 {
        return None;
    }
    let page = PAGES
        .iter()
        .find(|(_, names)| names.contains(&name.as_str()));
    let mut names = vec![name];
    if let Some((_, others)) = page {
        names.extend(others.iter().map(|other| (*other).to_owned()));
    }
    Some(Wish {
        on,
        names,
        page: page.map(|(page, _)| *page),
    })
}

impl Wish {
    /// Its switch on this screen, if there is no doubt which one that is.
    pub fn switch<'a>(&self, screen: &'a CompactScreen) -> Option<&'a Named> {
        // "Dark theme, Will turn on at night" is still the switch for the dark theme.
        let label = |item: &Named| squeeze(item.name.split(',').next().unwrap_or_default());
        let switches = || {
            screen
                .items
                .iter()
                .filter(|item| item.enabled && item.on.is_some())
        };
        let exact = |item: &&Named| self.names.contains(&label(item));
        // Settings pages like to write "Use Bluetooth".
        let close = |item: &&Named| {
            let label = label(item);
            self.names
                .iter()
                .any(|name| name.len() > 3 && label.contains(name.as_str()))
        };
        let only = |found: Vec<&'a Named>| match found[..] {
            [one] => Some(one),
            _ => None,
        };
        only(switches().filter(exact).collect())
            .or_else(|| only(switches().filter(close).collect()))
    }

    /// Whether the switch shows that this is not what the user wants.
    pub fn unmet<'a>(&self, screen: &'a CompactScreen) -> Option<&'a Named> {
        self.switch(screen).filter(|item| item.on != Some(self.on))
    }

    /// "Bluetooth is on."
    pub fn report(&self, item: &Named) -> String {
        let name = item.name.split(',').next().unwrap_or_default().trim();
        let name = name.strip_prefix("Use ").unwrap_or(name);
        format!("{name} is {}.", if self.on { "on" } else { "off" })
    }
}

#[cfg(test)]
#[path = "plain_tests.rs"]
mod tests;
