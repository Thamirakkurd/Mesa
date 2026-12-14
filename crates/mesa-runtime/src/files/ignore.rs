//! Minimal `.gitignore` matcher for the Files tab.
//!
//! Supports the subset the explorer needs: plain names, `*`/`?` globs (a `*`
//! never crosses `/`), a trailing `/` for directory-only rules, `!` negation,
//! and root-anchored `/x` (any pattern containing a `/` is anchored to the
//! directory holding its `.gitignore`). The last matching rule wins.

/// One parsed `.gitignore` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    /// Project-relative directory of the `.gitignore` (`""` for the root).
    base: String,
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

impl Rule {
    /// Whether this rule matches project-relative `rel_path`.
    fn matches(&self, rel_path: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        let sub = if self.base.is_empty() {
            rel_path
        } else {
            match rel_path.strip_prefix(self.base.as_str()) {
                Some(rest) if rest.starts_with('/') => &rest[1..],
                _ => return false,
            }
        };
        if sub.is_empty() {
            return false;
        }
        if self.anchored {
            matches_path_or_parent(&self.pattern, sub)
        } else {
            sub.split('/')
                .any(|segment| glob_match(&self.pattern, segment))
        }
    }
}

/// Ordered `.gitignore` rules; later rules override earlier ones.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IgnoreSet {
    rules: Vec<Rule>,
}

impl IgnoreSet {
    /// An empty set (matches nothing).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Parse `.gitignore` text whose rules are relative to `base`.
    pub fn parse(text: &str, base: &str) -> Self {
        let mut rules = Vec::new();
        for raw in text.lines() {
            if let Some(rule) = parse_rule(raw, base) {
                rules.push(rule);
            }
        }
        Self { rules }
    }

    /// Load the `.gitignore` files from `root` down to `rel` (a directory),
    /// each contributing rules anchored at its own directory.
    pub fn load_for(root: &std::path::Path, rel: &str) -> Self {
        let mut set = Self::empty();
        let mut dirs: Vec<String> = vec![String::new()];
        let mut prefix = String::new();
        for segment in rel
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
        {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            dirs.push(prefix.clone());
        }
        for dir in dirs {
            let path = if dir.is_empty() {
                root.join(".gitignore")
            } else {
                root.join(&dir).join(".gitignore")
            };
            if let Ok(text) = std::fs::read_to_string(&path) {
                set.rules.extend(Self::parse(&text, &dir).rules);
            }
        }
        set
    }

    /// Whether project-relative `rel_path` is ignored (last match decides).
    pub fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let mut ignored = false;
        for rule in &self.rules {
            if rule.matches(rel_path, is_dir) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

/// Parse one `.gitignore` line; `None` for blanks and comments.
fn parse_rule(raw: &str, base: &str) -> Option<Rule> {
    let mut line = raw.trim_end_matches([' ', '\r']).to_owned();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    // `\#` / `\!` escape a literal leading `#` / `!` (never a negation).
    let mut literal = false;
    if let Some(rest) = line.strip_prefix("\\#") {
        line = format!("#{rest}");
        literal = true;
    } else if let Some(rest) = line.strip_prefix("\\!") {
        line = format!("!{rest}");
        literal = true;
    }
    let negated = !literal && line.starts_with('!');
    if negated {
        line.remove(0);
    }
    let dir_only = line.ends_with('/');
    if dir_only {
        line.pop();
    }
    let anchored = if let Some(rest) = line.strip_prefix('/') {
        line = rest.to_owned();
        true
    } else {
        line.contains('/')
    };
    if line.is_empty() {
        return None;
    }
    Some(Rule {
        base: base.to_owned(),
        pattern: line,
        negated,
        dir_only,
        anchored,
    })
}

/// Glob-match `pattern` against `text`; `*` and `?` never match `/`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    // Two-pointer wildcard match: linear in the text, so a pathological
    // pattern like `a*a*a*…*b` cannot blow up exponentially the way the
    // recursive matcher did. `*` and `?` still never cross `/`.
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < text.len() {
        match pattern.get(pi) {
            Some('*') => {
                star = Some(pi);
                star_ti = ti;
                pi += 1;
            }
            Some('?') if text[ti] != '/' => {
                pi += 1;
                ti += 1;
            }
            Some(ch) if *ch == text[ti] => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                // Backtrack to the last `*` and let it swallow one more
                // character, unless that character is a path separator.
                Some(star_pi) if text[star_ti] != '/' => {
                    star_ti += 1;
                    ti = star_ti;
                    pi = star_pi + 1;
                }
                _ => return false,
            },
        }
    }
    while pattern.get(pi) == Some(&'*') {
        pi += 1;
    }
    pi == pattern.len()
}

/// Anchored match: the pattern matches `path` or any parent prefix of it, so
/// ignoring a directory also ignores everything beneath it.
fn matches_path_or_parent(pattern: &str, path: &str) -> bool {
    let mut prefix = String::new();
    for (index, segment) in path.split('/').enumerate() {
        if index > 0 {
            prefix.push('/');
        }
        prefix.push_str(segment);
        if glob_match(pattern, &prefix) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{glob_match, IgnoreSet};

    fn set(text: &str) -> IgnoreSet {
        IgnoreSet::parse(text, "")
    }

    #[test]
    fn plain_names_match_at_any_depth() {
        let rules = set("target\n*.log\n");
        assert!(rules.is_ignored("target", true));
        assert!(rules.is_ignored("src/target", true));
        assert!(rules.is_ignored("src/target/app.bin", false));
        assert!(rules.is_ignored("a/b/error.log", false));
        assert!(!rules.is_ignored("src/main.rs", false));
        assert!(!rules.is_ignored("target.rs", false));
    }

    #[test]
    fn trailing_slash_matches_directories_only() {
        let rules = set("build/\n");
        assert!(rules.is_ignored("build", true));
        assert!(!rules.is_ignored("build", false));
        assert!(!rules.is_ignored("src/build.rs", false));
    }

    #[test]
    fn negation_reincludes_and_last_match_wins() {
        let rules = set("*.log\n!important.log\n");
        assert!(rules.is_ignored("a.log", false));
        assert!(!rules.is_ignored("important.log", false));
        let flipped = set("!important.log\n*.log\n");
        assert!(flipped.is_ignored("important.log", false));
    }

    #[test]
    fn leading_slash_anchors_to_the_gitignore_directory() {
        let rules = set("/root-only.txt\n");
        assert!(rules.is_ignored("root-only.txt", false));
        assert!(!rules.is_ignored("nested/root-only.txt", false));
    }

    #[test]
    fn slash_patterns_are_anchored_with_parent_matching() {
        let rules = set("docs/gen\n");
        assert!(rules.is_ignored("docs/gen", true));
        assert!(rules.is_ignored("docs/gen/page.html", false));
        assert!(!rules.is_ignored("other/docs/gen", true));
    }

    #[test]
    fn nested_gitignore_bases_and_comments() {
        // Comments and blank lines carry no rule; a base-scoped rule only
        // applies beneath its own directory.
        let root = set("# comment\n\nignored.txt\n");
        assert!(root.is_ignored("ignored.txt", false));
        let nested = IgnoreSet::parse("local.txt\n", "sub");
        assert!(nested.is_ignored("sub/local.txt", false));
        assert!(!nested.is_ignored("local.txt", false));
        assert!(!nested.is_ignored("other/local.txt", false));
    }

    #[test]
    fn glob_star_and_question_stay_within_a_segment() {
        assert!(glob_match("a*c", "abbc"));
        assert!(glob_match("a?c", "abc"));
        assert!(!glob_match("a?c", "ac"));
        assert!(!glob_match("a*c", "a/c"));
        assert!(!glob_match("a?c", "a/c"));
    }

    #[test]
    fn pathological_glob_finishes_without_exponential_backtracking() {
        // A recursive matcher takes 2^n steps on this; the two-pointer one
        // is linear, so a 10-second timeout would have tripped long ago.
        let pattern = format!("{}b", "a*".repeat(40));
        let text = "a".repeat(400);
        let started = std::time::Instant::now();
        assert!(!glob_match(&pattern, &text));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        // `*` still cannot cross a path separator.
        assert!(!glob_match("a*z", "a/b/z"));
        assert!(glob_match("a*z", "abz"));
    }
}
