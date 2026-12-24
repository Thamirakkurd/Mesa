//! What the user has touched so far. When the code has changed the app starts again: it is
//! touched again in the same way, and so it stands on the page where it was.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::Phone;

/// More than so many touches are not done again.
const MOST: usize = 200;
/// How long the app may move after a touch.
const REST_MS: u64 = 1000;

#[derive(Default)]
pub struct Touched {
    all: Vec<Touch>,
    /// How many of them led to the page that is shown now.
    done: usize,
    /// The clock of the app is ahead by so much, because it was touched again.
    ahead_ms: u64,
    /// The page that is shown.
    page: String,
}

struct Touch {
    /// Which page it was, as a number: what looks the same is the same.
    page: u64,
    /// What lay there, the innermost first. Nothing: it was the phone's button to go back.
    on: Vec<Thing>,
    value: String,
}

/// Something that can be touched.
#[derive(Clone)]
struct Thing {
    number: usize,
    /// How it looks from outside: the event and its first words.
    mark: String,
    /// How many things could be touched on that page.
    count: usize,
    more: More,
}

/// What another touch of the same thing means.
#[derive(Clone, Copy, PartialEq)]
enum More {
    New,
    /// Only the last one counts: a word that is typed, a page that is swiped to.
    Instead,
    /// A finger that goes on.
    Further,
}

/// The things of a page that can be touched.
fn things(page: &str) -> Vec<Thing> {
    let mut all = Vec::new();
    for (at, name) in page.match_indices("data-on-") {
        let Some((event, rest)) = page[at + name.len()..].split_once("=\"") else {
            continue;
        };
        let number = rest
            .split('"')
            .next()
            .and_then(|number| number.parse().ok());
        let Some(number) = number else {
            continue;
        };
        let (tag, after) = rest.split_once('>').unwrap_or((rest, ""));
        let label = tag
            .split_once("aria-label=\"")
            .and_then(|(_, label)| label.split('"').next());
        let words = label.map_or_else(|| words_of(after), str::to_owned);
        all.push(Thing {
            number,
            mark: format!("{event} {words}"),
            count: 0,
            more: match event {
                "change" if tag.contains("data-pull=") => More::Further,
                "input" | "change" => More::Instead,
                _ => More::New,
            },
        });
    }
    let count = all.len();
    for thing in &mut all {
        thing.count = count;
    }
    all
}

/// The first words of a page.
fn words_of(page: &str) -> String {
    let mut is_tag = false;
    let letters = page.chars().take(1500).filter(|letter| {
        let was_tag = is_tag;
        is_tag = (is_tag || *letter == '<') && *letter != '>';
        !is_tag && !was_tag
    });
    letters.take(24).collect()
}

impl Phone {
    pub fn set_time(&mut self, ms: u64) {
        self.run.clock = ms + self.touched.ahead_ms;
    }

    pub fn next_due(&self) -> Option<u64> {
        let due = self.run.next_due()?;
        Some(due.saturating_sub(self.touched.ahead_ms))
    }

    pub fn page(&mut self) -> String {
        let page = self.run.page();
        self.touched.page.clone_from(&page);
        page
    }

    pub fn act(&mut self, numbers: &[usize], value: &str) {
        let all = things(&self.touched.page);
        let of = |number: &usize| all.iter().find(|one| one.number == *number).cloned();
        let on: Vec<Thing> = numbers.iter().filter_map(of).collect();
        if !on.is_empty() {
            self.remember(on, value);
        }
        self.run.act(numbers, value);
    }

    pub fn go_back(&mut self) -> bool {
        let page = self.page_number();
        let went = self.run.go_back();
        if went {
            self.touched.add(Touch {
                page,
                on: Vec::new(),
                value: String::new(),
            });
        }
        went
    }

    /// The page that is shown, and what the app wrote down, as one number.
    fn page_number(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.touched.page.hash(&mut hasher);
        let mut kept: Vec<_> = self.run.kept.iter().collect();
        kept.sort_by_key(|(name, _)| *name);
        for (name, all) in kept {
            (name, all.shown()).hash(&mut hasher);
        }
        hasher.finish()
    }

    fn remember(&mut self, on: Vec<Thing>, value: &str) {
        let done = self.touched.done;
        self.touched.all.truncate(done);
        let last = self.touched.all.last_mut();
        if let (Some(last), Some(first)) = (last, on.first()) {
            if last.on.first().is_some_and(|one| one.mark == first.mark) {
                match first.more {
                    More::New => {}
                    More::Instead => {
                        value.clone_into(&mut last.value);
                        return;
                    }
                    More::Further => {
                        let far = |one: &str| one.parse().unwrap_or(0.0);
                        let (before, now): (f64, f64) = (far(&last.value), far(value));
                        // The other way is another movement.
                        if before * now >= 0.0 {
                            last.value = (before + now).to_string();
                            return;
                        }
                    }
                }
            }
        }
        let page = self.page_number();
        self.touched.add(Touch {
            page,
            on,
            value: value.to_owned(),
        });
    }

    /// After a new start: go to the page where the app was before.
    pub fn touch_again(&mut self) {
        let mut all = std::mem::take(&mut self.touched.all);
        self.touched.done = 0;
        let few = all.len() <= MOST;
        for touch in all.iter_mut().take_while(|_| few) {
            self.page();
            touch.page = self.page_number();
            let page = &self.touched.page;
            let numbers: Option<Vec<usize>> = touch.on.iter().map(|one| one.now_on(page)).collect();
            match numbers {
                None => break,
                Some(numbers) if numbers.is_empty() => {
                    self.run.go_back();
                }
                Some(numbers) => self.run.act(&numbers, &touch.value),
            }
            self.run.clock += REST_MS;
            self.touched.ahead_ms += REST_MS;
            self.touched.done += 1;
        }
        self.touched.all = all;
    }
}

impl Touched {
    fn add(&mut self, touch: Touch) {
        // Those that a change of the code has made impossible end here.
        self.all.truncate(self.done);
        // Whoever is on a page again needs nothing of what was in between.
        if let Some(at) = self.all.iter().position(|one| one.page == touch.page) {
            self.all.truncate(at);
        }
        self.all.push(touch);
        self.done = self.all.len();
    }
}

impl Thing {
    /// Its number on this page.
    fn now_on(&self, page: &str) -> Option<usize> {
        let all = things(page);
        let same = all.iter().filter(|one| one.mark == self.mark);
        match same.min_by_key(|one| one.number.abs_diff(self.number)) {
            Some(one) => Some(one.number),
            // It is called something else now.
            None => (all.len() == self.count).then_some(self.number),
        }
    }
}
