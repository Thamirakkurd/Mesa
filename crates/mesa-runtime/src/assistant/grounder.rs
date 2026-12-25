//! The controls on the screen, and finding one by its number, place or name.

use mesa_core::assistant::ElementNode;

use crate::pilot::ui_tree::UiElement;

/// Convert one Android node into the assistant's element model.
///
/// `index` is the 1-based position used by `tap #N`; `dialog_text` is filled in
/// by the caller when the element sits inside a dialog.
pub fn ui_element_to_node(element: &UiElement, index: u32, dialog_text: &str) -> ElementNode {
    let (left, top, right, bottom) = element.bounds;
    let (text, hint) = match element.shows_hint {
        true => (String::new(), element.text.clone()),
        false => (element.text.clone(), String::new()),
    };
    ElementNode {
        ref_id: element.ref_id.clone(),
        index,
        role: short_role(&element.class_name),
        text,
        content_desc: element.content_desc.clone(),
        resource_id: element.resource_id.clone(),
        hint,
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

fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && !STOPWORDS.contains(word))
        .map(str::to_owned)
        .collect()
}

/// The words on a control. Its id counts without the app it belongs to: everything in
/// an app called "contacts" would match "contact" otherwise.
fn element_tokens(element: &ElementNode) -> Vec<String> {
    let id = &element.resource_id;
    let short = id.rsplit('/').next().unwrap_or_default();
    let labels = element.labels().into_iter();
    labels
        .flat_map(|label| tokens(if label == id { short } else { label }))
        .collect()
}

/// Score how well `element` matches `target` (0.0..=1.0).
fn score(target_tokens: &[String], role_hint: Option<&str>, element: &ElementNode) -> f32 {
    let element_tokens = element_tokens(element);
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
            let el_tokens = element_tokens(el);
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

/// The screen as it was read last.
#[derive(Debug, Default)]
pub struct Grounder {
    last_activity: String,
    elements: Vec<ElementNode>,
}

impl Grounder {
    pub fn last_activity(&self) -> &str {
        &self.last_activity
    }

    pub fn elements(&self) -> &[ElementNode] {
        &self.elements
    }

    /// Replace the reading. Nothing from the old screen may be used on the new one.
    pub fn update(&mut self, activity: &str, elements: Vec<ElementNode>) {
        self.last_activity = activity.to_owned();
        self.elements = elements;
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
        control_at(&self.elements, x, y)
    }
}

/// The same for controls that were read at another time.
pub fn control_at(elements: &[ElementNode], x: i32, y: i32) -> Option<&ElementNode> {
    elements
        .iter()
        .filter(|el| el.clickable || el.password || !el.labels().is_empty())
        .filter(|el| (el.cx - x).abs() * 2 <= el.width && (el.cy - y).abs() * 2 <= el.height)
        .min_by_key(|el| i64::from(el.width) * i64::from(el.height))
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
            checkable: false,
            checked: false,
            selected: false,
            focused: false,
            password: true,
            shows_hint: false,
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
        let empty = UiElement {
            text: "Search".to_owned(),
            shows_hint: true,
            ..element
        };
        let node = ui_element_to_node(&empty, 2, "");
        assert_eq!((node.text.as_str(), node.hint.as_str()), ("", "Search"));
    }

    #[test]
    fn short_role_strips_the_package() {
        assert_eq!(short_role("android.widget.EditText"), "EditText");
        assert_eq!(short_role("Button"), "Button");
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

        let mut star = node(1, "Button", "Add to Favorites", 100, 100);
        star.resource_id = "com.google.android.contacts:id/menu_star".to_owned();
        assert!(match_confident("add contact", &[star.clone()]).is_none());
        assert!(match_confident("star", &[star]).is_some());
    }

    #[test]
    fn a_point_resolves_to_the_smallest_control_under_it() {
        let mut row = node(1, "ViewGroup", "Chat with Ann", 500, 500);
        row.width = 1000;
        row.height = 300;
        let send = node(2, "Button", "Send", 900, 500);
        let mut field = node(3, "EditText", "Message", 300, 900);
        field.focused = true;
        let mut grounder = Grounder::default();
        grounder.update("a/.B", vec![row, send, field]);
        assert_eq!(grounder.at_point(905, 505).map(|el| el.index), Some(2));
        assert_eq!(grounder.at_point(200, 450).map(|el| el.index), Some(1));
        assert_eq!(grounder.at_point(5, 2000).map(|el| el.index), None);
        assert_eq!(grounder.focused().map(|el| el.index), Some(3));
    }
}
