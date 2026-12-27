//! Speaks with `codex app-server`, the way in that OpenAI made for other programs: JSON-RPC
//! without its header, one message a line.
//!
//! The server knows threads (chats) and turns (answers). Mesa asks for a turn, hears what the
//! model does, and is asked before a command runs. Codex has a sandbox of its own, but Android
//! allows none of its ways. So it runs without one, and Mesa decides what its mode allows.

use std::collections::{BTreeMap, HashMap};
use std::fs;

use mesa_proto::{
    slug_with_level, split_level_suffix, HarnessId, HarnessModelEntry, PermissionDecision,
    PlanLimit, ToolCallDelta, THINKING_LEVELS,
};
use serde_json::{json, Map, Value};

use super::approval::{only_reads, simple_words};
use super::control::{ControlLine, PendingTool};
use super::permissions::{effective_perm_mode, PermMode};
use super::plan::ask;
use super::run::{HarnessRun, PermissionReply, LAUNCH_TOKEN_ENV};
use super::stream::{is_auth_error, truncate_chars, HarnessEvent, HarnessParser, Usage};
use crate::agents::{DELEGATE_DEPTH_ENV, DELEGATE_MODE_ENV};
use crate::mcp::sync::{free_tools, CODEX_CONFIG_REL};
use crate::own_tasks::mcp::CHAT_ENV;
use crate::shell::ShellLauncher;

const RESULT_LIMIT: usize = 2000;
const DIFF_LIMIT: usize = 8000;
/// The first message of each run.
const HELLO: u64 = 1;

/// What the server is to answer.
enum Asked {
    Hello,
    Thread,
    Turn,
    /// Words of the user while it worked, with their id.
    Words(String, String),
}

/// One run of `codex app-server`, for one chat.
pub struct CodexParser {
    /// What a thread begins and goes on with.
    setup: Value,
    resume: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    mode: PermMode,
    asked: HashMap<u64, Asked>,
    /// The number of the next request.
    next: u64,
    thread: String,
    /// Empty between two answers.
    turn: String,
    /// The prompt, until there is a thread for it.
    prompt: Option<String>,
    /// Words of the user that no answer could take yet.
    held: Vec<(String, String)>,
    replies: Vec<Value>,
    /// Steps that have begun: their name and arguments.
    open: BTreeMap<String, (String, String)>,
    /// The part of the answer or of the thinking that came in pieces.
    streamed: String,
    has_text: bool,
    has_thought: bool,
    plans: usize,
    failed_tries: usize,
    problem: Option<HarnessEvent>,
}

fn request(id: u64, method: &str, params: &Value) -> Value {
    json!({"id": id, "method": method, "params": params})
}

fn hello() -> [Value; 2] {
    let who = json!({"name": "mesa", "title": "Mesa", "version": env!("CARGO_PKG_VERSION")});
    [
        request(HELLO, "initialize", &json!({ "clientInfo": who })),
        json!({"method": "initialized"}),
    ]
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// `gpt-6-sol-high` is the model `gpt-6-sol` with the effort `high`. Mesa makes such names from
/// what each model offers (see [`models_of`]).
fn model_and_effort(slug: &str) -> (Option<String>, Option<String>) {
    let slug = slug.trim();
    if matches!(slug, "" | "default") {
        return (None, None);
    }
    match split_level_suffix(slug) {
        Some((model, level)) => (Some(model.to_owned()), Some(level.to_owned())),
        None => (Some(slug.to_owned()), None),
    }
}

/// The command that the user would type: Codex names the shell around it, too.
fn inner_command(command: &str) -> String {
    match simple_words(command).as_deref() {
        Some([shell, flag, inner])
            if matches!(flag.as_str(), "-lc" | "-c")
                && ["bash", "sh", "zsh"].iter().any(|one| shell.ends_with(one)) =>
        {
            inner.clone()
        }
        _ => command.to_owned(),
    }
}

/// Mesa's MCP servers as Codex wants them. The user's own ones stand in his `config.toml`.
fn servers(launcher: &ShellLauncher) -> Value {
    let ShellLauncher::Vroot { rootfs, .. } = launcher else {
        return json!({});
    };
    let written = fs::read_to_string(rootfs.join(CODEX_CONFIG_REL)).unwrap_or_default();
    let written: Value = serde_json::from_str(&written).unwrap_or_default();
    codex_servers(&written["mcpServers"])
}

fn codex_servers(written: &Value) -> Value {
    let mut all = Map::new();
    for (name, server) in written.as_object().into_iter().flatten() {
        let mut one = Map::new();
        for (theirs, ours) in [
            ("command", "command"),
            ("args", "args"),
            ("env", "env"),
            ("url", "url"),
            ("headers", "http_headers"),
        ] {
            if let Some(value) = server.get(theirs) {
                one.insert(ours.to_owned(), value.clone());
            }
        }
        if one.contains_key("command") {
            // A server gets no variables of Codex but those that are named here.
            one.insert(
                "env_vars".to_owned(),
                json!([
                    CHAT_ENV,
                    LAUNCH_TOKEN_ENV,
                    DELEGATE_DEPTH_ENV,
                    DELEGATE_MODE_ENV
                ]),
            );
        }
        if let Some(free) = free_tools(name) {
            let free = free.iter().map(|tool| {
                let mode = json!({"approval_mode": "approve"});
                ((*tool).to_owned(), mode)
            });
            one.insert("default_tools_approval_mode".to_owned(), json!("prompt"));
            one.insert("tools".to_owned(), Value::Object(free.collect()));
        }
        all.insert(name.clone(), Value::Object(one));
    }
    Value::Object(all)
}

impl CodexParser {
    pub(super) fn new(run: &HarnessRun) -> Self {
        // As with the other CLIs, no mode means that it may work without asking.
        let mode = effective_perm_mode(&run.permission_mode, run.read_only);
        let mode = mode.unwrap_or(PermMode::Auto);
        let (model, effort) = model_and_effort(&run.model);
        let mut setup = json!({
            "cwd": run.guest_cwd.as_deref().unwrap_or("/root"),
            "sandbox": "danger-full-access",
            // `never` would forbid what looks dangerous instead of asking.
            "approvalPolicy": if mode == PermMode::Auto { "on-request" } else { "untrusted" },
            "config": {
                "mcp_servers": servers(&run.launcher),
                "project_doc_fallback_filenames": ["CLAUDE.md"],
            },
        });
        if mode == PermMode::Plan {
            setup["developerInstructions"] = json!(
                "This chat may only read. Commands that only read work, all others and every \
                 change of a file are refused. Do not try them: explain, or say what you would do."
            );
        }
        if let Some(model) = &model {
            setup["model"] = json!(model);
        }
        Self {
            setup,
            resume: run.resume.clone().filter(|id| !id.trim().is_empty()),
            model,
            effort: effort.or_else(|| run.effort.clone()),
            mode,
            asked: HashMap::from([(HELLO, Asked::Hello)]),
            next: HELLO + 1,
            thread: String::new(),
            turn: String::new(),
            prompt: None,
            held: Vec::new(),
            replies: Vec::new(),
            open: BTreeMap::new(),
            streamed: String::new(),
            has_text: false,
            has_thought: false,
            plans: 0,
            failed_tries: 0,
            problem: None,
        }
    }

    fn ask(&mut self, what: Asked, method: &str, params: &Value) {
        self.asked.insert(self.next, what);
        self.replies.push(request(self.next, method, params));
        self.next += 1;
    }

    fn begin_turn(&mut self, words: &str, id: Option<&str>) {
        self.has_text = false;
        self.has_thought = false;
        self.failed_tries = 0;
        self.problem = None;
        let mut params = json!({
            "threadId": self.thread,
            "input": [{"type": "text", "text": words}],
            "summary": "auto",
        });
        for (key, value) in [
            ("model", self.model.as_deref()),
            ("effort", self.effort.as_deref()),
            ("clientUserMessageId", id),
        ] {
            if let Some(value) = value {
                params[key] = json!(value);
            }
        }
        self.ask(Asked::Turn, "turn/start", &params);
    }

    /// Give the words to the answer that is being made now.
    fn steer(&mut self, id: String, words: String) {
        let params = json!({
            "threadId": self.thread,
            "expectedTurnId": self.turn,
            "clientUserMessageId": id,
            "input": [{"type": "text", "text": words}],
        });
        self.ask(Asked::Words(id, words), "turn/steer", &params);
    }

    /// The words that no answer took begin the next one.
    fn go_on_with_words(&mut self) {
        if !self.held.is_empty() && self.turn.is_empty() {
            let (id, words) = self.held.remove(0);
            self.begin_turn(&words, Some(&id));
        }
    }

    fn on_answer(&mut self, message: &Value) -> Vec<HarnessEvent> {
        let id = message["id"].as_u64();
        let Some(what) = id.and_then(|id| self.asked.remove(&id)) else {
            return Vec::new();
        };
        let problem = message["error"]["message"].as_str();
        match (what, problem) {
            (Asked::Words(id, words), Some(_)) => {
                // The answer was over already, or cannot take any.
                self.held.push((id, words));
                self.go_on_with_words();
            }
            (Asked::Words(..), None) => {}
            (_, Some(problem)) => return vec![failure(problem, "")],
            (Asked::Hello, None) => {
                self.replies.push(hello()[1].clone());
                let mut params = self.setup.clone();
                let method = match &self.resume {
                    Some(thread) => {
                        params["threadId"] = json!(thread);
                        params["excludeTurns"] = json!(true);
                        "thread/resume"
                    }
                    None => "thread/start",
                };
                self.ask(Asked::Thread, method, &params);
            }
            (Asked::Thread, None) => {
                self.thread = text(&message["result"]["thread"]["id"]);
                if let Some(prompt) = self.prompt.take() {
                    self.begin_turn(&prompt, None);
                }
                return vec![
                    HarnessEvent::SessionId(self.thread.clone()),
                    HarnessEvent::Steerable,
                ];
            }
            (Asked::Turn, None) => {}
        }
        Vec::new()
    }

    fn on_news(&mut self, method: &str, news: &Value) -> Vec<HarnessEvent> {
        // A helper of the model works in a thread of its own.
        let elsewhere = news["threadId"]
            .as_str()
            .is_some_and(|id| id != self.thread);
        if elsewhere && !self.thread.is_empty() {
            return Vec::new();
        }
        match method {
            "turn/started" => {
                self.turn = text(&news["turn"]["id"]);
                for (id, words) in std::mem::take(&mut self.held) {
                    self.steer(id, words);
                }
            }
            "item/started" => return self.on_item(&news["item"], false),
            "item/completed" => return self.on_item(&news["item"], true),
            "item/agentMessage/delta" => {
                self.has_text = true;
                self.streamed = text(&news["itemId"]);
                return vec![HarnessEvent::Text(text(&news["delta"]))];
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                self.streamed = text(&news["itemId"]);
                self.has_thought = true;
                return vec![HarnessEvent::Thinking(text(&news["delta"]))];
            }
            "item/reasoning/summaryPartAdded" if news["summaryIndex"].as_u64() > Some(0) => {
                return vec![HarnessEvent::Thinking("\n\n".to_owned())];
            }
            "turn/plan/updated" => {
                self.plans += 1;
                return vec![work_list(&news["plan"], self.plans)];
            }
            // A thread that goes on tells the last answer's again.
            "thread/tokenUsage/updated" if news["turnId"] == self.turn.as_str() => {
                return vec![HarnessEvent::Usage(usage(&news["tokenUsage"]["last"]))];
            }
            "account/rateLimits/updated" => {
                let limits = limits(&news["rateLimits"]);
                let some = (!limits.is_empty()).then_some(HarnessEvent::Plan(limits));
                return some.into_iter().collect();
            }
            "error" => return self.on_error(news),
            "turn/completed" => return self.on_end(&news["turn"]),
            _ => {}
        }
        Vec::new()
    }

    fn on_error(&mut self, news: &Value) -> Vec<HarnessEvent> {
        let error = &news["error"];
        if news["willRetry"] == true {
            self.failed_tries += 1;
            // The first one can be an old token, which Codex renews by itself.
            if self.failed_tries > 1 && is_refused(error) {
                let problem = text(&error["message"]);
                return vec![HarnessEvent::AuthRequired(problem)];
            }
            // The first ones are over in a moment.
            let note = (self.failed_tries > 1).then(|| {
                HarnessEvent::Activity("▸ No answer from OpenAI. Trying again".to_owned())
            });
            return note.into_iter().collect();
        }
        self.problem = Some(failure_of(error));
        Vec::new()
    }

    fn on_end(&mut self, turn: &Value) -> Vec<HarnessEvent> {
        self.turn.clear();
        self.streamed.clear();
        // A command that takes long goes on after the answer.
        let mut out: Vec<HarnessEvent> = std::mem::take(&mut self.open)
            .into_iter()
            .map(|(id, (name, arguments))| {
                step(id, name, arguments, Some("It goes on".to_owned()), false)
            })
            .collect();
        if turn["status"] == "failed" {
            let problem = self.problem.take();
            out.push(problem.unwrap_or_else(|| failure_of(&turn["error"])));
            return out;
        }
        out.push(HarnessEvent::Done);
        self.go_on_with_words();
        out
    }

    /// One part of the answer: words, thinking, or a step.
    fn on_item(&mut self, item: &Value, is_done: bool) -> Vec<HarnessEvent> {
        let id = text(&item["id"]);
        let kind = item["type"].as_str().unwrap_or_default();
        match kind {
            "userMessage" if !is_done => {
                let ours = item["clientId"].as_str();
                return ours
                    .map(|id| HarnessEvent::Read(id.to_owned()))
                    .into_iter()
                    .collect();
            }
            "agentMessage" if !is_done => {
                let next = self.has_text.then(|| HarnessEvent::Text("\n\n".to_owned()));
                return next.into_iter().collect();
            }
            "agentMessage" if self.streamed != id => {
                self.has_text = true;
                return vec![HarnessEvent::Text(text(&item["text"]))];
            }
            "reasoning" if !is_done => {
                // After a step, the pause is made elsewhere.
                let next = std::mem::take(&mut self.has_thought);
                return match next {
                    true => vec![HarnessEvent::Thinking("\n\n".to_owned())],
                    false => Vec::new(),
                };
            }
            "reasoning" if self.streamed != id => {
                let parts = item["summary"].as_array().into_iter().flatten();
                let parts: Vec<&str> = parts.filter_map(Value::as_str).collect();
                self.has_thought = !parts.is_empty();
                return match parts.is_empty() {
                    true => Vec::new(),
                    false => vec![HarnessEvent::Thinking(parts.join("\n\n"))],
                };
            }
            "contextCompaction" if !is_done => {
                let note = "▸ Making the conversation shorter".to_owned();
                return vec![HarnessEvent::Activity(note)];
            }
            _ => {}
        }
        let steps = steps_of(item, &id, kind);
        if steps.is_empty() {
            return Vec::new();
        }
        self.has_thought = false;
        let result = is_done.then(|| result_of(item, kind));
        let mut out = Vec::new();
        for (id, name, arguments) in steps {
            match &result {
                Some((said, failed)) => {
                    self.open.remove(&id);
                    out.push(step(id, name, arguments, Some(said.clone()), *failed));
                }
                None => {
                    let kept = (name.clone(), arguments.clone());
                    self.open.insert(id.clone(), kept);
                    out.push(step(id, name, arguments, None, false));
                }
            }
        }
        out
    }

    /// Whether the mode answers for the user. `None`: he is asked.
    fn mode_allows(&self, changes_files: bool, command: &str) -> Option<bool> {
        match self.mode {
            PermMode::Auto => Some(true),
            _ if only_reads(command) => Some(true),
            PermMode::Plan => Some(false),
            PermMode::AcceptEdits => changes_files.then_some(true),
        }
    }
}

impl HarnessParser for CodexParser {
    fn on_line(&mut self, line: &str) -> Vec<HarnessEvent> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        match message["method"].as_str() {
            Some(method) => self.on_news(method, &message["params"]),
            None => self.on_answer(&message),
        }
    }

    fn prompt(&mut self, text: &str) -> Vec<Value> {
        if self.thread.is_empty() {
            self.prompt = Some(text.to_owned());
            return vec![hello()[0].clone()];
        }
        self.begin_turn(text, None);
        self.replies()
    }

    fn say(&mut self, id: &str, text: &str) -> Vec<Value> {
        let (id, words) = (id.to_owned(), text.to_owned());
        if self.turn.is_empty() {
            self.held.push((id, words));
        } else {
            self.steer(id, words);
        }
        self.replies()
    }

    /// Codex takes no words back that it has. It reads them within a moment.
    fn unsay(&mut self, id: &str) -> Vec<Value> {
        self.held.retain(|(held, _)| held != id);
        Vec::new()
    }

    fn replies(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.replies)
    }

    fn question(&mut self, line: &str) -> ControlLine {
        let message: Value = serde_json::from_str(line).unwrap_or_default();
        let (Some(method), Some(id)) = (message["method"].as_str(), message.get("id")) else {
            return ControlLine::NotControl;
        };
        let asks = &message["params"];
        let mut pending = PendingTool {
            request_id: id.to_string(),
            tool_name: String::new(),
            tool_use_id: text(&asks["itemId"]),
            input: json!({}),
            description: text(&asks["reason"]),
        };
        let allows = match method {
            "item/commandExecution/requestApproval" => {
                let command = inner_command(asks["command"].as_str().unwrap_or_default());
                pending.tool_name = "Bash".to_owned();
                pending.input = json!({ "command": command });
                self.mode_allows(false, &command)
            }
            "item/fileChange/requestApproval" => {
                let kept = self.open.range(pending.tool_use_id.clone()..).next();
                let kept = kept.filter(|(id, _)| id.starts_with(&pending.tool_use_id));
                let about = kept.and_then(|(_, (_, about))| serde_json::from_str(about).ok());
                pending.tool_name = "Edit".to_owned();
                pending.input = about.unwrap_or_else(|| json!({}));
                self.mode_allows(true, "")
            }
            "mcpServer/elicitation/request" => {
                let tool = asks["_meta"]["tool_name"].as_str();
                // Another question of a server than whether its tool may be used.
                let Some(tool) = tool else {
                    return ControlLine::Answered(answer(id, &refused_form()));
                };
                let server = asks["serverName"].as_str().unwrap_or_default();
                pending.tool_name = format!("mcp__{server}__{tool}");
                pending.description = text(&asks["message"]);
                pending.input = asks["_meta"]["tool_params"].clone();
                self.mode_allows(false, "")
            }
            "item/tool/requestUserInput" => {
                pending.tool_name = "AskUserQuestion".to_owned();
                pending.input = questions(&asks["questions"]);
                None
            }
            // It has all rights already.
            "item/permissions/requestApproval" => {
                let granted = json!({"permissions": asks["permissions"], "scope": "turn"});
                return ControlLine::Answered(answer(id, &granted));
            }
            _ => {
                return ControlLine::Unsupported {
                    request_id: pending.request_id,
                    subtype: method.to_owned(),
                }
            }
        };
        match allows {
            None => ControlLine::CanUseTool(Box::new(pending)),
            Some(yes) => {
                let decision = match yes {
                    true => PermissionDecision::AllowOnce,
                    false => PermissionDecision::Deny,
                };
                let reply = PermissionReply {
                    decision,
                    ..PermissionReply::default()
                };
                ControlLine::Answered(self.decision(&pending, &reply))
            }
        }
    }

    fn decision(&self, pending: &PendingTool, reply: &PermissionReply) -> Value {
        let yes = reply.decision != PermissionDecision::Deny;
        let result = match pending.tool_name.as_str() {
            "AskUserQuestion" => json!({"answers": answers(&pending.input, reply)}),
            name if name.starts_with("mcp__") => match yes {
                true => json!({"action": "accept", "content": {}, "_meta": null}),
                false => refused_form(),
            },
            _ => json!({"decision": match reply.decision {
                PermissionDecision::AllowOnce => "accept",
                PermissionDecision::AllowForSession => "acceptForSession",
                PermissionDecision::Deny => "decline",
            }}),
        };
        let id = serde_json::from_str(&pending.request_id).unwrap_or_default();
        answer(&id, &result)
    }

    fn unsupported(&self, request_id: &str, what: &str) -> Value {
        let id: Value = serde_json::from_str(request_id).unwrap_or_default();
        let message = format!("Mesa does not know {what}");
        json!({"id": id, "error": {"code": -32601, "message": message}})
    }
}

fn answer(id: &Value, result: &Value) -> Value {
    json!({"id": id, "result": result})
}

fn refused_form() -> Value {
    json!({"action": "decline", "content": null, "_meta": null})
}

/// Its questions in the shape that the page knows from Claude, with their ids.
fn questions(asked: &Value) -> Value {
    let asked = asked.as_array().into_iter().flatten();
    let all = asked.map(|one| {
        json!({
            "id": one["id"], "header": one["header"], "question": one["question"],
            "multiSelect": false, "options": one["options"],
        })
    });
    json!({ "questions": all.collect::<Vec<_>>() })
}

fn answers(asked: &Value, reply: &PermissionReply) -> Value {
    let mut all = Map::new();
    for one in asked["questions"].as_array().into_iter().flatten() {
        let given = reply
            .answers
            .iter()
            .find(|(question, _)| one["question"] == *question);
        let Some((_, given)) = given else {
            continue;
        };
        // The page shows "label — description".
        let options = one["options"].as_array().into_iter().flatten();
        let labels = options.filter_map(|option| option["label"].as_str());
        let mut chosen = labels.filter(|label| {
            let rest = given.strip_prefix(label);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(" — "))
        });
        let chosen = chosen.next().unwrap_or(given.as_str());
        all.insert(text(&one["id"]), json!({ "answers": [chosen] }));
    }
    Value::Object(all)
}

fn step(
    id: String,
    name: String,
    arguments: String,
    result: Option<String>,
    failed: bool,
) -> HarnessEvent {
    HarnessEvent::ToolCall(ToolCallDelta {
        id,
        name,
        arguments,
        result,
        failed,
    })
}

/// The steps in an item, with the names that the page knows from Claude: id, name, arguments.
fn steps_of(item: &Value, id: &str, kind: &str) -> Vec<(String, String, String)> {
    let one = |name: &str, arguments: Value| {
        vec![(id.to_owned(), name.to_owned(), arguments.to_string())]
    };
    match kind {
        "commandExecution" => {
            let command = inner_command(item["command"].as_str().unwrap_or_default());
            one("Bash", json!({ "command": command }))
        }
        "fileChange" => {
            let changes = item["changes"].as_array().into_iter().flatten();
            let steps = changes.enumerate().map(|(nth, change)| {
                let diff = truncate_chars(change["diff"].as_str().unwrap_or_default(), DIFF_LIMIT);
                let path = &change["path"];
                let (name, arguments) = match change["kind"]["type"].as_str() {
                    Some("add") => ("Write", json!({"file_path": path, "content": diff})),
                    Some("delete") => ("Edit", json!({"file_path": path, "change": "deleted"})),
                    _ => ("Edit", json!({"file_path": path, "diff": diff})),
                };
                let id = format!("{id}#{nth}");
                (id, name.to_owned(), arguments.to_string())
            });
            steps.collect()
        }
        "mcpToolCall" => {
            let part = |key: &str| item[key].as_str().unwrap_or_default();
            let name = format!("mcp__{}__{}", part("server"), part("tool"));
            one(&name, item["arguments"].clone())
        }
        "webSearch" => one("WebSearch", json!({"query": item["query"]})),
        "imageView" => one("Read", json!({"file_path": item["path"]})),
        "collabAgentToolCall" if item["tool"] == "spawnAgent" => {
            one("Task", json!({"description": item["prompt"]}))
        }
        _ => Vec::new(),
    }
}

/// What came out of a step, and whether it went wrong.
fn result_of(item: &Value, kind: &str) -> (String, bool) {
    let status = item["status"].as_str().unwrap_or("completed");
    let said = match kind {
        _ if status == "declined" => "It was not allowed".to_owned(),
        "commandExecution" => text(&item["aggregatedOutput"]),
        "mcpToolCall" => {
            let parts = item["result"]["content"].as_array().into_iter().flatten();
            let parts: Vec<&str> = parts.filter_map(|part| part["text"].as_str()).collect();
            match item["error"]["message"].as_str() {
                Some(problem) => problem.to_owned(),
                None => parts.join("\n"),
            }
        }
        _ => String::new(),
    };
    let bad_end = item["exitCode"].as_i64().is_some_and(|code| code != 0);
    let failed = bad_end || !matches!(status, "completed" | "inProgress");
    (truncate_chars(&said, RESULT_LIMIT), failed)
}

/// Its plan for the work, as Claude's list.
fn work_list(plan: &Value, nth: usize) -> HarnessEvent {
    let steps = plan.as_array().into_iter().flatten();
    let todos = steps.map(|step| {
        let status = match step["status"].as_str() {
            Some("inProgress") => "in_progress",
            Some("completed") => "completed",
            _ => "pending",
        };
        json!({"content": step["step"], "status": status})
    });
    let arguments = json!({ "todos": todos.collect::<Vec<_>>() }).to_string();
    let id = format!("plan-{nth}");
    step(
        id,
        "TodoWrite".to_owned(),
        arguments,
        Some(String::new()),
        false,
    )
}

fn usage(last: &Value) -> Usage {
    let count = |key: &str| {
        let count = last[key].as_u64().unwrap_or(0);
        u32::try_from(count).unwrap_or(u32::MAX)
    };
    Usage {
        input: count("inputTokens"),
        output: count("outputTokens"),
        cached: count("cachedInputTokens"),
        thinking: count("reasoningOutputTokens"),
    }
}

/// OpenAI does not know who asks (401).
fn is_refused(error: &Value) -> bool {
    let kinds = error["codexErrorInfo"].as_object().into_iter().flatten();
    kinds
        .into_iter()
        .any(|(_, why)| why["httpStatusCode"] == 401)
}

fn failure_of(error: &Value) -> HarnessEvent {
    let kind = error["codexErrorInfo"].as_str().unwrap_or_default();
    failure(error["message"].as_str().unwrap_or("It broke off"), kind)
}

fn failure(problem: &str, kind: &str) -> HarnessEvent {
    match kind == "unauthorized" || is_auth_error(problem) {
        true => HarnessEvent::AuthRequired(problem.to_owned()),
        false => HarnessEvent::Error(problem.to_owned()),
    }
}

/// The limits of the plan: a short one, and a long one.
fn limits(said: &Value) -> Vec<PlanLimit> {
    let windows = [&said["primary"], &said["secondary"]];
    let read = windows.into_iter().filter_map(|window| {
        let minutes = window["windowDurationMins"].as_u64()?;
        let key = match minutes {
            300 => "five_hour".to_owned(),
            10_080 => "seven_day".to_owned(),
            _ => format!("hours_{}", minutes.div_ceil(60)),
        };
        let percent = window["usedPercent"].as_i64()?.clamp(0, 100);
        Some(PlanLimit {
            key,
            percent: u8::try_from(percent).unwrap_or(100),
            resets_at_ms: window["resetsAt"].as_u64().unwrap_or(0) * 1000,
            group: String::new(),
        })
    });
    read.collect()
}

/// Ask Codex one thing, without a chat and without any AI.
async fn ask_codex(launcher: &ShellLauncher, method: &str) -> Result<Value, String> {
    let id = HELLO + 1;
    let [first, second] = hello();
    let lines = [first, second, request(id, method, &json!({}))];
    let args = codex_args();
    let said = ask(launcher, HarnessId::Codex, args, &lines, |line| {
        line["id"] == id && line.get("method").is_none()
    });
    let said = said.await?;
    match said["error"]["message"].as_str() {
        Some(problem) => Err(problem.to_owned()),
        None => Ok(said["result"].clone()),
    }
}

pub(super) fn codex_args() -> Vec<String> {
    ["codex", "app-server"].map(str::to_owned).to_vec()
}

/// How much of the plan is used. An empty answer: signed in with a key, and so without one.
pub(super) async fn codex_plan(launcher: &ShellLauncher) -> Result<Vec<PlanLimit>, String> {
    let said = ask_codex(launcher, "account/rateLimits/read").await?;
    Ok(limits(&said["rateLimits"]))
}

/// The models of the signed-in account.
pub async fn codex_models(launcher: &ShellLauncher) -> Option<Vec<HarnessModelEntry>> {
    let said = ask_codex(launcher, "model/list").await.ok()?;
    let models = models_of(&said);
    (!models.is_empty()).then_some(models)
}

/// One entry for each effort that a model offers and Mesa has a name for.
fn models_of(said: &Value) -> Vec<HarnessModelEntry> {
    let all = said["data"].as_array().into_iter().flatten();
    let shown = all.filter(|model| model["hidden"] != true);
    let entries = shown.flat_map(|model| {
        let (slug, name) = (text(&model["model"]), text(&model["displayName"]));
        let offers = model["supportedReasoningEfforts"].as_array();
        let offers = offers.into_iter().flatten();
        let offers: Vec<&str> = offers
            .filter_map(|effort| effort["reasoningEffort"].as_str())
            .collect();
        let mut levels = THINKING_LEVELS
            .iter()
            .filter(|level| offers.contains(level))
            .map(|level| HarnessModelEntry {
                slug: slug_with_level(&slug, level),
                display_name: name.clone(),
            })
            .collect::<Vec<_>>();
        if levels.is_empty() {
            levels.push(HarnessModelEntry {
                slug,
                display_name: name,
            });
        }
        levels
    });
    entries.filter(|entry| !entry.slug.is_empty()).collect()
}

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;
