//! Skydive assistant core: pure, synchronous planning primitives.
//!
//! Everything here is deterministic and free of async runtimes or platform
//! bindings, so it can be unit-tested on the host and shared by the daemon,
//! the UI and the live voice backends.

pub mod aim;
pub mod clock;
pub mod commands;
pub mod compact;
pub mod draw;
pub mod flow;
pub mod game;
pub mod gui_owl;
pub mod intents;
pub mod lens;
pub mod locked;
pub mod memory;
pub mod safety;
pub mod scroll;
pub mod som;
pub mod stroke;
pub mod words;
pub mod workflow;

pub use aim::aim;
pub use commands::{parse_command_line, AssistantCmd, CoordSpace};
pub use draw::{DrawBudget, DrawCmd, DrawKind};
pub use intents::{resolve_open_intent, validate_intent, ResolvedIntent};
pub use memory::{
    action_edge_id, extract_package, match_action_edge, normalize_goal_template,
    resolve_edge_command, screen_signature, target_signature, templatize_action, ActionEdge,
};
pub use safety::{assess_command, assess_pilot_tool, SafetyAction, SafetyVerdict};
pub use som::{build_som_boxes, compute_zoom_crop, ui_tree_diff_summary, SomBox, UiTreeDiff};
pub use words::in_words;
pub use workflow::{
    default_workflow_name, distill_trace, match_workflow, parse_remember_workflow, RecordedStep,
};

/// One addressable element of an on-screen UI tree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElementNode {
    /// Stable per-snapshot reference such as `e1`.
    pub ref_id: String,
    /// 1-based index used by `tap #1` style commands.
    pub index: u32,
    /// Short Android widget class (`Button`, `EditText`, ...).
    pub role: String,
    pub text: String,
    pub content_desc: String,
    pub resource_id: String,
    pub hint: String,
    /// Text of the surrounding dialog/sheet/alert, when the element sits in one.
    pub dialog_text: String,
    pub clickable: bool,
    pub enabled: bool,
    /// Android `focused="true"` attribute (real target for typing/Enter checks).
    pub focused: bool,
    /// Android `password="true"` attribute.
    pub password: bool,
    /// Whether a switch, checkbox or radio button is on.
    pub checked: bool,
    /// Whether it is the current one, such as the open tab.
    pub selected: bool,
    pub scrollable: bool,
    pub cx: i32,
    pub cy: i32,
    pub width: i32,
    pub height: i32,
}

impl ElementNode {
    /// Every non-empty human-readable label of this element.
    pub fn labels(&self) -> Vec<&str> {
        [
            self.text.as_str(),
            self.content_desc.as_str(),
            self.resource_id.as_str(),
            self.hint.as_str(),
            self.dialog_text.as_str(),
        ]
        .into_iter()
        .filter(|label| !label.is_empty())
        .collect()
    }

    /// Whether this is a list that fills much of the page from top to bottom.
    pub fn is_long_list(&self) -> bool {
        self.scrollable && self.height * 2 > self.width
    }

    /// Whether this element accepts typed text.
    pub fn is_text_input(&self) -> bool {
        const ROLES: [&str; 4] = [
            "EditText",
            "TextField",
            "AutoCompleteTextView",
            "SearchView",
        ];
        let role = self.role.to_ascii_lowercase();
        ROLES
            .iter()
            .any(|hint| role.contains(&hint.to_ascii_lowercase()))
    }
}
