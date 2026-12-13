//! Deterministic placeholder data for `LazyColumn` items and text parameters.

/// Return a deterministic sample label when a Compose text expression is dynamic.
pub fn sample_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(lit) = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
    {
        return lit.to_owned();
    }
    if trimmed.is_empty() {
        "Sample text".to_owned()
    } else {
        format!("{{{trimmed}}}")
    }
}

/// Fixed placeholder items used for `LazyColumn` / `RecyclerView` previews.
pub const SAMPLE_LIST_ITEMS: [&str; 3] = ["Sample item 1", "Sample item 2", "Sample item 3"];
