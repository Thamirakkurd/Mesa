//! "Scroll down a little bit", "scroll up again", "more": which way, how far and how often.
//!
//! A model that is asked after every movement whether something is left to do finds that
//! there always is. How much was meant is in the words, so it is decided here.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Down,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Far {
    /// "A little bit": a few lines, without a swing.
    Little,
    /// Most of a screen, so many times.
    Pages(u32),
    /// "To the bottom", "keep scrolling": until the page ends or the user says stop.
    On,
}

/// A task that only scrolls. In words, it is a task again: "scroll up a little".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll {
    pub way: Way,
    pub far: Far,
}

/// Most pages for one wish such as "scroll down five times".
const MAX_PAGES: u32 = 10;

/// These may stand in such a wish and say nothing about it.
const AROUND: [&str; 50] = [
    "please", "can", "could", "would", "will", "you", "i", "want", "need", "like", "to", "i'd",
    "let's", "just", "now", "hey", "ok", "okay", "and", "then", "do", "uh", "um", "uhm", "hm",
    "hmm", "ah", "oh", "the", "it", "this", "page", "screen", "for", "me", "on", "yes", "yeah",
    "no", "but", "so", "go", "move", "a", "back", "mesa", "time", "times", "of", "slowly",
];
const LITTLE: [&str; 5] = ["little", "bit", "slightly", "small", "tiny"];
const MORE: [&str; 4] = ["more", "again", "further", "another"];
const GOES_ON: [&str; 7] = ["keep", "continue", "all", "way", "end", "bottom", "top"];

/// What the task wants, if it wants nothing but that. `last` is the way of the task before
/// this one, which "more" is about.
pub fn wish(task: &str, last: Option<Way>) -> Option<Scroll> {
    let task = task.to_lowercase();
    // "Until I say stop" is no wish to stop.
    let (task, until) = match task.split_once(" until i ") {
        Some((task, end)) if end.contains("stop") => (task, true),
        _ => (task.as_str(), false),
    };
    let words: Vec<&str> = task
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .collect();
    let (mut scrolls, mut little, mut goes_on) = (false, false, until);
    let (mut way, mut more, mut count) = (None, 0, None);
    for word in &words {
        match *word {
            // Recognizers also hear "scroller" and "scrolled".
            word if word.starts_with("scroll") => scrolls = true,
            // What was said last counts: "down, no, up".
            "down" | "bottom" => way = Some(Way::Down),
            "up" | "top" => way = Some(Way::Up),
            _ => {}
        }
        if let Some(number) = number(word) {
            count = Some(number);
        } else if MORE.contains(word) {
            more += 1;
        } else {
            little |= LITTLE.contains(word);
            goes_on |= GOES_ON.contains(word);
            let known = word.starts_with("scroll")
                || ["down", "up"].contains(word)
                || LITTLE.contains(word)
                || GOES_ON.contains(word)
                || AROUND.contains(word);
            if !known {
                return None;
            }
        }
    }
    // "More" and "down" alone go on with what was just done. "The bottom" is no wish.
    let follows = last.is_some() && (more > 0 || way.is_some());
    let moves = way.is_some() && ["go", "move"].iter().any(|word| words.contains(word));
    let names_way = words.iter().any(|word| ["up", "down"].contains(word)) || goes_on;
    if !(scrolls || follows || (moves && names_way)) {
        return None;
    }
    let far = if goes_on {
        Far::On
    } else if little {
        Far::Little
    } else {
        Far::Pages(count.unwrap_or(more).clamp(1, MAX_PAGES))
    };
    Some(Scroll {
        way: way.or(last).unwrap_or(Way::Down),
        far,
    })
}

fn number(word: &str) -> Option<u32> {
    const NAMES: [&str; 11] = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    match word {
        "once" => return Some(1),
        "twice" => return Some(2),
        _ => {}
    }
    let named = NAMES.iter().position(|name| *name == word);
    word.parse().ok().or(named.map(|at| at as u32))
}

impl Way {
    pub fn name(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Up => "up",
        }
    }
}

impl fmt::Display for Scroll {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "scroll {}", self.way.name())?;
        match self.far {
            Far::Little => f.write_str(" a little"),
            Far::Pages(1) => Ok(()),
            Far::Pages(pages) => write!(f, " {pages} times"),
            Far::On => write!(
                f,
                " to the {}",
                match self.way {
                    Way::Down => "bottom",
                    Way::Up => "top",
                }
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meant(task: &str, last: Option<Way>) -> String {
        wish(task, last).map_or_else(String::new, |wish| wish.to_string())
    }

    #[test]
    fn how_much_was_meant_is_in_the_words() {
        for (task, expected) in [
            ("Scroll down.", "scroll down"),
            ("scroll", "scroll down"),
            ("Scroll down a little bit", "scroll down a little"),
            ("Can you please scroll up slightly?", "scroll up a little"),
            ("Okay, scroll up again", "scroll up"),
            ("scroll back up", "scroll up"),
            ("More more scroll scroll up", "scroll up 2 times"),
            ("scroll down three times", "scroll down 3 times"),
            ("scroll down twice", "scroll down 2 times"),
            ("scroll down 200 times", "scroll down 10 times"),
            ("go down a bit", "scroll down a little"),
            ("scroll to the bottom", "scroll down to the bottom"),
            ("scroll all the way up", "scroll up to the top"),
            ("go to the top of the page", "scroll up to the top"),
            ("go to the top", "scroll up to the top"),
            ("keep scrolling", "scroll down to the bottom"),
            ("scroll up until I say stop", "scroll up to the top"),
        ] {
            assert_eq!(meant(task, None), expected, "{task}");
        }
    }

    #[test]
    fn more_goes_on_with_what_was_just_done() {
        let up = Some(Way::Up);
        assert_eq!(meant("more", up), "scroll up");
        assert_eq!(meant("a little more", up), "scroll up a little");
        assert_eq!(meant("again", Some(Way::Down)), "scroll down");
        assert_eq!(meant("down", up), "scroll down");
        assert_eq!(meant("Uh more more scroller more", up), "scroll up 3 times");
        for task in ["more", "again", "up", "a little more", "okay", "yes please"] {
            assert_eq!(meant(task, None), "", "{task}");
        }
        assert_eq!(meant("okay", up), "");
    }

    #[test]
    fn anything_else_is_for_the_model() {
        for task in [
            "scroll down to the comments",
            "scroll down and open the first video",
            "stop scrolling",
            "don't scroll",
            "find more videos",
            "turn the volume up",
            "go home",
            "go back",
            "sign up",
            "scroll left",
        ] {
            assert_eq!(meant(task, Some(Way::Down)), "", "{task}");
        }
    }

    #[test]
    fn in_words_it_means_the_same_again() {
        for way in [Way::Down, Way::Up] {
            for far in [Far::Little, Far::Pages(1), Far::Pages(4), Far::On] {
                let wanted = Scroll { way, far };
                assert_eq!(wish(&wanted.to_string(), None), Some(wanted));
            }
        }
    }
}
