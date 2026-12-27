use std::path::PathBuf;

use mesa_proto::ToolCallDelta;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::super::permissions::PermMode;
use super::*;

/// A run in `mode`, whose thread and first turn have begun.
fn working(mode: &str) -> CodexParser {
    let mut parser = begun(mode, None);
    assert_eq!(parser.replies().len(), 2);
    let line = r#"{"id":2,"result":{"thread":{"id":"t1"}}}"#;
    let begins = [
        HarnessEvent::SessionId("t1".to_owned()),
        HarnessEvent::Steerable,
    ];
    assert_eq!(parser.on_line(line), begins);
    let sent = parser.replies();
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "say hi");
    assert_eq!(sent[0]["params"]["model"], "gpt-6-sol");
    assert_eq!(sent[0]["params"]["effort"], "high");
    let line = r#"{"method":"turn/started","params":{"threadId":"t1","turn":{"id":"u1"}}}"#;
    assert_eq!(parser.on_line(line), []);
    parser
}

/// A run that has said hello.
fn begun(mode: &str, resume: Option<&str>) -> CodexParser {
    let run = HarnessRun {
        id: HarnessId::Codex,
        model: "gpt-6-sol-high".to_owned(),
        permission_mode: mode.to_owned(),
        resume: resume.map(str::to_owned),
        guest_cwd: Some("/workspace/app".to_owned()),
        message_id: "m".to_owned(),
        generation_id: 1,
        token: CancellationToken::new(),
        events: mpsc::unbounded_channel().0,
        launcher: ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        },
        workspace: None,
        prompt: String::new(),
        read_only: false,
        fresh_prompt: None,
        steer: None,
        extra_env: Vec::new(),
        permission_tx: None,
        chat_session_id: String::new(),
        source_label: String::new(),
        plan_mode: false,
        effort: None,
        agy_settings: None,
        pilot: None,
    };
    let mut parser = CodexParser::new(&run);
    let hello = parser.prompt("say hi");
    assert_eq!(hello[0]["method"], "initialize");
    let line = r#"{"id":1,"result":{"userAgent":"mesa/0.180.0 (Ubuntu 24.4.0; aarch64)"}}"#;
    assert_eq!(parser.on_line(line), []);
    parser
}

fn item(state: &str, item: &Value) -> String {
    let params = json!({"threadId": "t1", "turnId": "u1", "item": item});
    json!({"method": format!("item/{state}"), "params": params}).to_string()
}

fn call(event: &HarnessEvent) -> &ToolCallDelta {
    match event {
        HarnessEvent::ToolCall(call) => call,
        other => panic!("no step: {other:?}"),
    }
}

fn ends(status: &str) -> String {
    let turn = json!({"id": "u1", "status": status, "error": null});
    json!({"method": "turn/completed", "params": {"threadId": "t1", "turn": turn}}).to_string()
}

#[test]
fn a_thread_begins_with_the_mode_of_the_chat() {
    let mut parser = begun("workspace-write", None);
    let sent = parser.replies();
    assert_eq!(sent[0]["method"], "initialized");
    assert_eq!(sent[1]["method"], "thread/start");
    let asks = &sent[1]["params"];
    assert_eq!(asks["approvalPolicy"], "untrusted");
    assert_eq!(asks["cwd"], "/workspace/app");
    assert_eq!(asks["model"], "gpt-6-sol");
    assert!(asks.get("developerInstructions").is_none());

    let asks = &begun("", None).replies()[1]["params"].clone();
    assert_eq!(asks["approvalPolicy"], "on-request");

    let sent = begun("read-only", Some("t0")).replies();
    assert_eq!(sent[1]["method"], "thread/resume");
    assert_eq!(sent[1]["params"]["threadId"], "t0");
    assert!(sent[1]["params"]["developerInstructions"].is_string());
}

#[test]
fn words_and_thinking_come_in_pieces_and_only_once() {
    let mut parser = working("");
    let text = |text: &str| HarnessEvent::Text(text.to_owned());
    let thinking = |text: &str| HarnessEvent::Thinking(text.to_owned());
    let delta = |method: &str, id: &str, delta: &str| {
        let params = json!({"threadId": "t1", "turnId": "u1", "itemId": id, "delta": delta});
        json!({"method": method, "params": params}).to_string()
    };
    let mut events = Vec::new();
    for line in [
        item(
            "started",
            &json!({"type": "reasoning", "id": "r1", "summary": []}),
        ),
        delta("item/reasoning/summaryTextDelta", "r1", "Hm"),
        item(
            "completed",
            &json!({"type": "reasoning", "id": "r1", "summary": ["Hm"]}),
        ),
        item(
            "started",
            &json!({"type": "agentMessage", "id": "m1", "text": ""}),
        ),
        delta("item/agentMessage/delta", "m1", "Hel"),
        delta("item/agentMessage/delta", "m1", "lo"),
        item(
            "completed",
            &json!({"type": "agentMessage", "id": "m1", "text": "Hello"}),
        ),
        // This one comes whole.
        item(
            "started",
            &json!({"type": "agentMessage", "id": "m2", "text": ""}),
        ),
        item(
            "completed",
            &json!({"type": "agentMessage", "id": "m2", "text": "Bye"}),
        ),
    ] {
        events.extend(parser.on_line(&line));
    }
    let wanted = [
        thinking("Hm"),
        text("Hel"),
        text("lo"),
        text("\n\n"),
        text("Bye"),
    ];
    assert_eq!(events, wanted);
    // Another thread is a helper's.
    let other = r#"{"method":"item/agentMessage/delta","params":{"threadId":"t9","delta":"x"}}"#;
    assert_eq!(parser.on_line(other), []);
}

#[test]
fn steps_have_the_names_that_the_page_knows() {
    let mut parser = working("");
    let mut command = json!({
        "type": "commandExecution", "id": "c1", "status": "inProgress",
        "command": "/bin/bash -lc \"sed -n '1,5p' notes.txt && ls\"",
    });
    let events = parser.on_line(&item("started", &command));
    assert_eq!(call(&events[0]).name, "Bash");
    let arguments = json!({"command": "sed -n '1,5p' notes.txt && ls"});
    assert_eq!(call(&events[0]).arguments, arguments.to_string());
    assert_eq!(call(&events[0]).result, None);
    command["status"] = json!("completed");
    command["aggregatedOutput"] = json!("hello world\n");
    command["exitCode"] = json!(1);
    let events = parser.on_line(&item("completed", &command));
    assert_eq!(call(&events[0]).result.as_deref(), Some("hello world\n"));
    assert!(call(&events[0]).failed);

    let change = json!({"type": "fileChange", "id": "f1", "status": "declined", "changes": [
        {"path": "/w/new.txt", "kind": {"type": "add"}, "diff": "first line\n"},
        {"path": "/w/notes.txt", "kind": {"type": "update"}, "diff": "@@ -1 +1 @@\n-a\n+b\n"},
    ]});
    let events = parser.on_line(&item("completed", &change));
    let names: Vec<&str> = events.iter().map(|e| call(e).name.as_str()).collect();
    assert_eq!(names, ["Write", "Edit"]);
    assert!(events.iter().all(|event| call(event).failed));

    let tool = json!({
        "type": "mcpToolCall", "id": "x1", "server": "mesa-tasks", "tool": "list_own_tasks",
        "status": "completed", "arguments": {}, "result": {"content": [{"text": "none"}]},
    });
    let events = parser.on_line(&item("completed", &tool));
    assert_eq!(call(&events[0]).name, "mcp__mesa-tasks__list_own_tasks");
    assert_eq!(call(&events[0]).result.as_deref(), Some("none"));

    // What still runs at the end is closed: its end may never come.
    parser.on_line(&item(
        "started",
        &json!({"type": "webSearch", "id": "w1", "query": "a"}),
    ));
    let events = parser.on_line(&ends("completed"));
    assert_eq!(call(&events[0]).name, "WebSearch");
    assert!(call(&events[0]).result.is_some());
    assert_eq!(events[1], HarnessEvent::Done);
}

#[test]
fn a_mode_answers_what_it_can_and_asks_for_the_rest() {
    let command = |command: &str| {
        let params = json!({"threadId": "t1", "itemId": "c1", "command": command});
        let method = "item/commandExecution/requestApproval";
        json!({"id": 7, "method": method, "params": params}).to_string()
    };
    let change = json!({"id": 8, "method": "item/fileChange/requestApproval",
        "params": {"threadId": "t1", "itemId": "f1"}})
    .to_string();
    let says = |parser: &mut CodexParser, line: &str| match parser.question(line) {
        ControlLine::Answered(answer) => Some(answer["result"]["decision"].clone()),
        ControlLine::CanUseTool(_) => None,
        other => panic!("{other:?}"),
    };
    let (read, build) = (command("rg -n mesa src | head"), command("cargo build"));
    let (yes, no) = (Some(json!("accept")), Some(json!("decline")));
    for (mode, reads, builds, changes) in [
        ("", &yes, &yes, &yes),
        ("danger-full-access", &yes, &yes, &yes),
        ("workspace-write", &yes, &None, &yes),
        ("read-only", &yes, &no, &no),
    ] {
        let mut parser = working(mode);
        assert_eq!(&says(&mut parser, &read), reads, "{mode}");
        assert_eq!(&says(&mut parser, &build), builds, "{mode}");
        assert_eq!(&says(&mut parser, &change), changes, "{mode}");
    }
    let mut parser = working("workspace-write");
    let ControlLine::CanUseTool(asked) = parser.question(&build) else {
        panic!("no question");
    };
    assert_eq!(asked.tool_name, "Bash");
    assert_eq!(asked.input, json!({"command": "cargo build"}));
    let reply = PermissionReply {
        decision: PermissionDecision::AllowForSession,
        ..PermissionReply::default()
    };
    let wanted = json!({"id": 7, "result": {"decision": "acceptForSession"}});
    assert_eq!(parser.decision(&asked, &reply), wanted);
    // An ordinary line is no question.
    assert!(matches!(
        parser.question(&ends("completed")),
        ControlLine::NotControl
    ));
    assert!(matches!(
        parser.question(r#"{"id":9,"method":"something/new","params":{}}"#),
        ControlLine::Unsupported { .. }
    ));
}

#[test]
fn a_question_goes_to_the_user_and_his_answer_back() {
    let mut parser = working("");
    let line = json!({"id": "q-1", "method": "item/tool/requestUserInput", "params": {
        "threadId": "t1", "itemId": "i1", "questions": [{
            "id": "colour", "header": "Colour", "question": "Which one?",
            "options": [{"label": "Red", "description": "Warm"}, {"label": "Red wine"}],
        }],
    }});
    let ControlLine::CanUseTool(asked) = parser.question(&line.to_string()) else {
        panic!("no question");
    };
    assert_eq!(asked.tool_name, "AskUserQuestion");
    assert_eq!(asked.input["questions"][0]["question"], "Which one?");
    let answer = |given: &str| {
        let reply = PermissionReply {
            decision: PermissionDecision::AllowOnce,
            answers: vec![("Which one?".to_owned(), given.to_owned())],
            ..PermissionReply::default()
        };
        let answer = parser.decision(&asked, &reply);
        assert_eq!(answer["id"], "q-1");
        answer["result"]["answers"]["colour"]["answers"][0].clone()
    };
    assert_eq!(answer("Red — Warm"), "Red");
    assert_eq!(answer("Red wine"), "Red wine");
    assert_eq!(answer("Blue"), "Blue");
}

#[test]
fn words_while_it_works_go_into_the_answer_or_begin_the_next() {
    let mut parser = working("");
    let sent = parser.say("m_5", "also this");
    assert_eq!(sent[0]["method"], "turn/steer");
    assert_eq!(sent[0]["params"]["expectedTurnId"], "u1");
    let message = json!({"type": "userMessage", "id": "x", "clientId": "m_5"});
    let read = HarnessEvent::Read("m_5".to_owned());
    assert_eq!(parser.on_line(&item("started", &message)), [read]);

    // The answer ends in the same moment.
    let id = parser.say("m_6", "and that")[0]["id"].clone();
    assert_eq!(parser.on_line(&ends("completed")), [HarnessEvent::Done]);
    let refused = json!({"id": id, "error": {"code": -32600, "message": "no active turn"}});
    assert_eq!(parser.on_line(&refused.to_string()), []);
    let sent = parser.replies();
    assert_eq!(sent[0]["method"], "turn/start");
    assert_eq!(sent[0]["params"]["clientUserMessageId"], "m_6");
    assert_eq!(sent[0]["params"]["input"][0]["text"], "and that");

    // Taken back before the next turn has begun.
    assert_eq!(parser.say("m_7", "wait"), Vec::<Value>::new());
    parser.unsay("m_7");
    let line = r#"{"method":"turn/started","params":{"threadId":"t1","turn":{"id":"u2"}}}"#;
    parser.on_line(line);
    assert_eq!(parser.replies(), Vec::<Value>::new());
}

#[test]
fn a_failure_says_why() {
    let error = |message: &str, kind: &str, again: bool| {
        let error = json!({"message": message, "codexErrorInfo": kind});
        let params = json!({"threadId": "t1", "turnId": "u1", "error": error, "willRetry": again});
        json!({"method": "error", "params": params}).to_string()
    };
    let mut parser = working("");
    assert_eq!(parser.on_line(&error("Reconnecting", "other", true)), []);
    assert_eq!(
        parser.on_line(&error("Reconnecting", "other", true)).len(),
        1
    );
    let limit = "You've hit your usage limit";
    assert_eq!(
        parser.on_line(&error(limit, "usageLimitExceeded", false)),
        []
    );
    let failed = HarnessEvent::Error(limit.to_owned());
    assert_eq!(parser.on_line(&ends("failed")), [failed]);

    let mut parser = working("");
    let refused = json!({"message": "Reconnecting... 2/5", "codexErrorInfo":
        {"responseStreamDisconnected": {"httpStatusCode": 401}}});
    let params = json!({"threadId": "t1", "error": refused, "willRetry": true});
    let refused = json!({"method": "error", "params": params}).to_string();
    assert_eq!(parser.on_line(&refused), []);
    assert!(matches!(
        parser.on_line(&refused)[0],
        HarnessEvent::AuthRequired(_)
    ));

    let mut parser = working("");
    parser.on_line(&error("Your session has ended", "unauthorized", false));
    assert!(matches!(
        parser.on_line(&ends("failed"))[0],
        HarnessEvent::AuthRequired(_)
    ));
}

#[test]
fn usage_and_limits_have_mesas_shape() {
    let mut parser = working("");
    let used = |turn: &str| {
        let last = json!({"inputTokens": 1200, "cachedInputTokens": 1000, "outputTokens": 50,
            "reasoningOutputTokens": 10});
        let params = json!({"threadId": "t1", "turnId": turn, "tokenUsage": {"last": last}});
        json!({"method": "thread/tokenUsage/updated", "params": params}).to_string()
    };
    let usage = Usage {
        input: 1200,
        output: 50,
        cached: 1000,
        thinking: 10,
    };
    assert_eq!(parser.on_line(&used("u1")), [HarnessEvent::Usage(usage)]);
    assert_eq!(parser.on_line(&used("u0")), []);

    let said = json!({
        "primary": {"usedPercent": 25, "windowDurationMins": 300, "resetsAt": 1_730_947_200},
        "secondary": {"usedPercent": 101, "windowDurationMins": 10_080, "resetsAt": null},
    });
    let read = limits(&said);
    assert_eq!(
        (read[0].key.as_str(), read[0].percent, read[0].resets_at_ms),
        ("five_hour", 25, 1_730_947_200_000)
    );
    assert_eq!(
        (read[1].key.as_str(), read[1].percent, read[1].resets_at_ms),
        ("seven_day", 100, 0)
    );
    assert_eq!(limits(&json!({"primary": null, "secondary": null})), []);
}

#[test]
fn a_model_stands_once_for_each_of_its_efforts() {
    let said = json!({"data": [
        {"model": "gpt-6-sol", "displayName": "GPT-6-Sol", "hidden": false,
            "supportedReasoningEfforts": [
                {"reasoningEffort": "medium"}, {"reasoningEffort": "low"},
                {"reasoningEffort": "xhigh"}, {"reasoningEffort": "ultra"},
                {"reasoningEffort": "max"}, {"reasoningEffort": "new"}]},
        {"model": "gpt-6-old", "displayName": "GPT-6-Old", "hidden": true},
        {"model": "gpt-6-luna", "displayName": "GPT-6-Luna", "hidden": false,
            "supportedReasoningEfforts": []},
    ]});
    let slugs: Vec<String> = models_of(&said).into_iter().map(|m| m.slug).collect();
    let wanted = [
        "gpt-6-sol-low",
        "gpt-6-sol-medium",
        "gpt-6-sol-xhigh",
        "gpt-6-sol@max",
        "gpt-6-sol@ultra",
        "gpt-6-luna",
    ];
    assert_eq!(slugs, wanted);
    let split = |slug: &str| {
        let (model, effort) = model_and_effort(slug);
        (model.unwrap_or_default(), effort.unwrap_or_default())
    };
    let pair = |model: &str, effort: &str| (model.to_owned(), effort.to_owned());
    assert_eq!(split("gpt-6-sol-xhigh"), pair("gpt-6-sol", "xhigh"));
    assert_eq!(split("gpt-6-sol@max"), pair("gpt-6-sol", "max"));
    assert_eq!(split("gpt-6-sol@ultra"), pair("gpt-6-sol", "ultra"));
    // A name, not an effort.
    let max = "gpt-5.1-codex-max";
    assert_eq!(split(max), pair(max, ""));
    assert_eq!(split("gpt-5.1-codex-max-high"), pair(max, "high"));
    assert_eq!(split("gpt-6-luna"), pair("gpt-6-luna", ""));
    assert_eq!(split("default"), pair("", ""));
}

#[test]
fn mesas_servers_keep_their_rules() {
    let written = json!({
        "mesa-tasks": {"command": "/usr/bin/mesa-tasks", "args": ["serve"]},
        "docs": {"url": "https://example.test/mcp", "headers": {"X-Key": "1"}},
    });
    let servers = codex_servers(&written);
    let tasks = &servers["mesa-tasks"];
    assert_eq!(tasks["command"], "/usr/bin/mesa-tasks");
    assert_eq!(tasks["env_vars"][0], CHAT_ENV);
    assert_eq!(tasks["default_tools_approval_mode"], "prompt");
    let free = free_tools("mesa-tasks").expect("one of Mesa's");
    assert_eq!(tasks["tools"][free[0]]["approval_mode"], "approve");
    assert_eq!(servers["docs"]["http_headers"]["X-Key"], "1");
    assert!(servers["docs"].get("default_tools_approval_mode").is_none());
}

#[test]
fn no_mode_means_that_it_may_work_alone() {
    let mode = |mode: &str, read_only| effective_perm_mode(mode, read_only);
    assert_eq!(mode("read-only", false), Some(PermMode::Plan));
    assert_eq!(mode("workspace-write", false), Some(PermMode::AcceptEdits));
    assert_eq!(mode("danger-full-access", false), Some(PermMode::Auto));
    assert_eq!(mode("danger-full-access", true), Some(PermMode::Plan));
}
