//! Background-task awareness for interactive Claude turns.
//!
//! In `stream-json` input mode Claude keeps waiting for more stdin after its
//! `result`, so the pump closes stdin to let it exit. But a turn that started
//! background work (`run_in_background` Bash, background `Agent` subagents,
//! `Monitor`) is resumed by the CLI itself when that work finishes — and
//! every approval in the resumed turn needs the same stdin for its
//! `control_response`. Closing stdin early made each of those tool calls
//! fail with "Tool permission request failed: Stream closed".
//!
//! [`BackgroundTracker`] follows the CLI's own list of running tasks, or, for a
//! version without one, counts background starts and completions, so the pump keeps stdin open while work is outstanding,
//! and closes it on the first `result` with nothing pending or after
//! [`BACKGROUND_IDLE_LINGER`] without any output.

use std::time::Duration;

use serde_json::Value;
use tokio::time::Instant;

/// Longest silent wait for outstanding background work after a `result`
/// before stdin is closed anyway (the user can always Stop sooner).
pub const BACKGROUND_IDLE_LINGER: Duration = Duration::from_secs(45 * 60);

/// Background starts/completions seen in one interactive Claude run.
#[derive(Debug, Default)]
pub struct BackgroundTracker {
    started: usize,
    finished: usize,
    /// Tasks that run now, as the CLI itself reports them.
    running: Option<usize>,
    /// `result` events seen; each one after the first is a CLI-resumed turn.
    results: usize,
    /// Set once a `result` arrived while work was still pending.
    lingering: bool,
    last_activity: Option<Instant>,
}

impl BackgroundTracker {
    /// Fold one stdout line (before the parser sees it).
    pub fn observe(&mut self, line: &str) {
        self.last_activity = Some(Instant::now());
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if value.get("subtype").and_then(Value::as_str) == Some("background_tasks_changed") {
            let tasks = value.get("tasks").and_then(Value::as_array);
            self.running = tasks.map(Vec::len);
        }
        self.started += background_starts(&value);
        self.finished += task_notifications(&value);
    }

    /// Account for one `result`; returns true when stdin should close now.
    pub fn on_result(&mut self) -> bool {
        self.results += 1;
        // A turn nobody typed can only come from a finished task, so every
        // resumed `result` proves at least one completion.
        self.finished = self.finished.max(self.results - 1);
        self.lingering = match self.running {
            Some(tasks) => tasks > 0,
            None => self.finished < self.started,
        };
        !self.lingering
    }

    /// While lingering, when stdin should be closed for lack of output.
    pub fn idle_deadline(&self) -> Option<Instant> {
        if !self.lingering {
            return None;
        }
        let since = self.last_activity.unwrap_or_else(Instant::now);
        Some(since + BACKGROUND_IDLE_LINGER)
    }

    /// Stop lingering (stdin was closed after the idle deadline).
    pub fn stop_lingering(&mut self) {
        self.lingering = false;
    }
}

/// Background jobs started by one `assistant` line's `tool_use` blocks.
pub fn background_starts(value: &Value) -> usize {
    if value.get("type").and_then(Value::as_str) != Some("assistant") {
        return 0;
    }
    content_blocks(value)
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter(|block| is_background_tool(block))
        .count()
}

/// Task-completion notifications carried by one `user` / `system` line.
pub fn task_notifications(value: &Value) -> usize {
    match value.get("type").and_then(Value::as_str) {
        Some("system") => {
            let subtype = value.get("subtype").and_then(Value::as_str).unwrap_or("");
            usize::from(subtype.contains("task_notification"))
        }
        Some("user") => content_blocks(value)
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .map(|text| text.matches("<task-notification>").count())
            .sum::<usize>()
            .max(message_text_notifications(value)),
        _ => 0,
    }
}

/// Notifications in a plain-string `message.content`.
fn message_text_notifications(value: &Value) -> usize {
    value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .map_or(0, |text| text.matches("<task-notification>").count())
}

/// The `message.content` array, or nothing.
fn content_blocks(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// Whether a `tool_use` block starts work that finishes after the turn.
fn is_background_tool(block: &Value) -> bool {
    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
    let flag = block
        .get("input")
        .and_then(|input| input.get("run_in_background"))
        .and_then(Value::as_bool);
    match name {
        // Subagents are synchronous unless `run_in_background` is true.
        "Agent" | "Task" => flag == Some(true),
        "Monitor" => true,
        _ => flag == Some(true),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{background_starts, task_notifications, BackgroundTracker};

    fn assistant(blocks: serde_json::Value) -> String {
        json!({"type": "assistant", "message": {"content": blocks}}).to_string()
    }

    fn result_line() -> String {
        json!({"type": "result", "subtype": "success"}).to_string()
    }

    #[test]
    fn counts_background_bash_agents_and_monitors_only() {
        let line = assistant(json!([
            {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}},
            {"type": "tool_use", "name": "Bash",
             "input": {"command": "sleep 9", "run_in_background": true}},
            {"type": "tool_use", "name": "Agent", "input": {"prompt": "sync"}},
            {"type": "tool_use", "name": "Agent",
             "input": {"prompt": "explicit-false", "run_in_background": false}},
            {"type": "tool_use", "name": "Agent",
             "input": {"prompt": "async", "run_in_background": true}},
            {"type": "tool_use", "name": "Task", "input": {"prompt": "sync-task"}},
            {"type": "tool_use", "name": "Monitor", "input": {}},
            {"type": "text", "text": "run_in_background"},
        ]));
        let value = serde_json::from_str(&line).expect("json");
        assert_eq!(background_starts(&value), 3);
    }

    #[test]
    fn notifications_are_read_from_user_and_system_lines() {
        let user = json!({"type": "user", "message": {"content": [
            {"type": "text", "text": "<task-notification><task-id>a</task-id>"}
        ]}});
        assert_eq!(task_notifications(&user), 1);
        let plain = json!({"type": "user", "message": {"content": "<task-notification>"}});
        assert_eq!(task_notifications(&plain), 1);
        let system = json!({"type": "system", "subtype": "task_notification"});
        assert_eq!(task_notifications(&system), 1);
        let quoted = json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "<task-notification>"}
        ]}});
        assert_eq!(task_notifications(&quoted), 0);
    }

    /// Helpers work in the background without being asked to, which only this list shows.
    #[test]
    fn the_cli_itself_says_what_still_runs() {
        let tasks = |ids: &[&str]| {
            let tasks: Vec<_> = ids.iter().map(|id| json!({"task_id": id})).collect();
            json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
                .to_string()
        };
        let mut tracker = BackgroundTracker::default();
        tracker.observe(&assistant(json!([
            {"type": "tool_use", "name": "Agent", "input": {"prompt": "count"}}
        ])));
        tracker.observe(&tasks(&["a"]));
        assert!(!tracker.on_result());
        assert!(tracker.idle_deadline().is_some());
        tracker.observe(&tasks(&[]));
        assert!(tracker.on_result());
    }

    #[test]
    fn plain_turn_closes_stdin_on_its_first_result() {
        let mut tracker = BackgroundTracker::default();
        tracker.observe(&assistant(json!([
            {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}}
        ])));
        tracker.observe(&result_line());
        assert!(tracker.on_result());
        assert!(tracker.idle_deadline().is_none());
    }

    #[test]
    fn background_turn_lingers_until_the_resumed_result() {
        let mut tracker = BackgroundTracker::default();
        tracker.observe(&assistant(json!([
            {"type": "tool_use", "name": "Bash",
             "input": {"command": "sleep 60", "run_in_background": true}}
        ])));
        assert!(!tracker.on_result(), "keep stdin open for the pending task");
        assert!(tracker.idle_deadline().is_some());
        // The CLI resumes by itself once the task finishes.
        assert!(tracker.on_result(), "resumed result with nothing pending");
        assert!(tracker.idle_deadline().is_none());
    }

    #[test]
    fn resumed_turn_that_starts_more_work_keeps_lingering() {
        let mut tracker = BackgroundTracker::default();
        let background = assistant(json!([
            {"type": "tool_use", "name": "Bash",
             "input": {"command": "watch", "run_in_background": true}}
        ]));
        tracker.observe(&background);
        assert!(!tracker.on_result());
        tracker.observe(&background);
        assert!(!tracker.on_result(), "second task still pending");
        tracker.stop_lingering();
        assert!(tracker.idle_deadline().is_none());
    }
}
