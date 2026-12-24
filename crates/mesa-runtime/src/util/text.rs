//! Words for places that show no Markdown.

/// The dock and notifications show plain text, and some models cannot leave their asterisks.
pub fn plain_words(text: &str) -> String {
    let lines: Vec<String> = text
        .trim()
        .lines()
        .map(|line| {
            let line = line.trim_end();
            // "## Title" is a title, "#news" is a word.
            let title = line.trim_start_matches('#').strip_prefix(' ');
            let bare = title.filter(|_| line.starts_with('#')).unwrap_or(line);
            let item = bare
                .strip_prefix("* ")
                .or_else(|| bare.strip_prefix("- "))
                .map(|rest| format!("• {rest}"));
            item.unwrap_or_else(|| bare.to_owned()).replace("**", "")
        })
        .collect();
    lines.join("\n")
}
