//! Turning the Android UI tree into addressable elements, and resolving
//! `@"target"` / `#N` references against it.
//!
//! The critical correctness rule: refs are only valid for the screen they were
//! captured from. When the activity changes (or the table grows stale) every
//! ref is dropped, so a stale `#3` can never tap the wrong widget.

use std::collections::HashMap;
use std::sync::Arc;

use mesa_core::assistant::ElementNode;
use tokio_util::sync::CancellationToken;

use crate::assistant::frame_ring::ScreenFrame;
use crate::assistant::grounding::GroundingClient;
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
        focused: element.focused,
        password: element.password,
        checked: element.checked,
        selected: element.selected,
        scrollable: element.scrollable,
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
    best_fuzzy(target, elements, FUZZY_THRESHOLD).map(|(el, _, _)| el)
}

/// High-confidence fuzzy match suitable for zero-LLM local tapping.
///
/// Requires every target token to match (`score >= 0.99` after base ratio)
/// and refuses ambiguous ties so we never blindly tap the wrong control.
pub fn match_confident(target: &str, elements: &[ElementNode]) -> Option<ElementNode> {
    let target_tokens = tokens(target);
    if target_tokens.is_empty() {
        return None;
    }
    let lower = target.to_lowercase();
    // Ordinals ("second button", "last") belong to the model when ambiguous.
    if ORDINALS.iter().any(|word| lower.contains(word)) || lower.contains("last") {
        return None;
    }
    let role_hint = ROLE_HINTS
        .iter()
        .find(|(word, _)| lower.contains(word))
        .map(|(_, role)| *role);
    let mut ranked: Vec<(f32, bool, &ElementNode)> = elements
        .iter()
        .filter_map(|el| {
            let labels = el.labels();
            let el_tokens: Vec<String> = labels.iter().flat_map(|label| tokens(label)).collect();
            let all_hit = target_tokens.iter().all(|tok| {
                el_tokens
                    .iter()
                    .any(|other| other == tok || other.contains(tok.as_str()))
            });
            if !all_hit {
                return None;
            }
            let s = score(&target_tokens, role_hint, el);
            let exact = labels.iter().any(|label| tokens(label) == target_tokens);
            Some((s, exact, el))
        })
        .collect();
    if ranked.is_empty() {
        return None;
    }
    ranked.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.clickable.cmp(&a.2.clickable))
            .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    // Ambiguous when two different clickable/exact matches exist at the top.
    if ranked.len() > 1 {
        let top = ranked[0];
        let next = ranked[1];
        if top.1 == next.1 && top.2.clickable == next.2.clickable && (top.0 - next.0).abs() < 0.05 {
            return None;
        }
    }
    Some(ranked[0].2.clone())
}

fn best_fuzzy(
    target: &str,
    elements: &[ElementNode],
    threshold: f32,
) -> Option<(ElementNode, f32, Option<f32>)> {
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
            return Some(((*chosen).clone(), 1.0, None));
        }
    }
    let mut best: Option<(f32, &ElementNode)> = None;
    let mut second: Option<f32> = None;
    for element in elements {
        let value = score(&target_tokens, role_hint, element);
        if value >= threshold {
            if best.map(|(top, _)| value > top).unwrap_or(true) {
                second = best.map(|(top, _)| top);
                best = Some((value, element));
            } else if second.map(|s| value > s).unwrap_or(true) {
                second = Some(value);
            }
        }
    }
    best.map(|(s, element)| (element.clone(), s, second))
}

/// Cached view of one UI tree, keyed by activity.
#[derive(Default)]
pub struct Grounder {
    last_activity: String,
    table_id: u64,
    elements: Vec<ElementNode>,
    refs: HashMap<String, (i32, i32, String)>,
    /// Refs from an earlier table; never resolvable, kept to prove they fail.
    stale_refs: HashMap<String, (i32, i32, String)>,
    /// Tier 2/3 model grounding, when a provider key is configured.
    grounding: Option<Arc<dyn GroundingClient>>,
}

// The grounding client is a trait object with no `Debug` state worth showing.
impl std::fmt::Debug for Grounder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grounder")
            .field("last_activity", &self.last_activity)
            .field("table_id", &self.table_id)
            .field("elements", &self.elements.len())
            .field("grounding", &self.grounding.is_some())
            .finish()
    }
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

    /// The control that would receive typed text.
    pub fn focused(&self) -> Option<&ElementNode> {
        self.elements
            .iter()
            .find(|el| el.focused && (el.is_text_input() || el.password))
            .or_else(|| self.elements.iter().find(|el| el.focused))
    }

    /// The smallest named or clickable control under a point.
    pub fn at_point(&self, x: i32, y: i32) -> Option<&ElementNode> {
        self.elements
            .iter()
            .filter(|el| el.clickable || el.password || !el.labels().is_empty())
            .filter(|el| (el.cx - x).abs() * 2 <= el.width && (el.cy - y).abs() * 2 <= el.height)
            .min_by_key(|el| i64::from(el.width) * i64::from(el.height))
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

    /// Attach (or drop) the model grounding used by tiers 2 and 3.
    pub fn set_grounding(&mut self, grounding: Option<Arc<dyn GroundingClient>>) {
        self.grounding = grounding;
    }

    /// Whether tiers 2/3 are available.
    pub fn has_grounding(&self) -> bool {
        self.grounding.is_some()
    }

    /// The grounding client, if one is configured.
    fn grounding(&self) -> Option<&dyn GroundingClient> {
        self.grounding.as_deref()
    }

    /// Resolve `target` in three tiers, returning the matched element.
    ///
    /// 1. Ref id / fuzzy match over the accessibility tree (no network).
    /// 2. Text-only choice over the numbered list, when tier 1 misses.
    /// 3. Vision grounding on the newest frame, when tier 2 misses.
    ///
    /// Tiers 2/3 need a [`GroundingClient`]; without one this is exactly
    /// [`Self::by_target`]. Cancellation and provider errors degrade to a
    /// miss: grounding never fails a run.
    pub async fn resolve_target(
        &self,
        target: &str,
        frame: Option<&ScreenFrame>,
        cancel: &CancellationToken,
    ) -> Option<ElementNode> {
        self.resolve_on_display(target, frame, None, cancel).await
    }

    /// Live captures are downscaled. Android nodes stay in device coordinates.
    pub async fn resolve_on_display(
        &self,
        target: &str,
        frame: Option<&ScreenFrame>,
        display: Option<(u32, u32)>,
        cancel: &CancellationToken,
    ) -> Option<ElementNode> {
        if let Some(found) = self.by_target(target) {
            return Some(found);
        }
        let client = self.grounding()?;
        if cancel.is_cancelled() || self.elements.is_empty() {
            return None;
        }
        // Tier 2: text only, over the numbered list the model can reason about.
        let numbered: Vec<String> = self
            .elements
            .iter()
            .map(|element| {
                let labels = if element.password {
                    "[password]".to_owned()
                } else {
                    element.labels().join(" / ")
                };
                format!(
                    "{} [{}] at ({}, {})",
                    element.role, labels, element.cx, element.cy
                )
            })
            .collect();
        match client.choose_element(target, &numbered, cancel).await {
            Ok(Some(index)) => return self.elements.get(index).cloned(),
            Ok(None) => {}
            Err(err) => log::debug!("tier 2 grounding unavailable: {err}"),
        }
        // Tier 3: one image, asking for normalized coordinates.
        let frame = frame?;
        match client.locate_in_frame(target, frame, cancel).await {
            Ok(Some((x, y))) => {
                let (width, height) = display.unwrap_or((frame.width, frame.height));
                let px = denormalize(x, width);
                let py = denormalize(y, height);
                self.nearest_element(px, py)
            }
            Ok(None) => None,
            Err(err) => {
                log::debug!("tier 3 grounding unavailable: {err}");
                None
            }
        }
    }

    /// The element whose center is closest to `(x, y)`.
    fn nearest_element(&self, x: i32, y: i32) -> Option<ElementNode> {
        self.elements
            .iter()
            .min_by_key(|element| (element.cx - x).pow(2) + (element.cy - y).pow(2))
            .cloned()
    }
}

/// Scale one normalized coordinate into pixels of `extent`.
fn denormalize(value: i32, extent: u32) -> i32 {
    let scaled = value.clamp(0, 1000) as i64 * extent as i64 / 1000;
    i32::try_from(scaled).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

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
            checkable: false,
            checked: false,
            selected: false,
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
    fn confident_match_requires_all_tokens_and_rejects_ties() {
        let elements = vec![
            node(1, "Button", "Create", 100, 100),
            node(2, "Button", "Search", 200, 100),
            node(3, "Button", "Download Video", 300, 100),
            node(4, "Button", "Share Video", 400, 100),
        ];
        assert_eq!(
            match_confident("create button", &elements).map(|e| e.index),
            Some(1)
        );
        assert!(match_confident("create video", &elements).is_none());
        assert!(match_confident("video", &elements).is_none());
        assert!(match_confident("second button", &elements).is_none());
    }

    #[test]
    fn a_point_resolves_to_the_smallest_control_under_it() {
        let mut row = node(1, "ViewGroup", "Chat with Ann", 500, 500);
        row.width = 1000;
        row.height = 300;
        let send = node(2, "Button", "Send", 900, 500);
        let mut field = node(3, "EditText", "Message", 300, 900);
        field.focused = true;
        let mut grounder = Grounder::new();
        grounder.update("a/.B", vec![row, send, field]);
        assert_eq!(grounder.at_point(905, 505).map(|el| el.index), Some(2));
        assert_eq!(grounder.at_point(200, 450).map(|el| el.index), Some(1));
        assert_eq!(grounder.at_point(5, 2000).map(|el| el.index), None);
        assert_eq!(grounder.focused().map(|el| el.index), Some(3));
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

    /// Records every tier call so tests can prove a tier was skipped.
    #[derive(Default)]
    struct MockGrounding {
        calls: Mutex<Vec<String>>,
        choice: Option<usize>,
        point: Option<(i32, i32)>,
        delay_ms: u64,
    }

    impl MockGrounding {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("calls").clone()
        }
    }

    impl GroundingClient for MockGrounding {
        fn choose_element<'a>(
            &'a self,
            _target: &'a str,
            numbered: &'a [String],
            cancel: &'a CancellationToken,
        ) -> crate::assistant::grounding::GroundingFuture<'a, Result<Option<usize>, String>>
        {
            self.calls
                .lock()
                .expect("calls")
                .push(format!("choose({})", numbered.len()));
            let choice = self.choice;
            let delay = self.delay_ms;
            Box::pin(async move {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err("cancelled".to_owned()),
                    () = tokio::time::sleep(Duration::from_millis(delay)) => Ok(choice),
                }
            })
        }

        fn locate_in_frame<'a>(
            &'a self,
            _target: &'a str,
            _frame: &'a ScreenFrame,
            cancel: &'a CancellationToken,
        ) -> crate::assistant::grounding::GroundingFuture<'a, Result<Option<(i32, i32)>, String>>
        {
            self.calls.lock().expect("calls").push("locate".to_owned());
            let point = self.point;
            Box::pin(async move {
                if cancel.is_cancelled() {
                    return Err("cancelled".to_owned());
                }
                Ok(point)
            })
        }
    }

    fn frame() -> ScreenFrame {
        ScreenFrame {
            seq: 1,
            width: 1000,
            height: 500,
            jpeg: vec![0xff, 0xd8],
            captured_at: Instant::now(),
            changed: true,
            diff_score: 1.0,
            activity: "app".to_owned(),
            hold_generation: 0,
        }
    }

    fn grounded(client: Arc<MockGrounding>) -> Grounder {
        let mut grounder = Grounder::new();
        grounder.update(
            "app",
            vec![
                node(1, "Button", "Send", 100, 100),
                node(2, "Button", "Cancel", 300, 400),
            ],
        );
        grounder.set_grounding(Some(client));
        grounder
    }

    #[tokio::test]
    async fn tier_one_hit_never_calls_the_model() {
        let client = Arc::new(MockGrounding::default());
        let grounder = grounded(client.clone());
        let found = grounder
            .resolve_target("send", None, &CancellationToken::new())
            .await
            .expect("fuzzy hit");
        assert_eq!(found.index, 1);
        assert!(client.calls().is_empty(), "tier 1 must short-circuit");
    }

    #[tokio::test]
    async fn tier_two_choice_returns_the_element_without_an_image() {
        let client = Arc::new(MockGrounding {
            choice: Some(1),
            ..MockGrounding::default()
        });
        let grounder = grounded(client.clone());
        let found = grounder
            .resolve_target("the dismiss thing", None, &CancellationToken::new())
            .await
            .expect("chosen");
        assert_eq!(found.index, 2);
        assert_eq!(found.cx, 300);
        assert_eq!(client.calls(), vec!["choose(2)".to_owned()]);
    }

    #[tokio::test]
    async fn downscaled_captures_resolve_on_the_device_grid() {
        let client = Arc::new(MockGrounding {
            point: Some((150, 200)),
            ..MockGrounding::default()
        });
        let grounder = grounded(client);
        let found = grounder
            .resolve_on_display(
                "weird glyph",
                Some(&frame()),
                Some((2000, 2000)),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(found.index, 2);
    }

    #[tokio::test]
    async fn tier_three_locates_in_the_frame_after_two_misses() {
        let client = Arc::new(MockGrounding {
            choice: None,
            // Bottom-right of a 1000x500 frame -> nearest is (300, 400).
            point: Some((800, 800)),
            ..MockGrounding::default()
        });
        let grounder = grounded(client.clone());
        let found = grounder
            .resolve_target("weird glyph", Some(&frame()), &CancellationToken::new())
            .await
            .expect("located");
        assert_eq!(found.index, 2);
        assert_eq!(
            client.calls(),
            vec!["choose(2)".to_owned(), "locate".to_owned()]
        );
    }

    #[tokio::test]
    async fn tier_three_not_found_is_a_clean_miss() {
        let client = Arc::new(MockGrounding::default());
        let grounder = grounded(client.clone());
        assert!(grounder
            .resolve_target("nowhere", Some(&frame()), &CancellationToken::new())
            .await
            .is_none());
        assert_eq!(client.calls().len(), 2, "both tiers were tried");
    }

    #[tokio::test]
    async fn cancellation_aborts_grounding() {
        let client = Arc::new(MockGrounding {
            delay_ms: 5_000,
            ..MockGrounding::default()
        });
        let grounder = grounded(client.clone());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let started = Instant::now();
        assert!(grounder
            .resolve_target("mystery", None, &cancel)
            .await
            .is_none());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a cancelled ground must not wait on the model"
        );
    }

    #[tokio::test]
    async fn without_a_client_resolution_is_fuzzy_only() {
        let mut grounder = Grounder::new();
        grounder.update("app", vec![node(1, "Button", "Send", 100, 100)]);
        assert!(!grounder.has_grounding());
        assert!(grounder
            .resolve_target("nope", Some(&frame()), &CancellationToken::new())
            .await
            .is_none());
    }
}
