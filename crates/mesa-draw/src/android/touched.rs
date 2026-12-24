//! What the user has touched so far. An app made with views starts again when its code has
//! changed: it is touched again in the same way, and so it stands on the page where it was.

use super::views::view_of;
use super::Phone;

/// More than so many touches are not done again.
const MOST: usize = 300;
/// How long the app may move after a touch.
const REST_MS: u64 = 1000;

#[derive(Default)]
pub struct Touched {
    all: Vec<Touch>,
    /// How many of them led to the page that is shown now.
    done: usize,
    /// The clock of the app is ahead by so much, because it was touched again.
    ahead_ms: u64,
    page: String,
}

#[derive(Clone)]
struct Touch {
    number: usize,
    mark: String,
    /// How many things could be touched on that page.
    count: usize,
    is_typed: bool,
    value: String,
}

/// The things of a page that can be touched: their numbers, and how they look from outside.
fn marks(page: &str) -> Vec<(usize, String, bool)> {
    let mut all = Vec::new();
    for (at, _) in page.match_indices("data-on-") {
        let rest = &page[at + 8..];
        let Some((event, rest)) = rest.split_once("=\"") else {
            continue;
        };
        let Some(number) = rest.split('"').next().and_then(|number| number.parse().ok()) else {
            continue;
        };
        let (tag, after) = rest.split_once('>').unwrap_or((rest, ""));
        let label = tag.split_once("aria-label=\"").and_then(|(_, label)| label.split('"').next());
        let mark = label.map_or_else(|| words_of(after), str::to_owned);
        all.push((number, format!("{event} {mark}"), event == "input"));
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
        if self.is_made_of_views() {
            self.touched.page.clone_from(&page);
        }
        page
    }

    pub fn act(&mut self, numbers: &[usize], value: &str) {
        self.remember(numbers.first().copied(), value);
        self.run.act(numbers, value);
    }

    /// Apps made with Compose keep what they know by themselves.
    fn is_made_of_views(&self) -> bool {
        self.run.ui.root.as_ref().is_some_and(|root| view_of(root).is_some())
    }

    fn remember(&mut self, number: Option<usize>, value: &str) {
        let marks = marks(&self.touched.page);
        let found = marks.iter().find(|(one, ..)| Some(*one) == number);
        let Some((number, mark, is_typed)) = found.cloned() else {
            return;
        };
        let touched = &mut self.touched;
        touched.all.truncate(touched.done);
        // Of a word that is typed only the last letter counts.
        let goes_on = |last: &&mut Touch| last.is_typed && is_typed && last.mark == mark;
        if let Some(last) = touched.all.last_mut().filter(goes_on) {
            value.clone_into(&mut last.value);
            return;
        }
        let count = marks.len();
        let value = value.to_owned();
        touched.all.push(Touch { number, mark, count, is_typed, value });
        touched.done = touched.all.len();
    }

    /// After a new start: go to the page where the app was before.
    pub fn touch_again(&mut self) {
        let all = std::mem::take(&mut self.touched.all);
        self.touched.done = 0;
        if self.is_made_of_views() && all.len() <= MOST {
            for touch in &all {
                self.page();
                let marks = marks(&self.touched.page);
                let same = marks.iter().filter(|(_, mark, _)| *mark == touch.mark);
                let near = same.min_by_key(|(number, ..)| number.abs_diff(touch.number));
                let number = match near {
                    Some((number, ..)) => *number,
                    // It is called something else now.
                    None if marks.len() == touch.count => touch.number,
                    None => break,
                };
                self.run.act(&[number], &touch.value);
                self.run.clock += REST_MS;
                self.touched.ahead_ms += REST_MS;
                self.touched.done += 1;
            }
        }
        self.touched.all = all;
    }
}
