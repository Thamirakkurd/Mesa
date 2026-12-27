use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use mesa_proto::{McpEnvEntry, McpServerConfig, McpTransport, ProjectSummary};
use serde_json::{json, Value};

use super::{claude_pilot_rules, collect_secrets, sync_all};

fn secret_entry(key: &str, slot: &str) -> McpEnvEntry {
    McpEnvEntry {
        key: key.to_owned(),
        value: String::new(),
        secret_slot: Some(slot.to_owned()),
        has_secret: true,
    }
}

fn plain_entry(key: &str, value: &str) -> McpEnvEntry {
    McpEnvEntry {
        key: key.to_owned(),
        value: value.to_owned(),
        secret_slot: None,
        has_secret: false,
    }
}

fn stdio_server(name: &str, project_id: Option<&str>) -> McpServerConfig {
    McpServerConfig {
        id: format!("mcp-{name}"),
        name: name.to_owned(),
        transport: McpTransport::Stdio,
        command: "/usr/bin/node".to_owned(),
        args: vec!["server.js".to_owned()],
        url: String::new(),
        env: vec![
            plain_entry("LOG_LEVEL", "info"),
            secret_entry("API_TOKEN", "mcp_secret:fs_token"),
        ],
        headers: Vec::new(),
        enabled: true,
        builtin: false,
        project_id: project_id.map(str::to_owned),
    }
}

fn project() -> ProjectSummary {
    ProjectSummary {
        id: "proj-1".to_owned(),
        name: "Mesa".to_owned(),
        root_path: "mesa".to_owned(),
        git_remote: String::new(),
        default_branch: "main".to_owned(),
        created_at_ms: 1,
        last_opened_at_ms: 1,
        auto_commit: None,
    }
}

fn write(path: &Path, value: Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("config dir");
    }
    fs::write(path, value.to_string()).expect("seed config");
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).expect("config exists")).expect("config json")
}

fn roots(dir: &Path) -> (PathBuf, PathBuf) {
    (dir.join("rootfs"), dir.join("workspace"))
}

#[test]
fn sync_preserves_unrelated_keys_and_user_mcp_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    fs::create_dir_all(workspace.join("mesa")).expect("workspace");
    let agy_path = rootfs.join("root/.gemini/config/mcp_config.json");
    let claude_path = rootfs.join("root/.claude.json");
    write(
        &agy_path,
        json!({
            "theme": "dark",
            "customKey": {"keep": true},
            "mcpServers": {"user-defined": {"command": "/usr/bin/user", "args": []}},
        }),
    );
    write(
        &claude_path,
        json!({
            "oauthAccount": {"email": "user@example.test"},
            "projects": {"/workspace/mesa": {"allowedTools": []}},
            "theme": "dark",
            "customKey": 7,
            "mcpServers": {"manual": {"command": "/usr/bin/manual", "args": ["-x"]}},
        }),
    );

    let mut servers = vec![
        stdio_server("mesa-global", None),
        stdio_server("mesa-project", Some("proj-1")),
    ];
    servers[0].headers.clear();
    let secrets = collect_secrets(&servers, |slot| {
        (slot == "mcp_secret:fs_token").then(|| "resolved-token".to_owned())
    });
    let report =
        sync_all(&rootfs, &workspace, Some(&project()), &servers, &secrets).expect("sync succeeds");
    assert_eq!(report.files_written, 5);

    let agy = read(&agy_path);
    assert_eq!(agy["theme"], "dark");
    assert_eq!(agy["customKey"]["keep"], json!(true));
    assert_eq!(
        agy["mcpServers"]["user-defined"]["command"],
        "/usr/bin/user"
    );
    assert_eq!(
        agy["mcpServers"]["mesa-global"]["env"]["API_TOKEN"],
        "resolved-token"
    );
    assert_eq!(
        agy["mcpServers"]["mesa-project"]["command"],
        "/usr/bin/node"
    );

    let claude = read(&claude_path);
    assert_eq!(claude["oauthAccount"]["email"], "user@example.test");
    assert_eq!(
        claude["projects"]["/workspace/mesa"]["allowedTools"],
        json!([])
    );
    assert_eq!(claude["theme"], "dark");
    assert_eq!(claude["customKey"], 7);
    // Permission rules belong in settings.json, never in `.claude.json`.
    assert!(claude.get("permissions").is_none());
    let settings = read(&rootfs.join("root/.claude/settings.json"));
    let allow = settings["permissions"]["allow"].as_array().expect("allow");
    assert!(allow
        .iter()
        .any(|rule| rule == "mcp__mesa-pilot__ui_snapshot"));
    assert!(!allow.iter().any(|rule| rule == "mcp__mesa-pilot__tap"));
    assert_eq!(claude["mcpServers"]["manual"]["command"], "/usr/bin/manual");
    assert_eq!(
        claude["mcpServers"]["mesa-global"]["env"]["LOG_LEVEL"],
        "info"
    );
    // Claude's global config never carries a project-scoped server.
    assert!(claude["mcpServers"].get("mesa-project").is_none());

    let project_file = workspace.join("mesa/.mcp.json");
    let scoped = read(&project_file);
    assert!(scoped["mcpServers"].get("mesa-project").is_some());
    assert!(scoped["mcpServers"].get("mesa-global").is_none());

    let raw = fs::read_to_string(&claude_path).expect("claude file");
    assert!(!raw.contains("raw-secret-value"));
    assert!(raw.contains("resolved-token"));

    // `dsh` receives the same global + project set as Antigravity,
    // including mesa-pilot style global rows, in its settings document.
    let dsh_path = rootfs.join("root/.dsh/settings.yaml");
    let dsh = read(&dsh_path);
    assert_eq!(
        dsh["mcpServers"]["mesa-global"]["env"]["API_TOKEN"],
        "resolved-token"
    );
    assert!(dsh["mcpServers"]["mesa-project"].is_object());
}

#[test]
fn inactive_project_configs_are_scrubbed_on_sync() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    fs::create_dir_all(workspace.join("mesa")).expect("workspace");
    fs::create_dir_all(workspace.join("old")).expect("old project");
    let servers = vec![stdio_server("mesa-project", Some("proj-1"))];
    let secrets = collect_secrets(&servers, |slot| {
        (slot == "mcp_secret:fs_token").then(|| "resolved-token".to_owned())
    });
    // First sync with `mesa` active writes its project entry.
    sync_all(&rootfs, &workspace, Some(&project()), &servers, &secrets).expect("first sync");
    let old_file = workspace.join("old/.mcp.json");
    fs::write(
        &old_file,
        r#"{"mcpServers":{"user":{"command":"/usr/bin/user"},"mesa-project":{"command":"/usr/bin/node","env":{"API_TOKEN":"resolved-token"}}}}"#,
    )
    .expect("seed old");
    fs::write(
        workspace.join("old").join(".mesa_managed_mcp.json"),
        r#"{"servers":["mesa-project"]}"#,
    )
    .expect("seed sidecar");

    // Now `me` is active and `old` is not: its Mesa entry and the
    // resolved secret must disappear while the user's own entry stays.
    let me = ProjectSummary {
        id: "proj-2".to_owned(),
        name: "Me".to_owned(),
        root_path: "me".to_owned(),
        ..project()
    };
    sync_all(&rootfs, &workspace, Some(&me), &servers, &secrets).expect("second sync");
    let scrubbed = read(&old_file);
    assert!(scrubbed["mcpServers"].get("mesa-project").is_none());
    assert_eq!(scrubbed["mcpServers"]["user"]["command"], "/usr/bin/user");
    let raw = fs::read_to_string(&old_file).expect("old file");
    assert!(!raw.contains("resolved-token"));
    assert!(!workspace
        .join("old")
        .join(".mesa_managed_mcp.json")
        .exists());
}

#[test]
fn dsh_yaml_settings_are_preserved_when_not_json() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let dsh_path = rootfs.join("root/.dsh/settings.yaml");
    fs::create_dir_all(dsh_path.parent().expect("parent")).expect("dsh dir");
    fs::write(&dsh_path, "model: deepseek-v4-pro\ntheme: dark\n").expect("seed yaml");
    let servers = vec![stdio_server("mesa-pilot", None)];
    let secrets = collect_secrets(&servers, |_| None);
    // The YAML document gains an mcpServers block while its own keys
    // stay intact, and the JSON harnesses still sync cleanly.
    sync_all(&rootfs, &workspace, None, &servers, &secrets).expect("sync succeeds");
    let merged = fs::read_to_string(&dsh_path).expect("yaml kept");
    assert!(
        merged.starts_with("model: deepseek-v4-pro\ntheme: dark\n"),
        "{merged}"
    );
    assert!(merged.contains("mcpServers:"), "{merged}");
    assert!(merged.contains("mesa-pilot"), "{merged}");
    assert!(read(&rootfs.join("root/.claude.json"))["mcpServers"]["mesa-pilot"].is_object());
}

#[test]
fn dsh_yaml_replaces_a_duplicate_mcp_servers_key() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    fs::create_dir_all(workspace.join("mesa")).expect("workspace");
    let dsh_path = rootfs.join("root/.dsh/settings.yaml");
    fs::create_dir_all(dsh_path.parent().expect("parent")).expect("dsh dir");
    // A stale inline key above the real block: appending our own
    // `mcpServers:` would leave two keys of the same name.
    fs::write(
        &dsh_path,
        "model: deepseek-v4-pro\nmcpServers: {}\nother: 1\nmcpServers:\n  keep:\n    command: /usr/bin/keep\n",
    )
    .expect("seed yaml");
    let servers = vec![stdio_server("mesa-global", None)];
    let secrets = collect_secrets(&servers, |slot| {
        (slot == "mcp_secret:fs_token").then(|| "resolved-token".to_owned())
    });
    sync_all(&rootfs, &workspace, None, &servers, &secrets).expect("sync");
    let merged = fs::read_to_string(&dsh_path).expect("dsh file");
    assert_eq!(merged.matches("mcpServers:").count(), 1, "{merged}");
    assert!(merged.contains("mesa-global"));
    assert!(merged.contains("keep:"));
    assert!(merged.contains("other: 1"));
}

#[test]
fn dsh_yaml_merge_keeps_user_mcp_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let dsh_path = rootfs.join("root/.dsh/settings.yaml");
    fs::create_dir_all(dsh_path.parent().expect("parent")).expect("dsh dir");
    let yaml = "model: deepseek-v4-pro\n\
                mcpServers:\n  \
                user-tool:\n    \
                command: /usr/bin/user\ntheme: dark\n";
    fs::write(&dsh_path, yaml).expect("seed yaml");
    let servers = vec![stdio_server("mesa-pilot", None)];
    let secrets = collect_secrets(&servers, |_| None);
    sync_all(&rootfs, &workspace, None, &servers, &secrets).expect("sync succeeds");
    let merged = fs::read_to_string(&dsh_path).expect("dsh file");
    assert!(merged.contains("user-tool"), "user entry kept: {merged}");
    assert!(merged.contains("mesa-pilot"), "mesa entry added: {merged}");
    assert!(merged.ends_with("theme: dark\n"), "suffix kept: {merged}");
    assert!(merged.contains("model: deepseek-v4-pro"), "{merged}");
}

#[test]
fn disabling_and_deleting_removes_only_mesa_managed_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    fs::create_dir_all(workspace.join("mesa")).expect("workspace");
    let claude_path = rootfs.join("root/.claude.json");
    write(
        &claude_path,
        json!({
            "oauthAccount": {"email": "user@example.test"},
            "mcpServers": {"manual": {"command": "/usr/bin/manual", "args": []}},
        }),
    );
    let servers = vec![stdio_server("mesa-global", None)];
    let secrets = collect_secrets(&servers, |_| None);
    sync_all(&rootfs, &workspace, Some(&project()), &servers, &secrets).expect("first sync");
    assert!(read(&claude_path)["mcpServers"]["mesa-global"].is_object());

    // Disabled and deleted servers disappear on the next pass; the manual
    // entry and unrelated keys survive untouched.
    let mut disabled = servers;
    disabled[0].enabled = false;
    sync_all(&rootfs, &workspace, Some(&project()), &disabled, &secrets).expect("second sync");
    let claude = read(&claude_path);
    assert!(claude["mcpServers"].get("mesa-global").is_none());
    assert_eq!(claude["mcpServers"]["manual"]["command"], "/usr/bin/manual");
    assert_eq!(claude["oauthAccount"]["email"], "user@example.test");

    let sidecar =
        fs::read_to_string(rootfs.join("root/.mesa_managed_mcp.json")).expect("sidecar exists");
    assert!(sidecar.contains("\"servers\": []"));
}

#[test]
fn project_sync_git_excludes_the_mcp_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let project_dir = workspace.join("mesa");
    fs::create_dir_all(project_dir.join(".git/info")).expect("git dir");
    let servers = vec![stdio_server("mesa-project", Some("proj-1"))];
    let secrets = collect_secrets(&servers, |_| None);
    sync_all(&rootfs, &workspace, Some(&project()), &servers, &secrets).expect("sync");
    let exclude = fs::read_to_string(project_dir.join(".git/info/exclude")).expect("exclude");
    assert!(exclude.lines().any(|line| line == ".mcp.json"), "{exclude}");
    assert!(
        exclude.lines().any(|line| line == ".mesa_managed_mcp.json"),
        "{exclude}"
    );
    // A resync never duplicates the entries.
    sync_all(&rootfs, &workspace, Some(&project()), &servers, &secrets).expect("resync");
    let exclude = fs::read_to_string(project_dir.join(".git/info/exclude")).expect("exclude");
    assert_eq!(
        exclude
            .lines()
            .filter(|line| matches!(*line, ".mcp.json" | ".mesa_managed_mcp.json"))
            .count(),
        2,
        "{exclude}"
    );
}

#[test]
fn project_sync_removes_the_file_entry_but_keeps_other_keys() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let project_path = workspace.join("mesa/.mcp.json");
    write(
        &project_path,
        json!({"customKey": "keep", "mcpServers": {"manual": {"url": "http://x"}}}),
    );
    let project = project();
    let servers = vec![stdio_server("mesa-project", Some("proj-1"))];
    let secrets = collect_secrets(&servers, |_| None);
    sync_all(&rootfs, &workspace, Some(&project), &servers, &secrets).expect("project sync");
    let synced = read(&project_path);
    assert_eq!(synced["customKey"], "keep");
    assert_eq!(synced["mcpServers"]["manual"]["url"], "http://x");
    assert!(synced["mcpServers"]["mesa-project"].is_object());

    sync_all(&rootfs, &workspace, Some(&project), &[], &secrets).expect("project cleanup");
    let cleaned = read(&project_path);
    assert!(cleaned["mcpServers"].get("mesa-project").is_none());
    assert!(cleaned["mcpServers"].get("manual").is_some());
    assert_eq!(cleaned["customKey"], "keep");
}

#[test]
fn secret_slots_never_fall_back_to_a_stored_value() {
    let mut server = stdio_server("mesa-global", None);
    server.env[1].value = "must-not-leak".to_owned();
    let secrets = collect_secrets(&[server.clone()], |_| None);
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    sync_all(&rootfs, &workspace, None, &[server], &secrets).expect("sync");
    let raw = fs::read_to_string(rootfs.join("root/.claude.json")).expect("claude");
    assert!(!raw.contains("must-not-leak"));
    let parsed: Value = serde_json::from_str(&raw).expect("json");
    assert!(parsed["mcpServers"]["mesa-global"]["env"]
        .get("API_TOKEN")
        .is_none());
}

#[test]
fn malformed_permissions_do_not_block_mcp_sync() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let settings_path = rootfs.join("root/.claude/settings.json");
    write(
        &settings_path,
        json!({"permissions": "bad", "custom": true}),
    );
    let server = stdio_server("mesa-global", None);
    sync_all(&rootfs, &workspace, None, &[server], &HashMap::new()).expect("sync");
    let settings = read(&settings_path);
    assert_eq!(settings["permissions"], json!("bad"));
    assert_eq!(settings["custom"], json!(true));
    let claude = read(&rootfs.join("root/.claude.json"));
    assert!(claude["mcpServers"]["mesa-global"].is_object());
}

#[test]
fn allow_rule_is_added_once_and_existing_rules_survive() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let settings_path = rootfs.join("root/.claude/settings.json");
    write(
        &settings_path,
        json!({"model": "opus", "permissions": {"allow": ["Bash", "Read"]}}),
    );
    sync_all(&rootfs, &workspace, None, &[], &HashMap::new()).expect("sync");
    sync_all(&rootfs, &workspace, None, &[], &HashMap::new()).expect("resync");
    let settings = read(&settings_path);
    assert_eq!(settings["model"], "opus");
    let allow = settings["permissions"]["allow"].as_array().expect("allow");
    assert_eq!(allow[0], "Bash");
    assert_eq!(allow[1], "Read");
    // Only read-only inspection tools are pre-approved, never `tap` etc.
    assert!(allow
        .iter()
        .any(|rule| rule == "mcp__mesa-pilot__ui_snapshot"));
    assert!(!allow.iter().any(|rule| rule == "mcp__mesa-pilot"));
    assert!(!allow.iter().any(|rule| rule == "mcp__mesa-pilot__tap"));
    // A trigger can run a command, so Claude asks for that one.
    assert!(allow
        .iter()
        .any(|rule| rule == "mcp__mesa-tasks__start_task"));
    assert!(!allow
        .iter()
        .any(|rule| rule == "mcp__mesa-tasks__set_trigger"));
    assert_eq!(allow.len(), 2 + claude_pilot_rules().len());
}

#[test]
fn allow_rule_creates_missing_claude_settings() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    sync_all(&rootfs, &workspace, None, &[], &HashMap::new()).expect("sync");
    let settings = read(&rootfs.join("root/.claude/settings.json"));
    let allow = settings["permissions"]["allow"].as_array().expect("allow");
    let expected = claude_pilot_rules();
    assert_eq!(
        allow,
        &expected.iter().map(|rule| json!(rule)).collect::<Vec<_>>()
    );
}

#[test]
fn malformed_existing_configs_are_never_clobbered() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let claude_path = rootfs.join("root/.claude.json");
    fs::create_dir_all(claude_path.parent().expect("parent")).expect("root dir");
    fs::write(&claude_path, "{not json").expect("broken config");
    let servers = vec![stdio_server("mesa-global", None)];
    let secrets = std::collections::HashMap::new();
    let error = sync_all(&rootfs, &workspace, None, &servers, &secrets)
        .expect_err("broken Json is reported");
    assert!(error.contains("not valid JSON"));
    assert_eq!(fs::read_to_string(&claude_path).expect("file"), "{not json");
}

#[test]
fn agy_reaches_a_remote_server_through_mesa_and_the_others_by_themselves() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (rootfs, workspace) = roots(temp.path());
    let mut server = stdio_server("far", None);
    server.transport = McpTransport::Http;
    server.url = "https://example.test/mcp".to_owned();
    server.headers = vec![secret_entry("authorization", "mcp_secret:far")];
    let servers = [server];
    let secrets = collect_secrets(&servers, |_| Some("s3cret".to_owned()));
    sync_all(&rootfs, &workspace, None, &servers, &secrets).expect("sync");
    let agy_path = rootfs.join("root/.gemini/config/mcp_config.json");
    let through_mesa = json!({
        "type": "stdio",
        "command": "/usr/local/bin/mesa-pilot",
        "args": ["http", "mcp-far"],
    });
    assert_eq!(read(&agy_path)["mcpServers"]["far"], through_mesa);
    for other in ["root/.claude.json", "root/.codex/mesa-mcp.json"] {
        let entry = &read(&rootfs.join(other))["mcpServers"]["far"];
        assert_eq!(entry["url"], "https://example.test/mcp");
        assert_eq!(entry["headers"]["authorization"], "s3cret");
    }
}
