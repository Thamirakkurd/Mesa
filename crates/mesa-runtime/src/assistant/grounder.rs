//! Turning the Android UI tree into addressable elements, and resolving
//! `@"target"` / `#N` references against it.
//!
//! The critical correctness rule: refs are only valid for the screen they were
//! captured from. When the activity changes (or the table grows stale) every
//! ref is dropped, so a stale `#3` can never tap the wrong widget.

use std::collections::HashMap;

use mesa_core::assistant::ElementNode;

use crate::pilot::ui_tree::UiElement;

/// Convert one Android node into the assistant's element model.
///
/// `index` is the 1-based position used by `tap #N`; `dialog_text` is filled in
/// by the caller when the element sits inside a dialog.
pub fn ui_element_to_node(element: &UiElement, index: u32, dialog_text: &str) -> ElementNode {
    let (left, top, right, bottom) = element.bounds;
    ElementNode {
        ref_id: element.ref_id.clone(),
        index,
        role: short_role(&element.class_name),
        text: element.text.clone(),
        content_desc: element.content_desc.clone(),
        resource_id: element.resource_id.clone(),
        hint: String::new(),
        dialog_text: dialog_text.to_owned(),
        clickable: element.clickable,
        enabled: element.enabled,
        password: element.password,
        cx: (left + right) / 2,
        cy: (top + bottom) / 2,
        width: (right - left).max(0),
        height: (bottom - top).max(0),
    }
}

/// `android.widget.EditText` -> `EditText`.
pub fn short_role(class_name: &str) -> String {
    class_name
        .rsplit('.')
        .next()
        .unwrap_or(class_name)
        .to_owned()
}

/// Words ignored when comparing a target phrase with element labels.
const STOPWORDS: [&str; 20] = [
    "the", "a", "an", "button", "field", "icon", "of", "to", "in", "on", "for", "tap", "click",
    "press", "text", "box", "input", "and", "at", "it",
];

/// Ordinal words understood by the matcher.
const ORDINALS: [&str; 10] = [
    "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth", "tenth",
];

/// Role hints a target phrase may carry implicitly.
const ROLE_HINTS: [(&str, &str); 6] = [
    ("button", "Button"),
    ("field", "EditText"),
    ("input", "EditText"),
    ("search", "SearchView"),
    ("tab", "Tab"),
    ("checkbox", "CheckBox"),
];

/// Minimum fuzzy score accepted by [`match_fuzzy`].
pub const FUZZY_THRESHOLD: f32 = 0.5;

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && !STOPWORDS.contains(word))
        .map(str::to_owned)
        .collect()
}

/// Score how well `element` matches `target` (0.0..=1.0).
fn score(target_tokens: &[String], role_hint: Option<&str>, element: &ElementNode) -> f32 {
    let labels = element.labels();
    let element_tokens: Vec<String> = labels.iter().flat_map(|label| tokens(label)).collect();
    if target_tokens.is_empty() || element_tokens.is_empty() {
        return 0.0;
    }
    let hits = target_tokens
        .iter()
        .filter(|token| {
            element_tokens
                .iter()
                .any(|other| other == *token || other.contains(token.as_str()))
        })
        .count();
    let mut score = hits as f32 / target_tokens.len() as f32;
    if score <= 0.0 {
        return 0.0;
    }
    if element.clickable {
        score += 0.1;
    }
    if !element.dialog_text.is_empty() {
        score += 0.1;
    }
    if let Some(hint) = role_hint {
        if element.role.to_lowercase().contains(&hint.to_lowercase()) {
            score += 0.2;
        }
    }
    score.min(1.0)
}

/// Best fuzzy match for `target`, or `None` below the threshold.
pub fn match_fuzzy(target: &str, elements: &[ElementNode]) -> Option<ElementNode> {
    let lower = target.to_lowercase();
    let target_tokens = tokens(target);
    let role_hint = ROLE_HINTS
        .iter()
        .find(|(word, _)| lower.contains(word))
        .map(|(_, role)| *role);
    // "last" and "first" style ordinals pick by reading order.
    let ordinal = ORDINALS
        .iter()
        .position(|word| lower.contains(word))
        .or_else(|| {
            lower
                .contains("last")
                .then(|| elements.len().saturating_sub(1))
        });
    if let Some(position) = ordinal {
        let mut ordered: Vec<&ElementNode> = elements.iter().filter(|el| el.clickable).collect();
        if ordered.is_empty() {
            ordered = elements.iter().collect();
        }
        ordered.sort_by_key(|el| (el.cy / 8, el.cx));
        if let Some(chosen) = ordered.get(position.min(ordered.len().saturating_sub(1))) {
            return Some((*chosen).clone());
        }
    }
    let mut best: Option<(f32, &ElementNode)> = None;
    for element in elements {
        let value = score(&target_tokens, role_hint, element);
        if value >= FUZZY_THRESHOLD && best.map(|(top, _)| value > top).unwrap_or(true) {
            best = Some((value, element));
        }
    }
    best.map(|(_, element)| element.clone())
}

/// Cached view of one UI tree, keyed by activity.
#[derive(Debug, Default)]
pub struct Grounder {
    last_activity: String,
    table_id: u64,
    elements: Vec<ElementNode>,
    refs: HashMap<String, (i32, i32, String)>,
    /// Refs from an earlier table; never resolvable, kept to prove they fail.
    stale_refs: HashMap<String, (i32, i32, String)>,
}

/// Rebuild the ref table as `(index, center, role)` entries.
fn build_refs(elements: &[ElementNode]) -> HashMap<String, (i32, i32, String)> {
    elements
        .iter()
        .map(|el| (el.ref_id.clone(), (el.cx, el.cy, el.role.clone())))
        .collect()
}

impl Grounder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current activity the elements belong to.
    pub fn last_activity(&self) -> &str {
        &self.last_activity
    }

    /// Identifier of the current table (bumped on every update).
    pub fn table_id(&self) -> u64 {
        self.table_id
    }

    pub fn elements(&self) -> &[ElementNode] {
        &self.elements
    }

    /// Replace the elements for `activity`.
    ///
    /// Any activity change (or an oversized table) drops every ref first: a
    /// ref captured on the old screen must never resolve against the new one.
    /// Refs for the new screen are re-registered under the new table id, so
    /// lookups carry the table they belong to.
    pub fn update(&mut self, activity: &str, elements: Vec<ElementNode>) {
        let activity_changed = activity != self.last_activity;
        if activity_changed || self.refs.len() > 64 {
            self.refs.clear();
        }
        self.last_activity = activity.to_owned();
        self.refs = build_refs(&elements);
        self.stale_refs.clear();
        self.elements = elements;
        self.table_id += 1;
    }

    /// Forget every ref without touching the element list (privacy hold,
    /// screen turned off, unexpected activity change mid-plan).
    pub fn invalidate_refs(&mut self) {
        for (ref_id, entry) in std::mem::take(&mut self.refs) {
            self.stale_refs.insert(ref_id, entry);
        }
    }

    /// Resolve `#N` to an element.
    pub fn by_index(&self, index: u32) -> Option<&ElementNode> {
        self.elements.iter().find(|el| el.index == index)
    }

    /// Resolve `@"target"` fuzzy-first, then by ref id.
    pub fn by_target(&self, target: &str) -> Option<ElementNode> {
        if let Some(element) = self.elements.iter().find(|el| el.ref_id == target) {
            return Some(element.clone());
        }
        match_fuzzy(target, &self.elements)
    }

    /// Center of a known ref, if it still belongs to the current table.
    pub fn ref_center(&self, ref_id: &str) -> Option<(i32, i32)> {
        if self.stale_refs.contains_key(ref_id) {
            return None;
        }
        self.refs.get(ref_id).map(|(x, y, _)| (*x, *y))
    }

    /// Whether a freshly re-read element is still the one we planned against.
    ///
    /// Same role and primary label, and the center moved by at most 16 px;
    /// otherwise the target is stale and must be re-planned.
    pub fn verify_element_unchanged(fresh: &ElementNode, expected: &ElementNode) -> bool {
        let label = |el: &ElementNode| {
            el.labels()
                .first()
                .map(|label| label.to_lowercase())
                .unwrap_or_default()
        };
        fresh.role == expected.role
            && label(fresh) == label(expected)
            && (fresh.cx - expected.cx).abs() <= 16
            && (fresh.cy - expected.cy).abs() <= 16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32, role: &str, text: &str, cx: i32, cy: i32) -> ElementNode {
        ElementNode {
            ref_id: format!("e{index}"),
            index,
            role: role.to_owned(),
            text: text.to_owned(),
            clickable: true,
            enabled: true,
            cx,
            cy,
            width: 100,
            height: 40,
            ..ElementNode::default()
        }
    }

    #[test]
    fn converts_android_elements() {
        let element = UiElement {
            ref_id: "e2".to_owned(),
            text: "Send".to_owned(),
            content_desc: "send message".to_owned(),
            resource_id: "id/send".to_owned(),
            class_name: "android.widget.Button".to_owned(),
            clickable: true,
            long_clickable: false,
            scrollable: false,
            focusable: true,
            enabled: true,
            checked: false,
            focused: false,
            password: true,
            bounds: (10, 20, 110, 60),
        };
        let node = ui_element_to_node(&element, 2, "Delete draft?");
        assert_eq!(node.index, 2);
        assert_eq!(node.role, "Button");
        assert!(node.password);
        assert_eq!((node.cx, node.cy), (60, 40));
        assert_eq!((node.width, node.height), (100, 40));
        assert_eq!(node.dialog_text, "Delete draft?");
        // text, content_desc, resource_id and dialog_text; hint is empty.
        assert_eq!(node.labels().len(), 4);
    }

    #[test]
    fn short_role_strips_the_package() {
        assert_eq!(short_role("android.widget.EditText"), "EditText");
        assert_eq!(short_role("Button"), "Button");
    }

    #[test]
    fn fuzzy_matching_prefers_label_overlap() {
        let elements = vec![
            node(1, "Button", "Cancel", 10, 10),
            node(2, "Button", "Send", 10, 90),
            node(3, "EditText", "Search", 10, 170),
        ];
        let found = match_fuzzy("send", &elements).expect("send button");
        assert_eq!(found.index, 2);
        let search = match_fuzzy("search field", &elements).expect("search field");
        assert_eq!(search.index, 3, "role hint breaks the tie");
        assert!(match_fuzzy("subscribe to newsletter", &elements).is_none());
    }

    #[test]
    fn ordinals_follow_reading_order() {
        let elements = vec![
            node(1, "Button", "One", 10, 200),
            node(2, "Button", "Two", 10, 50),
            node(3, "Button", "Three", 10, 500),
        ];
        assert_eq!(
            match_fuzzy("second button", &elements)
                .expect("second")
                .index,
            1
        );
        assert_eq!(match_fuzzy("last", &elements).expect("last").index, 3);
    }

    #[test]
    fn activity_change_clears_refs() {
        let mut grounder = Grounder::new();
        grounder.update("com.a/.Home", vec![node(1, "Button", "Open", 10, 10)]);
        assert!(grounder.ref_center("e1").is_some());
        grounder.update("com.a/.Settings", vec![node(2, "Button", "Back", 10, 10)]);
        assert!(
            grounder.ref_center("e1").is_none(),
            "refs must not survive an activity change"
        );
        assert!(
            grounder.ref_center("e2").is_some(),
            "the new screen registers fresh refs"
        );
        assert_eq!(grounder.last_activity(), "com.a/.Settings");
    }

    #[test]
    fn invalidate_refs_makes_the_current_table_unresolvable() {
        let mut grounder = Grounder::new();
        grounder.update("com.a/.Home", vec![node(1, "Button", "Open", 10, 10)]);
        grounder.invalidate_refs();
        assert!(grounder.ref_center("e1").is_none());
        grounder.update("com.a/.Home", vec![node(1, "Button", "Open", 10, 10)]);
        assert!(
            grounder.ref_center("e1").is_some(),
            "a fresh table re-registers the ref"
        );
    }

    #[test]
    fn same_activity_keeps_refs_but_bumps_table() {
        let mut grounder = Grounder::new();
        grounder.update("com.a/.Home", vec![node(1, "Button", "Open", 10, 10)]);
        let first_table = grounder.table_id();
        grounder.update("com.a/.Home", vec![node(1, "Button", "Open", 10, 10)]);
        assert!(grounder.ref_center("e1").is_some());
        assert!(grounder.table_id() > first_table);
    }

    #[test]
    fn target_resolution_falls_back_to_fuzzy() {
        let mut grounder = Grounder::new();
        grounder.update("app", vec![node(1, "Button", "Continue", 10, 10)]);
        assert_eq!(grounder.by_target("e1").expect("ref").index, 1);
        assert_eq!(grounder.by_target("continue").expect("fuzzy").index, 1);
        assert!(grounder.by_target("nonexistent widget").is_none());
        assert_eq!(grounder.by_index(1).expect("index").text, "Continue");
    }

    #[test]
    fn stale_target_detection() {
        let expected = node(1, "Button", "Send", 100, 100);
        let same = node(1, "Button", "Send", 108, 92);
        assert!(Grounder::verify_element_unchanged(&same, &expected));
        let moved = node(1, "Button", "Send", 140, 100);
        assert!(!Grounder::verify_element_unchanged(&moved, &expected));
        let relabelled = node(1, "Button", "Delete", 100, 100);
        assert!(!Grounder::verify_element_unchanged(&relabelled, &expected));
        let reroled = node(1, "EditText", "Send", 100, 100);
        assert!(!Grounder::verify_element_unchanged(&reroled, &expected));
    }
}
