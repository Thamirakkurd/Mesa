//! Pure synchronous Set-of-Mark (SoM) box math, zoom-crop clamping, and
//! 13 ms UI-tree diff verification for Mesa Assistant.
//!
//! Zero image decoding, zero async runtime, zero platform FFI: all geometry and
//! state-diff math lives in `mesa-core` so it can be exhaustively unit-tested.

use std::collections::BTreeSet;

use super::ElementNode;

/// Default maximum numbered Set-of-Mark boxes drawn on one frame.
pub const DEFAULT_MAX_SOM_BOXES: usize = 36;

/// One clamped, numbered Set-of-Mark bounding box in device pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SomBox {
    /// 1-based `#N` index matching `ElementNode::index`.
    pub index: u32,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub cx: i32,
    pub cy: i32,
    pub label: String,
}

/// Build clamped Set-of-Mark boxes for visible, non-password interactive nodes.
pub fn build_som_boxes(
    elements: &[ElementNode],
    screen_w: i32,
    screen_h: i32,
    max_boxes: usize,
) -> Vec<SomBox> {
    if screen_w <= 0 || screen_h <= 0 || max_boxes == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for el in elements {
        if out.len() >= max_boxes {
            break;
        }
        if el.password || el.width <= 0 || el.height <= 0 {
            continue;
        }
        // Keep clickable/editable elements and labelled controls; skip huge
        // full-screen containers that would draw a distracting outer border.
        let screen_area = (i64::from(screen_w) * i64::from(screen_h)).max(1);
        let area_ratio = (i64::from(el.width) * i64::from(el.height)) * 100 / screen_area;
        if area_ratio >= 85 && el.labels().is_empty() {
            continue;
        }
        let half_w = el.width / 2;
        let half_h = el.height / 2;
        let left = (el.cx - half_w).clamp(0, screen_w - 1);
        let top = (el.cy - half_h).clamp(0, screen_h - 1);
        let right = (el.cx + half_w).clamp(left + 1, screen_w);
        let bottom = (el.cy + half_h).clamp(top + 1, screen_h);
        let label = el.labels().first().copied().unwrap_or("").to_owned();
        out.push(SomBox {
            index: el.index,
            left,
            top,
            right,
            bottom,
            cx: el.cx.clamp(0, screen_w - 1),
            cy: el.cy.clamp(0, screen_h - 1),
            label,
        });
    }
    out
}

/// Clamp a requested `inspect x y w h` region into valid image crop coordinates
/// `(x, y, width, height)` in device pixels.
///
/// When `w <= 0` or `h <= 0`, centers a 320×320 context window around `(x, y)`.
pub fn compute_zoom_crop(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    screen_w: i32,
    screen_h: i32,
) -> Option<(u32, u32, u32, u32)> {
    if screen_w <= 0 || screen_h <= 0 {
        return None;
    }
    let (raw_x, raw_y, raw_w, raw_h) = if w <= 0 || h <= 0 {
        let box_w = 320.min(screen_w);
        let box_h = 320.min(screen_h);
        (x - box_w / 2, y - box_h / 2, box_w, box_h)
    } else {
        (x, y, w.clamp(64, screen_w), h.clamp(64, screen_h))
    };
    let cw = raw_w.clamp(1, screen_w);
    let ch = raw_h.clamp(1, screen_h);
    let cx = raw_x.clamp(0, screen_w - cw);
    let cy = raw_y.clamp(0, screen_h - ch);
    Some((cx as u32, cy as u32, cw as u32, ch as u32))
}

/// Pure-Rust post-action UI-tree diff result (~13 ms total with `mesa-driver`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UiTreeDiff {
    pub changed: bool,
    pub added_labels: Vec<String>,
    pub removed_labels: Vec<String>,
    pub state_changes: Vec<String>,
}

impl UiTreeDiff {
    /// One compact feedback line for the planner (or empty when unchanged).
    pub fn summary_line(&self) -> String {
        if !self.changed {
            return String::new();
        }
        let mut parts = Vec::new();
        if !self.added_labels.is_empty() {
            let sample: Vec<&str> = self
                .added_labels
                .iter()
                .take(4)
                .map(String::as_str)
                .collect();
            parts.push(format!("added [{}]", sample.join(", ")));
        }
        if !self.removed_labels.is_empty() {
            let sample: Vec<&str> = self
                .removed_labels
                .iter()
                .take(4)
                .map(String::as_str)
                .collect();
            parts.push(format!("removed [{}]", sample.join(", ")));
        }
        if !self.state_changes.is_empty() {
            let sample: Vec<&str> = self
                .state_changes
                .iter()
                .take(3)
                .map(String::as_str)
                .collect();
            parts.push(format!("updated [{}]", sample.join(", ")));
        }
        if parts.is_empty() {
            "UI layout changed.".to_owned()
        } else {
            format!("UI changed: {}.", parts.join("; "))
        }
    }
}

fn node_signature(el: &ElementNode) -> String {
    let label = if el.password {
        "[password]"
    } else {
        el.labels().first().copied().unwrap_or("")
    };
    format!(
        "{}|{}|{}|{}|{},{}",
        el.role,
        label,
        el.focused as u8,
        el.enabled as u8,
        el.cx / 16,
        el.cy / 16
    )
}

fn clean_label(el: &ElementNode) -> Option<String> {
    if el.password {
        return None;
    }
    let raw = el.labels().first().copied()?.trim();
    if raw.is_empty() {
        return None;
    }
    let capped: String = raw.chars().take(32).collect();
    Some(capped)
}

/// Compare two consecutive UI snapshots to verify whether an action took effect
/// without paying for a second LLM turn.
pub fn ui_tree_diff_summary(before: &[ElementNode], after: &[ElementNode]) -> UiTreeDiff {
    if before.is_empty() && after.is_empty() {
        return UiTreeDiff::default();
    }
    let before_sigs: BTreeSet<String> = before.iter().map(node_signature).collect();
    let after_sigs: BTreeSet<String> = after.iter().map(node_signature).collect();
    if before_sigs == after_sigs {
        return UiTreeDiff::default();
    }
    let before_labels: BTreeSet<String> = before.iter().filter_map(clean_label).collect();
    let after_labels: BTreeSet<String> = after.iter().filter_map(clean_label).collect();
    let added_labels: Vec<String> = after_labels.difference(&before_labels).cloned().collect();
    let removed_labels: Vec<String> = before_labels.difference(&after_labels).cloned().collect();

    let mut state_changes = Vec::new();
    for after_el in after {
        let Some(label) = clean_label(after_el) else {
            continue;
        };
        if let Some(prev) = before
            .iter()
            .find(|b| clean_label(b).as_deref() == Some(label.as_str()) && b.role == after_el.role)
        {
            if prev.focused != after_el.focused {
                state_changes.push(format!(
                    "{label} ({})",
                    if after_el.focused {
                        "focused"
                    } else {
                        "unfocused"
                    }
                ));
            } else if prev.enabled != after_el.enabled {
                state_changes.push(format!(
                    "{label} ({})",
                    if after_el.enabled {
                        "enabled"
                    } else {
                        "disabled"
                    }
                ));
            }
        }
    }

    UiTreeDiff {
        changed: true,
        added_labels,
        removed_labels,
        state_changes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32, role: &str, text: &str, cx: i32, cy: i32, w: i32, h: i32) -> ElementNode {
        ElementNode {
            ref_id: format!("e{index}"),
            index,
            role: role.to_owned(),
            text: text.to_owned(),
            clickable: true,
            enabled: true,
            cx,
            cy,
            width: w,
            height: h,
            ..ElementNode::default()
        }
    }

    #[test]
    fn som_boxes_clamp_to_screen_and_skip_password_and_fullscreen_containers() {
        let mut pw = node(1, "EditText", "secret", 200, 300, 300, 80);
        pw.password = true;
        let container = node(2, "FrameLayout", "", 540, 1200, 1080, 2400);
        let btn = node(3, "Button", "Search", 540, 200, 200, 80);
        let boxes = build_som_boxes(&[pw, container, btn], 1080, 2400, 20);
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0].index, 3);
        assert_eq!((boxes[0].left, boxes[0].top), (440, 160));
        assert_eq!((boxes[0].right, boxes[0].bottom), (640, 240));
    }

    #[test]
    fn zoom_crop_clamps_point_and_explicit_regions() {
        let point = compute_zoom_crop(10, 10, 0, 0, 1080, 2400).expect("crop");
        assert_eq!(point, (0, 0, 320, 320));
        let explicit = compute_zoom_crop(900, 2200, 400, 400, 1080, 2400).expect("crop");
        assert_eq!(explicit, (680, 2000, 400, 400));
    }

    #[test]
    fn ui_tree_diff_detects_added_removed_and_focus_changes() {
        let before = vec![
            node(1, "EditText", "Search", 500, 150, 800, 100),
            node(2, "Button", "Cancel", 900, 150, 120, 80),
        ];
        let mut search_focused = node(1, "EditText", "Search", 500, 150, 800, 100);
        search_focused.focused = true;
        let after = vec![
            search_focused,
            node(2, "TextView", "Results", 500, 400, 800, 100),
        ];
        let diff = ui_tree_diff_summary(&before, &after);
        assert!(diff.changed);
        assert_eq!(diff.added_labels, vec!["Results"]);
        assert_eq!(diff.removed_labels, vec!["Cancel"]);
        assert_eq!(diff.state_changes, vec!["Search (focused)"]);
        assert!(diff.summary_line().contains("Results"));

        let same = ui_tree_diff_summary(&before, &before);
        assert!(!same.changed);
        assert!(same.summary_line().is_empty());
    }
}
