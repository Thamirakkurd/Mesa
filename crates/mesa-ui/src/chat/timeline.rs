//! Pure turn-activity timeline: API tool-loop calls, CLI harness
//! thinking/tool lines and mesa-pilot calls unified into ordered steps.
//!
//! Prose stays out of this model — a message's Markdown blocks render
//! beside the collapsed activity line, while every tool call and thinking
//! passage lands here. [`build_timeline`] derives steps from the same
//! [`MessageView`] data the old inline tool pills used (trace, tool
//! marks, cleaned thinking text), plus the live stream state for the
//! trailing active step.

/// One step of a turn's activity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineStep {
    /// A finished or running tool invocation with everything the
    /// inspector needs: display title, request payload, human
    /// description and bounded response text.
    Tool {
        title: String,
        request: String,
        description: String,
        response: String,
        /// Image sources for visual pilot tools (screenshots, bursts),
        /// parsed from staged/file references in the bounded result.
        images: Vec<String>,
    },
    /// A passage of model reasoning (API `thinking` or harness prose).
    Thinking { summary: String },
    /// The still-running tail of a live turn, labelled by what the
    /// model is doing right now.
    Active { label: String },
}

/// The ordered activity of one assistant turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Timeline {
    pub steps: Vec<TimelineStep>,
    /// Running → finished tool-call phone-clock entries are not stored
    /// per call; this is the total tool count shown when collapsed.
    pub tool_count: usize,
    /// Wall-clock seconds spent on tools when known, for the collapsed
    /// summary (`Ran 4 tools · 2.1s`). `None` renders no duration part.
    pub elapsed_s: Option<f64>,
    /// Whether the turn is still streaming (drives the sage wave vs the
    /// static completed summary on the collapsed line).
    pub live: bool,
    /// Live `m:ss` turn clock for the running line; empty when settled.
    pub clock: String,
}

impl Timeline {
    /// Whether any activity exists worth collapsing under the reply.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// The trailing live step label, if the turn is still running.
    pub fn live_label(&self) -> Option<&str> {
        match self.steps.last() {
            Some(TimelineStep::Active { label }) => Some(label.as_str()),
            _ => None,
        }
    }

    /// Collapsed summary for the activity line above the reply, e.g.
    /// `Ran 4 tools · 2.1s`. Thinking-only turns read `Thought …` and an
    /// empty timeline explains itself so callers never blank the line.
    pub fn collapsed_label(&self) -> String {
        let count = self.tool_count;
        let base = match count {
            0 => "Thought for a moment".to_owned(),
            1 => "Ran 1 tool".to_owned(),
            n => format!("Ran {n} tools"),
        };
        match self.elapsed_s {
            Some(secs) if secs > 0.0 => format!("{base} · {:.1}s", secs),
            _ => base,
        }
    }
}

/// Build the ordered timeline for one message view.
///
/// Sources, in turn order:
/// - cleaned `thinking` prose → [`TimelineStep::Thinking`] steps
///   (legacy/live `▸` tool-activity lines are lifted out as tools),
/// - `tool_trace` API calls → tool steps positioned by their recorded
///   completed-block marks when present, else appended in trace order,
/// - mesa-pilot visual calls keep their image references on the step,
/// - a streaming turn gets one trailing [`TimelineStep::Active`] step
///   whose label names what is running now.
///
/// No per-call timings are stored, so `elapsed_s` stays unset here;
/// [`Timeline::collapsed_label`] appends a duration only when supplied.
pub fn build_timeline(view: &crate::app_model::MessageView) -> Timeline {
    let mut steps: Vec<TimelineStep> = Vec::new();
    let mut tool_count = 0usize;
    let elapsed_s: Option<f64> = None;

    // Thinking + harness activity lines, in written order.
    let mut pending: Vec<TimelineStep> = Vec::new();
    for line in view.msg.thinking.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('▸') {
            if let Some(step) = harness_tool_step(trimmed) {
                pending.push(step);
            }
        } else if !trimmed.is_empty() {
            push_thinking(&mut pending, trimmed);
        }
    }
    tool_count = pending
        .iter()
        .filter(|s| matches!(s, TimelineStep::Tool { .. }))
        .count();

    // API tool-loop calls, positioned by block marks when recorded.
    let end = view.doc.completed_len();
    let mut positioned: Vec<(usize, TimelineStep)> = Vec::new();
    let mut unpositioned: Vec<TimelineStep> = Vec::new();
    for call in &view.msg.tool_trace {
        let step = tool_step(call);
        match view
            .tool_marks
            .iter()
            .find(|(_, id)| id == &call.id)
            .map(|(block, _)| (*block).min(end))
        {
            Some(at) => positioned.push((at, step)),
            None => unpositioned.push(step),
        }
    }
    tool_count += positioned.len() + unpositioned.len();
    steps.extend(pending);

    // Replayed traces have no marks: fold them before the live tail so
    // ordering stays trace order. Marked calls interleave by block, but
    // the prose blocks themselves live outside the timeline, so marked
    // steps simply append in mark order — never before earlier prose.
    positioned.sort_by_key(|(at, _)| *at);
    steps.extend(positioned.into_iter().map(|(_, step)| step));
    steps.extend(unpositioned);

    let live = view.msg.status == mesa_proto::MessageStatus::Streaming;
    if live {
        steps.push(TimelineStep::Active {
            label: active_label(view),
        });
    }
    // No stored per-call timings exist, so elapsed stays unset here;
    // `collapsed_label` only appends a duration when a caller supplies
    // one, keeping settled summaries honest.

    Timeline {
        steps,
        tool_count,
        elapsed_s,
        live,
        clock: String::new(),
    }
}

/// Label for the trailing active step, mirroring the old status line:
/// pilot capture first, then a running tool, then harness thinking,
/// then plain generation.
fn active_label(view: &crate::app_model::MessageView) -> String {
    if let Some(call) = view
        .msg
        .tool_trace
        .iter()
        .rev()
        .find(|c| c.result.is_none())
    {
        if is_burst_call(&call.name) {
            return "Capturing burst".to_owned();
        }
        if is_shell_call(&call.name) {
            return "Running command".to_owned();
        }
        return format!("Running {}", pretty_tool_name(&call.name));
    }
    // Harness turns narrate in thinking lines; the newest activity line
    // (or plain reasoning) names the wait.
    if let Some(line) = view
        .msg
        .thinking
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
    {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix('▸') {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest.to_owned();
            }
        }
        if !trimmed.is_empty() {
            return "Thinking".to_owned();
        }
    }
    if let Some(text) = view.msg.content.lines().last() {
        if text.contains("Waiting for CI") || text.contains("CI") {
            return "Waiting for CI".to_owned();
        }
    }
    "Thinking".to_owned()
}

/// Append or extend a thinking step: consecutive prose lines merge into
/// one readable passage instead of fragmenting the rail.
fn push_thinking(steps: &mut Vec<TimelineStep>, line: &str) {
    if let Some(TimelineStep::Thinking { summary }) = steps.last_mut() {
        summary.push('\n');
        summary.push_str(line);
    } else {
        steps.push(TimelineStep::Thinking {
            summary: line.to_owned(),
        });
    }
}

/// Parse one harness `▸ name args → result` activity line into a tool
/// step. Returns `None` for lines that carry no call.
fn harness_tool_step(line: &str) -> Option<TimelineStep> {
    let rest = line.strip_prefix('▸')?.trim();
    if rest.is_empty() {
        return None;
    }
    let (call_part, response) = match rest.split_once(" → ") {
        Some((call, resp)) => (call.trim(), resp.trim()),
        None => (rest, ""),
    };
    let (name, request) = match call_part.split_once(' ') {
        Some((n, args)) => (n.trim(), args.trim()),
        None => (call_part, ""),
    };
    if name.is_empty() {
        return None;
    }
    let mut images = Vec::new();
    if is_visual_tool(name) {
        images = image_refs(response);
        if images.is_empty() {
            images = image_refs(request);
        }
    }
    Some(TimelineStep::Tool {
        title: pretty_tool_name(name),
        request: request.to_owned(),
        description: describe_tool(name, request),
        response: response.to_owned(),
        images,
    })
}

/// Build a tool step from one API trace delta.
fn tool_step(call: &mesa_proto::ToolCallDelta) -> TimelineStep {
    let result = call.result.clone().unwrap_or_default();
    let mut images = Vec::new();
    if is_visual_tool(&call.name) {
        images = image_refs(&result);
        if images.is_empty() {
            images = image_refs(&call.arguments);
        }
    }
    TimelineStep::Tool {
        title: pretty_tool_name(&call.name),
        request: call.arguments.clone(),
        description: describe_tool(&call.name, &call.arguments),
        response: result,
        images,
    }
}

/// Human title for a call: `read_file` → `Read file`, `mcp__x__y` and
/// pilot names keep their readable tail.
pub fn pretty_tool_name(name: &str) -> String {
    let tail = name.rsplit("__").next().unwrap_or(name);
    let mut out = String::new();
    for (i, part) in tail.split('_').filter(|p| !p.is_empty()).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() {
        tail.to_owned()
    } else {
        out
    }
}

/// One-line human description of a call for the inspector.
fn describe_tool(name: &str, request: &str) -> String {
    let subject = tool_subject(name, request);
    match name {
        n if is_burst_call(n) => "Capture a burst of device screenshots".to_owned(),
        n if n == "run_command" || n == "bash" || n == "shell" => {
            if subject.is_empty() {
                "Run a shell command".to_owned()
            } else {
                format!("Run `{subject}`")
            }
        }
        n if n.contains("screenshot") => "Capture a device screenshot".to_owned(),
        n if n.contains("read_file") || n == "read" => {
            if subject.is_empty() {
                "Read a file".to_owned()
            } else {
                format!("Read {subject}")
            }
        }
        n if n.contains("write_file") || n.contains("edit") => {
            if subject.is_empty() {
                "Edit a file".to_owned()
            } else {
                format!("Edit {subject}")
            }
        }
        n if n.contains("tap") => "Tap the device screen".to_owned(),
        n if n.contains("swipe") => "Swipe on the device screen".to_owned(),
        n if n.contains("type") => "Type text on device".to_owned(),
        n if n.contains("press") || n.contains("key") => "Press a device key".to_owned(),
        n if n.contains("open_app") => {
            if subject.is_empty() {
                "Open an app".to_owned()
            } else {
                format!("Open {subject}")
            }
        }
        _ => {
            if subject.is_empty() {
                format!("Run {}", pretty_tool_name(name))
            } else {
                format!("{} {subject}", pretty_tool_name(name))
            }
        }
    }
}

/// Best-effort subject (path/command/label) pulled from a JSON request.
fn tool_subject(name: &str, request: &str) -> String {
    for key in ["\"command\"", "\"path\"", "\"file\"", "\"app\"", "\"text\""] {
        if let Some(value) = json_string_value(request, key) {
            if !value.is_empty() {
                return value;
            }
        }
    }
    let _ = name;
    // Bare harness args: first whitespace-free token is usually the path.
    let bare = request.trim();
    if !bare.is_empty() && !bare.starts_with('{') {
        return bare.split_whitespace().next().unwrap_or("").to_owned();
    }
    String::new()
}

/// Extract a quoted JSON string value for `key` without a JSON parser;
/// display-only, so a miss simply yields an empty subject.
fn json_string_value(text: &str, key: &str) -> Option<String> {
    let at = text.find(key)?;
    let rest = &text[at + key.len()..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let inner = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

/// Whether a call name denotes a visual pilot capture.
pub fn is_visual_tool(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("screenshot")
        || n.contains("capture_burst")
        || n.contains("burst")
        || (n.contains("pilot") && n.contains("capture"))
}

/// Whether a call captures a screenshot burst specifically.
pub fn is_burst_call(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("capture_burst") || n.contains("burst")
}

/// Whether a call runs a shell command.
pub fn is_shell_call(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("run_command") || n == "bash" || n == "shell" || n.contains("exec")
}

/// Pull image references (data URLs or `.png`/`.jpg` paths) out of a
/// bounded pilot result so the inspector can render them inline.
pub fn image_refs(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let is_break = |c: char| {
        c.is_whitespace()
            || c == '"'
            || c == '\''
            || c == '('
            || c == ')'
            || c == ','
            || c == '['
            || c == ']'
    };
    for token in text.split(is_break) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let lower = token.to_ascii_lowercase();
        let is_image = token.starts_with("data:image/")
            || lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".webp");
        if is_image && !out.iter().any(|seen| seen == token) {
            out.push(token.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use mesa_proto::{ChatMessage, MessageRole, MessageStatus, ToolCallDelta};

    use super::*;
    use crate::app_model::MessageView;
    use crate::chat::StreamingDoc;

    fn view(thinking: &str, content: &str, trace: Vec<ToolCallDelta>) -> MessageView {
        MessageView {
            msg: ChatMessage {
                id: "m1".to_owned(),
                session_id: "s1".to_owned(),
                role: MessageRole::Assistant,
                content: content.to_owned(),
                thinking: thinking.to_owned(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: 1_000,
                attachment_names: Vec::new(),
                tool_trace: trace,
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            },
            doc: StreamingDoc::default(),
            tool_capped: false,
            tool_marks: Vec::new(),
        }
    }

    fn call(name: &str, args: &str, result: Option<&str>) -> ToolCallDelta {
        ToolCallDelta {
            id: format!("c-{name}"),
            name: name.to_owned(),
            arguments: args.to_owned(),
            result: result.map(str::to_owned),
            failed: false,
        }
    }

    #[test]
    fn groups_harness_lines_into_tools_and_thinking() {
        let v = view(
            "Checking the repo first\n\
             ▸ read_file {\"path\":\"src/main.rs\"} → 42 lines\n\
             Now patching it",
            "Done.",
            Vec::new(),
        );
        let tl = build_timeline(&v);
        assert_eq!(tl.steps.len(), 3, "{tl:?}");
        assert!(matches!(tl.steps[0], TimelineStep::Thinking { .. }));
        match &tl.steps[1] {
            TimelineStep::Tool {
                title,
                request,
                response,
                ..
            } => {
                assert_eq!(title, "Read file");
                assert!(request.contains("src/main.rs"), "{request}");
                assert_eq!(response, "42 lines");
            }
            other => panic!("expected tool, got {other:?}"),
        }
        assert!(matches!(tl.steps[2], TimelineStep::Thinking { .. }));
        assert_eq!(tl.tool_count, 1);
    }

    #[test]
    fn merges_consecutive_thinking_lines() {
        let v = view("First thought\nSecond thought\nThird", "", Vec::new());
        let tl = build_timeline(&v);
        assert_eq!(tl.steps.len(), 1);
        match &tl.steps[0] {
            TimelineStep::Thinking { summary } => {
                assert_eq!(summary, "First thought\nSecond thought\nThird");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn appends_api_trace_in_order_after_thinking() {
        let v = view(
            "Reasoning",
            "Final.",
            vec![
                call("read_file", "{\"path\":\"a.rs\"}", Some("ok a")),
                call(
                    "run_command",
                    "{\"command\":\"cargo test\"}",
                    Some("passed"),
                ),
            ],
        );
        let tl = build_timeline(&v);
        assert_eq!(tl.steps.len(), 3);
        assert_eq!(tl.tool_count, 2);
        match &tl.steps[1] {
            TimelineStep::Tool { title, .. } => assert_eq!(title, "Read file"),
            other => panic!("{other:?}"),
        }
        match &tl.steps[2] {
            TimelineStep::Tool {
                title, description, ..
            } => {
                assert_eq!(title, "Run command");
                assert_eq!(description, "Run `cargo test`");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn pilot_visual_tools_carry_image_refs() {
        let v = view(
            "",
            "",
            vec![call(
                "mesa-pilot__screenshot",
                "{}",
                Some("saved /tmp/shot.png and /tmp/shot2.jpg done"),
            )],
        );
        let tl = build_timeline(&v);
        match &tl.steps[0] {
            TimelineStep::Tool { images, .. } => {
                assert_eq!(images, vec!["/tmp/shot.png", "/tmp/shot2.jpg"]);
            }
            other => panic!("{other:?}"),
        }
        assert!(is_burst_call("capture_burst"));
        assert!(is_visual_tool("mesa-pilot__screenshot"));
    }

    #[test]
    fn live_turn_gets_active_trailing_step_with_label() {
        let mut v = view(
            "Thinking it through",
            "Working…",
            vec![call("run_command", "{}", None)],
        );
        v.msg.status = MessageStatus::Streaming;
        let tl = build_timeline(&v);
        assert!(tl.live);
        assert_eq!(tl.live_label(), Some("Running command"));
        assert!(matches!(tl.steps.last(), Some(TimelineStep::Active { .. })));
    }

    #[test]
    fn live_pilot_burst_and_ci_labels() {
        let mut v = view("", "", vec![call("capture_burst", "{}", None)]);
        v.msg.status = MessageStatus::Streaming;
        assert_eq!(build_timeline(&v).live_label(), Some("Capturing burst"));

        let mut v2 = view("", "Waiting for CI checks", Vec::new());
        v2.msg.status = MessageStatus::Streaming;
        assert_eq!(build_timeline(&v2).live_label(), Some("Waiting for CI"));
    }

    #[test]
    fn collapsed_label_counts_tools_and_duration() {
        let v = view(
            "▸ a {} → x\n▸ b {} → y\n▸ c {} → z\n▸ d {} → w",
            "",
            Vec::new(),
        );
        let mut tl = build_timeline(&v);
        assert_eq!(tl.collapsed_label(), "Ran 4 tools");
        tl.elapsed_s = Some(2.1);
        assert_eq!(tl.collapsed_label(), "Ran 4 tools · 2.1s");
        tl.tool_count = 1;
        assert_eq!(tl.collapsed_label(), "Ran 1 tool · 2.1s");
        tl.tool_count = 0;
        tl.elapsed_s = None;
        assert_eq!(tl.collapsed_label(), "Thought for a moment");
    }

    #[test]
    fn empty_turn_has_no_steps() {
        let v = view("", "Just prose.", Vec::new());
        let tl = build_timeline(&v);
        assert!(tl.is_empty());
        assert_eq!(tl.live_label(), None);
        assert_eq!(tl.collapsed_label(), "Thought for a moment");
    }

    #[test]
    fn image_refs_dedupes_and_ignores_prose() {
        let refs = image_refs("see a.png and b.txt and a.png again plus data:image/png;base64,AAA");
        assert_eq!(refs, vec!["a.png", "data:image/png;base64,AAA"]);
    }
}
