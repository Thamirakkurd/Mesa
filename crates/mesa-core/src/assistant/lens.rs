//! "Translate this to French", "summarise this page", "select text": wishes about the words
//! on the screen.
//!
//! They need no plan and no tap, so they never go to the model that works in apps. Only a
//! sentence that says nothing else counts: "translate good morning" is a question, and
//! "open Translate" is a task.

/// A language that can be asked for by name.
#[derive(Debug, PartialEq, Eq)]
pub struct Language {
    /// Its BCP 47 tag.
    pub id: &'static str,
    /// What a model understands best.
    pub name: &'static str,
    /// What its speakers call it.
    pub own: &'static str,
    /// How it is said, in small letters.
    said: &'static [&'static str],
}

const fn language(
    id: &'static str,
    name: &'static str,
    own: &'static str,
    said: &'static [&'static str],
) -> Language {
    Language {
        id,
        name,
        own,
        said,
    }
}

/// In the order in which they are offered. A longer name stands before one that it contains.
pub static LANGUAGES: [Language; 26] = [
    language("en", "English", "English", &["english"]),
    language(
        "ckb",
        "Central Kurdish (Sorani, in Arabic script)",
        "کوردی",
        &[
            "sorani kurdish",
            "kurdish sorani",
            "central kurdish",
            "sorani",
        ],
    ),
    language(
        "kmr-Arab",
        "Badini Kurdish (Northern Kurdish of Duhok, in Arabic script)",
        "بادینی",
        &["badini kurdish", "kurdish badini", "badini", "bahdini"],
    ),
    language("ar", "Arabic", "العربية", &["arabic"]),
    language("fr", "French", "Français", &["french"]),
    language("de", "German", "Deutsch", &["german"]),
    language("tr", "Turkish", "Türkçe", &["turkish"]),
    language("fa", "Persian", "فارسی", &["persian", "farsi"]),
    language("es", "Spanish", "Español", &["spanish"]),
    language(
        "kmr",
        "Northern Kurdish (Kurmanji, in Latin script)",
        "Kurmancî",
        &["kurmanji kurdish", "kurdish kurmanji", "kurmanji"],
    ),
    language("it", "Italian", "Italiano", &["italian"]),
    language("pt", "Portuguese", "Português", &["portuguese"]),
    language("ru", "Russian", "Русский", &["russian"]),
    language("uk", "Ukrainian", "Українська", &["ukrainian"]),
    language("nl", "Dutch", "Nederlands", &["dutch"]),
    language("sv", "Swedish", "Svenska", &["swedish"]),
    language("pl", "Polish", "Polski", &["polish"]),
    language("el", "Greek", "Ελληνικά", &["greek"]),
    language("he", "Hebrew", "עברית", &["hebrew"]),
    language("hi", "Hindi", "हिन्दी", &["hindi"]),
    language("ur", "Urdu", "اردو", &["urdu"]),
    language(
        "zh",
        "Simplified Chinese",
        "中文",
        &["simplified chinese", "chinese", "mandarin"],
    ),
    language("ja", "Japanese", "日本語", &["japanese"]),
    language("ko", "Korean", "한국어", &["korean"]),
    language("id", "Indonesian", "Bahasa Indonesia", &["indonesian"]),
    language("vi", "Vietnamese", "Tiếng Việt", &["vietnamese"]),
];

impl Language {
    pub fn by_id(id: &str) -> Option<&'static Self> {
        LANGUAGES.iter().find(|language| language.id == id)
    }

    /// The language of a phone that is set to `tag`, such as `ar-IQ`.
    pub fn of_phone(tag: &str) -> Option<&'static Self> {
        let main = tag.split(['-', '_']).next()?;
        Self::by_id(if main == "ku" { "ckb" } else { main })
    }

    /// What the user calls it: "Sorani Kurdish".
    pub fn label(&self) -> String {
        let words = self.said[0].split(' ').map(|word| {
            let (first, rest) = word.split_at(1);
            first.to_uppercase() + rest
        });
        words.collect::<Vec<_>>().join(" ")
    }

    /// The language that somebody calls `name`: "Sorani", "Kurdish", "کوردی".
    pub fn by_name(name: &str) -> Option<&'static Self> {
        let name = name.trim().to_lowercase();
        let own = LANGUAGES
            .iter()
            .find(|language| language.id == name || language.own.to_lowercase() == name);
        own.or_else(|| Some(Self::cut_from(&name)?.0))
    }

    /// The first language named in `text`, and the text without it.
    fn cut_from(text: &str) -> Option<(&'static Self, String)> {
        let padded = format!(" {text} ");
        let cut = |said: &str| {
            let said = format!(" {said} ");
            padded
                .contains(&said)
                .then(|| padded.replacen(&said, " ", 1))
        };
        let named = LANGUAGES.iter().find_map(|language| {
            let rest = language.said.iter().find_map(|said| cut(said))?;
            Some((language, rest))
        });
        // Most people who just say "Kurdish" here read Sorani.
        named.or_else(|| Some((Self::by_id("ckb")?, cut("kurdish")?)))
    }
}

/// What to do with the words on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    /// Without a language: the one that was used last.
    Translate(Option<&'static Language>),
    /// Take the translation away again.
    Original,
    Summarise,
    Select,
}

impl Wish {
    /// What a live voice asks for in its own words. `None`: Mesa does not know this.
    pub fn named(what: &str, language: &str) -> Option<Self> {
        let to = Language::by_name(language);
        match what.trim() {
            "translate" if to.is_some() || language.trim().is_empty() => Some(Self::Translate(to)),
            "original" => Some(Self::Original),
            "summarise" | "summarize" => Some(Self::Summarise),
            "select" => Some(Self::Select),
            _ => None,
        }
    }
}

/// These may stand in such a sentence and say nothing more about it.
const AROUND: [&str; 44] = [
    "please",
    "can",
    "could",
    "would",
    "will",
    "you",
    "i",
    "want",
    "need",
    "let",
    "me",
    "hey",
    "mesa",
    "ok",
    "okay",
    "now",
    "and",
    "just",
    "for",
    "to",
    "into",
    "in",
    "the",
    "this",
    "that",
    "it",
    "these",
    "all",
    "of",
    "on",
    "my",
    "here",
    "whole",
    "a",
    "screen",
    "page",
    "text",
    "words",
    "article",
    "paragraph",
    "paragraphs",
    "message",
    "everything",
    "post",
];

/// What `text` wants, if it wants nothing but that.
pub fn wish(text: &str) -> Option<Wish> {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect();
    let text = words.join(" ");
    let (language, rest) = match Language::cut_from(&text) {
        Some((language, rest)) => (Some(language), rest),
        None => (None, text),
    };
    let left: Vec<&str> = rest
        .split(' ')
        .filter(|word| !word.is_empty() && !AROUND.contains(word))
        .collect();
    let says = |phrases: &[&str]| phrases.contains(&left.join(" ").as_str());
    let selects = says(&["select"])
        && ["text", "words", "paragraph", "paragraphs", "article"]
            .iter()
            .any(|word| rest.split(' ').any(|said| said == *word));
    if says(&["translate", "translation"]) {
        return Some(Wish::Translate(language));
    }
    if language.is_some() {
        // "What does this say in English", "show this in German".
        let asks = says(&["what does say", "what's", "what is", "show", "read"]);
        return asks.then_some(Wish::Translate(language));
    }
    if says(&[
        "original",
        "show original",
        "stop translating",
        "stop translation",
        "hide translation",
        "remove translation",
        "turn off translation",
    ]) {
        return Some(Wish::Original);
    }
    if says(&[
        "summarize",
        "summarise",
        "summary",
        "give summary",
        "sum up",
    ]) {
        return Some(Wish::Summarise);
    }
    selects.then_some(Wish::Select)
}

/// Whether `text` wants something from an app, so that it is not about the words that are
/// marked: "send this to Azad", but not "make it shorter".
pub fn leaves_the_page(text: &str) -> bool {
    const LEAVES: [&str; 43] = [
        "open", "launch", "start", "go", "play", "pause", "resume", "scroll", "swipe", "tap",
        "press", "click", "turn", "switch", "set", "call", "close", "back", "home", "send",
        "share", "search", "google", "add", "save", "book", "buy", "order", "navigate", "take",
        "mute", "text", "message", "email", "post", "remind", "install", "download", "type",
        "enter", "paste", "put", "stop",
    ];
    let text = text.to_lowercase();
    let first = text.split(|c: char| !c.is_alphanumeric()).find(|word| {
        !word.is_empty() && !["please", "can", "could", "you", "now", "ok"].contains(word)
    });
    first.is_some_and(|first| LEAVES.contains(&first))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_voice_names_what_it_wants() {
        let to = |id| Some(Wish::Translate(Language::by_id(id)));
        for name in ["Kurdish", "sorani", "کوردی", "ckb", "Kurdish (Sorani)"] {
            assert_eq!(Wish::named("translate", name), to("ckb"), "{name}");
        }
        assert_eq!(Wish::named("translate", "French"), to("fr"));
        assert_eq!(Wish::named("translate", ""), Some(Wish::Translate(None)));
        assert_eq!(Wish::named("translate", "Klingon"), None);
        assert_eq!(Wish::named("select", ""), Some(Wish::Select));
        assert_eq!(Wish::named("sing", ""), None);
    }

    #[test]
    fn what_is_done_with_marked_words() {
        for said in [
            "Make it shorter",
            "write a reply",
            "is this true?",
            "find the date",
            "why?",
        ] {
            assert!(!leaves_the_page(said), "{said}");
        }
        for said in [
            "Send this to Azad",
            "please open the clock",
            "Search for this",
            "add it to my calendar",
        ] {
            assert!(leaves_the_page(said), "{said}");
        }
    }

    fn to(id: &str) -> Option<Wish> {
        Some(Wish::Translate(Some(Language::by_id(id).unwrap())))
    }

    #[test]
    fn a_translation_can_be_asked_for_in_many_ways() {
        for said in [
            "Translate this to French",
            "translate this page into French, please",
            "Can you translate it to french?",
            "translate the whole article in French",
            "French translation",
            "What does this say in French?",
            "Show me this in French.",
        ] {
            assert_eq!(wish(said), to("fr"), "{said}");
        }
        assert_eq!(wish("translate this"), Some(Wish::Translate(None)));
        assert_eq!(wish("Translate."), Some(Wish::Translate(None)));
    }

    #[test]
    fn kurdish_has_more_than_one_name() {
        assert_eq!(wish("translate this to Kurdish"), to("ckb"));
        assert_eq!(wish("translate this to Sorani Kurdish"), to("ckb"));
        assert_eq!(wish("translate this to Badini"), to("kmr-Arab"));
        assert_eq!(wish("translate to Kurdish Kurmanji"), to("kmr"));
    }

    #[test]
    fn other_wishes_about_the_screen() {
        assert_eq!(wish("Summarize this page"), Some(Wish::Summarise));
        assert_eq!(wish("give me a summary of this"), Some(Wish::Summarise));
        assert_eq!(wish("show the original"), Some(Wish::Original));
        assert_eq!(wish("stop translating"), Some(Wish::Original));
        assert_eq!(wish("select text"), Some(Wish::Select));
        assert_eq!(wish("let me select the words"), Some(Wish::Select));
    }

    #[test]
    fn a_task_stays_a_task() {
        for said in [
            "open translate",
            "translate good morning to French",
            "search for a French translation of hello",
            "select the first video",
            "select it",
            "set the language to French",
            "open the French article",
            "send a summary to Azad",
            "what's on the screen",
            "",
        ] {
            assert_eq!(wish(said), None, "{said}");
        }
    }

    #[test]
    fn the_phone_says_which_language_its_owner_reads() {
        let id = |tag: &str| Language::of_phone(tag).map(|language| language.id);
        assert_eq!(id("ar-IQ"), Some("ar"));
        assert_eq!(id("ku_IQ"), Some("ckb"));
        assert_eq!(id("ckb-Arab-IQ"), Some("ckb"));
        assert_eq!(id("xx"), None);
        assert_eq!(Language::by_id("ckb").unwrap().label(), "Sorani Kurdish");
        assert_eq!(Language::by_id("fr").unwrap().label(), "French");
    }
}
