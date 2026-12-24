//! Example data for what an app gets from outside, so that its lists are not empty.

/// So many examples a list gets.
pub const COUNT: i64 = 3;
/// In an app for phones, where lists are often made of small pictures side by side.
pub const COUNT_ON_PHONES: i64 = 6;
const HOUR_MS: i64 = 3_600_000;

/// Lists that are empty most of the time: with examples in them an app would show an error,
/// a question or a download.
const PASSING: [&str; 25] = [
    "queue",
    "pending",
    "error",
    "notice",
    "attach",
    "select",
    "result",
    "permission",
    "recent",
    "toast",
    "alert",
    "running",
    "download",
    "warning",
    "log",
    "undo",
    "expanded",
    "open",
    "history",
    "stack",
    "change",
    "conflict",
    "fault",
    "hidden",
    "dismissed",
];

pub fn is_passing(name: &str) -> bool {
    PASSING.iter().any(|word| name.contains(word))
}

/// `posterUrl` as `poster_url`.
pub fn snake(name: &str) -> String {
    let mut all = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        if c.is_uppercase() && !all.is_empty() {
            all.push('_');
        }
        all.extend(c.to_lowercase());
    }
    all
}

pub fn number(name: &str, nth: i64, now_ms: i64) -> i64 {
    let is_time = ["_ms", "time", "date", "_at", "created", "updated"];
    if is_time.iter().any(|word| name.contains(word)) && !name.contains("duration") {
        return now_ms - (nth * 5 + 1) * HOUR_MS;
    }
    if name.contains("bytes") || name.contains("size") {
        return (nth + 1) * 12_500_000;
    }
    nth + 1
}

/// Words that fit the name of a field.
pub fn text(name: &str, nth: i64) -> String {
    let number = nth + 1;
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let words = ["First", "Second", "Third", "Fourth", "Fifth", "Sixth"];
    let word = words[nth.rem_euclid(6) as usize];
    if name == "id" || name.ends_with("_id") || name.ends_with("key") || has(&["slug", "ref"]) {
        return format!("{}-{number}", name.trim_end_matches("_id"));
    }
    if has(&["mail"]) {
        return format!("name{number}@example.com");
    }
    // Each picture has an address of its own, so that they do not all look the same.
    let shows = [
        "poster", "cover", "photo", "avatar", "backdrop", "artwork", "banner",
    ];
    if has(&shows) || (has(&["image", "thumb", "icon", "logo", "picture"]) && has(&["url", "uri"]))
    {
        return format!("https://example.com/{name}/{number}");
    }
    if has(&["url", "link", "remote"]) {
        return "https://example.com".to_owned();
    }
    if has(&["path", "file", "dir"]) {
        return format!("folder/file-{number}.txt");
    }
    if has(&["version", "tag"]) {
        return format!("1.{number}");
    }
    if has(&["branch"]) {
        return "main".to_owned();
    }
    if has(&["error", "thumbnail", "image", "icon", "data", "json"]) {
        return String::new();
    }
    if has(&[
        "text",
        "content",
        "body",
        "message",
        "description",
        "detail",
        "summary",
        "hint",
    ]) {
        return format!("{word} example text.");
    }
    format!("{word} example")
}
