//! Detector for a model re-reading the same workspace content forever.
//!
//! The failure streak in [`super::tool_loop::RunawayGuard`] only sees
//! failing calls. This detector covers the quiet twin: successful built-in
//! `read_file` / `grep_search` / `list_dir` batches that keep returning
//! identical information. One completed provider tool batch is one step. A
//! step is fingerprinted from its ordered calls (canonical arguments with
//! defaults normalised) plus the exact redacted, bounded results the model
//! was shown; only fixed-size SHA-256 digests of the last
//! [`HISTORY_STEPS`] steps are kept, and nothing is ever logged.
//!
//! The pause fires on the newest suffix: the fourth identical step, or the
//! third complete repeat of an exact two- or three-step cycle. Any error,
//! cancellation, mixed batch or non-allowlisted tool clears the history, so
//! a changed result or genuinely new step can never complete an old pattern.

use std::collections::VecDeque;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::tools::{ParsedToolCall, ToolResultData};

/// Identical consecutive steps that pause the turn.
pub const IDENTICAL_STEP_THRESHOLD: usize = 4;
/// Complete repeats of a 2- or 3-step cycle that pause the turn.
pub const CYCLE_REPEAT_THRESHOLD: usize = 3;
/// Digests retained (3 steps x 3 repeats).
pub const HISTORY_STEPS: usize = 9;

type Digest32 = [u8; 32];

/// Per-generation read-loop state; a fresh generation starts empty.
#[derive(Debug, Default)]
pub struct ReadLoopDetector {
    history: VecDeque<Digest32>,
}

impl ReadLoopDetector {
    /// Fold one completed tool batch in; returns `true` when the newest
    /// suffix is a repeat that should pause the turn. `is_mcp` reports names
    /// served by MCP so a colliding MCP tool is never treated as built-in.
    pub fn record_step(
        &mut self,
        calls: &[ParsedToolCall],
        results: &[ToolResultData],
        is_mcp: &dyn Fn(&str) -> bool,
    ) -> bool {
        match step_digest(calls, results, is_mcp) {
            Some(digest) => {
                if self.history.len() == HISTORY_STEPS {
                    self.history.pop_front();
                }
                self.history.push_back(digest);
                self.repeating()
            }
            None => {
                self.history.clear();
                false
            }
        }
    }

    fn repeating(&self) -> bool {
        let n = self.history.len();
        let h = &self.history;
        if n >= IDENTICAL_STEP_THRESHOLD
            && (1..IDENTICAL_STEP_THRESHOLD).all(|i| h[n - 1] == h[n - 1 - i])
        {
            return true;
        }
        [2usize, 3].iter().any(|&period| {
            let span = period * CYCLE_REPEAT_THRESHOLD;
            n >= span && (0..span - period).all(|i| h[n - 1 - i] == h[n - 1 - i - period])
        })
    }
}

fn is_read_tool(name: &str) -> bool {
    matches!(name, "read_file" | "grep_search" | "list_dir")
}

/// Digest of one qualifying step, or `None` when it breaks the pattern.
fn step_digest(
    calls: &[ParsedToolCall],
    results: &[ToolResultData],
    is_mcp: &dyn Fn(&str) -> bool,
) -> Option<Digest32> {
    if calls.is_empty() || calls.len() != results.len() {
        return None;
    }
    let mut hasher = Sha256::new();
    for (call, result) in calls.iter().zip(results) {
        if !is_read_tool(&call.name)
            || is_mcp(&call.name)
            || result.is_error
            || result.id != call.id
            || result.name != call.name
        {
            return None;
        }
        feed(&mut hasher, call.name.as_bytes());
        let mut args = String::new();
        canonical(&normalized_args(call), &mut args);
        feed(&mut hasher, args.as_bytes());
        feed(&mut hasher, result.content.as_bytes());
        feed(&mut hasher, &result.images.len().to_le_bytes());
    }
    Some(hasher.finalize().into())
}

fn feed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Arguments reduced to what the executor actually uses, defaults filled.
fn normalized_args(call: &ParsedToolCall) -> Value {
    let args = &call.arguments;
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_owned);
    let dir = |key: &str| {
        let raw = text(key).unwrap_or_default();
        let trimmed = raw.trim();
        if trimmed == "." || trimmed == "./" {
            String::new()
        } else {
            trimmed.to_owned()
        }
    };
    match call.name.as_str() {
        "read_file" => serde_json::json!({
            "path": text("path").unwrap_or_default(),
            "start_line": args.get("start_line").and_then(Value::as_u64).unwrap_or(1),
            "end_line": args.get("end_line").and_then(Value::as_u64),
        }),
        "grep_search" => serde_json::json!({
            "pattern": text("pattern").unwrap_or_default(),
            "path": dir("path"),
        }),
        _ => serde_json::json!({ "path": dir("path") }),
    }
}

/// Compact JSON with object keys sorted, independent of arrival order.
fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::ReadLoopDetector;
    use crate::provider::tools::{ParsedToolCall, ToolResultData};

    fn call(id: &str, name: &str, arguments: Value) -> ParsedToolCall {
        ParsedToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments,
            thought_signature: None,
        }
    }

    fn result(call: &ParsedToolCall, content: &str, is_error: bool) -> ToolResultData {
        ToolResultData {
            id: call.id.clone(),
            name: call.name.clone(),
            content: content.to_owned(),
            is_error,
            images: Vec::new(),
        }
    }

    fn no_mcp(_: &str) -> bool {
        false
    }

    /// Record one single-call read step reading `path` and returning `body`.
    fn step(det: &mut ReadLoopDetector, id: &str, path: &str, body: &str) -> bool {
        let c = call(id, "read_file", json!({ "path": path }));
        let r = result(&c, body, false);
        det.record_step(&[c], &[r], &no_mcp)
    }

    #[test]
    fn identical_steps_trip_on_the_fourth_not_the_third() {
        let mut det = ReadLoopDetector::default();
        for i in 0..3 {
            assert!(
                !step(&mut det, &format!("id{i}"), "a.rs", "body"),
                "step {i}"
            );
        }
        assert!(step(&mut det, "id3", "a.rs", "body"));
    }

    #[test]
    fn call_ids_and_key_order_do_not_matter() {
        let mut det = ReadLoopDetector::default();
        let shapes = [
            json!({ "path": "a.rs", "start_line": 1 }),
            json!({ "start_line": 1, "path": "a.rs" }),
            json!({ "path": "a.rs" }),
            json!({ "end_line": null, "path": "a.rs", "start_line": 1 }),
        ];
        let mut tripped = Vec::new();
        for (i, args) in shapes.into_iter().enumerate() {
            let c = call(&format!("unique-{i}"), "read_file", args);
            let r = result(&c, "same", false);
            tripped.push(det.record_step(&[c], &[r], &no_mcp));
        }
        assert_eq!(tripped, [false, false, false, true]);
    }

    #[test]
    fn changed_result_or_range_prevents_a_trip() {
        let mut det = ReadLoopDetector::default();
        for i in 0..3 {
            step(&mut det, &format!("i{i}"), "a.rs", "body");
        }
        assert!(!step(&mut det, "i3", "a.rs", "changed body"));
        let mut det = ReadLoopDetector::default();
        for i in 0..3 {
            step(&mut det, &format!("i{i}"), "a.rs", "body");
        }
        let ranged = call("r", "read_file", json!({ "path": "a.rs", "start_line": 2 }));
        let r = result(&ranged, "body", false);
        assert!(!det.record_step(&[ranged], &[r], &no_mcp));
        // Case differences in the path are different reads.
        assert!(!step(&mut det, "c", "A.rs", "body"));
    }

    #[test]
    fn different_searches_and_listings_are_distinct() {
        let mut det = ReadLoopDetector::default();
        for i in 0..20 {
            let c = call(
                &format!("g{i}"),
                "grep_search",
                json!({ "pattern": format!("p{i}") }),
            );
            let r = result(&c, "hit", false);
            assert!(!det.record_step(&[c], &[r], &no_mcp));
        }
        // Default and explicit project-root listings are equivalent.
        let mut det = ReadLoopDetector::default();
        let shapes = [
            json!({}),
            json!({ "path": "." }),
            json!({ "path": "" }),
            json!({}),
        ];
        let mut last = false;
        for (i, args) in shapes.into_iter().enumerate() {
            let c = call(&format!("l{i}"), "list_dir", args);
            let r = result(&c, "a\nb", false);
            last = det.record_step(&[c], &[r], &no_mcp);
        }
        assert!(last);
    }

    fn cycle_trips(pattern: &[&str], repeats: usize) -> Vec<bool> {
        let mut det = ReadLoopDetector::default();
        let mut out = Vec::new();
        for r in 0..repeats {
            for (i, path) in pattern.iter().enumerate() {
                out.push(step(&mut det, &format!("{r}-{i}"), path, path));
            }
        }
        out
    }

    #[test]
    fn two_and_three_step_cycles_trip_on_the_third_repeat() {
        let ab = cycle_trips(&["a", "b"], 3);
        assert_eq!(ab.iter().position(|t| *t), Some(5));
        let ab_two = cycle_trips(&["a", "b"], 2);
        assert!(ab_two.iter().all(|t| !t));
        let abc = cycle_trips(&["a", "b", "c"], 3);
        assert_eq!(abc.iter().position(|t| *t), Some(8));
        let abc_two = cycle_trips(&["a", "b", "c"], 2);
        assert!(abc_two.iter().all(|t| !t));
    }

    #[test]
    fn a_new_step_or_error_breaks_the_cycle() {
        let mut det = ReadLoopDetector::default();
        for r in 0..2 {
            step(&mut det, &format!("a{r}"), "a", "a");
            step(&mut det, &format!("b{r}"), "b", "b");
        }
        // Genuinely new step in the cycle's place.
        assert!(!step(&mut det, "n", "new", "new"));
        assert!(!step(&mut det, "b", "b", "b"));
        // An error clears everything, so the old pattern cannot resume.
        let mut det = ReadLoopDetector::default();
        for r in 0..2 {
            step(&mut det, &format!("a{r}"), "a", "a");
            step(&mut det, &format!("b{r}"), "b", "b");
        }
        let bad = call("e", "read_file", json!({ "path": "zzz" }));
        let r = result(&bad, "no such file", true);
        assert!(!det.record_step(&[bad], &[r], &no_mcp));
        assert!(!step(&mut det, "a", "a", "a"));
        assert!(!step(&mut det, "b", "b", "b"));
    }

    #[test]
    fn multi_call_batches_are_one_step_and_mixed_batches_break() {
        let mut det = ReadLoopDetector::default();
        let mut last = false;
        for i in 0..4 {
            let a = call(&format!("a{i}"), "read_file", json!({ "path": "a" }));
            let b = call(&format!("b{i}"), "list_dir", json!({}));
            let (ra, rb) = (result(&a, "A", false), result(&b, "B", false));
            last = det.record_step(&[a, b], &[ra, rb], &no_mcp);
        }
        assert!(last);
        // Reordering the batch is a different step.
        let mut det = ReadLoopDetector::default();
        for i in 0..3 {
            let a = call(&format!("a{i}"), "read_file", json!({ "path": "a" }));
            let b = call(&format!("b{i}"), "list_dir", json!({}));
            let (ra, rb) = (result(&a, "A", false), result(&b, "B", false));
            det.record_step(&[a, b], &[ra, rb], &no_mcp);
        }
        let a = call("x", "read_file", json!({ "path": "a" }));
        let b = call("y", "list_dir", json!({}));
        let (ra, rb) = (result(&a, "A", false), result(&b, "B", false));
        assert!(!det.record_step(&[b, a], &[rb, ra], &no_mcp));
        // A batch containing an excluded tool never counts.
        let mut det = ReadLoopDetector::default();
        for i in 0..8 {
            let a = call(&format!("a{i}"), "read_file", json!({ "path": "a" }));
            let w = call(&format!("w{i}"), "write_file", json!({ "path": "a" }));
            let (ra, rw) = (result(&a, "A", false), result(&w, "ok", false));
            assert!(!det.record_step(&[a, w], &[ra, rw], &no_mcp));
        }
    }

    #[test]
    fn excluded_tools_and_mcp_collisions_never_trip() {
        for name in ["run_command", "draft_status", "edit_file", "capture_burst"] {
            let mut det = ReadLoopDetector::default();
            for i in 0..10 {
                let c = call(&format!("{i}"), name, json!({}));
                let r = result(&c, "same", false);
                assert!(!det.record_step(&[c], &[r], &no_mcp), "{name}");
            }
        }
        let mut det = ReadLoopDetector::default();
        let collides = |name: &str| name == "read_file";
        for i in 0..10 {
            let c = call(&format!("{i}"), "read_file", json!({ "path": "a" }));
            let r = result(&c, "same", false);
            assert!(!det.record_step(&[c], &[r], &collides));
        }
    }

    #[test]
    fn history_is_bounded_and_fresh_detectors_are_independent() {
        let mut det = ReadLoopDetector::default();
        for i in 0..50 {
            step(&mut det, &format!("{i}"), &format!("f{i}"), "x");
        }
        assert_eq!(det.history.len(), super::HISTORY_STEPS);
        let mut fresh = ReadLoopDetector::default();
        for i in 0..3 {
            step(&mut fresh, &format!("{i}"), "a", "same");
        }
        assert!(!ReadLoopDetector::default().record_step(&[], &[], &no_mcp));
        assert!(step(&mut fresh, "3", "a", "same"));
        let mut other = ReadLoopDetector::default();
        assert!(!step(&mut other, "0", "a", "same"));
    }
}
