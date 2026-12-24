//! Files that a recipe names with `*` and `**`, in the order in which GitHub looks at them.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// `hashFiles`: the same number as on GitHub, because recipes name finished work with it.
pub fn hash(root: &Path, patterns: &[String]) -> String {
    let mut all = Sha256::new();
    let files = find(root, patterns);
    for file in &files {
        all.update(Sha256::digest(fs::read(file).unwrap_or_default()));
    }
    if files.is_empty() {
        return String::new();
    }
    hex(&all.finalize())
}

/// A short name for a text of any length.
pub fn number(text: &str) -> String {
    hex(&Sha256::digest(text)[..8])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// All files that fit. A folder stands for all that is in it, and `!` leaves something out.
pub fn find(root: &Path, patterns: &[String]) -> Vec<PathBuf> {
    let patterns = patterns.iter().map(|one| one.trim());
    let patterns = patterns.filter(|one| !one.is_empty() && !one.starts_with('#'));
    let (not, wanted): (Vec<&str>, Vec<&str>) = patterns.partition(|one| one.starts_with('!'));
    let not = not.iter().map(|one| parts(&one[1..])).collect::<Vec<_>>();
    let wanted = wanted.into_iter().map(parts).collect::<Vec<_>>();
    let mut starts: Vec<PathBuf> = Vec::new();
    for pattern in &wanted {
        let start: PathBuf = pattern.iter().take_while(|part| !is_open(part)).collect();
        // One that lies in another is looked at with it.
        let is_known = wanted.iter().any(|other| {
            let other: PathBuf = other.iter().take_while(|part| !is_open(part)).collect();
            start.starts_with(&other) && start != other
        });
        if !is_known && !starts.contains(&start) {
            starts.push(start);
        }
    }
    let mut found = Vec::new();
    for start in starts {
        walk(root, &start, &mut |path| {
            let path_parts: Vec<&str> = path.iter().filter_map(|part| part.to_str()).collect();
            let fits_one = |all: &[Vec<&str>]| all.iter().any(|one| fits(one, &path_parts));
            if fits_one(&wanted) && !fits_one(&not) {
                found.push(root.join(path));
            }
        });
    }
    found
}

fn parts(pattern: &str) -> Vec<&str> {
    let parts = pattern.split('/');
    parts
        .filter(|part| !part.is_empty() && *part != ".")
        .collect()
}

fn is_open(part: &str) -> bool {
    part.contains(['*', '?', '['])
}

fn walk(root: &Path, at: &Path, each: &mut dyn FnMut(&Path)) {
    let path = root.join(at);
    if path.is_dir() {
        let entries = fs::read_dir(&path).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries.map(|entry| entry.file_name()).collect();
        names.sort();
        for name in names {
            walk(root, &at.join(name), each);
        }
    } else if path.symlink_metadata().is_ok() {
        each(at);
    }
}

/// Whether a path lies below a pattern, part by part.
fn fits(pattern: &[&str], path: &[&str]) -> bool {
    match (pattern, path) {
        ([], _) => true,
        (["**", rest @ ..], _) => (0..=path.len()).any(|skip| fits(rest, &path[skip..])),
        ([one, pattern @ ..], [name, path @ ..]) => fits_name(one, name) && fits(pattern, path),
        _ => false,
    }
}

/// Whether a name fits to one part of a pattern: `*`, `?` and `[a-z]`.
pub fn fits_name(pattern: &str, name: &str) -> bool {
    let mut letters = pattern.chars();
    let rest = |letters: &std::str::Chars| letters.as_str().to_owned();
    match letters.next() {
        None => name.is_empty(),
        Some('*') => {
            let rest = rest(&letters);
            let mut ends = name.char_indices().map(|(at, _)| at).chain([name.len()]);
            ends.any(|at| fits_name(&rest, &name[at..]))
        }
        Some(first) => {
            let mut name = name.chars();
            let Some(letter) = name.next() else {
                return false;
            };
            let set = (first == '[')
                .then(|| letters.as_str().split_once(']'))
                .flatten();
            let (is_it, rest) = match set {
                Some((set, rest)) => (is_in(set, letter), rest.to_owned()),
                None => (first == '?' || first == letter, rest(&letters)),
            };
            is_it && fits_name(&rest, name.as_str())
        }
    }
}

fn is_in(set: &str, letter: char) -> bool {
    let letters: Vec<char> = set.trim_start_matches(['!', '^']).chars().collect();
    let is_not = set.starts_with(['!', '^']);
    let spans = letters
        .windows(3)
        .any(|three| three[1] == '-' && (three[0]..=three[2]).contains(&letter));
    (spans || letters.contains(&letter)) != is_not
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fit_or_not() {
        for (pattern, name, expected) in [
            ("*.kts", "build.gradle.kts", true),
            ("*.kts", "build.gradle", false),
            ("a?c", "abc", true),
            ("lib[a-c0].so", "lib0.so", true),
            ("lib[!a].so", "liba.so", false),
            ("*", "", true),
        ] {
            assert_eq!(fits_name(pattern, name), expected, "{pattern} {name}");
        }
    }

    #[test]
    fn files_are_found_in_githubs_order() {
        let root = std::env::temp_dir().join(format!("mesa-files-{}", std::process::id()));
        for (name, text) in [
            ("a/one.txt", "1"),
            ("a/two.md", "2"),
            ("a/b/three.txt", "3"),
            ("four.txt", "4"),
        ] {
            let path = root.join(name);
            fs::create_dir_all(path.parent().expect("a folder")).expect("folders");
            fs::write(path, text).expect("a file");
        }
        let names = |patterns: &[&str]| {
            let patterns: Vec<String> = patterns.iter().map(|&one| one.to_owned()).collect();
            let found = find(&root, &patterns).into_iter();
            let names = found.map(|path| {
                path.strip_prefix(&root)
                    .expect("inside")
                    .to_string_lossy()
                    .into_owned()
            });
            names.collect::<Vec<_>>()
        };
        assert_eq!(
            names(&["**/*.txt"]),
            ["a/b/three.txt", "a/one.txt", "four.txt"]
        );
        assert_eq!(
            names(&["four.txt", "a"]),
            ["four.txt", "a/b/three.txt", "a/one.txt", "a/two.md"]
        );
        assert_eq!(
            names(&["a/**", "!a/b/**", "a/b/three.txt"]),
            ["a/one.txt", "a/two.md"]
        );
        assert_eq!(names(&["none/*"]), Vec::<String>::new());
        assert_eq!(hash(&root, &["none/*".to_owned()]), "");
        let made = |text: &str| Sha256::digest(text.as_bytes());
        let both: Vec<u8> = [made("3"), made("1")].concat();
        let expected = hex(&Sha256::digest(&both));
        assert_eq!(hash(&root, &["a/**/*.txt".to_owned()]), expected);
        fs::remove_dir_all(&root).expect("an end");
    }
}
