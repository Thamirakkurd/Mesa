//! Atomic dual-harness MCP config sync.
//!
//! Mesa owns only the `mcpServers` entries named in a small sidecar
//! (`.mesa_managed_mcp.json`), so adding, disabling or deleting a server never
//! clobbers a manually configured entry or any unrelated top-level key.
//! Secrets are resolved in daemon memory at sync time and written only to the
//! harness config that actually consumes them.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use mesa_proto::{McpEnvEntry, McpServerConfig, McpTransport, ProjectSummary};
use serde_json::{json, Map, Value};

/// Antigravity CLI MCP config, relative to the Ubuntu rootfs.
pub const ANTIGRAVITY_CONFIG_REL: &str = "root/.gemini/config/mcp_config.json";

/// Claude Code CLI MCP config, relative to the Ubuntu rootfs.
pub const CLAUDE_CONFIG_REL: &str = "root/.claude.json";

/// Claude Code user settings, relative to the Ubuntu rootfs. Unlike
/// `~/.claude.json` (MCP servers + app state), this is the file Claude Code
/// reads `permissions.allow` rules from.
pub const CLAUDE_SETTINGS_REL: &str = "root/.claude/settings.json";

/// Read-only Pilot inspection tools auto-allowed in Claude settings.
///
/// Mutating or destructive Pilot tools (taps, text input, app installs,
/// shell commands) stay gated behind Claude's normal permission prompt.
const CLAUDE_PILOT_READONLY_TOOLS: &[&str] = &[
    "ui_snapshot",
    "screenshot",
    "capture_burst",
    "wait_for_stable",
    "get_current_activity",
    "wait_for_ui",
    "list_packages",
    "watch_logs",
];

fn claude_pilot_rules() -> Vec<String> {
    CLAUDE_PILOT_READONLY_TOOLS
        .iter()
        .map(|tool| format!("mcp__mesa-pilot__{tool}"))
        .collect()
}

/// DeepSeek `dsh` settings, relative to the Ubuntu rootfs. YAML is a JSON
/// superset, so the JSON document written here parses as YAML in `dsh`.
pub const DSH_CONFIG_REL: &str = "root/.dsh/settings.yaml";

/// Sidecar listing the server names Mesa inserted into one target file.
const MANAGED_FILE: &str = ".mesa_managed_mcp.json";

/// One sync pass' counters; no server name or secret value is included.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub files_written: usize,
    pub servers_synced: usize,
}

impl SyncReport {
    fn add(&mut self, files: usize, servers: usize) {
        self.files_written += files;
        self.servers_synced += servers;
    }
}

/// Resolve every referenced vault slot from daemon memory exactly once.
///
/// Missing or empty values are simply absent: sync omits that env/header entry
/// rather than writing a placeholder secret.
pub fn collect_secrets(
    servers: &[McpServerConfig],
    lookup: impl Fn(&str) -> Option<String>,
) -> HashMap<String, String> {
    let mut secrets: HashMap<String, String> = HashMap::new();
    for server in servers {
        for entry in server.env.iter().chain(server.headers.iter()) {
            let Some(slot) = entry
                .secret_slot
                .as_deref()
                .map(str::trim)
                .filter(|slot| !slot.is_empty())
            else {
                continue;
            };
            if let Some(value) = lookup(slot).filter(|value| !value.is_empty()) {
                secrets.insert(slot.to_owned(), value);
            }
        }
    }
    secrets
}

/// Write enabled servers into every harness config plus the active project.
///
/// * Antigravity: enabled global servers and enabled active-project servers.
/// * Claude Code: enabled global servers (`oauthAccount`, `projects`, ... kept).
/// * DeepSeek `dsh`: like Antigravity, best-effort (see below).
/// * Active project: enabled project-scoped servers in `<project>/.mcp.json`.
pub fn sync_all(
    rootfs: &Path,
    workspace: &Path,
    active_project: Option<&ProjectSummary>,
    servers: &[McpServerConfig],
    secrets: &HashMap<String, String>,
) -> Result<SyncReport, String> {
    let global: Vec<&McpServerConfig> = servers
        .iter()
        .filter(|server| server.enabled && server.project_id.is_none())
        .collect();
    let project: Vec<&McpServerConfig> = match active_project {
        Some(active) => servers
            .iter()
            .filter(|server| {
                server.enabled && server.project_id.as_deref() == Some(active.id.as_str())
            })
            .collect(),
        None => Vec::new(),
    };

    let mut report = SyncReport::default();
    let mut agy: Vec<&McpServerConfig> = global.clone();
    agy.extend(project.iter().copied());
    report.add(
        sync_target(&rootfs.join(ANTIGRAVITY_CONFIG_REL), &agy, secrets)?,
        agy.len(),
    );
    report.add(
        sync_target(&rootfs.join(CLAUDE_CONFIG_REL), &global, secrets)?,
        global.len(),
    );
    // Claude Code rejects MCP tools it has not been told to allow, and it
    // only reads `permissions.allow` from `~/.claude/settings.json` (a rule
    // in `~/.claude.json` is ignored). Pre-approve the first-party pilot
    // server there so Claude can call the bridge instead of replying
    // "permission not granted". Existing user entries are preserved.
    let claude_settings = rootfs.join(CLAUDE_SETTINGS_REL);
    if let Err(err) = allow_claude_pilot_tools(&claude_settings) {
        eprintln!("failed to add Claude pilot tool allow rule: {err}");
    }
    // `dsh` owns settings.yaml as YAML. A missing or JSON-shaped file
    // receives the standard merged `mcpServers` document; real YAML (the
    // normal case once dsh has run) gets a textual `mcpServers:` merge via
    // [`sync_dsh_yaml`] so user entries and other keys survive.
    let dsh_path = rootfs.join(DSH_CONFIG_REL);
    match sync_target(&dsh_path, &agy, secrets) {
        Ok(files) => report.add(files, agy.len()),
        Err(_) => {
            if let Ok(files) = sync_dsh_yaml(&dsh_path, &agy, secrets) {
                report.add(files, agy.len());
            }
        }
    }
    let active_target =
        active_project.map(|active| workspace.join(&active.root_path).join(".mcp.json"));
    if let Some(target) = &active_target {
        report.add(sync_target(target, &project, secrets)?, project.len());
        // `.mcp.json` holds resolved vault secrets and the sidecar lists the
        // managed names: never let either end up in a commit.
        if let Some(project_dir) = target.parent() {
            exclude_from_git(project_dir, &[".mcp.json", MANAGED_FILE]);
        }
    }
    // Projects that are no longer active (closed, deleted, or switched)
    // would otherwise keep their Mesa-managed entries - including resolved
    // vault secrets - in `.mcp.json` on disk forever.
    report.files_written +=
        prune_inactive_project_configs(workspace, active_target.as_deref(), secrets)?;
    Ok(report)
}

/// Add `names` to `<project>/.git/info/exclude` (when the project is a git
/// checkout), so Mesa-written config never shows up as a pending change.
///
/// Lines already present are kept as-is; the file is only rewritten when
/// something is actually missing.
pub fn exclude_from_git(project_dir: &Path, names: &[&str]) {
    let git_dir = project_dir.join(".git");
    if !git_dir.is_dir() {
        return;
    }
    let exclude = git_dir.join("info").join("exclude");
    let existing = fs::read_to_string(&exclude).unwrap_or_default();
    let mut missing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| {
            !existing
                .lines()
                .any(|line| line.trim().trim_start_matches('/') == *name)
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    missing.dedup();
    let mut body = existing;
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    for name in missing {
        body.push_str(name);
        body.push('\n');
    }
    if let Some(parent) = exclude.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = exclude.with_file_name(tmp_name(&exclude));
    let _ = write_tmp(&tmp, body.as_bytes()).and_then(|()| {
        fs::rename(&tmp, &exclude)
            .map_err(|err| format!("cannot write {}: {err}", exclude.display()))
    });
}

/// Scrub Mesa-managed entries out of every project `.mcp.json` in the
/// workspace except the active one. Only files with a Mesa sidecar are
/// touched, and the user's own entries in them are kept.
fn prune_inactive_project_configs(
    workspace: &Path,
    active_target: Option<&Path>,
    secrets: &HashMap<String, String>,
) -> Result<usize, String> {
    let mut written = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(workspace.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Hidden trees (`.mesa-drafts`, `.git`, ...) never hold projects.
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            if path.join(MANAGED_FILE).exists() {
                let target = path.join(".mcp.json");
                if active_target != Some(target.as_path()) {
                    // Only rewrite a file that is actually there: a project
                    // whose `.mcp.json` was already deleted must not get an
                    // empty one recreated just to be scrubbed.
                    if target.exists() {
                        let before = fs::read_to_string(&target).unwrap_or_default();
                        sync_target(&target, &[], secrets)?;
                        if fs::read_to_string(&target).unwrap_or_default() != before {
                            written += 1;
                        }
                    }
                    let _ = fs::remove_file(path.join(MANAGED_FILE));
                }
            }
            if depth < 3 {
                stack.push((path, depth + 1));
            }
        }
    }
    Ok(written)
}

/// Merge Mesa's servers into one JSON file, preserving everything else.
fn sync_target(
    path: &Path,
    servers: &[&McpServerConfig],
    secrets: &HashMap<String, String>,
) -> Result<usize, String> {
    let sidecar = sidecar_path(path);
    let managed = read_managed(&sidecar);
    if servers.is_empty() && managed.is_empty() {
        return Ok(0);
    }
    let mut document = read_object(path)?;
    let mut entries = mcp_entries(&document)?;
    for name in &managed {
        entries.remove(name);
    }
    let mut managed_now: BTreeSet<&str> = BTreeSet::new();
    for server in servers {
        entries.insert(server.name.clone(), server_json(server, secrets)?);
        managed_now.insert(server.name.as_str());
    }
    let object = document
        .as_object_mut()
        .ok_or_else(|| "MCP config must be a JSON object".to_owned())?;
    object.insert("mcpServers".to_owned(), Value::Object(entries));
    write_json_atomic(path, &document)?;
    write_managed(&sidecar, &managed_now)?;
    Ok(1)
}

/// Add the read-only `mcp__mesa-pilot__*` rules to Claude's allowlist.
///
/// A missing settings file is created. Only the rule owned by Mesa is
/// managed; unrelated allows and all other keys stay untouched. This function
/// is deliberately strict about a corrupt `permissions` value: it returns an
/// error rather than dropping a user's settings.
fn allow_claude_pilot_tools(path: &Path) -> Result<(), String> {
    let mut document = read_object(path)?;
    let object = document
        .as_object_mut()
        .ok_or_else(|| "Claude settings must be a JSON object".to_owned())?;
    let permissions = object
        .entry("permissions".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let permissions_obj = permissions
        .as_object_mut()
        .ok_or_else(|| "Claude permissions must be a JSON object".to_owned())?;
    let allow = permissions_obj
        .entry("allow".to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    let allow_array = allow
        .as_array_mut()
        .ok_or_else(|| "Claude permissions.allow must be a JSON array".to_owned())?;
    let mut added = false;
    for rule in claude_pilot_rules() {
        if !allow_array
            .iter()
            .any(|existing| existing.as_str() == Some(&rule))
        {
            allow_array.push(Value::String(rule));
            added = true;
        }
    }
    if !added {
        return Ok(());
    }
    write_json_atomic(path, &document)
}

/// YAML fallback for a `dsh` settings file dsh itself wrote.
///
/// The JSON path cannot parse block YAML, so without this the sync silently
/// never ran on any real install. The merge is textual: the existing
/// `mcpServers:` block's unmanaged entries are kept verbatim, Mesa's
/// entries are appended as compact JSON flow mappings (valid YAML), and
/// every other top-level key is untouched.
fn sync_dsh_yaml(
    path: &Path,
    servers: &[&McpServerConfig],
    secrets: &HashMap<String, String>,
) -> Result<usize, String> {
    let sidecar = sidecar_path(path);
    let managed = read_managed(&sidecar);
    if servers.is_empty() && managed.is_empty() {
        return Ok(0);
    }
    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    if existing.trim_start().starts_with('{') {
        return Err("dsh settings is JSON-shaped; the JSON sync owns it".to_owned());
    }
    let mut managed_now: BTreeSet<&str> = BTreeSet::new();
    let mut fresh: Vec<String> = Vec::new();
    let mut drop_names: BTreeSet<String> = managed;
    for server in servers {
        let entry = server_json(server, secrets)?;
        let name = serde_json::to_string(&server.name).map_err(|err| err.to_string())?;
        fresh.push(format!("  {name}: {entry}"));
        managed_now.insert(server.name.as_str());
        drop_names.insert(server.name.clone());
    }
    let (prefix, kept, suffix) = yaml_mcp_parts(&existing, &drop_names);
    let mut lines = prefix;
    if !kept.is_empty() || !fresh.is_empty() {
        lines.push("mcpServers:".to_owned());
        lines.extend(kept);
        lines.extend(fresh);
    }
    lines.extend(suffix);
    let mut body = lines.join("\n");
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
    }
    write_text_atomic(path, &body)?;
    write_managed(&sidecar, &managed_now)?;
    Ok(1)
}

/// Whether `line` is the top-level `mcpServers:` key, in either the block
/// form (`mcpServers:`) or an inline flow value (`mcpServers: {}`).
fn is_mcp_key(line: &str) -> bool {
    let trimmed = line.trim_end();
    trimmed == "mcpServers:" || trimmed.starts_with("mcpServers: ")
}

/// Split a YAML document around its `mcpServers:` block, returning the
/// lines before it, the unmanaged entry lines inside it, and the rest.
///
/// A second top-level `mcpServers:` key (left by an older sync, or an
/// inline `mcpServers: {}` sitting above the block) is dropped from the
/// suffix: appending another `mcpServers:` below it would produce a
/// duplicate YAML key.
fn yaml_mcp_parts(
    existing: &str,
    drop_names: &BTreeSet<String>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let lines: Vec<&str> = existing.lines().collect();
    fn owned_lines(slice: &[&str]) -> Vec<String> {
        slice.iter().map(|line| (*line).to_owned()).collect()
    }
    // Prefer the block form when both exist: an inline `mcpServers: {}`
    // left above the real block must not hide the user's entries.
    let Some(start) = lines
        .iter()
        .position(|line| line.trim_end() == "mcpServers:")
        .or_else(|| lines.iter().position(|line| is_mcp_key(line)))
    else {
        return (owned_lines(&lines), Vec::new(), Vec::new());
    };
    // An inline flow value owns no indented lines below it; a block header
    // owns everything up to the next top-level key.
    let block_form = lines[start].trim_end() == "mcpServers:";
    let mut end = if block_form { lines.len() } else { start + 1 };
    if block_form {
        for (index, line) in lines.iter().enumerate().skip(start + 1) {
            if !line.trim().is_empty() && !line.starts_with(' ') && !line.starts_with('\t') {
                end = index;
                break;
            }
        }
    }
    // Any other top-level `mcpServers:` line before the chosen block (an
    // inline `mcpServers: {}`, or a stale duplicate) is dropped so the
    // rewritten document has exactly one key of that name.
    let mut prefix: Vec<String> = lines[..start]
        .iter()
        .filter(|line| !is_mcp_key(line))
        .map(|line| (*line).to_owned())
        .collect();
    // Drop the blank line a removed duplicate left behind.
    if lines[..start].last().is_some_and(|line| is_mcp_key(line)) {
        while prefix.last().is_some_and(|line| line.trim().is_empty()) {
            prefix.pop();
        }
    }
    let entry_indent = lines[start + 1..end]
        .iter()
        .find(|line| !line.trim().is_empty())
        .map_or(2, |line| line.len() - line.trim_start().len());
    let mut kept: Vec<String> = Vec::new();
    let mut chunk: Vec<&str> = Vec::new();
    let mut chunk_name = String::new();
    for line in &lines[start + 1..end] {
        let indent = line.len() - line.trim_start().len();
        let starts_entry = indent == entry_indent && !line.trim().is_empty();
        if starts_entry && !chunk.is_empty() {
            if !drop_names.contains(&chunk_name) {
                kept.extend(chunk.iter().map(|l| (*l).to_owned()));
            }
            chunk.clear();
        }
        if starts_entry && chunk.is_empty() {
            chunk_name = line
                .trim()
                .split(':')
                .next()
                .unwrap_or_default()
                .trim()
                .trim_matches('"')
                .to_owned();
        }
        chunk.push(line);
    }
    if !chunk.is_empty() && !drop_names.contains(&chunk_name) {
        kept.extend(chunk.iter().map(|l| (*l).to_owned()));
    }
    // Keep the rest of the document, minus any later top-level
    // `mcpServers:` block: two keys of the same name is not valid YAML.
    let mut suffix: Vec<String> = Vec::new();
    let mut skipping = false;
    for line in &lines[end..] {
        let top_level =
            !line.trim().is_empty() && !line.starts_with(' ') && !line.starts_with('\t');
        if top_level {
            skipping = is_mcp_key(line);
        }
        if !skipping {
            suffix.push((*line).to_owned());
        }
    }
    (prefix, kept, suffix)
}

/// Write `<path>.tmp`, flush it, then rename over the target (text body).
fn write_text_atomic(path: &Path, body: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let tmp = path.with_file_name(tmp_name(path));
    if let Err(err) = write_tmp(&tmp, body.as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("cannot replace {}: {err}", path.display())
    })
}

/// The existing `mcpServers` object, or an empty one when absent.
fn mcp_entries(document: &Value) -> Result<Map<String, Value>, String> {
    match document.get("mcpServers") {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(_) => Err("mcpServers must be a JSON object".to_owned()),
    }
}

/// Build the standard MCP entry for one server.
fn server_json(
    server: &McpServerConfig,
    secrets: &HashMap<String, String>,
) -> Result<Value, String> {
    match server.transport {
        McpTransport::Stdio => stdio_json(server, secrets),
        McpTransport::Http => http_json(server, secrets),
    }
}

fn stdio_json(
    server: &McpServerConfig,
    secrets: &HashMap<String, String>,
) -> Result<Value, String> {
    let command = server.command.trim();
    if command.is_empty() {
        return Err(format!("MCP server '{}' has no command", server.name));
    }
    let mut entry = Map::new();
    entry.insert("type".to_owned(), json!("stdio"));
    entry.insert("command".to_owned(), json!(command));
    if !server.args.is_empty() {
        entry.insert("args".to_owned(), json!(server.args));
    }
    let env = entries_json(&server.env, secrets);
    if !env.is_empty() {
        entry.insert("env".to_owned(), Value::Object(env));
    }
    Ok(Value::Object(entry))
}

fn http_json(server: &McpServerConfig, secrets: &HashMap<String, String>) -> Result<Value, String> {
    let url = server.url.trim();
    if url.is_empty() {
        return Err(format!("MCP server '{}' has no URL", server.name));
    }
    let mut entry = Map::new();
    entry.insert("type".to_owned(), json!("http"));
    entry.insert("url".to_owned(), json!(url));
    let headers = entries_json(&server.headers, secrets);
    if !headers.is_empty() {
        entry.insert("headers".to_owned(), Value::Object(headers));
    }
    Ok(Value::Object(entry))
}

/// Env/header map with literal values and resolved vault secrets.
///
/// A secret slot never falls back to the stored `value` field: an unresolved
/// slot is omitted entirely.
fn entries_json(entries: &[McpEnvEntry], secrets: &HashMap<String, String>) -> Map<String, Value> {
    let mut out = Map::new();
    for entry in entries {
        let key = entry.key.trim();
        if key.is_empty() {
            continue;
        }
        let value = match entry
            .secret_slot
            .as_deref()
            .map(str::trim)
            .filter(|slot| !slot.is_empty())
        {
            Some(slot) => match secrets.get(slot) {
                Some(secret) if !secret.is_empty() => secret.clone(),
                _ => continue,
            },
            None => entry.value.clone(),
        };
        out.insert(key.to_owned(), Value::String(value));
    }
    out
}

/// Sidecar path next to one target file (`<dir>/.mesa_managed_mcp.json`).
fn sidecar_path(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    parent.join(MANAGED_FILE)
}

/// Read the managed names, tolerating a missing or malformed sidecar.
fn read_managed(path: &Path) -> BTreeSet<String> {
    let Ok(bytes) = fs::read(path) else {
        return BTreeSet::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return BTreeSet::new();
    };
    let items: &[Value] = match &value {
        Value::Array(items) => items,
        Value::Object(map) => match map.get("servers").and_then(Value::as_array) {
            Some(items) => items,
            None => return BTreeSet::new(),
        },
        _ => return BTreeSet::new(),
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn write_managed(path: &Path, servers: &BTreeSet<&str>) -> Result<(), String> {
    write_json_atomic(path, &json!({"servers": servers}))
}

/// Load one config object, or an empty object when the file is absent.
fn read_object(path: &Path) -> Result<Value, String> {
    match fs::read(path) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|err| format!("{} is not valid JSON: {err}", path.display()))?;
            if value.is_object() {
                Ok(value)
            } else {
                Err(format!("{} must contain a JSON object", path.display()))
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(err) => Err(format!("cannot read {}: {err}", path.display())),
    }
}

/// Write `<path>.tmp`, flush it, then rename over the target.
fn write_json_atomic(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let mut body = serde_json::to_vec_pretty(value).map_err(|err| err.to_string())?;
    body.push(b'\n');
    let tmp = path.with_file_name(tmp_name(path));
    if let Err(err) = write_tmp(&tmp, &body) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("cannot replace {}: {err}", path.display())
    })
}

/// Write one already-serialized body to a mode-0600 temp file.
fn write_tmp(path: &Path, body: &[u8]) -> Result<(), String> {
    // Secrets (API keys, env blocks) are never created with the default umask,
    // not even for the instant before a chmod would land.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    file.write_all(body)
        .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    file.sync_all()
        .map_err(|err| format!("cannot flush {}: {err}", path.display()))
}

fn tmp_name(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("mcp.json");
    format!("{name}.tmp")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    use mesa_proto::{McpEnvEntry, McpServerConfig, McpTransport, ProjectSummary};
    use serde_json::{json, Value};

    use super::{collect_secrets, sync_all, CLAUDE_PILOT_READONLY_TOOLS};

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
        let report = sync_all(&rootfs, &workspace, Some(&project()), &servers, &secrets)
            .expect("sync succeeds");
        assert_eq!(report.files_written, 4);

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
        assert_eq!(allow.len(), 2 + CLAUDE_PILOT_READONLY_TOOLS.len());
    }

    #[test]
    fn allow_rule_creates_missing_claude_settings() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (rootfs, workspace) = roots(temp.path());
        sync_all(&rootfs, &workspace, None, &[], &HashMap::new()).expect("sync");
        let settings = read(&rootfs.join("root/.claude/settings.json"));
        let allow = settings["permissions"]["allow"].as_array().expect("allow");
        let expected: Vec<String> = CLAUDE_PILOT_READONLY_TOOLS
            .iter()
            .map(|tool| format!("mcp__mesa-pilot__{tool}"))
            .collect();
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
}
