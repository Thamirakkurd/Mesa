//! A service lists every model it has: new and old ones, trial versions, and names that move.
//! This puts such a list in order for people, with real names and the newest of each kind first.

/// Where a model belongs in the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shelf {
    /// The newest of its kind.
    Newest,
    /// A name that always means the newest one.
    Moving,
    Older,
    /// Made for one purpose, or without a version.
    Special,
}

/// One model as people read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedModel {
    pub id: String,
    pub name: String,
    /// A few words about it, or empty.
    pub note: &'static str,
    pub shelf: Shelf,
}

/// The first words of the names that are understood here.
const FAMILIES: [&str; 6] = ["chatgpt", "claude", "gemini", "gemma", "gpt", "o"];

/// Whether [`arrange`] knows how this service names its models. A gateway in the place of
/// one has names like `openai/gpt-6`, and they are shown as they are.
pub fn can_arrange(provider_id: &str, models: &[String]) -> bool {
    matches!(provider_id, "anthropic" | "gemini" | "openai")
        && !models.iter().any(|id| bare(id).contains('/'))
}

fn bare(id: &str) -> &str {
    id.trim().trim_start_matches("models/")
}

fn is_known(id: &str) -> bool {
    let kind = parts(id).kind;
    kind.first().is_some_and(|first| FAMILIES.contains(first))
}

/// What the id of a model says.
#[derive(Debug, Default, PartialEq, Eq)]
struct Parts<'a> {
    /// Everything but the version, such as `gemini`, `flash`, `lite`.
    kind: Vec<&'a str>,
    /// `3.5` is `[3, 5]`.
    version: Vec<u32>,
    trial: bool,
    moving: bool,
    special: bool,
}

fn parts(id: &str) -> Parts<'_> {
    let mut parts = Parts::default();
    let mut version_goes_on = false;
    let mut dated = false;
    for word in id.split('-') {
        let numbers: Option<Vec<u32>> = word.split('.').map(|part| part.parse().ok()).collect();
        // `o3`: the letter is the kind.
        let numbers = numbers.or_else(|| {
            let rest = word.strip_prefix('o').filter(|_| parts.kind.is_empty())?;
            parts.kind.push("o");
            rest.parse().ok().map(|number| vec![number])
        });
        if let Some(numbers) = numbers {
            // A date is no version, and after "preview" there is only the month of it.
            dated = dated || parts.trial || word.len() >= 4 && !word.contains('.');
            if !dated && (parts.version.is_empty() || version_goes_on) {
                parts.version.extend(numbers);
                version_goes_on = true;
            }
            continue;
        }
        version_goes_on = false;
        match word {
            "latest" => parts.moving = true,
            "preview" | "exp" | "experimental" | "beta" => parts.trial = true,
            // "Instruction tuned", as every Gemma for a chat is.
            "it" => {}
            "customtools" | "computer" | "research" => {
                parts.special = true;
                parts.kind.push(word);
            }
            "o" if parts.kind == ["o"] => {}
            _ => parts.kind.push(word),
        }
    }
    parts
}

fn capital(word: &str) -> String {
    match word {
        "gpt" => return "GPT".to_owned(),
        "chatgpt" => return "ChatGPT".to_owned(),
        "customtools" => return "custom tools".to_owned(),
        "4o" => return word.to_owned(),
        _ => {}
    }
    // `31b` is a size.
    if word.contains(|letter: char| letter.is_ascii_digit()) {
        return word.to_ascii_uppercase();
    }
    let mut letters = word.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

/// A name made from the id, for services that do not tell one.
fn name_from_id(id: &str) -> String {
    let Parts { kind, version, .. } = parts(id);
    if kind.first() == Some(&"o") {
        return id.to_owned();
    }
    let version: Vec<String> = version.iter().map(u32::to_string).collect();
    let version = version.join(".");
    let mut words: Vec<String> = kind.iter().map(|word| capital(word)).collect();
    if !version.is_empty() {
        // Claude's version stands behind the name, the others' in front of it.
        match words.first().map(String::as_str) {
            Some("Claude") => words.push(version),
            Some("GPT") => words[0] = format!("GPT-{version}"),
            _ => words.insert(1.min(words.len()), version),
        }
    }
    words.join(" ").replace("Flash Lite", "Flash-Lite")
}

fn note(id: &str, trial: bool) -> &'static str {
    match id {
        // What Google says about them (ai.google.dev/gemini-api/docs/models).
        "gemini-4-argon" => "Flagship, for hard questions",
        "gemini-3.8-flash" => "Strongest Flash model",
        "gemini-3.5-flash-lite" => "Fastest, lowest cost",
        _ if trial => "Preview",
        _ => "",
    }
}

/// The name of one model. `names` holds `(id, name)` as the service tells them.
pub fn model_name(id: &str, names: &[(String, String)]) -> String {
    let id = bare(id);
    if !is_known(id) {
        return id.to_owned();
    }
    if parts(id).moving {
        return format!("{}, newest", name_from_id(id));
    }
    let told = names.iter().find(|(known, _)| known == id);
    let told = told.and_then(|(_, name)| name.split(" Preview").next());
    match told.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => name.to_owned(),
        None => name_from_id(id),
    }
}

/// The name without its first word, for places with little room: `Gemini 3.5 Flash` is
/// `3.5 Flash`.
pub fn short_name(name: &str) -> &str {
    let short = ["Gemini ", "Claude "]
        .iter()
        .find_map(|family| name.strip_prefix(family));
    short.unwrap_or(name)
}

/// The models of one service in the order in which people look for them.
pub fn arrange(
    provider_id: &str,
    models: &[String],
    names: &[(String, String)],
) -> Vec<NamedModel> {
    let read: Vec<(&String, Parts<'_>)> = models.iter().map(|id| (id, parts(bare(id)))).collect();
    let plain = |one: &Parts<'_>| !one.moving && !one.special && !one.version.is_empty();
    let finished = || {
        let all = read.iter().map(|(_, one)| one);
        all.filter(move |one| plain(one) && !one.trial)
    };
    let mut shown: Vec<(NamedModel, &Parts<'_>)> = Vec::with_capacity(read.len());
    for (id, one) in &read {
        let same_kind = || finished().filter(|other| other.kind == one.kind);
        // The finished model is there too.
        if one.trial && plain(one) && same_kind().any(|other| other.version == one.version) {
            continue;
        }
        let family = one.kind.first();
        let of_family = || finished().filter(|other| other.kind.first() == family);
        let shelf = if !is_known(id) {
            // The user wrote it down for a reason.
            Shelf::Newest
        } else if one.moving {
            Shelf::Moving
        } else if !plain(one) {
            Shelf::Special
        } else if one.trial {
            let is_ahead = of_family().all(|other| other.version < one.version);
            if is_ahead {
                Shelf::Newest
            } else {
                Shelf::Older
            }
        } else {
            let replaced = same_kind().any(|other| other.version > one.version);
            // OpenAI renames its models with every generation, so an old kind stays the
            // newest of its name for ever.
            let left_behind = provider_id == "openai"
                && (family != Some(&"gpt")
                    || of_family().any(|other| other.version[0] > one.version[0]));
            if replaced || left_behind {
                Shelf::Older
            } else {
                Shelf::Newest
            }
        };
        let named = NamedModel {
            id: (*id).clone(),
            name: model_name(id, names),
            note: note(bare(id), one.trial),
            shelf,
        };
        shown.push((named, one));
    }
    shown.sort_by(|(a, one), (b, other)| {
        a.shelf
            .cmp(&b.shelf)
            .then_with(|| one.kind.first().cmp(&other.kind.first()))
            .then_with(|| other.version.cmp(&one.version))
            .then_with(|| a.name.cmp(&b.name))
    });
    shown.into_iter().map(|(named, _)| named).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(ids: &str) -> Vec<String> {
        ids.split_whitespace().map(str::to_owned).collect()
    }

    fn on(shown: &[NamedModel], shelf: Shelf) -> Vec<&str> {
        let here = shown.iter().filter(|model| model.shelf == shelf);
        here.map(|model| model.name.as_str()).collect()
    }

    /// What Google listed for a real key on 23 December 2026.
    const GEMINI: &str = "gemma-4-31b-it gemma-4-26b-a4b-it gemini-pro-latest gemini-helium \
        gemini-flash-lite-latest gemini-flash-latest gemini-4-neon gemini-4-hydrogen \
        gemini-4-helium gemini-4-carbon gemini-4-argon gemini-3.8-flash gemini-3.7-flash \
        gemini-3.6-flash gemini-3.5-flash-lite gemini-3.5-flash \
        gemini-3.1-pro-preview-customtools gemini-3.1-pro-preview \
        gemini-3.1-flash-lite-preview gemini-3.1-flash-lite gemini-3-flash-preview \
        gemini-2.5-computer-use-preview-10-2025";

    #[test]
    fn googles_list_is_short_and_nothing_is_lost() {
        let names = [
            ("gemma-4-31b-it", "Gemma 4 31B IT"),
            ("gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview"),
        ];
        let names = names.map(|(id, name)| (id.to_owned(), name.to_owned()));
        let shown = arrange("gemini", &list(GEMINI), &names);
        assert_eq!(
            on(&shown, Shelf::Newest),
            [
                "Gemini 4 Argon",
                "Gemini 4 Carbon",
                "Gemini 4 Helium",
                "Gemini 4 Hydrogen",
                "Gemini 4 Neon",
                "Gemini 3.8 Flash",
                "Gemini 3.5 Flash-Lite",
                "Gemma 4 26B A4B",
                "Gemma 4 31B IT",
            ]
        );
        assert_eq!(
            on(&shown, Shelf::Moving),
            [
                "Gemini Flash, newest",
                "Gemini Flash-Lite, newest",
                "Gemini Pro, newest"
            ]
        );
        assert_eq!(
            on(&shown, Shelf::Older),
            [
                "Gemini 3.7 Flash",
                "Gemini 3.6 Flash",
                "Gemini 3.5 Flash",
                "Gemini 3.1 Flash-Lite",
                "Gemini 3.1 Pro",
                "Gemini 3 Flash",
            ]
        );
        assert_eq!(
            on(&shown, Shelf::Special),
            [
                "Gemini 3.1 Pro custom tools",
                "Gemini 2.5 Computer Use",
                "Gemini Helium"
            ]
        );
        // Only the trial version of a finished model is left out.
        assert_eq!(shown.len(), 21);
        let pro = shown
            .iter()
            .find(|model| model.id == "gemini-3.1-pro-preview");
        assert_eq!(pro.map(|model| model.note), Some("Preview"));
    }

    #[test]
    fn a_trial_version_ahead_of_all_others_is_among_the_newest() {
        let shown = arrange(
            "gemini",
            &list("gemini-4-argon gemini-5-xenon-preview"),
            &[],
        );
        assert_eq!(
            on(&shown, Shelf::Newest),
            ["Gemini 5 Xenon", "Gemini 4 Argon"]
        );
    }

    #[test]
    fn claude_and_gpt_have_their_own_ways_to_name() {
        let claude = "claude-opus-5-6 claude-sonnet-5-6 claude-haiku-5-5 claude-opus-5-5 \
            claude-sonnet-5-5 claude-sonnet-4-20250514";
        let shown = arrange("anthropic", &list(claude), &[]);
        assert_eq!(
            on(&shown, Shelf::Newest),
            ["Claude Opus 5.6", "Claude Sonnet 5.6", "Claude Haiku 5.5"]
        );
        assert_eq!(
            on(&shown, Shelf::Older),
            ["Claude Opus 5.5", "Claude Sonnet 5.5", "Claude Sonnet 4"]
        );

        let gpt = "gpt-6.3-astra gpt-6.2-sol gpt-6-luna gpt-5.5 gpt-5.1-codex o3 o4-mini \
            chatgpt-4o-latest";
        let shown = arrange("openai", &list(gpt), &[]);
        assert_eq!(
            on(&shown, Shelf::Newest),
            ["GPT-6.3 Astra", "GPT-6.2 Sol", "GPT-6 Luna"]
        );
        assert_eq!(
            on(&shown, Shelf::Older),
            ["GPT-5.5", "GPT-5.1 Codex", "o4-mini", "o3"]
        );
        assert_eq!(on(&shown, Shelf::Moving), ["ChatGPT 4o, newest"]);
    }

    #[test]
    fn what_the_user_wrote_down_is_shown_as_it_is() {
        let shown = arrange("openai", &list("gpt-6.2-sol my-finetune"), &[]);
        assert_eq!(on(&shown, Shelf::Newest), ["GPT-6.2 Sol", "my-finetune"]);
        assert!(can_arrange("openai", &list("gpt-6.2-sol")));
        assert!(!can_arrange("openai", &list("openai/gpt-6.2-sol")));
        assert!(!can_arrange("custom", &list("gpt-6.2-sol")));
    }

    #[test]
    fn short_names_keep_what_tells_them_apart() {
        assert_eq!(short_name("Gemini 3.5 Flash-Lite"), "3.5 Flash-Lite");
        assert_eq!(short_name("Claude Opus 5.6"), "Opus 5.6");
        assert_eq!(short_name("GPT-6.2 Sol"), "GPT-6.2 Sol");
    }
}
