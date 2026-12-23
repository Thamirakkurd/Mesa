//! The words on the screen, as Mesa's helper on the phone reports them.

use serde::{Deserialize, Serialize};

/// Left, top, right and bottom on the screen.
pub type Sides = [i32; 4];

/// One paragraph, title or label.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Block {
    #[serde(rename = "t")]
    pub text: String,
    /// Where its letters are.
    #[serde(rename = "b")]
    pub words: Sides,
    /// The room its app gives it, which can be larger.
    #[serde(rename = "v")]
    pub view: Sides,
    /// The height of a line, or 0 when it is not known.
    #[serde(rename = "h")]
    pub line: i32,
    /// How many lines can be seen, or 0 when that is not known.
    #[serde(rename = "n")]
    pub lines: i32,
    /// The size of its letters, or 0 when it is not known.
    #[serde(rename = "s")]
    pub size: i32,
    /// Its end cannot be seen.
    pub cut: bool,
    /// Its beginning cannot be seen.
    pub begun: bool,
    /// It is a button, and only the place of the button is known.
    #[serde(rename = "btn")]
    pub button: bool,
    /// The sides of every letter, one after the other. All are 0 for a hidden one.
    #[serde(rename = "c", skip_serializing_if = "Vec::is_empty")]
    pub letters: Vec<i32>,
}

/// Everything that can be read at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Page {
    #[serde(rename = "pkg")]
    pub app: String,
    #[serde(rename = "w")]
    pub width: i32,
    #[serde(rename = "h")]
    pub height: i32,
    pub blocks: Vec<Block>,
    /// What comes into view when the user scrolls on, if the app tells.
    pub ahead: Vec<String>,
}

impl Page {
    pub fn parse(json: &str) -> Result<Self, String> {
        serde_json::from_str(json).map_err(|err| format!("unreadable screen: {err}"))
    }

    /// The page as plain text for a model, at most `longest` characters.
    pub fn as_text(&self, longest: usize) -> String {
        let mut all = String::new();
        let lines = self.blocks.iter().map(|block| block.text.as_str());
        for text in lines.chain(self.ahead.iter().map(String::as_str)) {
            if all.chars().count() + text.chars().count() > longest {
                break;
            }
            all.push_str(text.trim());
            all.push('\n');
        }
        all
    }
}

/// Whether there is something to translate in it: more than a sign, a number or an address.
pub fn is_words(text: &str) -> bool {
    let text = text.trim();
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let one_word = !text.contains(char::is_whitespace);
    let address = one_word
        && (text.starts_with(['@', '#'])
            || text.contains("://")
            || text.contains('/')
            || text.contains('@')
            || text.trim_end_matches('.').contains('.'));
    // One sign is a whole word in Chinese and Japanese.
    let wide = text.chars().any(|c| ('\u{3040}'..='\u{9fff}').contains(&c));
    !address && (letters >= 2 || (letters == 1 && wide)) && letters * 3 >= text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_read_with_the_places_of_its_words() {
        let page = Page::parse(
            r#"{"v":3,"pkg":"com.news","act":"com.news/.Read","w":1080,"h":2400,
                "blocks":[{"t":"Old bridge","b":[60,300,900,380],"v":[60,300,1020,380],"h":80,"n":1},
                          {"t":"After two years","b":[60,400,1000,600],"v":[60,400,1020,600],"s":44,"cut":true}],
                "ahead":["Workers replaced 340 stones"]}"#,
        )
        .unwrap();
        assert_eq!(page.app, "com.news");
        assert_eq!(page.blocks[0].line, 80);
        assert!(page.blocks[1].cut);
        assert_eq!(page.blocks[1].size, 44);
        assert_eq!(
            page.as_text(200),
            "Old bridge\nAfter two years\nWorkers replaced 340 stones\n"
        );
        assert_eq!(page.as_text(12), "Old bridge\n");
    }

    #[test]
    fn numbers_and_addresses_are_no_words() {
        for text in [
            "12:45",
            "82 %",
            "@azad",
            "#news",
            "bbc.com/news",
            "a",
            "4.7k",
            "…",
        ] {
            assert!(!is_words(text), "{text}");
        }
        for text in [
            "OK",
            "Reply",
            "2 comments",
            "سڵاو",
            "新",
            "Hello.",
            "It opens.",
        ] {
            assert!(is_words(text), "{text}");
        }
    }
}
