//! Finds the code of a page by the words that can be read on it.

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};

use mesa_proto::DraftCode;

use crate::util::newest::is_made;

/// Files in which people write what a page shows.
const CODE: [&str; 24] = [
    "kt", "java", "dart", "swift", "rs", "tsx", "jsx", "ts", "js", "mjs", "vue", "svelte", "astro",
    "html", "xml", "py", "php", "rb", "md", "mdx", "erb", "twig", "j2", "cs",
];
/// Files that only hold words. The code names them by a key.
const LISTS: [&str; 6] = ["json", "arb", "yml", "yaml", "properties", "po"];
const MOST_FILES: usize = 6_000;
const LARGEST: u64 = 400_000;
const DEEPEST: usize = 14;
/// Words that stand this close to each other belong to one piece.
const NEAR: usize = 14;
const BEFORE: usize = 3;
const AFTER: usize = 9;
const MOST_PIECES: usize = 8;

struct File {
    path: String,
    text: String,
    is_list: bool,
}

/// The pieces of code below `root` that show these words, the likeliest first.
pub fn pieces(root: &Path, words: &str) -> Vec<DraftCode> {
    let words: Vec<&str> = words
        .lines()
        .map(str::trim)
        .filter(|word| word.chars().count() > 2 && word.chars().any(char::is_alphabetic))
        .collect();
    let mut files = Vec::new();
    read(root, root, 0, &mut files);
    // Words in a list of translations lead to their key, and that leads to the code.
    let signs = words.iter().flat_map(|word| {
        let keys = files.iter().filter_map(|file| key_of(file, word));
        let keys = keys.map(|key| (*word, key));
        std::iter::once((*word, (*word).to_owned())).chain(keys)
    });
    let mut signs: Vec<(&str, String)> = signs.collect();
    signs.sort();
    signs.dedup();
    let mut found: Vec<(usize, Vec<DraftCode>)> = files
        .iter()
        .filter(|file| !file.is_list && !is_text_list(file))
        .map(|file| in_file(file, &signs))
        .filter(|(count, _)| *count > 0)
        .collect();
    found.sort_by_key(|(count, _)| Reverse(*count));
    let all = found.into_iter().flat_map(|(_, pieces)| pieces);
    all.take(MOST_PIECES).collect()
}

fn read(root: &Path, dir: &Path, deep: usize, files: &mut Vec<File>) {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut below: Vec<PathBuf> = entries.map(|entry| entry.path()).collect();
    below.sort();
    for path in below {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let Ok(about) = fs::symlink_metadata(&path) else {
            continue;
        };
        if name.starts_with('.') || files.len() >= MOST_FILES {
            continue;
        }
        if about.is_dir() {
            // Words in tests are not on the page.
            let is_test = matches!(&*name, "test" | "tests" | "androidTest" | "__tests__");
            if deep < DEEPEST && !is_made(&name) && !is_test {
                read(root, &path, deep + 1, files);
            }
            continue;
        }
        let end = name.rsplit('.').next().unwrap_or("");
        let is_list = LISTS.contains(&end);
        if (is_list || CODE.contains(&end)) && about.len() <= LARGEST {
            if let Ok(text) = fs::read_to_string(&path) {
                let path = path.strip_prefix(root).unwrap_or(&path);
                files.push(File {
                    path: path.to_string_lossy().into_owned(),
                    text,
                    is_list,
                });
            }
        }
    }
}

/// Android's list of words, which is written like its code.
fn is_text_list(file: &File) -> bool {
    file.path.contains("/values") && file.path.ends_with(".xml")
}

/// The key under which a list has exactly this word.
fn key_of(file: &File, word: &str) -> Option<String> {
    if is_text_list(file) {
        // <string name="settings">Settings</string>
        let line = file
            .text
            .lines()
            .find(|line| line.contains(&format!(">{word}</string>")))?;
        let key = line.split_once("name=\"")?.1.split('"').next()?;
        return Some(format!("string.{key}")).filter(|_| !key.is_empty());
    }
    if !file.is_list || word.chars().count() < 3 {
        return None;
    }
    let line = file.text.lines().find(|line| {
        let value = line.trim().trim_end_matches(',');
        let value = value.split_once([':', '=']).map_or("", |(_, value)| value);
        value.trim().trim_matches(['"', '\'']) == word
    })?;
    let key = line.split([':', '=']).next()?;
    let key = key.trim().trim_matches(['"', '\'']);
    // A short key would be found everywhere.
    let is_name = key
        .chars()
        .all(|c| c.is_alphanumeric() || "._-".contains(c));
    (is_name && key.len() > 3).then(|| key.to_owned())
}

/// How many of the words a file shows, and where.
fn in_file(file: &File, signs: &[(&str, String)]) -> (usize, Vec<DraftCode>) {
    let lines: Vec<&str> = file.text.lines().collect();
    let mut hits: Vec<(usize, &str)> = Vec::new();
    for (word, sign) in signs {
        let sign_in_xml = sign.replacen("string.", "@string/", 1);
        let at = lines.iter().position(|line| {
            let is_comment =
                line.trim_start().starts_with("//") || line.trim_start().starts_with('*');
            !is_comment && (has_word(line, sign) || has_word(line, &sign_in_xml))
        });
        if let Some(at) = at {
            if !hits.iter().any(|(_, known)| known == word) {
                hits.push((at, word));
            }
        }
    }
    let count = hits.len();
    hits.sort();
    let mut pieces: Vec<(usize, usize, Vec<&str>)> = Vec::new();
    for (at, word) in hits {
        match pieces.last_mut() {
            Some((_, last, words)) if at <= *last + NEAR => {
                *last = at;
                words.push(word);
            }
            _ => pieces.push((at, at, vec![word])),
        }
    }
    let pieces = pieces.into_iter().map(|(first, last, words)| {
        let from = first.saturating_sub(BEFORE);
        let to = (last + AFTER).min(lines.len());
        DraftCode {
            name: words.into_iter().take(3).collect::<Vec<_>>().join(", "),
            path: file.path.clone(),
            from: from as u32 + 1,
            text: lines[from..to].join("\n"),
        }
    });
    (count, pieces.collect())
}

/// Whether a line has this word, and not only as a part of a longer one.
fn has_word(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(at, _)| {
        let is_letter = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        let after = line[at + word.len()..].chars().next();
        !is_letter(line[..at].chars().next_back()) && !is_letter(after)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a folder");
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
            fs::write(path, text).expect("a file");
        }
        dir
    }

    #[test]
    fn words_lead_to_the_code_that_shows_them() {
        let page = "fun Settings() {\n    Text(\"Dark mode\")\n    Text(stringResource(R.string.language))\n}";
        let dir = project(&[
            ("app/src/main/java/Page.kt", page),
            (
                "app/src/main/java/Other.kt",
                "val a = \"Dark mode\"\n// Language",
            ),
            (
                "app/src/main/res/values/strings.xml",
                "<resources>\n<string name=\"language\">Language</string>\n</resources>",
            ),
            ("app/build/Made.kt", page),
        ]);
        let found = pieces(dir.path(), "Dark mode\nLanguage\n12:30\nOK");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].path, "app/src/main/java/Page.kt");
        assert_eq!(
            (found[0].name.as_str(), found[0].from),
            ("Dark mode, Language", 1)
        );
        assert!(found[0].text.contains("R.string.language"));
    }

    #[test]
    fn keys_of_translations_are_followed() {
        let dir = project(&[
            (
                "src/locales/en.json",
                "{\n  \"nav.receive\": \"Receive\",\n  \"ok\": \"Fine\"\n}",
            ),
            ("src/Nav.tsx", "import x\n<b>{t('nav.receive')}</b>"),
            ("src/Far.tsx", "<b>{t('nav.receiver')}</b> ok"),
        ]);
        let found = pieces(dir.path(), "Receive\nFine");
        let paths: Vec<&str> = found.iter().map(|piece| piece.path.as_str()).collect();
        assert_eq!(paths, ["src/Nav.tsx"]);
        assert!(pieces(dir.path(), "").is_empty());
    }
}
