//! What Mesa reads aloud comes back through the microphone, and somebody may talk over it.
//! Android takes most of Mesa's voice out, but not all of it. Mesa knows its own words, so
//! whatever else was heard is somebody's.

/// So many words of somebody else are no mistake of the recognizer.
const SURE: usize = 2;
/// So many of Mesa's words in a row are no coincidence. "The" is in every sentence.
const OWN: usize = 3;
/// From here on, letters are the same words, heard wrongly: "Duhok" and "the hook".
const ALIKE: f32 = 0.4;
/// The same without knowing where in the text they may stand.
const ALIKE_ANYWHERE: f32 = 0.62;

/// The user's part of what was heard while Mesa was reading `said` aloud, if there is any.
pub fn over(heard: &str, said: &str) -> Option<String> {
    use mesa_core::assistant::compact::{is_command, is_question};

    let letters = said.chars().filter(|c| c.is_alphabetic());
    let (total, latin) = letters.fold((0, 0), |(all, latin), c| {
        (all + 1, latin + usize::from(c.is_ascii()))
    });
    // The recognizer knows English only. Of other words it makes something new.
    if latin * 10 < total * 9 {
        return None;
    }
    let words: Vec<&str> = heard.split_whitespace().collect();
    let mine: Vec<String> = said.split_whitespace().map(plain).collect();
    // A spoken number has no letters to match. And a short fragment may
    // glue an article to a word, particularly with a different voice language.
    // Keep clear requests. The caller also checks explicit control words.
    let fused = words.len() == SURE
        && words.iter().any(|word| {
            let heard = plain(word);
            mine.iter().any(|word| {
                word.chars().count() >= 4
                    && heard.len() > word.len()
                    && (heard.ends_with(word) || heard.starts_with(word))
            })
        });
    if (total == 0 || fused) && !is_command(heard) && !is_question(heard) {
        return None;
    }
    let place = places(&words, &mine);
    let runs = runs(&place);
    let first = runs.iter().position(|run| {
        place[run.0].is_none() && run.1 - run.0 >= SURE && {
            let before = run.0.checked_sub(1).and_then(|at| place[at]);
            let after = place.get(run.1).copied().flatten();
            !is_misheard(&words[run.0..run.1], &mine, before, after)
        }
    })?;
    // Single words of a sentence also stand in the text by chance.
    let by_chance = |run: &&(usize, usize)| place[run.0].is_some() && run.1 - run.0 < OWN;
    let before = runs[..first].iter().rev().take_while(by_chance).last();
    let from = before.unwrap_or(&runs[first]).0;
    // Mesa may have gone on speaking after the user.
    let last = runs.last().filter(|run| run.0 >= runs[first].1);
    let to = match last {
        Some(run) if place[run.0].is_some() && run.1 - run.0 >= OWN => run.0,
        _ => words.len(),
    };
    Some(words[from..to].join(" "))
}

/// Whether `said` has these words in it, so that they may be Mesa's.
pub fn says(said: &str, words: &str) -> bool {
    let all = |text: &str| text.split_whitespace().map(plain).collect::<Vec<_>>();
    let (said, words) = (all(said), all(words));
    said.windows(words.len().max(1)).any(|some| some == words)
}

/// Only what matters for the ear.
fn plain(word: &str) -> String {
    let letters = word.chars().filter(|c| c.is_alphanumeric());
    letters.flat_map(char::to_lowercase).collect()
}

/// For each heard word, where it stands in the text. The order is the same in both.
fn places(heard: &[&str], mine: &[String]) -> Vec<Option<usize>> {
    let heard: Vec<String> = heard.iter().map(|word| plain(word)).collect();
    let wide = mine.len() + 1;
    // The most words that fit from here on.
    let mut best = vec![0u16; (heard.len() + 1) * wide];
    let same = |h: usize, m: usize| !heard[h].is_empty() && heard[h] == mine[m];
    for h in (0..heard.len()).rev() {
        for m in (0..mine.len()).rev() {
            let skip = best[(h + 1) * wide + m].max(best[h * wide + m + 1]);
            let take = u16::from(same(h, m)) + best[(h + 1) * wide + m + 1];
            best[h * wide + m] = if same(h, m) { skip.max(take) } else { skip };
        }
    }
    let mut place = vec![None; heard.len()];
    let (mut h, mut m) = (0, 0);
    while h < heard.len() && m < mine.len() {
        if same(h, m) && best[h * wide + m] == best[(h + 1) * wide + m + 1] + 1 {
            place[h] = Some(m);
            (h, m) = (h + 1, m + 1);
        } else if best[(h + 1) * wide + m] >= best[h * wide + m + 1] {
            h += 1;
        } else {
            m += 1;
        }
    }
    place
}

/// From where to where the words are somebody else's, or follow each other in the text.
fn runs(place: &[Option<usize>]) -> Vec<(usize, usize)> {
    /// One word may be missing.
    const NEXT: usize = 2;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for at in 0..place.len() {
        let goes_on = at > 0
            && match (place[at - 1], place[at]) {
                (None, None) => true,
                (Some(before), Some(now)) => now - before <= NEXT,
                _ => false,
            };
        match runs.last_mut() {
            Some(run) if goes_on => run.1 = at + 1,
            _ => runs.push((at, at + 1)),
        }
    }
    runs
}

/// Whether Mesa's own words between two places could sound like this.
fn is_misheard(
    words: &[&str],
    mine: &[String],
    before: Option<usize>,
    after: Option<usize>,
) -> bool {
    /// The recognizer splits and joins words.
    const MORE: usize = 3;
    let run: Vec<char> = words
        .iter()
        .flat_map(|word| plain(word).chars().collect::<Vec<_>>())
        .collect();
    let reach = words.len() + MORE;
    let (from, to, alike) = match (before, after) {
        (None, None) => (0, mine.len(), ALIKE_ANYWHERE),
        (Some(before), None) => (before + 1, before + 1 + reach, ALIKE),
        (None, Some(after)) => (after.saturating_sub(reach), after, ALIKE),
        (Some(before), Some(after)) => (before + 1, after.min(before + 1 + 2 * reach), ALIKE),
    };
    let text: Vec<char> = mine[from..to.min(mine.len()).max(from)]
        .iter()
        .flat_map(|word| word.chars())
        .collect();
    likeness(&run, &text) >= alike
}

/// How much of `run` some part of `text` has in common with it: 1 is all of it.
fn likeness(run: &[char], text: &[char]) -> f32 {
    // Where in the text it begins costs nothing.
    let mut row = vec![0usize; text.len() + 1];
    for (at, letter) in run.iter().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], at + 1);
        for (t, other) in text.iter().enumerate() {
            let change = corner + usize::from(letter != other);
            corner = row[t + 1];
            row[t + 1] = change.min(corner + 1).min(row[t] + 1);
        }
    }
    let wrong = row.into_iter().min().unwrap_or(run.len());
    1.0 - wrong as f32 / run.len().max(1) as f32
}

#[cfg(test)]
mod tests {
    use super::{over, says};

    const SAID: &str = "The weather in Duhok is sunny today, with 14 degrees in the afternoon. \
        Tomorrow it rains from the morning on, so take an umbrella with you.";

    #[test]
    fn its_own_words_are_nobody() {
        for heard in [
            "",
            "the weather in Duhok is sunny today",
            "the weather in the hook is sunny today with fourteen degrees",
            "weather in do hook is sunny to day",
            "tomorrow it rains from the morning on so take an um brella with you",
            "so take on umbrella",
            "the hook is honey today",
            "rains",
        ] {
            assert_eq!(over(heard, SAID), None, "{heard}");
        }
    }

    #[test]
    fn words_of_the_user_are_found_in_between() {
        for (heard, user) in [
            ("open YouTube", "open YouTube"),
            (
                "The weather in Duhok is sunny. Open YouTube please.",
                "Open YouTube please.",
            ),
            ("the weather in Duhok what about Erbil", "what about Erbil"),
            (
                "weather in Duhok is sunny play some music today with 14 degrees",
                "play some music",
            ),
            ("the next one please open it", "the next one please open it"),
            (
                "okay and call my brother then",
                "okay and call my brother then",
            ),
            (
                "what about the weather tomorrow",
                "what about the weather tomorrow",
            ),
        ] {
            assert_eq!(over(heard, SAID).as_deref(), Some(user), "{heard}");
        }
    }

    #[test]
    fn short_playback_fragments_are_not_new_tasks() {
        assert_eq!(over("Do us there?", "12"), None);
        assert_eq!(over("Claudus Zatask.", "The task is finished."), None);
        assert_eq!(over("Open Clock", "12").as_deref(), Some("Open Clock"));
        assert_eq!(over("What now?", "12").as_deref(), Some("What now?"));
    }

    #[test]
    fn a_short_order_may_be_its_own_word() {
        assert!(says("Press pause, then wait.", "Wait."));
        assert!(!says(SAID, "Wait."));
        assert!(!says("", "Wait."));
    }

    #[test]
    fn what_the_recognizer_makes_of_other_languages_is_nothing() {
        assert_eq!(over("a wish call open it", "ئاو و هەوا لە دهۆک خۆشە"), None);
    }
}
