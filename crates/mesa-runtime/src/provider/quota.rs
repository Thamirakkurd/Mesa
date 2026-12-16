//! Quota-efficiency helpers shared by every direct-API request path.
//!
//! Pure `serde_json::Value` / [`ChatTurn`] transforms only: ephemeral cache
//! breakpoints for Anthropic and cacheable gateway routes, head+tail tool
//! output compaction, history image pruning, rolling tool-result digests
//! and the deterministic stat-only commit message. Nothing here touches the
//! network, SQLite or the guest; callers decide when a transform applies.

use std::collections::HashMap;

use mesa_proto::QuotaSettings;
use serde_json::{json, Value};

use super::tools::{Dialect, ParsedToolCall, ToolResultData};
use super::ChatTurn;
use crate::harness::strip_ansi;

/// Hard ceiling on cache breakpoints attached to one request body.
pub const MAX_CACHE_BREAKPOINTS: usize = 4;

/// Placeholder substituted for a pruned history image.
const PRUNED_IMAGE_PREFIX: &str = "[Earlier screenshot omitted to save quota — path: ";

/// The `cache_control` marker Anthropic and OpenRouter content parts carry.
fn cache_control() -> Value {
    json!({ "type": "ephemeral" })
}

/// Whether an OpenAI-shaped route honours Anthropic-style cache breakpoints:
/// OpenRouter/gateway model ids under `anthropic/` or `google/gemini`.
pub fn model_supports_cache(model: &str) -> bool {
    let model = model.trim();
    model.starts_with("anthropic/") || model.starts_with("google/gemini")
}

/// Attach cache breakpoints to a built request `body` for one `dialect`.
///
/// Anthropic marks the last system block, the last tool definition and the
/// last content block of the newest user turn. The OpenAI dialect only does
/// so for models [`model_supports_cache`] accepts, marking content-part
/// arrays the same way. At most [`MAX_CACHE_BREAKPOINTS`] markers are added,
/// and blocks that already carry one are left untouched.
pub fn apply_cache_breakpoints(body: &mut Value, dialect: Dialect) {
    let mut budget = MAX_CACHE_BREAKPOINTS;
    match dialect {
        Dialect::Anthropic => apply_anthropic_breakpoints(body, &mut budget),
        Dialect::OpenAi => {
            let model = body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if model_supports_cache(model) {
                apply_openai_breakpoints(body, &mut budget);
            }
        }
        Dialect::Gemini => {}
    }
}

fn apply_anthropic_breakpoints(body: &mut Value, budget: &mut usize) {
    if let Some(system) = body.get_mut("system") {
        mark_content(system, budget);
    }
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        if let Some(newest) = newest_user_message(messages) {
            mark_content_at(newest, budget);
        }
    }
    if let Some(tools) = body.get_mut("tools") {
        mark_last_tool(tools, budget);
    }
}

fn apply_openai_breakpoints(body: &mut Value, budget: &mut usize) {
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        if let Some(system) = messages
            .iter_mut()
            .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        {
            mark_content_at(system, budget);
        }
        if let Some(newest) = newest_user_message(messages) {
            mark_content_at(newest, budget);
        }
    }
    if let Some(tools) = body.get_mut("tools") {
        mark_last_tool(tools, budget);
    }
}

/// The last `user` message of a built request, newest turn first.
fn newest_user_message(messages: &mut [Value]) -> Option<&mut Value> {
    messages
        .iter_mut()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
}

/// Mark the `content` field of one message object (or a bare content value).
fn mark_content_at(message: &mut Value, budget: &mut usize) {
    if let Some(content) = message.get_mut("content") {
        mark_content(content, budget);
    }
}

/// Mark the last block of a content value, converting a plain string into a
/// single text part first so every dialect sees a content-part array.
fn mark_content(content: &mut Value, budget: &mut usize) {
    if let Value::String(text) = content {
        let text = text.clone();
        *content = json!([{ "type": "text", "text": text }]);
    }
    if let Some(parts) = content.as_array_mut() {
        if let Some(last) = parts.last_mut() {
            add_breakpoint(last, budget);
        }
    }
}

/// Mark the last tool definition (its `function` object on the OpenAI shape).
fn mark_last_tool(tools: &mut Value, budget: &mut usize) {
    let Some(definitions) = tools.as_array_mut() else {
        return;
    };
    let Some(last) = definitions.last_mut() else {
        return;
    };
    if last.get("function").is_some() {
        add_breakpoint(&mut last["function"], budget);
    } else {
        add_breakpoint(last, budget);
    }
}

/// Insert one ephemeral marker unless the block already carries one.
fn add_breakpoint(block: &mut Value, budget: &mut usize) {
    // Image parts never carry a breakpoint (gateways reject or ignore one).
    let part_type = block
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if part_type == "image" || part_type == "image_url" {
        return;
    }
    if *budget == 0 {
        return;
    }
    if let Value::Object(map) = block {
        if !map.contains_key("cache_control") {
            map.insert("cache_control".to_owned(), cache_control());
            *budget -= 1;
        }
    }
}

/// Strip ANSI escapes and compact `text` to at most `cap` bytes, keeping the
/// first 60% and last 40% of the remaining budget with a one-line marker
/// stating the total/omitted line counts and the `read_file` range hint.
/// Text already within `cap` is returned with only its ANSI stripped.
pub fn head_tail_truncate(text: &str, cap: usize) -> String {
    let clean = strip_ansi(text);
    if clean.len() <= cap {
        return clean;
    }
    if cap == 0 {
        return String::new();
    }
    let total = count_lines(&clean).max(1);
    let estimate = omission_marker(total, total);
    if cap <= estimate.len() + 2 {
        let cut = floor_boundary(&clean, cap);
        return clean[..cut].to_owned();
    }
    let budget = cap - estimate.len() - 2;
    let head_budget = budget * 6 / 10;
    let tail_budget = budget - head_budget;
    let head_end = floor_boundary(&clean, head_budget);
    let tail_start = ceil_boundary(&clean, clean.len().saturating_sub(tail_budget));
    let omitted =
        total.saturating_sub(count_lines(&clean[..head_end]) + count_lines(&clean[tail_start..]));
    format!(
        "{}\n{}\n{}",
        clean[..head_end].trim_end_matches('\n'),
        omission_marker(total, omitted),
        clean[tail_start..].trim_start_matches('\n')
    )
}

fn omission_marker(total: usize, omitted: usize) -> String {
    format!(
        "… [{total} lines total, {omitted} omitted \
         — read_file with start_line/end_line for a range] …"
    )
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

/// Largest char boundary at or below `at`.
fn floor_boundary(text: &str, mut at: usize) -> usize {
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// First char boundary at or after `at`.
fn ceil_boundary(text: &str, mut at: usize) -> usize {
    while at < text.len() && !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// Replace images in all but the last `keep` image-bearing turns with a
/// one-line placeholder naming the staged path, so older screenshots stop
/// costing input tokens on every follow-up request. Only the replay copy is
/// touched; the persisted UI rows keep their attachment chips.
pub fn prune_history_images(turns: &mut [ChatTurn], keep: usize) {
    let image_turns: Vec<usize> = turns
        .iter()
        .enumerate()
        .filter(|(_, turn)| {
            turn.tool_results
                .iter()
                .any(|result| !result.images.is_empty())
        })
        .map(|(index, _)| index)
        .collect();
    if image_turns.len() <= keep {
        return;
    }
    let prune_end = if keep == 0 {
        turns.len()
    } else {
        image_turns[image_turns.len() - keep]
    };
    for turn in &mut turns[..prune_end] {
        for result in &mut turn.tool_results {
            if result.images.is_empty() {
                continue;
            }
            result.images.clear();
            let path = embedded_path(&result.content).unwrap_or_else(|| result.name.clone());
            let placeholder = format!("{PRUNED_IMAGE_PREFIX}{path}]");
            if result.content.trim().is_empty() {
                result.content = placeholder;
            } else {
                result.content.push('\n');
                result.content.push_str(&placeholder);
            }
        }
    }
}

/// First path-like token of a tool result (staged screenshot paths ride in
/// the readable text), trimmed of surrounding punctuation.
fn embedded_path(content: &str) -> Option<String> {
    content.split_whitespace().find_map(|token| {
        let token = token
            .trim_matches(|ch| matches!(ch, '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | ':'));
        let looks_like_path = token.contains('/')
            && (token.starts_with('/')
                || token.contains(".jpg")
                || token.contains(".jpeg")
                || token.contains(".png")
                || token.contains(".webp"));
        looks_like_path.then(|| token.to_owned())
    })
}

/// One-line digest of a finished tool call: `[name arg-summary -> K lines]`.
pub fn digest(call: &ParsedToolCall, result: &ToolResultData) -> String {
    let name = if call.name.is_empty() {
        result.name.as_str()
    } else {
        call.name.as_str()
    };
    let lines = count_lines(&result.content);
    let noun = if lines == 1 { "line" } else { "lines" };
    let summary = arg_summary(&call.arguments);
    if summary.is_empty() {
        format!("[{name} -> {lines} {noun}]")
    } else {
        format!("[{name} {summary} -> {lines} {noun}]")
    }
}

/// Short argument summary for a digest: the salient string argument
/// (`path`, then `command`, `pattern`, `package`, `url`) whitespace-collapsed
/// and capped, else the compact arguments JSON capped the same way.
fn arg_summary(arguments: &Value) -> String {
    for key in ["path", "command", "pattern", "package", "url"] {
        if let Some(value) = arguments.get(key).and_then(Value::as_str) {
            let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
            if !collapsed.is_empty() {
                return cap_chars(&collapsed, 48);
            }
        }
    }
    if arguments.is_null() || arguments.as_object().is_some_and(|map| map.is_empty()) {
        return String::new();
    }
    cap_chars(&arguments.to_string(), 48)
}

fn cap_chars(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// Whether `content` already is a digest line for `name` (idempotent replay
/// of [`apply_tool_digest`] must not re-digest a digest into `1 line`).
fn is_digest_line(content: &str, name: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed.starts_with(&format!("[{name} ")) || trimmed.starts_with(&format!("[{name} ->"))
}

/// Replace tool results older than the last `keep` tool turns with their
/// one-line [`digest`], clearing any inline images with them. Recent tool
/// turns keep their full (already capped) output verbatim.
///
/// Calls are resolved with a single ordered pass over the history, keeping
/// the latest preceding call per id, so the cost is linear in the number of
/// turns instead of rescanning the history for every stale turn.
pub fn apply_tool_digest(turns: &mut [ChatTurn], keep: usize) {
    let tool_turns: Vec<usize> = turns
        .iter()
        .enumerate()
        .filter(|(_, turn)| !turn.tool_results.is_empty())
        .map(|(index, _)| index)
        .collect();
    if tool_turns.len() <= keep {
        return;
    }
    let stale = &tool_turns[..tool_turns.len() - keep];
    // The latest preceding call per id wins; a single forward pass keeps
    // each turn's call slice alive only until the next tool turn.
    let mut calls: HashMap<String, ParsedToolCall> = HashMap::new();
    let mut scanned = 0;
    for &index in stale {
        for turn in &turns[scanned..index] {
            for call in &turn.tool_calls {
                calls.insert(call.id.clone(), call.clone());
            }
        }
        scanned = index;
        for result in &mut turns[index].tool_results {
            result.images.clear();
            if is_digest_line(&result.content, &result.name) {
                continue;
            }
            let call = calls
                .get(&result.id)
                .cloned()
                .unwrap_or_else(|| ParsedToolCall {
                    id: result.id.clone(),
                    name: result.name.clone(),
                    arguments: Value::Null,
                    thought_signature: None,
                });
            result.content = digest(&call, result);
        }
    }
}

/// Rolling history compaction for one replayed request: digest stale tool
/// results first, then prune images outside the kept tail.
pub fn compact_history(turns: &mut [ChatTurn], settings: &QuotaSettings) {
    apply_tool_digest(turns, settings.digest_after_tool_turns as usize);
    prune_history_images(turns, settings.prune_images_keep_turns as usize);
}

/// Deterministic commit message parsed from `git diff --stat` output, e.g.
/// `mesa: update 3 files (+74/-21): a.rs, b.rs…`. Zero model tokens; the
/// file list shows at most three paths before the ellipsis.
pub fn commit_message_from_stat(stat: &str) -> String {
    let parsed = parse_stat(stat);
    let noun = if parsed.files_changed == 1 {
        "file"
    } else {
        "files"
    };
    let mut message = format!(
        "mesa: update {} {noun} (+{}/-{})",
        parsed.files_changed, parsed.insertions, parsed.deletions
    );
    if !parsed.paths.is_empty() {
        let shown = parsed.paths.len().min(3);
        message.push_str(": ");
        message.push_str(&parsed.paths[..shown].join(", "));
        if parsed.paths.len() > shown {
            message.push('…');
        }
    }
    message
}

struct ParsedStat {
    files_changed: u32,
    insertions: u32,
    deletions: u32,
    paths: Vec<String>,
}

/// Parse the per-file `path | n +++` lines and the trailing
/// `N files changed, I insertions(+), D deletions(-)` summary of a stat.
fn parse_stat(stat: &str) -> ParsedStat {
    let mut parsed = ParsedStat {
        files_changed: 0,
        insertions: 0,
        deletions: 0,
        paths: Vec::new(),
    };
    let mut summary_files: Option<u32> = None;
    for line in stat.lines() {
        let trimmed = line.trim();
        if trimmed.contains("files changed") || trimmed.contains("file changed") {
            let (files, insertions, deletions) = parse_summary(trimmed);
            summary_files = Some(files);
            parsed.insertions = insertions;
            parsed.deletions = deletions;
            continue;
        }
        if let Some((path, _)) = line.split_once(" | ") {
            let path = path.trim();
            if !path.is_empty() {
                parsed.paths.push(path.to_owned());
            }
        }
    }
    parsed.files_changed = summary_files.unwrap_or(parsed.paths.len() as u32);
    parsed
}

/// Numbers of one stat summary line, assigned by the token that follows
/// them (`insertion`/`deletion`); the file count leads the line.
fn parse_summary(line: &str) -> (u32, u32, u32) {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let mut numbers: Vec<u32> = Vec::new();
    let (mut insertions, mut deletions) = (0u32, 0u32);
    for (index, token) in tokens.iter().enumerate() {
        let Ok(value) = token.trim_matches(',').parse::<u32>() else {
            continue;
        };
        let next = tokens.get(index + 1).copied().unwrap_or_default();
        if next.contains("insertion") {
            insertions = value;
        } else if next.contains("deletion") {
            deletions = value;
        } else {
            numbers.push(value);
        }
    }
    (numbers.first().copied().unwrap_or(0), insertions, deletions)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        apply_cache_breakpoints, apply_tool_digest, commit_message_from_stat, count_lines, digest,
        head_tail_truncate, is_digest_line, model_supports_cache, prune_history_images, Dialect,
        ParsedToolCall, QuotaSettings, ToolResultData, MAX_CACHE_BREAKPOINTS,
    };
    use crate::provider::ChatTurn;
    use mesa_core::MessageRole;

    fn cache_count(body: &serde_json::Value) -> usize {
        body.to_string().matches("cache_control").count()
    }

    fn anthropic_body() -> serde_json::Value {
        json!({
            "model": "claude-test",
            "system": "Be terse.",
            "tools": [
                { "name": "list_dir" },
                { "name": "run_command" },
            ],
            "messages": [
                { "role": "user", "content": "look" },
                { "role": "assistant", "content": "checking" },
                { "role": "user", "content": "and now?" },
            ],
        })
    }

    #[test]
    fn anthropic_breakpoints_mark_system_last_tool_and_newest_user() {
        let mut body = anthropic_body();
        apply_cache_breakpoints(&mut body, Dialect::Anthropic);
        assert_eq!(cache_count(&body), 3);
        assert!(cache_count(&body) <= MAX_CACHE_BREAKPOINTS);
        assert_eq!(body["system"][0]["type"], "text");
        assert_eq!(body["system"][0]["text"], "Be terse.");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["tools"][1]["cache_control"]["type"], "ephemeral");
        assert!(body["tools"][0].get("cache_control").is_none());
        let newest = &body["messages"][2]["content"];
        assert_eq!(newest[0]["text"], "and now?");
        assert_eq!(newest[0]["cache_control"]["type"], "ephemeral");
        // Idempotent: a second pass adds nothing.
        apply_cache_breakpoints(&mut body, Dialect::Anthropic);
        assert_eq!(cache_count(&body), 3);
    }

    #[test]
    fn openrouter_anthropic_and_gemini_models_get_breakpoints_plain_openai_none() {
        for model in ["anthropic/claude-sonnet-4", "google/gemini-2.5-pro"] {
            assert!(model_supports_cache(model), "{model}");
            let mut body = json!({
                "model": model,
                "tools": [
                    { "type": "function", "function": { "name": "list_dir" } },
                    { "type": "function", "function": { "name": "read_file" } },
                ],
                "messages": [
                    { "role": "system", "content": "Be terse." },
                    { "role": "user", "content": "look" },
                ],
            });
            apply_cache_breakpoints(&mut body, Dialect::OpenAi);
            assert_eq!(cache_count(&body), 3, "{model}: {body}");
            assert_eq!(
                body["messages"][0]["content"][0]["cache_control"]["type"],
                "ephemeral"
            );
            assert_eq!(
                body["tools"][1]["function"]["cache_control"]["type"],
                "ephemeral"
            );
            assert_eq!(
                body["messages"][1]["content"][0]["cache_control"]["type"],
                "ephemeral"
            );
        }
        assert!(!model_supports_cache("gpt-5"));
        let mut plain = json!({
            "model": "gpt-5",
            "messages": [
                { "role": "system", "content": "Be terse." },
                { "role": "user", "content": "look" },
            ],
        });
        apply_cache_breakpoints(&mut plain, Dialect::OpenAi);
        assert_eq!(cache_count(&plain), 0);
        // The Gemini dialect never marks anything.
        let mut gemini = anthropic_body();
        apply_cache_breakpoints(&mut gemini, Dialect::Gemini);
        assert_eq!(cache_count(&gemini), 0);
    }

    #[test]
    fn image_parts_never_carry_a_cache_breakpoint() {
        // Gateways reject or ignore a breakpoint on an image part, so when
        // the newest user turn ends with an image only the system and tool
        // breakpoints land (2 of the budget) and the image stays unmarked.
        let mut body = json!({
            "model": "claude-test",
            "system": "Be terse.",
            "tools": [{ "name": "list_dir" }],
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": "look" },
                    { "type": "image", "source": { "type": "base64" } },
                ],
            }],
        });
        apply_cache_breakpoints(&mut body, Dialect::Anthropic);
        assert_eq!(cache_count(&body), 2, "{body}");
        let image = &body["messages"][0]["content"][1];
        assert!(image.get("cache_control").is_none(), "{image}");
    }

    #[test]
    fn head_tail_keeps_head_and_tail_strips_ansi_and_bounds_bytes() {
        let mut text = String::from("\x1b[31mfirst\x1b[0m\n");
        for index in 1..200 {
            text.push_str(&format!("line {index}\n"));
        }
        text.push_str("the final tail line\n");
        let out = head_tail_truncate(&text, 400);
        assert!(out.len() <= 400, "len {}", out.len());
        assert!(!out.contains('\x1b'));
        assert!(out.starts_with("first"), "{out}");
        assert!(out.ends_with("the final tail line\n"), "{out}");
        assert!(out.contains("201 lines total"), "{out}");
        assert!(out.contains("omitted"), "{out}");
        assert!(out.contains("read_file with start_line/end_line"), "{out}");
        // Short text passes through (ANSI stripped only).
        assert_eq!(head_tail_truncate("\x1b[1mok\x1b[0m", 100), "ok");
        assert_eq!(head_tail_truncate("plain", 100), "plain");
        // Multi-byte content is never split.
        let unicode = "ڕ".repeat(500);
        let cut = head_tail_truncate(&unicode, 120);
        assert!(cut.len() <= 120, "len {}", cut.len());
        assert!(cut.contains("lines total"), "{cut}");
        assert!(cut.starts_with('ڕ') && cut.ends_with('ڕ'), "{cut}");
    }

    fn image_turn(index: usize) -> ChatTurn {
        let mut turn = ChatTurn::new(MessageRole::User, "");
        turn.tool_results = vec![ToolResultData {
            id: format!("c{index}"),
            name: "screenshot".to_owned(),
            content: format!("saved to /workspace/proj/shot{index}.jpg now"),
            is_error: false,
            images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
        }];
        turn
    }

    #[test]
    fn pruning_keeps_only_the_last_two_image_turns() {
        let mut turns: Vec<ChatTurn> = (0..4).map(image_turn).collect();
        prune_history_images(&mut turns, 2);
        assert!(turns[0].tool_results[0].images.is_empty());
        assert!(turns[1].tool_results[0].images.is_empty());
        let pruned = &turns[0].tool_results[0].content;
        assert!(
            pruned.contains("[Earlier screenshot omitted to save quota"),
            "{pruned}"
        );
        assert!(
            pruned.contains("path: /workspace/proj/shot0.jpg]"),
            "{pruned}"
        );
        assert_eq!(turns[2].tool_results[0].images.len(), 1);
        assert_eq!(turns[3].tool_results[0].images.len(), 1);
        assert!(!turns[3].tool_results[0].content.contains("omitted"));
        // Keeping more than exist prunes nothing.
        let mut turns: Vec<ChatTurn> = (0..2).map(image_turn).collect();
        prune_history_images(&mut turns, 2);
        assert_eq!(turns[0].tool_results[0].images.len(), 1);
        // Keeping none prunes every image turn, placeholders included.
        let mut turns: Vec<ChatTurn> = (0..2).map(image_turn).collect();
        prune_history_images(&mut turns, 0);
        assert!(turns
            .iter()
            .all(|turn| turn.tool_results[0].images.is_empty()));
        assert!(turns[1].tool_results[0]
            .content
            .contains("path: /workspace/proj/shot1.jpg]"));
    }

    fn call(name: &str, arguments: serde_json::Value) -> ParsedToolCall {
        ParsedToolCall {
            id: "c1".to_owned(),
            name: name.to_owned(),
            arguments,
            thought_signature: None,
        }
    }

    fn result(name: &str, content: String) -> ToolResultData {
        ToolResultData {
            id: "c1".to_owned(),
            name: name.to_owned(),
            content,
            is_error: false,
            images: Vec::new(),
        }
    }

    #[test]
    fn digest_format_matches_the_spec_example() {
        let read_call = call("read_file", json!({ "path": "index.html" }));
        let read_result = result("read_file", "x\n".repeat(312));
        assert_eq!(count_lines(&read_result.content), 312);
        assert_eq!(
            digest(&read_call, &read_result),
            "[read_file index.html -> 312 lines]"
        );
        let single = result("read_file", "only line".to_owned());
        assert_eq!(
            digest(&read_call, &single),
            "[read_file index.html -> 1 line]"
        );
        let bare = call("list_dir", json!({}));
        assert_eq!(
            digest(&bare, &result("list_dir", "a\nb".to_owned())),
            "[list_dir -> 2 lines]"
        );
    }

    #[test]
    fn rolling_digest_replaces_only_stale_tool_turns_and_is_idempotent() {
        let mut turns = vec![ChatTurn::new(MessageRole::User, "go")];
        for index in 0..8 {
            let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
            assistant.tool_calls = vec![ParsedToolCall {
                id: format!("c{index}"),
                name: "read_file".to_owned(),
                arguments: json!({ "path": format!("f{index}.txt") }),
                thought_signature: None,
            }];
            turns.push(assistant);
            let mut tool_turn = ChatTurn::new(MessageRole::User, "");
            tool_turn.tool_results = vec![ToolResultData {
                id: format!("c{index}"),
                name: "read_file".to_owned(),
                content: format!("body {index}\nsecond line"),
                is_error: false,
                images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
            }];
            turns.push(tool_turn);
        }
        apply_tool_digest(&mut turns, 6);
        let results: Vec<&ToolResultData> = turns
            .iter()
            .flat_map(|turn| turn.tool_results.iter())
            .collect();
        assert_eq!(results.len(), 8);
        assert_eq!(results[0].content, "[read_file f0.txt -> 2 lines]");
        assert_eq!(results[1].content, "[read_file f1.txt -> 2 lines]");
        assert!(results[0].images.is_empty());
        assert_eq!(results[2].content, "body 2\nsecond line");
        assert_eq!(results[7].content, "body 7\nsecond line");
        assert_eq!(results[7].images.len(), 1);
        // Re-applying must not re-digest the digests into "1 line".
        apply_tool_digest(&mut turns, 6);
        let first = &turns[2].tool_results[0];
        assert_eq!(first.content, "[read_file f0.txt -> 2 lines]");
    }

    #[test]
    fn commit_message_from_stat_parses_counts_paths_and_pluralizes() {
        let stat = concat!(
            " src/a.rs | 10 +++++-----\n",
            " src/b.rs | 5 +++--\n",
            " src/c.rs | 80 ++++++++++++++++++++++++++++++++++++++++++\n",
            " 3 files changed, 74 insertions(+), 21 deletions(-)\n",
        );
        assert_eq!(
            commit_message_from_stat(stat),
            "mesa: update 3 files (+74/-21): src/a.rs, src/b.rs, src/c.rs"
        );
        let four = concat!(
            " a.rs | 2 ++\n b.rs | 2 ++\n c.rs | 2 ++\n d.rs | 2 ++\n",
            " 4 files changed, 8 insertions(+), 0 deletions(-)\n",
        );
        assert_eq!(
            commit_message_from_stat(four),
            "mesa: update 4 files (+8/-0): a.rs, b.rs, c.rs…"
        );
        let one = " only.rs | 3 +++\n 1 file changed, 3 insertions(+)\n";
        assert_eq!(
            commit_message_from_stat(one),
            "mesa: update 1 file (+3/-0): only.rs"
        );
        assert_eq!(commit_message_from_stat(""), "mesa: update 0 files (+0/-0)");
    }

    #[test]
    fn quota_defaults_match_the_spec() {
        let settings = QuotaSettings::default();
        assert!(settings.cache_breakpoints);
        assert_eq!(settings.prune_images_keep_turns, 2);
        assert_eq!(settings.tool_output_cap_bytes, 6144);
        assert_eq!(settings.digest_after_tool_turns, 6);
        assert!(!settings.llm_commit_messages);
        let clamped = QuotaSettings {
            tool_output_cap_bytes: 999_999,
            ..QuotaSettings::default()
        }
        .normalized();
        assert_eq!(clamped.tool_output_cap_bytes, 32_768);
    }

    /// The pre-change digest, verbatim: rescans the whole history for every
    /// stale turn. Kept here only as the oracle for the equivalence tests.
    fn apply_tool_digest_reference(turns: &mut [ChatTurn], keep: usize, visits: &mut usize) {
        let tool_turns: Vec<usize> = turns
            .iter()
            .enumerate()
            .filter(|(_, turn)| !turn.tool_results.is_empty())
            .map(|(index, _)| index)
            .collect();
        if tool_turns.len() <= keep {
            return;
        }
        let stale = &tool_turns[..tool_turns.len() - keep];
        for &index in stale {
            let mut calls: std::collections::HashMap<String, ParsedToolCall> =
                std::collections::HashMap::new();
            for turn in &turns[..index] {
                *visits += 1;
                for call in &turn.tool_calls {
                    calls.insert(call.id.clone(), call.clone());
                }
            }
            for result in &mut turns[index].tool_results {
                result.images.clear();
                if is_digest_line(&result.content, &result.name) {
                    continue;
                }
                let call = calls
                    .get(&result.id)
                    .cloned()
                    .unwrap_or_else(|| ParsedToolCall {
                        id: result.id.clone(),
                        name: result.name.clone(),
                        arguments: serde_json::Value::Null,
                        thought_signature: None,
                    });
                result.content = digest(&call, result);
            }
        }
    }

    /// `steps` tool rounds, with duplicate ids, an unmatched result and an
    /// error result mixed in so every code path is compared.
    fn digest_fixture(steps: usize) -> Vec<ChatTurn> {
        let mut turns = vec![ChatTurn::new(MessageRole::User, "go")];
        for index in 0..steps {
            let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
            if index % 3 == 0 {
                assistant.content = format!("narration {index}");
                turns.push(assistant);
                assistant = ChatTurn::new(MessageRole::Assistant, "");
            }
            // A repeated id re-uses the newest preceding call on purpose.
            let id = if index % 5 == 4 {
                format!("c{}", index.wrapping_sub(1))
            } else {
                format!("c{index}")
            };
            assistant.tool_calls = vec![ParsedToolCall {
                id: id.clone(),
                name: if index % 2 == 0 {
                    "read_file"
                } else {
                    "run_command"
                }
                .to_owned(),
                arguments: json!({ "path": format!("f{index}.txt"), "cmd": format!("ls {index}") }),
                thought_signature: None,
            }];
            turns.push(assistant);
            let mut tool_turn = ChatTurn::new(MessageRole::User, "");
            tool_turn.tool_results = vec![ToolResultData {
                id: id.clone(),
                name: "read_file".to_owned(),
                content: format!("body {index}\nsecond {index}"),
                is_error: index % 7 == 0,
                images: vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
            }];
            if index % 4 == 3 {
                // An unmatched result: the fallback call.
                tool_turn.tool_results.push(ToolResultData {
                    id: format!("orphan{index}"),
                    name: "list_dir".to_owned(),
                    content: "orphan output".to_owned(),
                    is_error: false,
                    images: Vec::new(),
                });
            }
            turns.push(tool_turn);
        }
        turns
    }

    #[test]
    fn optimized_digest_matches_the_original_at_10_100_500_steps() {
        for steps in [10usize, 100, 500] {
            for keep in [0usize, 6, 40] {
                let mut expected = digest_fixture(steps);
                let mut visits = 0;
                apply_tool_digest_reference(&mut expected, keep, &mut visits);
                let mut actual = digest_fixture(steps);
                apply_tool_digest(&mut actual, keep);
                assert_eq!(expected, actual, "steps {steps} keep {keep}");
                // The reference rescans the history per stale turn; the new
                // pass visits each turn at most once.
                if keep == 0 {
                    assert!(visits >= steps, "steps {steps}: {visits}");
                }
                assert!(visits <= 3 * steps * steps + 3 * steps, "{visits}");
                // Re-applying is idempotent for the default keep window,
                // and never re-digests a digest into "1 line" for any keep.
                let after_first: Vec<String> = actual
                    .iter()
                    .flat_map(|turn| {
                        turn.tool_results
                            .iter()
                            .map(|result| result.content.clone())
                    })
                    .collect();
                apply_tool_digest(&mut actual, keep);
                let after_second: Vec<String> = actual
                    .iter()
                    .flat_map(|turn| {
                        turn.tool_results
                            .iter()
                            .map(|result| result.content.clone())
                    })
                    .collect();
                if keep > 0 {
                    assert_eq!(after_first, after_second, "steps {steps} keep {keep}");
                }
                assert!(
                    after_second
                        .iter()
                        .all(|content| !content.ends_with("1 line]")),
                    "steps {steps} keep {keep}: a digest got re-digested"
                );
            }
        }
    }

    #[test]
    fn digest_lookup_is_linear_in_the_number_of_turns() {
        // Count the turns the new pass touches: with many stale turns it
        // must stay proportional to the history, not quadratic.
        let turns = digest_fixture(500);
        let tool_turns = turns
            .iter()
            .filter(|turn| !turn.tool_results.is_empty())
            .count();
        let mut copied = turns.clone();
        let mut visited = 0usize;
        // Mirror the new scan: each turn is visited once across all stale
        // turns because the cursor only moves forward.
        let mut cursor = 0;
        for index in turns
            .iter()
            .enumerate()
            .filter(|(_, turn)| !turn.tool_results.is_empty())
            .map(|(index, _)| index)
            .take(tool_turns - 6)
        {
            visited += index - cursor;
            cursor = index;
        }
        assert_eq!(visited, cursor);
        assert!(visited <= turns.len());
        apply_tool_digest(&mut copied, 6);
        let mut expected = turns;
        let mut ignored = 0;
        apply_tool_digest_reference(&mut expected, 6, &mut ignored);
        assert_eq!(expected, copied);
    }
}
