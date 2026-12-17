//! Pilot Live session: one read of the foreground screen for the planner.
//!
//! The same parsed `uiautomator` tree as the Preview feeds this module, but the
//! result is shaped for the planner and for the gate:
//!
//! - **Controls** are enabled, clickable labels of the foreground app. Each one
//!   gets an id that means something only in this read (its index in the
//!   control list). A tap names that id and nothing else.
//! - **Readable text** is every visible label of the same app, control labels
//!   included. Text can answer a question but can never be tapped.
//! - Hidden, password, disabled and foreign subtrees contribute neither.
//! - Bounds, resource names and classes stay here. A planner never sees a
//!   coordinate, and the planner's view is built only by [`planner_view`].

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use mesa_core::pilot_live_session::{Control, Fingerprint, Observation, ScreenRead};
use mesa_proto::normalize_live_label;
use serde_json::{json, Value};

use super::live::{
    excluded_package, live_candidates, on_screen, valid_rect, LiveFingerprint, LiveTree, Rect,
};

/// Most controls one read keeps. Later ones are dropped, never guessed at.
pub const MAX_CONTROLS: usize = 200;
/// Most readable text items one read keeps.
pub const MAX_READABLE_ITEMS: usize = 120;
/// Most characters of readable text one read keeps, in total.
pub const MAX_READABLE_CHARS: usize = 3_000;
/// Longest single label or text item kept, in characters.
pub const MAX_LABEL_CHARS: usize = 200;

/// One complete read, split into what the gate sees and what stays local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRead {
    /// The gate's view. Its observation id is unique to this read.
    pub screen: ScreenRead,
    /// Plain text of the foreground app, for answering and checking only.
    pub readable: Vec<String>,
    /// Bounds of each control, index == control id. Never sent to a planner.
    pub rects: Vec<Rect>,
    /// A limit dropped some content. Visible text still proves presence, but
    /// absence and uniqueness are not proven, so the read never says "not
    /// visible". A read that dropped controls is unreadable outright.
    pub truncated: bool,
}

impl SessionRead {
    /// A read that could not be made. The gate refuses it as unreadable.
    pub fn unreadable() -> Self {
        Self {
            screen: ScreenRead::Unreadable,
            readable: Vec::new(),
            rects: Vec::new(),
            truncated: false,
        }
    }
}

/// Build one read from a parsed tree. `read_id` must be new for every read.
pub fn build_session_read(
    tree: &LiveTree,
    fingerprint: &LiveFingerprint,
    read_id: u64,
) -> SessionRead {
    let package = fingerprint.package.as_str();
    let screen = fingerprint.screen;
    let mut controls: Vec<Control> = Vec::new();
    let mut rects: Vec<Rect> = Vec::new();
    let mut seen: Vec<(usize, String)> = Vec::new();
    let mut controls_cut = false;
    for candidate in live_candidates(tree, screen, package) {
        if !candidate.enabled {
            continue;
        }
        if controls.len() >= MAX_CONTROLS {
            // More controls may follow. Uniqueness cannot be proven without them.
            controls_cut = true;
            break;
        }
        if !visible_subtree(tree, candidate.control, package, screen) {
            continue;
        }
        let label = candidate.label.trim().to_owned();
        if label.is_empty() || label.chars().count() > MAX_LABEL_CHARS {
            continue;
        }
        let key = (candidate.control, normalize_live_label(&label));
        if seen.contains(&key) {
            continue;
        }
        let Some(rect) = tree
            .nodes
            .get(candidate.control)
            .and_then(|node| node.bounds)
            .filter(|rect| valid_rect(*rect))
        else {
            continue;
        };
        seen.push(key);
        let Ok(id) = u32::try_from(controls.len()) else {
            controls_cut = true;
            break;
        };
        controls.push(Control {
            id,
            label,
            enabled: true,
        });
        rects.push(rect);
    }

    let (readable, text_cut) = readable_text(tree, package, screen);
    let screen_read = if controls_cut || (controls.is_empty() && readable.is_empty()) {
        ScreenRead::Unreadable
    } else {
        ScreenRead::Complete(Observation {
            id: read_id,
            fingerprint: Fingerprint {
                package: fingerprint.package.clone(),
                size: (
                    u32::try_from(screen.2).unwrap_or(0),
                    u32::try_from(screen.3).unwrap_or(0),
                ),
                orientation: fingerprint.rotation.clone(),
            },
            controls,
            content: content_digest(&readable),
        })
    };
    SessionRead {
        screen: screen_read,
        readable,
        rects,
        truncated: controls_cut || text_cut,
    }
}

/// Digest of the readable text. Equal text gives an equal digest within one
/// process, which is all the gate's progress check needs.
fn content_digest(readable: &[String]) -> u64 {
    let mut hasher = DefaultHasher::new();
    readable.hash(&mut hasher);
    hasher.finish()
}

/// Whether a node and every ancestor belong to `package`, are shown, are not
/// password fields or inside one, are enabled, and are not a system surface.
/// A disabled control drops its whole subtree, label and all.
fn visible_subtree(tree: &LiveTree, index: usize, package: &str, screen: Rect) -> bool {
    let Some(node) = tree.nodes.get(index) else {
        return false;
    };
    if !on_screen(node.bounds, screen) {
        return false;
    }
    let mut current = Some(index);
    let mut hops = 0usize;
    while let Some(at) = current {
        hops += 1;
        if hops > tree.nodes.len() {
            return false;
        }
        let Some(node) = tree.nodes.get(at) else {
            return false;
        };
        let foreign = node.package != package || excluded_package(&node.package);
        if foreign || node.hidden || node.password || node.under_password || !node.enabled {
            return false;
        }
        current = node.parent;
    }
    true
}

/// Every visible label of the foreground app, in tree order, de-duplicated and
/// bounded. Whitespace inside an item is collapsed. The flag is true when a
/// limit stopped the collection while more text may have followed.
fn readable_text(tree: &LiveTree, package: &str, screen: Rect) -> (Vec<String>, bool) {
    let mut out: Vec<String> = Vec::new();
    let mut total = 0usize;
    let mut cut = false;
    for (index, node) in tree.nodes.iter().enumerate() {
        if out.len() >= MAX_READABLE_ITEMS || total >= MAX_READABLE_CHARS {
            cut = true;
            break;
        }
        if node.text.trim().is_empty() && node.content_desc.trim().is_empty() {
            continue;
        }
        if !visible_subtree(tree, index, package, screen) {
            continue;
        }
        for raw in [node.text.as_str(), node.content_desc.as_str()] {
            let item = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            let length = item.chars().count();
            if item.is_empty() || length > MAX_LABEL_CHARS || out.contains(&item) {
                continue;
            }
            if out.len() >= MAX_READABLE_ITEMS || total + length > MAX_READABLE_CHARS {
                cut = true;
                break;
            }
            total += length;
            out.push(item);
        }
    }
    (out, cut)
}

/// What the planner is shown: observation-scoped control ids and the readable
/// text, nothing else. An unreadable read says so and nothing more.
pub fn planner_view(read: &SessionRead) -> Value {
    match &read.screen {
        ScreenRead::Complete(observation) => {
            let controls: Vec<Value> = observation
                .controls
                .iter()
                .map(|control| json!({ "id": control.id, "label": control.label }))
                .collect();
            json!({
                "observation": observation.id,
                "controls": controls,
                "text": read.readable,
            })
        }
        ScreenRead::Unreadable => json!({ "observation": null, "screen": "unreadable" }),
    }
}

/// The answer to "is this text on the screen?", from plain text only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisibleCheck {
    /// The text appears as a whole word or phrase in readable text.
    Visible,
    /// The screen was read completely and the text is not on it.
    NotVisible,
    /// The screen could not be read, so nothing can be said.
    Unreadable,
}

/// Check one needle against the readable text of a fresh read. Matching is on
/// normalized text, and the match must stand on word boundaries.
pub fn check_visible(read: &SessionRead, needle: &str) -> VisibleCheck {
    if matches!(read.screen, ScreenRead::Unreadable) {
        return VisibleCheck::Unreadable;
    }
    let wanted = normalize_live_label(needle);
    if wanted.is_empty() {
        return VisibleCheck::Unreadable;
    }
    let found = read
        .readable
        .iter()
        .any(|item| contains_phrase(&normalize_live_label(item), &wanted));
    if found {
        VisibleCheck::Visible
    } else if read.truncated {
        // Something was dropped, so the text may be on the part not kept.
        VisibleCheck::Unreadable
    } else {
        VisibleCheck::NotVisible
    }
}

fn contains_phrase(haystack: &str, phrase: &str) -> bool {
    haystack.match_indices(phrase).any(|(at, _)| {
        let before = haystack[..at].chars().next_back();
        let after = haystack[at + phrase.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// The centre of a control's bounds, for a tap or a swipe.
pub fn centre_of(rect: Rect) -> (i32, i32) {
    ((rect.0 + rect.2) / 2, (rect.1 + rect.3) / 2)
}

#[cfg(test)]
#[path = "session_view_tests.rs"]
mod tests;
