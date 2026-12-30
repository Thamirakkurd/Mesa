//! Newline-delimited JSON-RPC 2.0 MCP server for `mesa-pilot`.
//!
//! Tools validate arguments in Rust and delegate device actions to the
//! Android host, accessibility service, driver or shell. The three
//! closed-loop CI tools live in [`super::ci_tools`] on the same registry.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::{
    apps, burst, ci_tools, input, paths, prompt,
    rish::{self, RishOutput},
    smooth, svg, ui_tree, vision, BridgeLease, CallScope, PilotCall, PilotOwner, PilotService,
};
use crate::provider::tools::ToolWorkspace;
use crate::util::args::{optional_i32, optional_str, optional_u32, required_str};

mod actions;
mod notices;
mod reaction;
mod server;
mod specs;

#[cfg(test)]
mod tests;

use notices::*;
pub(super) use specs::tool;
pub use specs::{builtin_tool_specs, is_read_only_tool, READ_ONLY_TOOL_NAMES};

/// MCP protocol revision implemented by the built-in tool set.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Server name reported by `initialize`.
pub const SERVER_NAME: &str = "mesa-pilot";
/// JSON-RPC parse error.
const PARSE_ERROR: i64 = -32700;
/// JSON-RPC invalid request.
const INVALID_REQUEST: i64 = -32600;
/// JSON-RPC unknown method.
const METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC invalid parameters / unknown tool.
const INVALID_PARAMS: i64 = -32602;
/// Longest `ui_snapshot` text returned to a model.
const MAX_SNAPSHOT_BYTES: usize = 32 * 1024;
/// Longest per-command echo in an input tool result.
const MAX_COMMAND_BYTES: usize = 2 * 1024;
/// Default `wait_for_ui` timeout in seconds.
const DEFAULT_WAIT_TIMEOUT_SEC: u32 = 5;
/// Poll interval for `wait_for_ui` while the deadline has not passed.
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(700);
/// The same with the driver, which reads the screen in a few milliseconds.
const QUICK_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// How long a tap by text waits for a page that is still opening.
const LABEL_WAIT: Duration = Duration::from_secs(4);
/// Between two lines of a drawing, so that no app takes them for a double tap.
const STROKE_GAP: Duration = Duration::from_millis(20);
/// Host-side bound for one `ui_snapshot` dump (device `timeout 6` inside).
const UI_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);
/// Width of the picture that comes with a failure, when the call names none.
const FAILURE_WIDTH: u32 = 480;
/// Default settle delay before an input tool's `screenshot_after` capture.
const DEFAULT_SETTLE_MS: u32 = 800;
/// Longest accepted `settle_ms`.
const MAX_SETTLE_MS: u32 = 5_000;
/// Default `wait_for_stable` timeout in seconds.
const DEFAULT_STABLE_TIMEOUT_SEC: u32 = 5;
/// Default pause between `wait_for_stable` captures.
const DEFAULT_STABLE_INTERVAL_MS: u32 = 400;
/// Host budget in ms per `input motionevent` invocation (each starts `input`).
const MOTION_EVENT_MS: u64 = 400;
/// Host budget in ms per argument token of a long `input keyevent` call.
const KEY_TOKEN_MS: u64 = 20;
/// Upper bound for one input command (a long `draw_path` stroke).
const MAX_INPUT_TIMEOUT: Duration = Duration::from_secs(180);
/// Longest command echoed verbatim in an input result; longer ones
/// (strokes, field clears) are clipped.
const MAX_ECHO_CHARS: usize = 160;

/// One MCP tool contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Result of one tool execution, shaped for MCP `content`.
#[derive(Debug, Clone, Default)]
pub struct ToolOutcome {
    pub text: String,
    /// Inline images as `(mime_type, base64)` pairs, in attachment order.
    pub images: Vec<(String, String)>,
    pub is_error: bool,
}

impl ToolOutcome {
    /// Plain text success content.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Error content; MCP reports it as `isError` rather than a protocol error.
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
            ..Self::default()
        }
    }

    /// Text plus one inline image part.
    pub fn image(mime_type: String, image_base64: String, text: String) -> Self {
        Self::with_images(vec![(mime_type, image_base64)], text)
    }

    /// Text plus any number of inline image parts (e.g. burst sheets).
    pub fn with_images(images: Vec<(String, String)>, text: String) -> Self {
        Self {
            text,
            images,
            is_error: false,
        }
    }

    /// MCP `CallToolResult`.
    pub fn to_json(&self) -> Value {
        let mut content = vec![json!({"type": "text", "text": self.text})];
        for (mime_type, data) in &self.images {
            content.push(json!({
                "type": "image",
                "data": data,
                "mimeType": mime_type,
            }));
        }
        json!({"content": content, "isError": self.is_error})
    }
}

/// JSON-RPC server over the daemon's loopback bridge.
#[derive(Clone)]
pub struct PilotServer {
    service: Arc<PilotService>,
    tools: Vec<ToolSpec>,
    /// Guest workspace for vroot-side burst frame extraction (`ffmpeg`).
    ///
    /// The loopback bridge has no project context, so `capture_burst` falls
    /// back to timed `screencap` there; the API tool loop supplies its
    /// active workspace (see the harness/pilot bridge).
    guest_workspace: Option<ToolWorkspace>,
    /// Owning generation tag for left-Mesa attribution (`None` on the
    /// loopback bridge, whose harness turn consumes the untagged slot).
    gen_tag: Option<String>,
    /// Who this server acts for; decides whether a user Stop already
    /// refuses its calls (see [`super::stop`]).
    scope: CallScope,
}
