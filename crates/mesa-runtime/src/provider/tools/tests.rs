use std::fs;
use std::path::PathBuf;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{
    confine_path, execute_builtin, is_mutating_tool, push_bounded, run_command_async, tool_schemas,
    Dialect, McpToolDef, ParsedToolCall, ToolSet, ToolWorkspace, RUN_TAIL_KEEP_BYTES,
};
use crate::shell::ShellLauncher;

fn names(schema: &Value, dialect: Dialect) -> Vec<String> {
    match dialect {
        Dialect::OpenAi => schema
            .as_array()
            .expect("array")
            .iter()
            .map(|tool| tool["function"]["name"].as_str().expect("name").to_owned())
            .collect(),
        Dialect::Anthropic => schema
            .as_array()
            .expect("array")
            .iter()
            .map(|tool| tool["name"].as_str().expect("name").to_owned())
            .collect(),
        Dialect::Gemini => schema[0]["function_declarations"]
            .as_array()
            .expect("declarations")
            .iter()
            .map(|tool| tool["name"].as_str().expect("name").to_owned())
            .collect(),
    }
}

fn pilot_def() -> McpToolDef {
    McpToolDef {
        server_id: "builtin-mesa-pilot".to_owned(),
        name: "tap".to_owned(),
        description: "Tap the screen.".to_owned(),
        input_schema: json!({ "type": "object", "properties": {} }),
    }
}

#[test]
fn read_only_schema_omits_mutating_tools_in_every_dialect() {
    let read_only = ToolSet::read_only();
    let writable = ToolSet::writable();
    for dialect in [Dialect::Anthropic, Dialect::OpenAi, Dialect::Gemini] {
        let read_names = names(&tool_schemas(&read_only, dialect), dialect);
        assert_eq!(
            read_names,
            vec![
                "list_dir",
                "read_file",
                "grep_search",
                "video_frames",
                "update_steps",
            ],
            "{dialect:?}"
        );
        let full_names = names(&tool_schemas(&writable, dialect), dialect);
        assert_eq!(
            full_names,
            vec![
                "list_dir",
                "read_file",
                "grep_search",
                "video_frames",
                "update_steps",
                "write_file",
                "edit_file",
                "run_command"
            ],
            "{dialect:?}"
        );
        assert!(!read_names.iter().any(|name| name == "write_file"));
        assert!(full_names.iter().any(|name| name == "write_file"));
    }
    assert!(is_mutating_tool("run_command"));
    assert!(!is_mutating_tool("read_file"));
}

#[test]
fn read_only_turns_hide_mutating_pilot_mcp_tools() {
    let mut set = ToolSet::read_only();
    set.mcp.push(pilot_def());
    set.mcp.push(crate::provider::tools::McpToolDef {
        server_id: "builtin-mesa-pilot".to_owned(),
        name: "ui_snapshot".to_owned(),
        description: "Snapshot.".to_owned(),
        input_schema: json!({ "type": "object", "properties": {} }),
    });
    set.mcp.push(crate::provider::tools::McpToolDef {
        server_id: "other-server".to_owned(),
        name: "tap".to_owned(),
        description: "Not Pilot.".to_owned(),
        input_schema: json!({ "type": "object", "properties": {} }),
    });
    for dialect in [Dialect::Anthropic, Dialect::OpenAi, Dialect::Gemini] {
        let names = names(&tool_schemas(&set, dialect), dialect);
        assert!(
            names.iter().any(|name| name == "ui_snapshot"),
            "{dialect:?}"
        );
        // Pilot's mutating tools are gone; another server's same-named tool
        // is not touched.
        assert_eq!(
            names.iter().filter(|name| name.as_str() == "tap").count(),
            1,
            "{dialect:?}"
        );
    }
    let writable = {
        let mut set = ToolSet::writable();
        set.mcp.push(pilot_def());
        names(&tool_schemas(&set, Dialect::Anthropic), Dialect::Anthropic)
    };
    assert_eq!(
        writable
            .iter()
            .filter(|name| name.as_str() == "tap")
            .count(),
        1
    );
}

#[test]
fn a_change_in_draft_ui_gets_only_the_file_tools() {
    let mut set = ToolSet::writable();
    set.files_only = true;
    let offered = names(&tool_schemas(&set, Dialect::Anthropic), Dialect::Anthropic);
    let wanted = [
        "list_dir",
        "read_file",
        "grep_search",
        "write_file",
        "edit_file",
    ];
    assert_eq!(offered, wanted);
}

#[test]
fn schema_shapes_match_each_dialect_and_include_mcp_tools() {
    let mut set = ToolSet::writable();
    set.mcp.push(pilot_def());
    let anthropic = tool_schemas(&set, Dialect::Anthropic);
    assert_eq!(anthropic[0]["input_schema"]["type"], "object");
    assert_eq!(anthropic[8]["name"], "tap");
    let openai = tool_schemas(&set, Dialect::OpenAi);
    assert_eq!(openai[0]["type"], "function");
    assert_eq!(openai[0]["function"]["parameters"]["type"], "object");
    assert_eq!(openai[8]["function"]["name"], "tap");
    let gemini = tool_schemas(&set, Dialect::Gemini);
    assert_eq!(
        gemini[0]["function_declarations"][0]["parameters"]["type"],
        "OBJECT"
    );
    assert_eq!(gemini[0]["function_declarations"][8]["name"], "tap");
    // Gemini rejects `additionalProperties` anywhere in parameters.
    assert_no_additional_properties(&gemini);
}

fn assert_no_additional_properties(value: &Value) {
    match value {
        Value::Object(map) => {
            assert!(!map.contains_key("additionalProperties"), "{value}");
            for nested in map.values() {
                assert_no_additional_properties(nested);
            }
        }
        Value::Array(items) => {
            for nested in items {
                assert_no_additional_properties(nested);
            }
        }
        _ => {}
    }
}

#[test]
fn confinement_rejects_escapes_and_outside_absolute_paths() {
    let root = "/workspace/kml-creator";
    assert_eq!(confine_path(root, "").expect("empty"), ".");
    assert_eq!(
        confine_path(root, "src/../Cargo.toml").expect("in"),
        "Cargo.toml"
    );
    assert_eq!(
        confine_path(root, "/workspace/kml-creator/src/a.rs").expect("abs in"),
        "src/a.rs"
    );
    assert_eq!(
        confine_path(root, "/workspace/kml-creator").expect("root"),
        "."
    );
    assert!(confine_path(root, "../secret.txt").is_err());
    assert!(confine_path(root, "a/../../secret.txt").is_err());
    assert!(confine_path(root, "/etc/passwd").is_err());
    assert!(confine_path(root, "/workspace/other/x").is_err());
    assert!(confine_path(root, "/workspace/kml-creator/../secret").is_err());
    assert!(confine_path(root, "a\0b").is_err());
}

#[test]
fn mcp_tools_sort_by_name_after_the_builtins() {
    let mut set = ToolSet::read_only();
    for name in ["zeta", "alpha", "mid"] {
        set.mcp.push(McpToolDef {
            server_id: "srv".to_owned(),
            name: name.to_owned(),
            description: "d".to_owned(),
            input_schema: json!({ "type": "object" }),
        });
    }
    let read_names = names(&tool_schemas(&set, Dialect::Anthropic), Dialect::Anthropic);
    assert_eq!(
        read_names,
        vec![
            "list_dir",
            "read_file",
            "grep_search",
            "video_frames",
            "update_steps",
            "alpha",
            "mid",
            "zeta"
        ]
    );
}

fn direct_workspace(root: &std::path::Path) -> ToolWorkspace {
    ToolWorkspace {
        workspace: root.to_path_buf(),
        root_path: "proj".to_owned(),
        launcher: Some(ShellLauncher::Direct {
            program: PathBuf::from("/bin/sh"),
            args: Vec::new(),
        }),
        extra_env: Vec::new(),
    }
}

fn call(name: &str, arguments: Value) -> ParsedToolCall {
    ParsedToolCall {
        id: "call-1".to_owned(),
        name: name.to_owned(),
        arguments,
        thought_signature: None,
    }
}

#[test]
fn read_only_executor_refuses_mutating_tools() {
    let write = call("write_file", json!({ "path": "a.txt", "content": "x" }));
    let result = execute_builtin(&write, &ToolSet::read_only(), None);
    assert!(result.is_error);
    assert!(result.content.contains("read-only"), "{}", result.content);
}

#[test]
fn executor_runs_confined_tools_through_the_direct_launcher() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(project.join("src")).expect("project");
    fs::write(project.join("src/main.rs"), "fn main() {}\n").expect("seed");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::writable();

    let listed = execute_builtin(
        &call("list_dir", json!({ "path": "src/../src" })),
        &set,
        Some(&workspace),
    );
    assert!(!listed.is_error, "{}", listed.content);
    assert!(listed.content.contains("main.rs"), "{}", listed.content);

    let read = execute_builtin(
        &call("read_file", json!({ "path": "src/main.rs" })),
        &set,
        Some(&workspace),
    );
    // Exact bytes round-trip: the trailing newline survives.
    assert_eq!(read.content, "fn main() {}\n");

    let escaped = execute_builtin(
        &call("read_file", json!({ "path": "../outside.txt" })),
        &set,
        Some(&workspace),
    );
    assert!(escaped.is_error);
    assert!(escaped.content.contains("escapes"), "{}", escaped.content);

    let grep = execute_builtin(
        &call("grep_search", json!({ "pattern": "fn main" })),
        &set,
        Some(&workspace),
    );
    assert!(!grep.is_error, "{}", grep.content);
    assert!(grep.content.contains("main.rs"), "{}", grep.content);

    let written = execute_builtin(
        &call(
            "write_file",
            json!({ "path": "notes/readme.txt", "content": "hello tools" }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!written.is_error, "{}", written.content);
    assert_eq!(
        fs::read_to_string(project.join("notes/readme.txt")).expect("written"),
        "hello tools"
    );

    let edited = execute_builtin(
        &call(
            "edit_file",
            json!({
                "path": "notes/readme.txt",
                "old_string": "tools",
                "new_string": "mesa",
            }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!edited.is_error, "{}", edited.content);
    assert_eq!(
        fs::read_to_string(project.join("notes/readme.txt")).expect("edited"),
        "hello mesa"
    );

    let ran = execute_builtin(
        &call("run_command", json!({ "command": "pwd; ls src" })),
        &set,
        Some(&workspace),
    );
    assert!(!ran.is_error, "{}", ran.content);
    assert!(ran.content.contains("main.rs"), "{}", ran.content);
}

#[test]
fn read_file_line_ranges_slice_and_validate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(project.join("notes")).expect("notes");
    fs::write(project.join("notes/multi.txt"), "l1\nl2\nl3\nl4\n").expect("seed");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::read_only();
    let ranged = execute_builtin(
        &call(
            "read_file",
            json!({ "path": "notes/multi.txt", "start_line": 2, "end_line": 3 }),
        ),
        &set,
        Some(&workspace),
    );
    assert_eq!(ranged.content, "l2\nl3\n");
    let tailed = execute_builtin(
        &call(
            "read_file",
            json!({ "path": "notes/multi.txt", "start_line": 3 }),
        ),
        &set,
        Some(&workspace),
    );
    assert_eq!(tailed.content, "l3\nl4\n");
    let inverted = execute_builtin(
        &call(
            "read_file",
            json!({ "path": "notes/multi.txt", "start_line": 3, "end_line": 2 }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(inverted.is_error, "{}", inverted.content);
}

#[test]
fn executor_caps_results_at_the_set_output_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project");
    let body: String = (0..200).map(|index| format!("line {index}\n")).collect();
    fs::write(project.join("big.txt"), &body).expect("seed");
    let workspace = direct_workspace(dir.path());
    let mut set = ToolSet::read_only();
    set.tool_output_cap_bytes = 300;
    let read = execute_builtin(
        &call("read_file", json!({ "path": "big.txt" })),
        &set,
        Some(&workspace),
    );
    assert!(!read.is_error, "{}", read.content);
    assert!(read.content.len() <= 300, "len {}", read.content.len());
    assert!(read.content.contains("200 lines total"), "{}", read.content);
    assert!(read.content.starts_with("line 0\n"), "{}", read.content);
    assert!(read.content.ends_with("line 199\n"), "{}", read.content);
}

#[test]
fn executor_preserves_bytes_and_chunks_large_writes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(project.join("notes")).expect("project");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::writable();

    // Edits preserve leading whitespace, blank lines and the final
    // newline byte-for-byte (the old line-joining read corrupted them).
    let seeded = execute_builtin(
        &call(
            "write_file",
            json!({
                "path": "notes/exact.txt",
                "content": "\n  indented\nsecond line\n",
            }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!seeded.is_error, "{}", seeded.content);
    let exact = execute_builtin(
        &call(
            "edit_file",
            json!({
                "path": "notes/exact.txt",
                "old_string": "second",
                "new_string": "third",
            }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!exact.is_error, "{}", exact.content);
    assert_eq!(
        fs::read_to_string(project.join("notes/exact.txt")).expect("exact"),
        "\n  indented\nthird line\n"
    );

    // Writes past one `MAX_ARG_STRLEN`-sized script argument are
    // chunked, so a >128 KiB payload still lands intact.
    let big = "x".repeat(150_000);
    let chunked = execute_builtin(
        &call(
            "write_file",
            json!({ "path": "notes/big.txt", "content": big }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!chunked.is_error, "{}", chunked.content);
    assert_eq!(
        fs::read(project.join("notes/big.txt")).expect("big").len(),
        150_000
    );

    // A symlink out of the project is refused for reads.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/hostname", project.join("notes/escape")).expect("link");
        let escaped = execute_builtin(
            &call("read_file", json!({ "path": "notes/escape" })),
            &set,
            Some(&workspace),
        );
        assert!(escaped.is_error, "{}", escaped.content);
        assert!(escaped.content.contains("outside"), "{}", escaped.content);
    }
}

#[test]
fn host_tools_reject_traversal_and_absolute_paths() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::writable();

    for arguments in [
        json!({ "path": "../evil.txt", "content": "x" }),
        json!({ "path": "/etc/mesa-evil.txt", "content": "x" }),
        json!({ "path": "notes/../../evil.txt", "content": "x" }),
    ] {
        let written = execute_builtin(
            &call("write_file", arguments.clone()),
            &set,
            Some(&workspace),
        );
        assert!(written.is_error, "{arguments}: {}", written.content);
    }
    assert!(!dir.path().join("evil.txt").exists());

    let listed = execute_builtin(
        &call("list_dir", json!({ "path": "../" })),
        &set,
        Some(&workspace),
    );
    assert!(listed.is_error, "{}", listed.content);

    let edited = execute_builtin(
        &call(
            "edit_file",
            json!({ "path": "../evil.txt", "old_string": "a", "new_string": "b" }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(edited.is_error, "{}", edited.content);
}

#[cfg(unix)]
#[test]
fn host_tools_reject_symlinks_escaping_the_root_for_read_and_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    let outside_dir = dir.path().join("outside-dir");
    fs::create_dir_all(&project).expect("project");
    fs::create_dir_all(&outside_dir).expect("outside dir");
    let outside_file = dir.path().join("outside.txt");
    fs::write(&outside_file, "secret").expect("outside file");
    fs::write(outside_dir.join("secret.txt"), "secret").expect("outside seed");
    std::os::unix::fs::symlink(&outside_file, project.join("link.txt")).expect("file link");
    std::os::unix::fs::symlink(&outside_dir, project.join("linkdir")).expect("dir link");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::writable();

    let read = execute_builtin(
        &call("read_file", json!({ "path": "link.txt" })),
        &set,
        Some(&workspace),
    );
    assert!(read.is_error, "{}", read.content);
    assert!(read.content.contains("outside"), "{}", read.content);

    let written = execute_builtin(
        &call(
            "write_file",
            json!({ "path": "link.txt", "content": "pwned" }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(written.is_error, "{}", written.content);
    assert_eq!(
        fs::read_to_string(&outside_file).expect("outside untouched"),
        "secret"
    );

    let nested = execute_builtin(
        &call(
            "write_file",
            json!({ "path": "linkdir/new.txt", "content": "pwned" }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(nested.is_error, "{}", nested.content);
    assert!(!outside_dir.join("new.txt").exists());

    let nested_read = execute_builtin(
        &call("read_file", json!({ "path": "linkdir/secret.txt" })),
        &set,
        Some(&workspace),
    );
    assert!(nested_read.is_error, "{}", nested_read.content);
}

#[test]
fn grep_search_finds_matches_and_skips_vcs_and_vendor_dirs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(project.join("src")).expect("src");
    fs::create_dir_all(project.join(".git")).expect("git");
    fs::create_dir_all(project.join("node_modules/pkg")).expect("vendor");
    fs::create_dir_all(project.join("target")).expect("target");
    fs::write(project.join("src/main.rs"), "fn needle() {}\n").expect("seed src");
    fs::write(project.join("notes.txt"), "a needle here\nsecond line\n").expect("seed");
    fs::write(project.join(".git/config"), "needle in git\n").expect("seed git");
    fs::write(project.join("node_modules/pkg/index.js"), "needle vendor\n").expect("v");
    fs::write(project.join("target/build.rs"), "needle build\n").expect("seed target");
    let mut blob = vec![0u8];
    blob.extend_from_slice(b"needle in binary\n");
    fs::write(project.join("blob.bin"), blob).expect("seed blob");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::read_only();

    let grep = execute_builtin(
        &call("grep_search", json!({ "pattern": "needle" })),
        &set,
        Some(&workspace),
    );
    assert!(!grep.is_error, "{}", grep.content);
    assert!(
        grep.content.contains("src/main.rs:1: fn needle() {}"),
        "{}",
        grep.content
    );
    assert!(
        grep.content.contains("notes.txt:1: a needle here"),
        "{}",
        grep.content
    );
    assert!(!grep.content.contains(".git"), "{}", grep.content);
    assert!(!grep.content.contains("node_modules"), "{}", grep.content);
    assert!(!grep.content.contains("target/"), "{}", grep.content);
    assert!(!grep.content.contains("blob.bin"), "{}", grep.content);

    let scoped = execute_builtin(
        &call(
            "grep_search",
            json!({ "pattern": "needle", "path": "notes.txt" }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!scoped.is_error, "{}", scoped.content);
    assert!(scoped.content.contains("notes.txt"), "{}", scoped.content);
    assert!(!scoped.content.contains("main.rs"), "{}", scoped.content);

    let none = execute_builtin(
        &call("grep_search", json!({ "pattern": "absent-token-xyz" })),
        &set,
        Some(&workspace),
    );
    assert!(!none.is_error, "{}", none.content);
    assert_eq!(none.content, "(no matches)");
}

#[test]
fn edit_file_replaces_first_occurrence_only_unless_replace_all() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project");
    fs::write(project.join("tok.txt"), "tok tok tok\n").expect("seed");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::writable();

    let first = execute_builtin(
        &call(
            "edit_file",
            json!({ "path": "tok.txt", "old_string": "tok", "new_string": "rep" }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!first.is_error, "{}", first.content);
    assert_eq!(
        fs::read_to_string(project.join("tok.txt")).expect("after first"),
        "rep tok tok\n"
    );

    let all = execute_builtin(
        &call(
            "edit_file",
            json!({
                "path": "tok.txt",
                "old_string": "tok",
                "new_string": "rep",
                "replace_all": true,
            }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(!all.is_error, "{}", all.content);
    assert_eq!(
        fs::read_to_string(project.join("tok.txt")).expect("after all"),
        "rep rep rep\n"
    );

    let missing = execute_builtin(
        &call(
            "edit_file",
            json!({ "path": "tok.txt", "old_string": "absent", "new_string": "x" }),
        ),
        &set,
        Some(&workspace),
    );
    assert!(missing.is_error, "{}", missing.content);
    assert!(missing.content.contains("not found"), "{}", missing.content);
}

#[tokio::test]
async fn async_run_command_returns_output_and_exit_codes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project");
    let workspace = direct_workspace(dir.path());
    let set = ToolSet::writable();

    let ran = run_command_async(
        &call("run_command", json!({ "command": "echo hello-async" })),
        &set,
        Some(&workspace),
        &CancellationToken::new(),
    )
    .await;
    assert!(!ran.is_error, "{}", ran.content);
    assert!(ran.content.contains("hello-async"), "{}", ran.content);

    let warned = run_command_async(
        &call(
            "run_command",
            json!({ "command": "echo built; echo careful >&2" }),
        ),
        &set,
        Some(&workspace),
        &CancellationToken::new(),
    )
    .await;
    assert!(!warned.is_error, "{}", warned.content);
    assert_eq!(warned.content, "built\ncareful");

    let failed = run_command_async(
        &call("run_command", json!({ "command": "echo oops; exit 3" })),
        &set,
        Some(&workspace),
        &CancellationToken::new(),
    )
    .await;
    assert!(failed.is_error, "{}", failed.content);
    assert!(failed.content.contains("exit 3"), "{}", failed.content);
    assert!(failed.content.contains("oops"), "{}", failed.content);
}

#[test]
fn push_bounded_keeps_the_head_and_a_rolling_tail() {
    let mut held = Vec::new();
    for chunk in [
        vec![b'a'; 10],
        vec![b'b'; 10],
        vec![b'c'; RUN_TAIL_KEEP_BYTES],
    ] {
        push_bounded(&mut held, &chunk, 16);
    }
    push_bounded(&mut held, b"@@MESA_EXIT 4\n", 16);
    assert_eq!(held.len(), 16 + RUN_TAIL_KEEP_BYTES);
    assert!(held.starts_with(b"aaaaaaaaaabbbbbb"));
    assert!(held.ends_with(b"@@MESA_EXIT 4\n"));
}

#[tokio::test]
async fn huge_output_still_reports_the_exit_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("proj")).expect("project");
    let workspace = direct_workspace(dir.path());
    let failed = run_command_async(
        &call(
            "run_command",
            json!({ "command": "yes xxxxxxxxxxxxxxxxxxxxxxxx | head -c 600000; exit 7" }),
        ),
        &ToolSet::writable(),
        Some(&workspace),
        &CancellationToken::new(),
    )
    .await;
    assert!(failed.is_error, "{}", failed.content);
    assert!(failed.content.contains("exit 7"), "{}", failed.content);
}

#[cfg(unix)]
#[tokio::test]
async fn run_command_cancel_kills_the_whole_process_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project");
    let workspace = direct_workspace(dir.path());
    let token = CancellationToken::new();
    let call = call(
        "run_command",
        json!({
            "command": "read -r _a _b _c _d pgrp _f < /proc/self/stat; \
                        printf %s \"$pgrp\" > pgid.txt; sleep 30 & sleep 30",
        }),
    );
    let tools = ToolSet::writable();
    let fut = run_command_async(&call, &tools, Some(&workspace), &token);
    tokio::pin!(fut);
    let pgid_path = project.join("pgid.txt");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if pgid_path.exists() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run_command child never started"
        );
        tokio::select! {
            biased;
            done = &mut fut => panic!("run_command finished before cancel: {done:?}"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
        }
    }
    let pgid: i32 = fs::read_to_string(&pgid_path)
        .expect("pgid file")
        .trim()
        .parse()
        .expect("pgid is numeric");
    token.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_millis(500), &mut fut)
        .await
        .expect("cancelled run_command must return within 500 ms");
    assert!(result.is_error, "{}", result.content);
    assert!(result.content.contains("[cancelled]"), "{}", result.content);
    // The whole group (leader, inner shell and both sleeps) is gone:
    // no member is in a live state any more. Poll briefly — a killed
    // member lingers as a zombie until its parent (or init, for orphans)
    // reaps it, and in a container whose PID 1 does not reap, zombies
    // would make a bare `kill(-pgid, 0)` probe report "alive" forever
    // even though SIGKILL landed. A group with only zombies in it holds
    // no running code, which is what this assertion is really about.
    let mut dead = false;
    for _ in 0..100 {
        if !process_group_has_live_member(pgid) {
            dead = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(dead, "process group {pgid} still alive after cancel");
}

/// True while any process in `pgid` is in a non-zombie state (running,
/// sleeping or stopped). Zombies are dead for membership purposes: they
/// hold only an exit-status entry until reaped, and in containers whose
/// PID 1 never reaps they would otherwise look alive forever.
/// Unix-only, used by the process-group cancel test.
#[cfg(unix)]
fn process_group_has_live_member(pgid: i32) -> bool {
    // Fast path: no group at all → ESRCH → dead.
    // SAFETY: `kill` with scalar args only; signal 0 probes existence.
    let probe = unsafe { libc::kill(-pgid, 0) };
    if probe == -1 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true; // cannot inspect: conservatively report alive
    };
    for entry in entries.flatten() {
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // Fields after `comm` (which may contain spaces/parens): parse
        // from the last ')'. Tokens: state ppid pgrp …
        let Some(close) = stat.rfind(')') else {
            continue;
        };
        let mut fields = stat[close + 2..].split_whitespace();
        let (Some(state), Some(_ppid), Some(grp)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if grp.parse::<i32>().ok() == Some(pgid) && state != "Z" && state != "X" {
            return true;
        }
    }
    false
}
