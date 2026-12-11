//! Checkpoint 4 stress suite: deterministic, zero-network torture tests
//! for the full daemon (`MesaDaemon` + `SqliteStore` + loopback mock
//! providers/rish). Every server is a `127.0.0.1` [`MockHttp`] from
//! `tests/support`; no test fetches an external host (any `https://`
//! string below is parser input only, never dialed).
//!
//! Group map (see `PRE_UI_HARDENING_REPORT.md` Checkpoint 4):
//! 1. transport, epoch fencing, mid-stream/mid-tool-loop reattach
//! 2. SQLite 50x40 seed, FTS5/LIKE, fork, export, backup round-trip +
//!    corrupt-archive rollback (migration replay lives in mesa-core tests)
//! 3. API tool loop, provider correctness, quota engine, cancel latency
//! 4. queue/steer, Orchestrator pipelines, Table Mode, startup recovery
//! 5. mesa-pilot: sentinel framing, staging, install, logs, burst, CI
//! 6. files containment, local GGUF helpers, Skills import, MCP, updater

#[allow(dead_code)]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use mesa_core::{ConversationStore, MessageRole, MessageStatus, SessionSummary, SqliteStore};
use mesa_daemon::local_llm::{encode_settings, LocalLlmSettings};
use mesa_daemon::pilot::apps;
use mesa_daemon::pilot::burst::fallback_trigger_index;
use mesa_daemon::pilot::ci_tools::{pick_artifact_id, pick_asset, rank_artifact_ids};
use mesa_daemon::pilot::framing::{new_marker, split_stderr, split_stdout, wrap_command};
use mesa_daemon::pilot::mcp::PilotServer;
use mesa_daemon::pilot::rish::{RishOutput, DEFAULT_APP_ID};
use mesa_daemon::pilot::stage_server::{
    parse_stage_verify, sha256_hex, stage_download_command, StageServer,
};
use mesa_daemon::pilot::PilotService;
use mesa_daemon::provider::quota::{
    apply_cache_breakpoints, apply_tool_digest, commit_message_from_stat, head_tail_truncate,
    prune_history_images,
};
use mesa_daemon::provider::tool_loop::{loop_verdict, should_retry_without_tools, LoopVerdict};
use mesa_daemon::provider::{
    execute_tool_calls, normalize_turns, AnthropicAdapter, ChatTurn, Dialect, GenerationRequest,
    OpenAiCompatibleAdapter, ParsedToolCall, ProviderAdapter, ThinkingBlock, ToolResultData,
    effective_max_cycles, is_quota_error, merge_section_branch, next_after_review,
    parse_planner_sections, parse_verdict, pauses_for_approval, resolve_quota_fallback,
    resolve_role, resolver_prompt, steps, steps_for, Dispatch, MergeOutcome, ModelRef, Role, Stage,
    api_skill_bytes, import_request, normalize_url, pick_listing_entry, ApiSkillBody,
};
use mesa_daemon::skills::{parse_skill_md, SkillStore};
use mesa_daemon::update::{
    build_update_client, download_apk, fetch_release, fetch_sums, verify, ReleaseLookup,
};
use mesa_daemon::{MesaDaemon, RecordingTransport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AppSnapshot, ChatMessage, ClientBody, ClientFrame,
    DaemonBody, OrchestratorPipeline, QueuedItemSummary, SectionedRunStatus, SectionedSettings,
    StreamFinished, TableHandoff, TableHandoffTarget, TableRunStatus, TableSeatRef,
    TableSeatStatus, TableSeatSummary, TableStart, ThinkingLevel,
};
use serde_json::{json, Value};
use support::{Gate, MockHttp, MockOutcome, MockResponse, MockRish};
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(8);

fn wait_for(mut condition: impl FnMut() -> bool, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    condition()
}

fn direct_shell() -> ShellLauncher {
    ShellLauncher::Direct {
        program: PathBuf::from("/bin/sh"),
        args: Vec::new(),
    }
}

/// A started daemon over a tempdir DB plus its recording transport.
struct Harness {
    _dir: tempfile::TempDir,
    db_path: PathBuf,
    transport: Arc<RecordingTransport>,
    daemon: Arc<MesaDaemon>,
    epoch: u64,
    seq: u64,
}

impl Harness {
    fn start(name: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join(name);
        Self::start_at(dir, db_path)
    }

    fn start_at(dir: tempfile::TempDir, db_path: PathBuf) -> Self {
        let transport = Arc::new(RecordingTransport::new());
        let daemon = MesaDaemon::start(&db_path, transport.clone()).expect("daemon starts");
        Self {
            _dir: dir,
            db_path,
            transport,
            daemon,
            epoch: 0,
            seq: 0,
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.db_path.parent().expect("db parent").to_path_buf()
    }

    fn attach(&mut self) -> u64 {
        self.epoch = self.daemon.attach_client();
        self.epoch
    }

    fn send(&mut self, body: ClientBody) {
        self.seq += 1;
        let frame = ClientFrame {
            client_epoch: self.epoch,
            seq: self.seq,
            body,
        };
        let bytes = encode_client_frame(&frame).expect("encode client frame");
        for _ in 0..400 {
            if self.daemon.on_message(bytes.clone()) {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("daemon inbound queue stayed full");
    }

    fn bodies(&self) -> Vec<DaemonBody> {
        self.transport
            .frames()
            .iter()
            .filter_map(|bytes| decode_daemon_frame(bytes).ok().map(|frame| frame.body))
            .collect()
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::AppSnapshot(snapshot) => Some(snapshot),
                _ => None,
            })
            .collect()
        self.snapshots().into_iter().last()
    }

    fn wait_snapshot_where(&self, predicate: impl Fn(&AppSnapshot) -> bool) -> Option<AppSnapshot> {
        let mut found = None;
        let _ = wait_for(
            || {
                found = self.snapshots().into_iter().rev().find(|s| predicate(s));
                found.is_some()
            },
            WAIT,
        );
        found
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::StreamFinished(event) => Some(event),
                _ => None,
            })
            .collect()
        let mut text = String::new();
        for body in self.bodies() {
            if let DaemonBody::StreamDelta(delta) = body {
                if delta.message_id == message_id {
                    text.push_str(&delta.text_delta);
                }
            }
        }
        text
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::StreamDelta(delta) => Some(delta.text_delta),
                _ => None,
            })
            .collect()
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::Notice(notice) => Some(notice),
                _ => None,
            })
            .collect()
        self.daemon.shutdown();
    }
}

fn configure_custom(harness: &mut Harness, mock: &MockHttp) {
    let base_url = mock.url("/v1");
    harness.send(ClientBody::SaveProviderConfig {
        provider_id: "custom".to_owned(),
        base_url: base_url.clone(),
        default_model: "m".to_owned(),
        custom_models: Vec::new(),
        enabled: true,
        harness
            .wait_snapshot_where(|s| {
                s.providers.iter().any(|p| {
                    p.config.provider_id == "custom"
                        && p.config.base_url == base_url
                        && p.has_api_key
                })
            .is_some(),

fn send_chat(
    harness: &mut Harness,
    session_id: &str,
    text: &str,
    provider_id: &str,
    model_id: &str,
) {
    harness.send(ClientBody::SendUserMessage {
        session_id: session_id.to_owned(),
        text: text.to_owned(),
        provider_id: provider_id.to_owned(),
        model_id: model_id.to_owned(),
        thinking_level: ThinkingLevel::Off,
    });
}

fn create_session(harness: &mut Harness, provider_id: &str, model_id: &str) -> String {
    let before = harness.snapshots().len();
    harness.send(ClientBody::CreateSession {
        title: "stress".to_owned(),
        provider_id: provider_id.to_owned(),
        model_id: model_id.to_owned(),
        thinking_level: ThinkingLevel::Off,
    });
    let snapshot = harness
        .wait_snapshot_where(|s| {
            s.active_session_id.is_some()
                && s.sessions
                    .iter()
                    .any(|row| Some(row.id.as_str()) == s.active_session_id.as_deref())
        })
        .expect("session created");
    let _ = before;
    snapshot.active_session_id.expect("active session")
}

/// Create a project and return its host directory under `<data>/workspace`.
fn create_project(harness: &mut Harness, name: &str) -> PathBuf {
    let workspace = harness.data_dir().join("workspace");
    let before: Vec<PathBuf> = workspace
    harness.send(ClientBody::CreateProject {
        name: name.to_owned(),
    });
        harness
            .wait_snapshot_where(|s| !s.projects.is_empty())
            .is_some(),
        .read_dir()
        .expect("workspace dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|path| path.is_dir() && !before.contains(path))
        .collect();
    assert_eq!(dirs.len(), 1, "exactly one new project dir: {dirs:?}");
    dirs.into_iter().next().expect("project dir")
}

fn seed_session(id: &str, title: &str, at_ms: u64) -> SessionSummary {
    SessionSummary {
        id: id.to_owned(),
        title: title.to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-sonnet-4-5".to_owned(),
        thinking_level: ThinkingLevel::Off,
        created_at_ms: at_ms,
        updated_at_ms: at_ms,
        project_id: None,
    }
}

fn seed_message(
    id: &str,
    session_id: &str,
    role: MessageRole,
    content: &str,
    status: MessageStatus,
    at_ms: u64,
) -> ChatMessage {
    ChatMessage {
        id: id.to_owned(),
        session_id: session_id.to_owned(),
        role,
        content: content.to_owned(),
        thinking: String::new(),
        status,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        created_at_ms: at_ms,
        attachment_names: Vec::new(),
        tool_trace: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }
}

fn run_git(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Initialize a one-commit git repo at `dir` (test fixture for sections).
    assert!(
        run_git(dir, &["config", "user.email", "t@example.com"]),
        "git email"
    );
    assert!(run_git(dir, &["commit", "-qm", "init"]), "git commit");
}

// ---------------------------------------------------------------------------
// Group 1: transport & crash recovery
// ---------------------------------------------------------------------------

#[test]
fn chat_flood_10k_tokens_zero_dropped() {
    let mut harness = Harness::start("flood.sqlite3");
    let epoch = harness.attach();
    harness.send(ClientBody::StartChatFlood {
        tokens_per_sec: 50_000,
        max_tokens: 10_000,
    });
    let _ = epoch;
                harness
                    .bodies()
                    .iter()
                    .map(|body| match body {
                        DaemonBody::ChatDeltaBatch(batch) => u64::from(batch.token_count),
                        _ => 0,
                    })
                    .sum::<u64>()
                    >= 10_000
        "10k flood tokens arrive"
    );
    let mut intervals: Vec<(u64, u64)> = harness
            DaemonBody::ChatDeltaBatch(batch) => Some((
                batch.first_token,
                batch.first_token + u64::from(batch.token_count),
            )),
    intervals.sort_unstable();
        assert!(
            *begin <= covered_end,
            "gap before token {begin}, covered to {covered_end}"
        );
    assert_eq!(
        covered_end,
        start + 10_000,
        "exactly 10,000 tokens, none dropped"
    );
#[test]
fn client_frames_10k_stale_epoch_fencing() {
    let mut harness = Harness::start("epoch10k.sqlite3");
    let epoch = harness.attach();
    // A stale-epoch flood command must never start a stream.
    let stale = ClientFrame {
        client_epoch: 0,
        seq: 9001,
        body: ClientBody::StartChatFlood {
            tokens_per_sec: 1000,
    let _ = harness
        .daemon
        .on_message(encode_client_frame(&stale).expect("encode"));
        !harness
            .bodies()
            .iter()
            .any(|b| matches!(b, DaemonBody::ChatDeltaBatch(_))),
    let mut accepted = 0_usize;
    for i in 0..10_000_u64 {
        let frame_epoch = if i % 2 == 0 { 0 } else { epoch };
        let frame = ClientFrame {
            client_epoch: frame_epoch,
            seq: 10_000 + i,
            body: ClientBody::AckCredits(mesa_proto::AckCredits {
                stream_id: 4242,
                bytes: 1,
            }),
        };
        let bytes = encode_client_frame(&frame).expect("encode");
        let mut delivered = false;
        for _ in 0..200 {
            if harness.daemon.on_message(bytes.clone()) {
                delivered = true;
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(delivered, "frame {i} accepted by the pump");
        accepted += 1;
        if i % 500 == 499 {
            thread::sleep(Duration::from_millis(2));
    assert_eq!(
        harness.daemon.epoch(),
        epoch,
        "epoch untouched by stale frames"
    );
        wait_for(|| harness.snapshots().len() > snapshots_before, WAIT),
        "current-epoch snapshot still flows after 10k frames"
    );
    harness.shutdown();
}

#[test]
fn reattach_mid_stream_preserves_deltas_and_bumps_epoch() {
    let chunk = |text: &str| {
        let value = json!({ "choices": [{ "delta": { "content": text } }] });
        format!("data: {value}\n\n")
    };
    let mock = MockHttp::new();
    mock.route(
        "/v1/chat/completions",
        MockResponse::sse_chunks(vec![chunk("Hel"), chunk("lo")], Duration::from_millis(600)),
    );
    let mut harness = Harness::start("reattach_stream.sqlite3");
    let epoch = harness.attach();
    configure_custom(&mut harness, &mock);
    send_chat(&mut harness, "", "hi", "custom", "m");
    assert!(
        wait_for(|| harness.any_delta_text().contains("Hel"), WAIT),
    assert_eq!(
        epoch2,
        epoch + 1,
        "reattach increments client_epoch exactly"
    );
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
    assert_eq!(
        harness.delta_text(&event.message_id),
        "Hello",
        "zero dropped deltas"
    );
#[test]
fn reattach_mid_tool_loop_preserves_tool_trace() {
    let gate = Gate::new();
    let mock = MockHttp::scripted(vec![
        MockResponse::sse(&support::openai_tool_sse(
            "call_1",
            "read_file",
            json!({ "path": "a.txt" }),
        )),
        MockResponse::sse(&support::openai_text_sse("tool-done")).gated(gate.clone()),
    ]);
    let mut harness = Harness::start("reattach_tool.sqlite3");
    harness.attach();
    harness.daemon.configure_shell(direct_shell());
    configure_custom(&mut harness, &mock);
    let project_dir = create_project(&mut harness, "Stress Tools");
    fs::write(project_dir.join("a.txt"), "file-body").expect("project file");
    send_chat(&mut harness, "", "read a.txt", "custom", "m");
    assert!(
        mock.wait_for_requests(2, WAIT),
        "second tool-loop request is in flight"
    );
    let epoch2 = harness.attach();
            s.messages
                .iter()
                .any(|m| m.tool_trace.iter().any(|entry| entry.name == "read_file"))
        .messages
        .iter()
        .any(|m| m.content.contains("file-body") || !m.tool_trace.is_empty()));
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
    );
    let event = harness.finished().into_iter().last().expect("finished");
    assert_eq!(harness.delta_text(&event.message_id), "tool-done");
    harness.shutdown();
}

// ---------------------------------------------------------------------------
// Group 2: SQLite, FTS5, backup & migrations (migrations in mesa-core tests)
// ---------------------------------------------------------------------------

#[test]
fn sqlite_50_sessions_40_messages_fts_like_fork_export() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("seed.sqlite3");
    let mut store = SqliteStore::open(&path).expect("store");
    for s in 0..50_u64 {
        let session_id = format!("s-{s}");
            let role = if i % 2 == 0 {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
                format!("session {s} message {i} parser token")
            };
            let message = seed_message(
                &format!("m-{s}-{i}"),
                &session_id,
                role,
                &content,
                MessageStatus::Complete,
                1_000_000 + s * 10_000 + i,
            );
            store.insert_message(&message).expect("message");
    let hits = store
        .search_messages("quixotic zephyr", 50)
        .expect("fts search");
    assert!(
        hits.iter().any(|h| h.session_id == "s-49"),
        "FTS hit: {hits:?}"
    );
    let like_hits = store
        .search_messages("quixotic zephyr", 50)
        .expect("like search");
    assert!(
        like_hits.iter().any(|h| h.session_id == "s-49"),
        "LIKE hit: {like_hits:?}"
    );
    let fork_id = store
        .fork_session("m-7-20")
        .expect("fork")
        .expect("fork id");
    assert!(sessions
        .iter()
        .any(|s| s.id == fork_id && s.title.ends_with("(fork)")));
    let data = store
        .export_data("s-7")
        .expect("export data")
        .expect("some");
        &data.sectioned_runs,
        &data.table_runs,
    );
    assert!(markdown.starts_with("# Session 7\n"), "{markdown}");
    assert!(markdown.contains("**User**"), "{markdown}");
    assert!(markdown.contains("session 7 message 39"), "{markdown}");
}

fn seeded_table_run() -> mesa_proto::TableRunSummary {
    mesa_proto::TableRunSummary {
        id: "tbl-seed".to_owned(),
        session_id: "s-backup".to_owned(),
        prompt: "seed question".to_owned(),
        chair: TableSeatRef {
            provider_id: "custom".to_owned(),
            model_id: "m".to_owned(),
        },
        read_only_ctx: false,
        cross_critique: false,
        status: TableRunStatus::Completed,
        seats: vec![TableSeatSummary {
            id: "seat-seed".to_owned(),
            run_id: "tbl-seed".to_owned(),
            session_id: "s-backup".to_owned(),
            seat_index: 0,
            label: "Seat A".to_owned(),
            provider_id: "custom".to_owned(),
            model_id: "m".to_owned(),
            round: 1,
            content: "seat answer".to_owned(),
            error: String::new(),
            status: TableSeatStatus::Completed,
        }],
        synthesis: "seed synthesis".to_owned(),
        created_at_ms: 42,
    }
}

#[test]
/// Seed a DB file with the six settings groups a restore must preserve.
fn seed_backup_db(db_path: &Path) {
    let mut store = SqliteStore::open(db_path).expect("seed store");
    store
        .create_session(&seed_session("s-backup", "Backup Me", 10))
        .expect("session");
    let m1 = seed_message(
        "mb-1",
        "s-backup",
        MessageRole::User,
        "hello backup",
        MessageStatus::Complete,
        11,
    );
    store.insert_message(&m1).expect("m1");
    let m2 = seed_message(
        "mb-2",
        "s-backup",
        MessageRole::Assistant,
        "reply",
        MessageStatus::Complete,
    store
        .set_meta("pilot_overlay", Some("1"))
        .expect("pilot overlay");
    store
        .set_meta("usage_footer", Some("0"))
        .expect("usage footer");
    store
        .set_meta("voice_engine", Some("whisper"))
        .expect("voice");
    store
        .set_meta("pricing_overrides", Some(pricing))
        .expect("pricing");
    settings.threads = 4;
    let llm_key = mesa_daemon::local_llm::SETTINGS_META_KEY;
    store
        .upsert_table_run(&seeded_table_run(), 42)
        .expect("table run");
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("mesa.sqlite3");
    seed_backup_db(&db_path);
    let mut harness = Harness::start_at(dir, db_path.clone());
    harness.attach();
    let seeded = harness
        .wait_snapshot_where(|s| s.pilot_overlay && !s.usage_footer && s.voice_engine == "whisper")
        .expect("seeded settings replay on cold start");
    assert!(seeded
        .table_runs
        .iter()
        .any(|r| r.id == "tbl-seed" && r.status == TableRunStatus::Completed));
    assert_eq!(seeded.local_llm.ctx, 8192);

    harness.send(ClientBody::ExportBackup);
    assert!(
        wait_for(
            || {
                harness
                    .bodies()
                    .iter()
                    .any(|b| matches!(b, DaemonBody::BackupExported(_)))
            },
            WAIT,
    let archive_path = harness
        .bodies()
        .iter()
        .find_map(|body| match body {
            DaemonBody::BackupExported(file) => Some(file.path.clone()),
            _ => None,
        })
        .expect("archive path");
    harness.send(ClientBody::SetVoiceEngine {
        engine: "speech".to_owned(),
    });
        harness
            .wait_snapshot_where(|s| !s.pilot_overlay && s.usage_footer)
            .is_some(),
    assert!(
        wait_for(
            || {
                harness
                    .bodies()
                    .iter()
                    .any(|b| matches!(b, DaemonBody::BackupRestored(_)))
            },
            WAIT,
        ),
        "backup restored"
    );
    let restored = harness
        .wait_snapshot_where(|s| s.pilot_overlay && !s.usage_footer && s.voice_engine == "whisper")
        .expect("all settings survive restore");
    assert!(restored.table_runs.iter().any(|r| r.id == "tbl-seed"));
    assert_eq!(restored.local_llm.ctx, 8192);

    // Corrupt archive: rejected, no BackupRestored, live DB untouched.
    let backups_dir = harness.data_dir().join("backups");
    fs::create_dir_all(&backups_dir).expect("backups dir");
    let corrupt = backups_dir.join("corrupt.tar.gz");
    fs::write(&corrupt, b"not a gzip archive at all").expect("corrupt file");
    let restored_before = harness
        .bodies()
    harness.send(ClientBody::RestoreBackup {
        path: corrupt.to_string_lossy().into_owned(),
    });
        wait_for(
            || harness
                .notices()
                .iter()
                .any(|n| !n.ok && n.scope == "backup"),
            WAIT
        ),
    let restored_after = harness
        .bodies()
    assert_eq!(
        restored_after, restored_before,
        "corrupt archive never restores"
    );
        .expect("live DB untouched by corrupt restore");
    assert!(live.pilot_overlay, "settings still the restored ones");
        store
            .get_setting("pricing_overrides")
            .expect("pricing")
            .as_deref(),
}

// ---------------------------------------------------------------------------
// Group 3: API tool loop, providers & quota engine
// ---------------------------------------------------------------------------

fn generation_request(
    provider_id: &str,
    model: &str,
    thinking: ThinkingLevel,
    turns: Vec<ChatTurn>,
) -> GenerationRequest {
    GenerationRequest {
        provider_id: provider_id.to_owned(),
        base_url: "http://127.0.0.1:9/v1".to_owned(),
        api_key: "test-key".to_owned(),
        model: model.to_owned(),
        thinking,
        turns,
        session_id: "s-stress".to_owned(),
        extra_headers: Vec::new(),
        attachments: Vec::new(),
        tool_set: None,
        max_iterations: 40,
        quota: mesa_proto::QuotaSettings::default(),
    }
}

fn tool_call(id: &str, name: &str, arguments: Value) -> ParsedToolCall {
    ParsedToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments,
        thought_signature: None,
    }
}

fn tool_result(
    id: &str,
    name: &str,
    content: &str,
    images: Vec<(String, String)>,
) -> ToolResultData {
    ToolResultData {
        id: id.to_owned(),
        name: name.to_owned(),
        content: content.to_owned(),
        is_error: false,
        images,
    }
}

#[test]
fn tool_loop_40_iteration_cap_then_continue_turn() {
    let mut script: Vec<MockResponse> = (0..40)
        .map(|i| {
            MockResponse::sse(&support::openai_tool_sse(
                &format!("call_{i}"),
                "list_dir",
                json!({ "path": "." }),
    script.push(MockResponse::sse(&support::openai_text_sse(
        "done-after-cap",
    )));
    harness.daemon.configure_shell(direct_shell());
    configure_custom(&mut harness, &mock);
    let _project_dir = create_project(&mut harness, "Cap Project");
    send_chat(&mut harness, "", "loop forever", "custom", "m");
    assert!(
        wait_for(|| harness.finished().iter().any(|e| e.capped), WAIT),
        "turn stops at the 40-iteration cap: {:?}",
        harness.finished()
    );
    assert_eq!(mock.request_count(), 40, "exactly 40 provider requests");
    let session_id = created_session_id(&harness);
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
    );
    let done = harness.finished().into_iter().last().expect("finished");
    assert_eq!(harness.delta_text(&done.message_id), "done-after-cap");
    assert_eq!(mock.request_count(), 41);
    harness.shutdown();
}

#[test]
fn openai_multi_tool_image_ordering() {
    let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
    assistant.tool_calls = vec![
        tool_call("c1", "read_file", json!({ "path": "a.txt" })),
        tool_call("c2", "screenshot", json!({})),
    ];
        tool_result(
            "c2",
            "screenshot",
            "shot",
            vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
        ),
        "custom",
        "gpt-4o",
    let spec = OpenAiCompatibleAdapter
        .build_request(&request)
        .expect("builds");
    assert_eq!(
        roles,
        ["user", "assistant", "tool", "tool", "tool", "user"],
        "{roles:?}"
    );
    let ids: Vec<&str> = messages[2..5]
        .iter()
        .filter_map(|m| m["tool_call_id"].as_str())
        .collect();
    assert_eq!(
        ids,
        ["c1", "c2", "c3"],
        "tool messages contiguous and ordered"
    );
    let image_parts = messages
        .iter()
        .filter(|m| {
            m["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"))
        .count();
    assert_eq!(
        image_parts, 1,
        "images only in the single trailing user message"
    );
    assert_eq!(
        messages[3]["content"], "shot",
        "image tool result stays text in its tool slot"
    );
fn anthropic_thinking_with_tools_and_unsigned_omission() {
    let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
    assistant.tool_calls = vec![tool_call("toolu_1", "list_dir", json!({ "path": "." }))];
    assistant.thinking_blocks = vec![ThinkingBlock {
        thinking: "plan".to_owned(),
        signature: "sig-1".to_owned(),
    }];
    let mut results = ChatTurn::new(MessageRole::User, "");
    results.tool_results = vec![tool_result("toolu_1", "list_dir", "a.txt", Vec::new())];
    let signed = || {
        let mut a = ChatTurn::new(MessageRole::Assistant, "");
        a.tool_calls = assistant.tool_calls.clone();
        a.thinking_blocks = assistant.thinking_blocks.clone();
        a
    };
    let mut request = generation_request(
        vec![
            ChatTurn::new(MessageRole::User, "hi"),
            signed(),
            results.clone(),
        ],
    assert_eq!(
        spec.body["thinking"]["type"], "enabled",
        "thinking survives tool use"
    );
    assert_eq!(assistant_msg["content"][1]["type"], "tool_use");

    // Fresh tool-using turn (no unsigned history): thinking stays on.
    let mut fresh = generation_request(
        "anthropic",
        "claude-sonnet-4-5",
        ThinkingLevel::High,
        vec![ChatTurn::new(MessageRole::User, "hi")],
    );
    fresh.tool_set = Some(ToolSet::writable());
    let spec = AnthropicAdapter.build_request(&fresh).expect("builds");
    assert_eq!(spec.body["thinking"]["type"], "enabled");

    // Unsigned historical tool turn: thinking omitted, never replayed broken.
    let mut unsigned_assistant = ChatTurn::new(MessageRole::Assistant, "");
    unsigned_assistant.tool_calls = vec![tool_call("toolu_1", "list_dir", json!({ "path": "." }))];
    let mut unsigned = generation_request(
        vec![
            ChatTurn::new(MessageRole::User, "hi"),
            unsigned_assistant,
            results,
        ],
    assert!(
        spec.body.get("thinking").is_none(),
        "unsigned history omits thinking: {}",
        spec.body
    );
fn anthropic_cancelled_tool_history_placeholder_via_daemon() {
    let dir = tempfile::tempdir().expect("tempdir");
        store
            .create_session(&seed_session("s-ph", "Placeholder", 10))
            .expect("session");
            MessageRole::User,
            "q1",
            MessageStatus::Complete,
            11,
        );
        store.insert_message(&mp1).expect("m1");
        let mut cancelled = seed_message(
            "mp-2",
            "s-ph",
            MessageRole::Assistant,
            "",
            MessageStatus::Cancelled,
            12,
        );
        cancelled.tool_trace = vec![mesa_proto::ToolCallDelta {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            arguments: r#"{"path":"a.txt"}"#.to_owned(),
            result: Some("file body".to_owned()),
            failed: false,
        }];
        store.insert_message(&cancelled).expect("m2");
        let mp3 = seed_message(
            "mp-3",
            "s-ph",
            MessageRole::User,
            "q2",
            MessageStatus::Complete,
            13,
        );
    mock.route(
        "/v1/messages",
        MockResponse::sse(&support::anthropic_text_sse("ok")),
    );
    let base_url = mock.url("/v1");
    harness.send(ClientBody::SaveProviderConfig {
        provider_id: "anthropic".to_owned(),
        base_url: base_url.clone(),
        default_model: "claude-sonnet-4-5".to_owned(),
        custom_models: Vec::new(),
        enabled: true,
    });
    assert!(harness.daemon.set_provider_key("anthropic", "stress-key"));
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
        harness.notices()
    );
    let bodies = mock.bodies_json_to("/v1/messages");
    assert_eq!(bodies.len(), 1, "one Anthropic request");
    let messages = bodies[0]["messages"].as_array().expect("messages");
    let roles: Vec<&str> = messages.iter().filter_map(|m| m["role"].as_str()).collect();
    for pair in roles.windows(2) {
        assert_ne!(pair[0], pair[1], "roles must alternate: {roles:?}");
    }
    let flattened = serde_json::to_string(&messages).expect("render");
    assert!(
        flattened.contains("[Turn stopped before final reply]"),
        "placeholder keeps alternation: {flattened}"
    );
    harness.shutdown();
}

    assert!(should_retry_without_tools(
        400,
        r#"{"error":"tools are not supported"}"#,
        false
    ));
    assert!(should_retry_without_tools(
        400,
        "functions parameter invalid",
        false
    ));
    assert!(
        !should_retry_without_tools(400, "tools unsupported", true),
        "only once"
    );
    // Tool-loop cap arithmetic: capped exactly at the cap, done without calls.
    assert_eq!(loop_verdict(1, true, 40), LoopVerdict::Continue);
    assert_eq!(loop_verdict(39, true, 40), LoopVerdict::Continue);
    assert_eq!(loop_verdict(40, true, 40), LoopVerdict::Capped);
    assert_eq!(loop_verdict(41, true, 40), LoopVerdict::Capped);
    assert_eq!(loop_verdict(40, false, 40), LoopVerdict::Done);
    // normalize_turns folds same-role neighbours (the placeholder path's net).
    let merged = normalize_turns(vec![
        ChatTurn::new(MessageRole::User, "a"),
        ChatTurn::new(MessageRole::User, "b"),
        ChatTurn::new(MessageRole::Assistant, "c"),
    ]);
    assert_eq!(merged.len(), 2);
    assert!(merged[0].content.contains("a") && merged[0].content.contains("b"));
}

#[test]
fn daemon_retries_503_once_then_streams() {
    let mock = MockHttp::scripted(vec![
        MockResponse::json(503, r#"{"error":{"message":"overloaded"}}"#),
        MockResponse::sse(&support::openai_text_sse("recovered")),
    ]);
    let mut harness = Harness::start("retry503.sqlite3");
    harness.attach();
    configure_custom(&mut harness, &mock);
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
        harness.notices()
    );
    assert_eq!(mock.request_count(), 2);
    let event = harness.finished().into_iter().last().expect("finished");
    assert_eq!(harness.delta_text(&event.message_id), "recovered");
    harness.shutdown();
}

#[cfg(unix)]
#[tokio::test]
async fn run_command_cancel_latency_no_survivors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project dir");
    let workspace = ToolWorkspace {
        workspace: dir.path().to_path_buf(),
        root_path: "proj".to_owned(),
        launcher: Some(direct_shell()),
        extra_env: Vec::new(),
    };
    let call = tool_call(
        "c1",
        "run_command",
        json!({ "command": "echo $$ > leader.pid; sleep 30 & echo $! > bg.pid; wait" }),
    );
    let token = CancellationToken::new();
    let cancel = token.clone();
    let handle = tokio::spawn(async move {
        execute_tool_calls(
            &[call],
            &ToolSet::writable(),
            Some(&workspace),
            None,
        .await
        fs::read_to_string(project.join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        leader = read_pid("leader.pid");
        background = read_pid("bg.pid");
        if leader.is_some() && background.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let leader = leader.expect("leader pid written");
    let background = background.expect("background pid written");
    let cancelled_at = Instant::now();
    token.cancel();
    let results = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
    assert!(
        latency < Duration::from_millis(500),
        "cancel latency {latency:?} must be <500ms"
    );
    assert!(
        results[0].content.contains("[cancelled]"),
        "{}",
        results[0].content
    );
    while Instant::now() < deadline && (alive(leader) || alive(background)) {
    assert!(
        !alive(background),
        "background child {background} survived cancellation"
    );
#[tokio::test]
async fn gh_token_never_reaches_tool_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project dir");
    let workspace = ToolWorkspace {
        workspace: dir.path().to_path_buf(),
        root_path: "proj".to_owned(),
        launcher: Some(direct_shell()),
        extra_env: vec![
            ("GH_TOKEN".to_owned(), "ghp_SECRETVALUE123".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "ghp_SECRETVALUE123".to_owned()),
        ],
    };
    let call = tool_call(
        "c1",
        "run_command",
        json!({ "command": "echo token=$GH_TOKEN alt=$GITHUB_TOKEN" }),
    );
    let token = CancellationToken::new();
    let results = execute_tool_calls(
        &[call],
        &ToolSet::writable(),
        Some(&workspace),
        None,
        &token,
        &mut |_| {},
    )
    .await;
    assert!(
        !results[0].content.contains("ghp_SECRETVALUE123"),
    assert!(
        results[0].content.contains("token="),
        "command ran: {}",
        results[0].content
    );
    match value {
        Value::Object(map) => {
            map.values().map(count_cache_controls).sum::<usize>()
                + usize::from(map.contains_key("cache_control"))
        }
        Value::Array(items) => items.iter().map(count_cache_controls).sum(),
        _ => 0,
    }
}

fn image_blocks_carry_no_breakpoint(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let ty = map.get("type").and_then(Value::as_str).unwrap_or_default();
            if (ty == "image" || ty == "image_url") && map.contains_key("cache_control") {
                return false;
            }
            map.values().all(image_blocks_carry_no_breakpoint)
        }
        Value::Array(items) => items.iter().all(image_blocks_carry_no_breakpoint),
        _ => true,
    }
}

#[test]
fn cache_breakpoints_budget_and_image_exclusion() {
    // Anthropic: markers land on system/tools/last user block, never images.
    let mut results = ChatTurn::new(MessageRole::User, "");
    results.tool_results = vec![tool_result(
        "c1",
        "screenshot",
        "shot",
        vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
    )];
    let mut request = generation_request(
        "anthropic",
        "claude-sonnet-4-5",
        ThinkingLevel::Off,
        vec![
            ChatTurn::new(MessageRole::System, "system prompt"),
            ChatTurn::new(MessageRole::User, "hi"),
            results,
        ],
    );
    request.tool_set = Some(ToolSet::writable());
    assert!(
        (1..=4).contains(&count),
        "within the 4-breakpoint budget: {count}"
    );
    assert!(
        image_blocks_carry_no_breakpoint(&spec.body),
        "images never carry breakpoints"
    );
        "custom",
        "gpt-4o",
    let mut body = OpenAiCompatibleAdapter
        .build_request(&plain)
        .expect("builds")
        .body;
    let gateway = generation_request(
        "custom",
        "anthropic/claude-sonnet-4-5",
    let mut body = OpenAiCompatibleAdapter
        .build_request(&gateway)
        .expect("builds")
        .body;
    assert!(
        count_cache_controls(&body) >= 1,
        "gateway anthropic model gets breakpoints"
    );
fn quota_prune_truncate_digest_and_commit_message() {
    // 6 KiB head+tail truncation keeps head, tail and the omission marker.
    let text = (0..500)
        .map(|i| format!("line-{i:04} {}", "a".repeat(40)))
        .collect::<Vec<_>>()
        .join("\n");
    let truncated = head_tail_truncate(&text, 6144);
    assert!(truncated.len() <= 6144, "capped: {}", truncated.len());
    assert!(truncated.contains("omitted"), "{truncated}");
    assert!(truncated.starts_with("line-0000"), "{truncated}");
    assert!(truncated.contains("line-0499"), "{truncated}");

    // Image pruning keeps only the last 2 image-bearing turns.
    let image_turn = |path: &str| {
        let mut turn = ChatTurn::new(MessageRole::User, "");
        turn.tool_results = vec![tool_result(
            "c1",
            "screenshot",
            &format!("staged {path}"),
            vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
        )];
        turn
    };
    let mut turns = vec![
        image_turn("/shots/a.jpg"),
        image_turn("/shots/b.jpg"),
        image_turn("/shots/c.jpg"),
        image_turn("/shots/d.jpg"),
    assert!(turns[0].tool_results[0]
        .content
        .contains("[Earlier screenshot omitted to save quota"));
    assert_eq!(
        turns[3].tool_results[0].images.len(),
        1,
        "newest images kept"
    );
        .map(|i| {
            let mut turn = ChatTurn::new(MessageRole::User, "");
            turn.tool_results = vec![tool_result(
                &format!("c{i}"),
                "read_file",
                &"body line\n".repeat(30),
                Vec::new(),
            )];
            turn
        })
    assert!(
        !digested.contains('\n') && digested.starts_with("[read_file"),
        "{digested}"
    );
    assert_eq!(
        turns[7].tool_results[0].content.lines().count(),
        30,
        "recent kept verbatim"
    );
    assert_eq!(
        turns[0].tool_results[0].content, digested,
        "digest is idempotent"
    );
    assert_eq!(
        commit_message_from_stat(stat),
        "mesa: update 1 file (+4/-1): src/a.rs"
    );
// Group 4: queue, steer, Orchestrator & Table Mode
    harness
        .bodies()
        .into_iter()
        .rev()
        .find_map(|body| match body {
            DaemonBody::QueueUpdated { items, .. } => Some(items),
            _ => None,
        })
        .unwrap_or_default()
    harness
        .bodies()
        .into_iter()
        .find_map(|body| match body {
            DaemonBody::MessageCreated(message) => Some(message.session_id),
            _ => None,
        })
        .expect("a created message carries the session id")
fn queue_edit_reorder_cancel_then_drain() {
    let gate = Gate::new();
    let mock = MockHttp::scripted(vec![
        MockResponse::sse(&support::openai_text_sse("first-answer")).gated(gate.clone()),
        MockResponse::sse(&support::openai_text_sse("answer-a")),
        MockResponse::sse(&support::openai_text_sse("answer-b")),
        MockResponse::sse(&support::openai_text_sse("answer-c")),
        MockResponse::sse(&support::openai_text_sse("answer-d")),
    ]);
    let mut harness = Harness::start("queue.sqlite3");
    assert!(
        mock.wait_for_requests(1, WAIT),
        "first generation in flight (gated)"
    );
            session_id: session_id.clone(),
            text: format!("q{i}"),
            provider_id: "custom".to_owned(),
            model_id: "m".to_owned(),
            thinking_level: ThinkingLevel::Off,
            attachment_ids: Vec::new(),
        });
    }
    assert!(
        wait_for(|| latest_queue_items(&harness).len() == 5, WAIT),
        "5 queued: {:?}",
    let (q2, q3, q5) = (
        items[1].id.clone(),
        items[2].id.clone(),
        items[4].id.clone(),
    );
        text: "q2-edited".to_owned(),
    });
    harness.send(ClientBody::ReorderQueuedMessage {
        session_id: session_id.clone(),
        queue_id: q5,
        up: true,
    });
    harness.send(ClientBody::CancelQueuedMessage {
        session_id: session_id.clone(),
        queue_id: q3,
            || latest_queue_items(&harness)
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>()
        "edited/reordered/cancelled queue: {:?}",
        latest_queue_items(&harness)
    );
    gate.open();
    assert!(
        wait_for(
            || {
                harness
                    .finished()
                    .iter()
                    .filter(|e| e.status == MessageStatus::Complete)
                    .count()
                    >= 5
            },
            WAIT,
    assert!(
        wait_for(|| latest_queue_items(&harness).is_empty(), WAIT),
        "queue empty at end"
    );
        .expect("edited turn persisted");
    assert!(snapshot.messages.iter().any(|m| m.content == "q2-edited"));
    assert!(
        !snapshot.messages.iter().any(|m| m.content == "q3"),
        "cancelled queued turn never persisted"
    );
    harness.shutdown();
}

#[test]
fn steer_interrupts_active_generation() {
    let gate = Gate::new();
    let mock = MockHttp::scripted(vec![
        MockResponse::sse(&support::openai_text_sse("first")).gated(gate.clone()),
        MockResponse::sse(&support::openai_text_sse("steered-answer")),
    ]);
    let mut harness = Harness::start("steer.sqlite3");
    assert!(
        mock.wait_for_requests(1, WAIT),
        "first generation held at the gate"
    );
        text: "steer-now".to_owned(),
        queue_id: None,
        provider_id: "custom".to_owned(),
        model_id: "m".to_owned(),
        thinking_level: ThinkingLevel::Off,
        attachment_ids: Vec::new(),
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
        harness.finished()
    );
    let steered = harness
        .finished()
        .into_iter()
        .find(|e| e.status == MessageStatus::Complete)
        .expect("steered finish");
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Cancelled),
    );
    gate.open();
    harness.shutdown();
}

#[test]
fn orchestrator_pure_pipelines_roles_and_autofix() {
        steps(OrchestratorPipeline::ExecutorReview, true),
        [Stage::Execute, Stage::Review]
    );
    assert_eq!(
        steps(OrchestratorPipeline::PlannerExecutor, true),
        [Stage::Plan, Stage::Execute]
    );
    assert_eq!(
    assert_eq!(
        steps(OrchestratorPipeline::Sectioned, true),
    assert!(pauses_for_approval(
        OrchestratorPipeline::PlannerExecutor,
        false
    ));
    assert!(!pauses_for_approval(
        OrchestratorPipeline::ExecutorReview,
        false
    ));
        [Stage::Plan, Stage::Execute]
    );

    assert_eq!(
        ModelRef::new("local-gguf", "tiny.gguf").dispatch(),
        Dispatch::Api
    );
    assert!(matches!(
        ModelRef::new("agy", "x").dispatch(),
        Dispatch::Harness(_)
    ));
    assert!(matches!(
        ModelRef::new("claude", "x").dispatch(),
        Dispatch::Harness(_)
    ));
    assert!(matches!(
        ModelRef::new("cli-deepseek", "x").dispatch(),
        Dispatch::Harness(_)
    ));
    let mut settings = SectionedSettings::default();
    settings.role_routing = true;
    settings.planner = Some("custom::plan-m".to_owned());
    assert_eq!(
        resolve_role(&settings, Role::Planner, &active).model,
        "plan-m"
    );
    assert_eq!(
        resolve_role(&settings, Role::Executor, &active).model,
        "bare-exec"
    );
    assert_eq!(
        resolve_role(&settings, Role::Executor, &active).provider_id,
        "custom"
    );
    assert_eq!(
        resolve_role(&settings, Role::Reviewer, &active).provider_id,
        "anthropic"
    );

    // Quota fallback resolution.
    settings.quota_fallback = Some("custom::fallback-m".to_owned());
    let current = ModelRef::new("custom", "primary");
    assert_eq!(
    assert!(
        resolve_quota_fallback(&settings, &current, true).is_none(),
        "one-shot only"
    );
    assert!(
        resolve_quota_fallback(&settings, &same, false).is_none(),
        "never to itself"
    );

    // Auto-fix cycle arithmetic stops at the cap.
    let pass = parse_verdict(r#"{"pass":true,"issues":[]}"#);
    assert!(pass.pass);
    let fail = parse_verdict("Verdict: FAIL — broken auth");
    assert!(!fail.pass && !fail.issues.is_empty());
    assert_eq!(
        next_after_review(&fail, 2, 2),
        Stage::Done,
        "max cycles stop"
    );
    autofix.auto_fix = true;
    autofix.max_fix_cycles = 99;
    assert_eq!(effective_max_cycles(&autofix), 5, "clamped to 1..=5");

    // Planner JSON sections + dependency waves (Sectioned pipeline input).
    let plan = r#"[
      {"id":"s1","title":"Alpha","scope_files":["a.rs"],"depends_on":[],"standalone_prompt":"do a","verify_cmd":"true"},
      {"id":"s2","title":"Beta","scope_files":["b.rs"],"depends_on":["s1"],"standalone_prompt":"do b","verify_cmd":"true"}
    ]"#;
    let sections = parse_planner_sections(plan, 6).expect("planner JSON parses");
    assert_eq!(sections.len(), 2);
    assert_eq!(sections[1].depends_on, ["s1"]);
    let waves = dependency_waves(&sections);
    assert!(
        parse_planner_sections("not json", 6).is_none(),
        "bullet fallback handles junk"
    );
#[test]
fn read_only_toolset_refuses_mutation_with_zero_diff() {
    let dir = tempfile::tempdir().expect("tempdir");
    let project = dir.path().join("proj");
    fs::create_dir_all(&project).expect("project dir");
    let workspace = ToolWorkspace {
        workspace: dir.path().to_path_buf(),
        root_path: "proj".to_owned(),
    let call = tool_call(
        "c1",
        "write_file",
        json!({ "path": "evil.txt", "content": "x" }),
    let result =
        mesa_daemon::provider::execute_builtin(&call, &ToolSet::read_only(), Some(&workspace));
    assert!(
        !project.join("evil.txt").exists(),
        "0-byte diff: nothing written"
    );
    pipeline: OrchestratorPipeline,
    executor: Option<&str>,
    reviewer: Option<&str>,
) -> SectionedSettings {
    let mut settings = SectionedSettings::default();
    settings.enabled = true;
    settings.auto_run = true;
    settings.role_routing = true;
    settings.pipeline = pipeline;
    settings.executor = executor.map(str::to_owned);
    settings.reviewer = reviewer.map(str::to_owned);
    settings
    harness
        .bodies()
        .into_iter()
        .rev()
        .find_map(|body| match body {
            DaemonBody::SectionedRunUpdated(run) => Some(run),
            _ => None,
        })
    harness: &Harness,
    status: SectionedRunStatus,
) -> Option<mesa_proto::SectionedRunSummary> {
            found = harness
                .bodies()
                .into_iter()
                .rev()
                .find_map(|body| match body {
                    DaemonBody::SectionedRunUpdated(run) if run.status == status => Some(run),
                    _ => None,
                });
    );
    found
}

/// Git project + session + settings, ready for `StartSectionedTurn`.
fn sectioned_harness(name: &str, settings: SectionedSettings) -> (Harness, String) {
    let mut harness = Harness::start(name);
    harness.attach();
    harness.daemon.configure_shell(direct_shell());
    let project_dir = create_project(&mut harness, "Orch Repo");
    init_git_repo(&project_dir);
    let session_id = create_session(&mut harness, "custom", "m");
    harness.send(ClientBody::SetSectionedSettings { settings });
    (harness, session_id)
}

#[test]
fn orchestrator_executor_review_daemon_api_roles() {
    let mock = MockHttp::with_handler(|request| {
        if request.body_text().contains("independent Reviewer") {
            MockResponse::sse(&support::openai_text_sse(r#"{"pass":true,"issues":[]}"#))
        } else {
            MockResponse::sse(&support::openai_text_sse("executor-output"))
        }
    });
    let settings = section_settings(
        OrchestratorPipeline::ExecutorReview,
        Some("custom::exec-model"),
        Some("custom::rev-model"),
    );
    let (mut harness, session_id) = sectioned_harness("orch_exec.sqlite3", settings);
    configure_custom(&mut harness, &mock);
    harness.send(ClientBody::StartSectionedTurn {
        session_id: session_id.clone(),
        prompt: "do the task".to_owned(),
        provider_id: "custom".to_owned(),
        model_id: "m".to_owned(),
        section_count: 1,
    });
        run.sections
            .iter()
            .any(|s| s.output.contains("executor-output")),
        run.sections
            .iter()
            .map(|s| s.title.clone())
            .collect::<Vec<_>>()
    assert!(
        models.iter().any(|m| m == "exec-model"),
        "executor role honored: {models:?}"
    );
    assert!(
        models.iter().any(|m| m == "rev-model"),
        "reviewer role honored: {models:?}"
    );
#[test]
fn orchestrator_autofix_cycle_daemon() {
    let reviewer_calls = Arc::new(AtomicUsize::new(0));
    let counter = reviewer_calls.clone();
    let mock = MockHttp::with_handler(move |request| {
        let body = request.body_text();
        if body.contains("independent Reviewer") {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                MockResponse::sse(&support::openai_text_sse(
                    r#"{"pass":false,"issues":[{"detail":"blocking bug"}]}"#,
                ))
            } else {
                MockResponse::sse(&support::openai_text_sse(r#"{"pass":true,"issues":[]}"#))
            }
        } else if body.contains("Fix exactly the blocking") {
            MockResponse::sse(&support::openai_text_sse("fix-applied-output"))
        } else {
            MockResponse::sse(&support::openai_text_sse("executor-output"))
        }
    });
    let mut settings = section_settings(
        OrchestratorPipeline::ExecutorReview,
        Some("custom::exec-model"),
        Some("custom::rev-model"),
    );
    settings.auto_fix = true;
    settings.max_fix_cycles = 2;
    settings.fixer = Some("custom::fix-model".to_owned());
    let (mut harness, session_id) = sectioned_harness("orch_fix.sqlite3", settings);
    configure_custom(&mut harness, &mock);
    harness.send(ClientBody::StartSectionedTurn {
        session_id: session_id.clone(),
        prompt: "do the task".to_owned(),
        provider_id: "custom".to_owned(),
        model_id: "m".to_owned(),
        section_count: 1,
    });
    let run = wait_section_run(&harness, SectionedRunStatus::Completed)
        .expect("auto-fix run completes after a passing re-review");
        requests
            .iter()
            .any(|r| r.body_text().contains("Fix exactly the blocking")),
    assert_eq!(
        reviewer_calls.load(Ordering::SeqCst),
        2,
        "review -> fix -> re-review"
    );
#[test]
fn orchestrator_429_quota_fallback_daemon() {
    let mock = MockHttp::with_handler(|request| {
        let body = request.body_text();
        if request.json()["model"] == "primary-model" {
            MockResponse::json(429, r#"{"error":{"message":"quota exhausted"}}"#)
        } else if body.contains("independent Reviewer") {
            MockResponse::sse(&support::openai_text_sse(r#"{"pass":true,"issues":[]}"#))
        } else {
            MockResponse::sse(&support::openai_text_sse("fallback-output"))
        }
    });
    let mut settings = section_settings(
        OrchestratorPipeline::ExecutorReview,
        Some("custom::primary-model"),
        Some("custom::fallback-model"),
    );
    settings.quota_fallback = Some("custom::fallback-model".to_owned());
    let (mut harness, session_id) = sectioned_harness("orch_429.sqlite3", settings);
    configure_custom(&mut harness, &mock);
    harness.send(ClientBody::StartSectionedTurn {
        session_id: session_id.clone(),
        prompt: "do the task".to_owned(),
        provider_id: "custom".to_owned(),
        model_id: "m".to_owned(),
        section_count: 1,
    });
        run.sections
            .iter()
            .any(|s| s.output.contains("fallback-output")),
    let models: Vec<String> = mock
        .bodies_json_to("/v1/chat/completions")
        .iter()
        .filter_map(|b| b["model"].as_str().map(str::to_owned))
        .collect();
    assert!(
        models.iter().any(|m| m == "fallback-model"),
        "fallback dispatched: {models:?}"
    );
#[test]
fn orchestrator_sectioned_pipeline_daemon_blind_worktrees() {
    let mock = MockHttp::with_handler(|_request| {
        MockResponse::sse(&support::openai_text_sse("section-work-done"))
    });
    let settings = section_settings(
        OrchestratorPipeline::Sectioned,
        Some("custom::exec-model"),
        None,
    );
    let (mut harness, session_id) = sectioned_harness("orch_sec.sqlite3", settings);
    configure_custom(&mut harness, &mock);
    harness.send(ClientBody::StartSectionedTurn {
        session_id: session_id.clone(),
        prompt: "- task alpha\n- task beta".to_owned(),
        provider_id: "custom".to_owned(),
        model_id: "m".to_owned(),
        section_count: 2,
    });
    let run = wait_section_run(&harness, SectionedRunStatus::Completed)
        .expect("Sectioned pipeline merges and completes");
    assert!(
        run.merged_output.contains("section-work-done")
            || run
                .sections
                .iter()
                .any(|s| s.output.contains("section-work-done")),
        "section outputs merged: merged={:?}",
        run.merged_output
    );
    harness.shutdown();
}

#[test]
fn orchestrator_cancel_daemon() {
    let gate = Gate::new();
    let held = gate.clone();
    let mock = MockHttp::with_handler(move |_request| {
        MockResponse::sse(&support::openai_text_sse("never-seen")).gated(held.clone())
    });
    let settings = section_settings(
        OrchestratorPipeline::ExecutorReview,
        Some("custom::exec-model"),
        Some("custom::rev-model"),
    );
    let (mut harness, session_id) = sectioned_harness("orch_cancel.sqlite3", settings);
    configure_custom(&mut harness, &mock);
    harness.send(ClientBody::StartSectionedTurn {
        session_id: session_id.clone(),
        prompt: "do the task".to_owned(),
        provider_id: "custom".to_owned(),
    assert!(
        mock.wait_for_requests(1, WAIT),
        "executor stage in flight (gated)"
    );
        wait_section_run(&harness, SectionedRunStatus::Cancelled).is_some(),
        "run cancelled"
    );
    gate.open();
    harness.shutdown();
}

#[cfg(unix)]
#[test]
fn worktree_merge_conflict_and_ai_resolver_prompt() {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    init_git_repo(&repo);
    assert!(
        run_git(&repo, &["commit", "-qam", "section edit"]),
        "section commit"
    );
    assert!(
        run_git(&repo, &["commit", "-qam", "main edit"]),
        "main commit"
    );
    let outcome =
        merge_section_branch(&ctx, &repo, &dummy, "mesa-sec-x", "Task X").expect("merge attempted");
    assert!(
        files.iter().any(|f| f == "code.rs"),
        "conflicted files: {files:?}"
    );
    assert!(
        prompt.contains("mesa-sec-x") && prompt.contains("code.rs"),
        "{prompt}"
    );
    harness.send(ClientBody::ResolveSectionConflict {
        run_id: "missing-run".to_owned(),
        section_id: "missing-section".to_owned(),
        strategy: "ai".to_owned(),
    });
    harness.send(ClientBody::RequestSnapshot);
    assert!(
        harness.wait_snapshot_where(|_| true).is_some(),
        "daemon alive after ai-resolve frame"
    );
    harness.shutdown();
    harness
        .bodies()
        .into_iter()
        .rev()
        .find_map(|body| match body {
            DaemonBody::TableRunUpdated(run) => Some(run),
            _ => None,
        })
fn table_five_seat_rounds_chair_and_handoff() {
    let mock = MockHttp::with_handler(|request| {
        let body = request.body_text();
        if body.contains("Chair of a roundtable") {
            MockResponse::sse(&support::openai_text_sse("chair-synthesis"))
        } else if body.contains("roundtable debating") {
            MockResponse::sse(&support::openai_text_sse("critique-take"))
        } else {
            MockResponse::sse(&support::openai_text_sse("seat-answer"))
        }
    });
    let mut harness = Harness::start("table5.sqlite3");
    harness.attach();
    configure_custom(&mut harness, &mock);
    let session_id = create_session(&mut harness, "custom", "m");
    let seat = || TableSeatRef {
        provider_id: "custom".to_owned(),
        model_id: "seat-model".to_owned(),
    };
    harness.send(ClientBody::StartTableTurn {
        session_id: session_id.clone(),
        start: TableStart {
            seats: (0..5).map(|_| seat()).collect(),
            chair: TableSeatRef {
                provider_id: "custom".to_owned(),
                model_id: "chair-model".to_owned(),
            },
            prompt: "table question".to_owned(),
            read_only_ctx: false,
            cross_critique: true,
        },
    });
    assert!(
        wait_for(
            || latest_table_run(&harness).is_some_and(|r| r.status == TableRunStatus::Completed),
            WAIT,
        ),
        "table completes: {:?}",
        latest_table_run(&harness).map(|r| r.status)
    assert!(run
        .seats
        .iter()
        .all(|s| s.status == TableSeatStatus::Completed));
    assert!(
        run.seats.iter().all(|s| s.content.contains("seat-answer")),
        "round1 answers kept"
    );
    assert!(
        run.synthesis.contains("chair-synthesis"),
        "chair synthesis: {}",
        run.synthesis
    );
    assert!(
        mock.count_to("/v1/chat/completions") >= 10,
        "5 seats x2 rounds + chair"
    );
    }));
    assert!(
        wait_for(
            || harness.bodies().iter().any(|b| matches!(
                b,
                DaemonBody::MessageCreated(m) if m.content.contains("chair-synthesis")
            )),
            WAIT,
        ),
        "handoff seeds the synthesis into chat"
    );
    harness.shutdown();
}

#[test]
fn table_mid_run_cancel() {
    let gate = Gate::new();
    let held = gate.clone();
    let mock = MockHttp::with_handler(move |_request| {
        MockResponse::sse(&support::openai_text_sse("held-answer")).gated(held.clone())
    });
    let mut harness = Harness::start("table_cancel.sqlite3");
    harness.attach();
    configure_custom(&mut harness, &mock);
    let session_id = create_session(&mut harness, "custom", "m");
    let seat = || TableSeatRef {
        provider_id: "custom".to_owned(),
        model_id: "seat-model".to_owned(),
    };
    harness.send(ClientBody::StartTableTurn {
        session_id: session_id.clone(),
        start: TableStart {
            seats: vec![seat(), seat()],
            chair: TableSeatRef {
                provider_id: "custom".to_owned(),
                model_id: "chair-model".to_owned(),
            },
            prompt: "table question".to_owned(),
            read_only_ctx: false,
    assert!(
        mock.wait_for_requests(2, WAIT),
        "both seats in flight (gated)"
    );
        wait_for(
            || latest_table_run(&harness).is_some_and(|r| r.status == TableRunStatus::Cancelled),
            WAIT,
        ),
        "table run cancelled"
    );
    gate.open();
    harness.shutdown();
}

#[test]
fn startup_recovers_interrupted_sectioned_and_table_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
        store
            .create_session(&seed_session("s-rec", "Recover", 10))
            .expect("session");
        store
            .upsert_sectioned_run(
                &mesa_proto::SectionedRunSummary {
                    id: "run-live".to_owned(),
                    session_id: "s-rec".to_owned(),
                    prompt: "p".to_owned(),
                    status: SectionedRunStatus::Running,
                    sections: Vec::new(),
                    merged_output: String::new(),
                    created_at_ms: 1,
                },
                1,
            )
            .expect("sectioned run");
        store
            .upsert_table_run(&live_table, 42)
            .expect("live table run");
        store
            .upsert_table_run(&done_table, 42)
            .expect("done table run");
    harness.send(ClientBody::SelectSession {
        session_id: "s-rec".to_owned(),
    });
    let sectioned = snapshot
        .sectioned_runs
        .iter()
        .find(|r| r.id == "run-live")
        .expect("run");
    let live = snapshot
        .table_runs
        .iter()
        .find(|r| r.id == "tbl-live")
        .expect("live table");
    assert_eq!(
        live.status,
        TableRunStatus::Failed,
        "running table run recovered as Failed"
    );
    let done = snapshot
        .table_runs
        .iter()
        .find(|r| r.id == "tbl-done")
        .expect("done table");
    assert_eq!(
        done.status,
        TableRunStatus::Completed,
        "finished runs untouched"
    );
// ---------------------------------------------------------------------------
// Group 5: mesa-pilot & persistent shell (MockRish via with_runner)
// ---------------------------------------------------------------------------

fn pilot_service_at(dir: &Path, mock: Arc<MockRish>) -> Arc<PilotService> {
    let runner: Arc<dyn mesa_daemon::pilot::rish::RishRunner> = mock;
    Arc::new(PilotService::with_runner(dir, DEFAULT_APP_ID, runner))
    let text = server
        .handle_line(request)
        .await
        .expect("request gets a response");
#[tokio::test]
async fn pilot_100_sentinel_commands_in_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mock = Arc::new(MockRish::responding(|cmd| RishOutput {
        code: 0,
        stdout: format!("done:{cmd}").into_bytes(),
        stderr: String::new(),
    }));
    let service = pilot_service_at(dir.path(), mock.clone());
    let call = service.begin_call();
    for i in 0..100 {
        let output = service.run(&call, &format!("cmd-{i}")).await.expect("run");
        assert_eq!(output.stdout_text(), format!("done:cmd-{i}"));
    }
    assert_eq!(mock.calls().len(), 100);
    // Pure framing: fresh markers split device-stream shapes for 100 rounds.
    let mut markers = std::collections::HashSet::new();
    for _ in 0..100 {
        let marker = new_marker();
        assert!(markers.insert(marker.clone()), "markers unique");
        let wrapped = wrap_command("echo hi", &marker, 20);
        assert!(wrapped.contains(&marker));
        let stream = format!("payload\n{marker}:0\n").into_bytes();
        let (stdout, code) = split_stdout(&stream, &marker).expect("splits");
        assert_eq!(stdout, b"payload");
        assert_eq!(code, 0);
        let err_stream = format!("oops\n{marker}\n").into_bytes();
        assert_eq!(split_stderr(&err_stream, &marker).as_deref(), Some("oops"));
    }
}

#[tokio::test]
async fn pilot_1mib_binary_stdout_and_stderr() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pattern: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    let held = pattern.clone();
    let mock = Arc::new(MockRish::responding(move |cmd| {
        if cmd.contains("big") {
            RishOutput {
                code: 0,
                stdout: held.clone(),
                stderr: "e".repeat(64 * 1024),
            }
        } else {
            RishOutput {
                code: 0,
                stdout: b"ok".to_vec(),
                stderr: String::new(),
            }
        }
    }));
    let service = pilot_service_at(dir.path(), mock);
    let call = service.begin_call();
    let output = service.run(&call, "big transfer").await.expect("run");
    assert_eq!(output.stdout.len(), 1024 * 1024);
    assert_eq!(output.stdout, pattern);
    assert_eq!(output.stderr.len(), 64 * 1024);
    // Framing layer is binary-safe at the same size.
    let marker = new_marker();
    let mut stream = pattern.clone();
    stream.extend_from_slice(format!("\n{marker}:7\n").as_bytes());
    let (stdout, code) = split_stdout(&stream, &marker).expect("splits 1MiB");
    assert_eq!(stdout, pattern);
    assert_eq!(code, 7);
}

#[tokio::test]
    let server = StageServer::bind()
        .await
        .expect("stage server binds loopback");
    assert!(
        stage_download_command("tok", 9999, "/data/local/tmp/mesa-pilot-install.apk")
            .contains("nc 127.0.0.1 9999")
    );
    let progress_seen = seen.clone();
    let progress: Arc<dyn Fn(u64, u64) + Send + Sync> =
        Arc::new(move |sent, _total| progress_seen.store(sent as usize, Ordering::SeqCst));
    let served = tokio::spawn(server.serve_once(
        bytes.clone(),
        Duration::from_secs(5),
        &CancellationToken::new(),
        &progress,
    ));
    // Wrong token first: dropped, server keeps waiting for the real peer.
    let mut wrong = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .expect("connect");
    wrong.write_all(b"wrong-token\n").await.expect("write");
    drop(wrong);
    client
        .write_all(format!("{token}\n").as_bytes())
        .await
        .expect("token");
    assert_eq!(
        seen.load(Ordering::SeqCst),
        bytes.len(),
        "progress ticks reached total"
    );
        bytes.len(),
        sha256_hex(&bytes)
    );
    assert_eq!(
        parse_stage_verify(&verify_line),
        Some((bytes.len() as u64, sha256_hex(&bytes)))
    );
}

#[tokio::test]
async fn pilot_install_apk_signature_replace_flow() {
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).expect("workspace");
    fs::write(workspace.join("app.apk"), b"fake-apk-bytes").expect("apk fixture");
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = attempts.clone();
    let mock = Arc::new(MockRish::new(move |cmd| {
        if cmd.contains("pm install") {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                MockOutcome::output(
                    1,
                    "Failure [INSTALL_FAILED_UPDATE_INCOMPATIBLE: Package com.example.app \
                     signatures do not match previously installed version; ignoring!]\n",
                    "",
                )
            } else {
                MockOutcome::ok("Success\npackage:com.example.app\n")
            }
        } else if cmd.contains("dumpsys package") {
            MockOutcome::ok("versionName=9.8.7\nversionCode=99 minSdk=24\n")
        } else {
            MockOutcome::ok("Success\n")
        }
    }));
    let service = pilot_service_at(dir.path(), mock.clone());
    let server = PilotServer::new(service);
    let failed = pilot_line(
        &server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"install_apk","arguments":{"path":"/workspace/app.apk"}}}"#,
    let text = failed["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        text.contains("INSTALL_FAILED_UPDATE_INCOMPATIBLE"),
        "{text}"
    );
    assert!(
        text.contains("replace_on_signature_mismatch=true"),
        "{text}"
    );
        &server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"install_apk","arguments":{
                "path":"/workspace/app.apk","replace_on_signature_mismatch":true}}}"#,
    let text = replaced["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
        mock.calls().iter().any(|c| c.contains("pm uninstall")),
        "conflicting package uninstalled"
    );
    assert_eq!(mock.stdin_calls().len(), 2, "bytes re-staged for the retry");
    assert_eq!(mock.stdin_calls()[1].1, b"fake-apk-bytes".to_vec());
}

#[tokio::test]
async fn pilot_warm_status_timeout_recycle_and_priority_return() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mock = Arc::new(MockRish::new(|cmd| {
        if cmd.contains("sleep 99") {
            MockOutcome::ok("slept").delayed(Duration::from_secs(30))
        } else if cmd.contains("am start") {
            MockOutcome::ok("started")
        } else {
            MockOutcome::ok("ok")
        }
    }));
    let service = pilot_service_at(dir.path(), mock.clone());
    let uid = service.warm_up().await.expect("warm-up verifies uid=2000");
    assert_eq!(uid, 2000);
    assert!(
        service.status().state.connected(),
    assert_eq!(
        mock.reset_count(),
        1,
        "app-id change recycles the persistent shell"
    );
        .run_with_timeout(&call, "sleep 99", Duration::from_millis(60))
        .await;
    assert!(result.is_err(), "per-call timeout fires: {result:?}");

    let returned = service
        .return_to_mesa(Duration::from_secs(2))
        .await
        mock.calls()
            .iter()
            .any(|c| c == &apps::return_to_mesa_command("com.thamir.mesa.dev")),
}

#[tokio::test]
async fn pilot_ui_snapshot_timeout_then_recovers() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fast = Arc::new(AtomicBool::new(false));
    let flag = fast.clone();
    let mock = Arc::new(MockRish::new(move |cmd| {
        if cmd.contains("uiautomator dump") && !flag.load(Ordering::SeqCst) {
            MockOutcome::ok("<hierarchy/>").delayed(Duration::from_secs(30))
        } else {
            MockOutcome::ok("<hierarchy><node text=\"Go\"/></hierarchy>")
        }
    }));
    let service = pilot_service_at(dir.path(), mock);
        service
            .run_with_timeout(&call, dump, Duration::from_millis(60))
            .await
            .is_err(),
    let recovered = service
        .run_with_timeout(&call, dump, Duration::from_secs(2))
        .await
        .expect("recycled bridge answers again");
    assert!(recovered.stdout_text().contains("hierarchy"));
}

#[tokio::test]
async fn pilot_watch_logs_single_multi_and_zero_pid() {
    assert!(
        single.contains("--pid=111") && single.contains("-b crash"),
        "{single}"
    );
    assert!(
        multi.contains("--- pid 111 ---") && multi.contains("--pid=222"),
        "{multi}"
    );
    assert!(
        zero.contains("not running") && zero.contains("-b crash"),
        "{zero}"
    );
        assert!(
            !cmd.contains("2>/dev/null"),
            "errors never suppressed: {cmd}"
        );
    let mock = Arc::new(MockRish::new(|cmd| {
        if cmd.contains("pidof") {
            MockOutcome::ok("111 222\n")
        } else if cmd.contains("logcat") {
            MockOutcome::ok("main-log-line\nsecond-line\n")
        } else {
            MockOutcome::ok("ok")
        }
    }));
    let service = pilot_service_at(dir.path(), mock.clone());
    let server = PilotServer::new(service);
    let response = pilot_line(
        &server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"watch_logs","arguments":{"package":"com.example.app","lines":50}}}"#,
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        calls[1].contains("--pid=111") && calls[1].contains("--pid=222"),
        "{calls:?}"
    );
    let mock2 = Arc::new(MockRish::new(|cmd| {
        if cmd.contains("pidof") {
            MockOutcome::ok("")
        } else {
            MockOutcome::ok("crash-buffer-line\n")
        }
    }));
    let service2 = pilot_service_at(dir2.path(), mock2.clone());
    let server2 = PilotServer::new(service2);
    let response2 = pilot_line(
        &server2,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"watch_logs","arguments":{"package":"com.example.app","lines":50}}}"#,
    )
    assert!(
        calls2[1].contains("not running") && calls2[1].contains("-b crash"),
        "{calls2:?}"
    );
    let text2 = response2["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
#[tokio::test]
async fn pilot_burst_fallback_fires_trigger() {
    use base64::Engine as _;
    assert_eq!(fallback_trigger_index(0), None);
    assert_eq!(fallback_trigger_index(5), Some(0));
    let dir = tempfile::tempdir().expect("tempdir");
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(support::sample_png(32, 32));
    let mock = Arc::new(MockRish::responding(move |cmd| {
        let stdout: Vec<u8> = if cmd == "wm size" {
            b"Physical size: 1080x2400\n".to_vec()
        } else if cmd.contains("screenrecord") {
            Vec::new()
        } else if cmd.starts_with("base64 ") {
            b"ZmFrZS1tcDQtYnl0ZXM=".to_vec()
        } else if cmd.contains("screencap -p") {
            png_b64.clone().into_bytes()
        } else {
            b"ok".to_vec()
        };
        RishOutput {
            code: 0,
            stdout,
            stderr: String::new(),
        }
    }));
    let service = pilot_service_at(dir.path(), mock.clone());
    let server = PilotServer::new(service);
    let response = pilot_line(
        &server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"capture_burst","arguments":{
                "fps":2.0,"duration_sec":1.0,
                "trigger_action":{"tap":{"x":10,"y":20}}}}}"#,
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
        .iter()
        .enumerate()
        .filter(|(_, c)| c.contains("screencap -p"))
        .map(|(i, _)| i)
        .collect();
    let triggers: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, c)| *c == "input tap 10 20")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(screencaps.len(), 2, "{calls:?}");
    assert_eq!(triggers.len(), 1, "trigger fired exactly once: {calls:?}");
    assert!(
        screencaps[0] < triggers[0] && triggers[0] < screencaps[1],
        "trigger between frames: {calls:?}"
    );
}

#[test]
fn pilot_ci_multi_artifact_ranking() {
    let artifacts = json!({
        "artifacts": [
            { "id": 11, "name": "cargo-lock", "expired": false },
            { "id": 12, "name": "proot-arm64-v8a", "expired": false },
            { "id": 13, "name": "mesa-arm64.apk", "expired": true },
            { "id": 14, "name": "mesa-dev-arm64.apk", "expired": false },
            { "id": 15, "name": "android-arm64.apk", "expired": false }
    assert_eq!(
        ranked,
        [14, 15],
        "expired + non-APK artifacts skipped, APKs first"
    );
            { "name": "cargo-lock", "url": "u1" },
            { "name": "mesa-arm64.apk", "url": "u2" },
            { "name": "mesa-dev-arm64.apk", "browser_download_url": "u3" }
        ]
    });
    assert_eq!(
        pick_asset(&release, "*arm64*.apk"),
        Some(("mesa-arm64.apk".to_owned(), "u2".to_owned()))
    );
    assert_eq!(pick_asset(&release, "*nothing*"), None);
}

#[tokio::test]
async fn pilot_protected_package_blocklist() {
    for pkg in [
        "com.thamir.mesa",
        "com.thamir.mesa.dev",
        "com.thamir.mesa.debug.alpha",
        "moe.shizuku.privileged.api",
        "xyz.shevery.manager",
        assert!(
            mesa_core::pilot_safety::is_protected_package(pkg),
            "{pkg} protected"
        );
        assert!(
            mesa_core::pilot_safety::protected_reason(pkg).is_some(),
            "{pkg} reason"
        );
        assert!(
            apps::uninstall_command(pkg).is_err(),
            "{pkg} uninstall refused"
        );
    assert!(apps::uninstall_command("com.example.app")
        .expect("allowed")
        .contains("pm uninstall"));
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let mock = Arc::new(MockRish::responding(|_| RishOutput::default()));
    let service = pilot_service_at(dir.path(), mock.clone());
    let server = PilotServer::new(service);
    let response = pilot_line(
        &server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"uninstall_app","arguments":{"package":"com.thamir.mesa.dev"}}}"#,
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(
        text.contains("refused: com.thamir.mesa.dev is protected"),
        "{text}"
    );
    assert!(
        mock.calls().is_empty(),
        "refused before any host call: {:?}",
        mock.calls()
    );
// Group 6: files, local GGUF, Skills Hub, MCP & updater
// ---------------------------------------------------------------------------

#[test]
fn files_safe_join_fuzz_and_stale_mtime_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("proj");
    assert_eq!(
        safe_join(&root, "src/main.rs").expect("inside"),
        canon.join("src/main.rs")
    );
        canon.join("new/deep/file.txt")
    );
    for bad in [
        "../escape.txt",
        "src/../../escape.txt",
        "/etc/passwd",
        "\\windows\\escape",
        "a\u{0}b",
        "..",
        "src/..",
    ] {
        assert!(safe_join(&root, bad).is_err(), "{bad:?} must be refused");
    }
    #[cfg(unix)]
    {
        let outside = dir.path().join("outside");
        assert!(
            safe_join(&root, "link/secret.txt").is_err(),
            "symlink escape refused"
        );
        assert!(
            safe_join(&root, "link").is_err(),
            "symlink dir itself refused"
        );
        assert_eq!(
            safe_join(&root, "alias/file.txt").expect("inside symlink ok"),
            canon.join("real/file.txt")
        );
    }
    // Stale-mtime optimistic-concurrency writes.
    let created = tree_write_file("p1", &root, "note.txt", "v1", 0).expect("create");
    let opened_mtime = created.mtime_ns;
    assert!(opened_mtime > 0);
    // External edit moves mtime forward (poll briefly for coarse filesystems).
        let now = tree_read_file("p1", &root, "note.txt")
            .expect("read")
            .mtime_ns;
        attempts += 1;
        thread::sleep(Duration::from_millis(2));
    }
    let stale = tree_write_file("p1", &root, "note.txt", "v3-stale", opened_mtime);
    assert!(stale.is_err(), "stale write refused");
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).expect("content"),
        "v2-external",
    let saved =
        tree_write_file("p1", &root, "note.txt", "v3", fresh.mtime_ns).expect("fresh write");
    assert!(tree_write_file("p1", &root, "deep/nested/new.txt", "made", 0).is_ok());
}

#[test]
fn hf_url_subdir_query_resume_and_416_helpers() {
    let good = "https://huggingface.co/owner/repo/resolve/main/model.gguf";
    assert_eq!(hf_model_file(good).as_deref(), Some("model.gguf"));
    let subdir = "https://huggingface.co/owner/repo/resolve/main/IQ2_XS/model.gguf";
    assert_eq!(hf_model_file(subdir).as_deref(), Some("model.gguf"));
    let query = "https://huggingface.co/owner/repo/resolve/main/IQ2_XS/model.gguf?download=true";
    assert_eq!(hf_model_file(query).as_deref(), Some("model.gguf"));
    let fragment = "https://huggingface.co/owner/repo/resolve/main/model.gguf#sha256=abc";
    assert_eq!(hf_model_file(fragment).as_deref(), Some("model.gguf"));
    for bad in [
        "http://huggingface.co/owner/repo/resolve/main/model.gguf",
        "https://evil.example/owner/repo/resolve/main/model.gguf",
        "https://huggingface.co/owner/repo/resolve/main/../model.gguf",
        "https://huggingface.co/owner/model.gguf",
        "https://huggingface.co/owner/repo/resolve/main/model.bin",
        "https://huggingface.co/owner/repo/tree/main/model.gguf",
        "https://user@huggingface.co/owner/repo/resolve/main/model.gguf",
        "https://huggingface.co/owner/repo/resolve/main/mo del.gguf",
    ] {
        assert_eq!(hf_model_file(bad), None, "{bad}");
    }
    // Resume/restart arithmetic behind download_model (Range + HTTP 416).
    assert_eq!(
        resume_offset(100, 100),
        0,
        "complete part restarts (416 path)"
    );
    assert_eq!(
        resume_offset(150, 100),
        0,
        "oversized part restarts (416 path)"
    );

#[test]
fn local_llm_stderr_tail_utf8_boundaries() {
    // The trimmer contract behind spawn_stderr_drain's multibyte fix:
    assert!(
        tail.len() <= 10 && !tail.is_empty(),
        "tail {tail:?} len {}",
        tail.len()
    );
    assert!(mixed.ends_with(tail) && tail.len() <= 8, "{tail:?}");
    let short = mesa_core::tail_on_char_boundary("short", 100);
    assert_eq!(short, "short");
    // models.rs import/sanitize helpers exercise the same guarded names.
    assert_eq!(
    let stripped = mesa_daemon::local_llm::models::sanitize_model_name("../evil.gguf");
    assert_eq!(
        mesa_daemon::local_llm::models::sanitize_model_name("notes.txt"),
        None
    );
async fn skills_github_listing_import_via_mock() {
    const SKILL_MD: &str = concat!(
        "---\n",
        "name: Demo Skill\n",
        "description: A demo skill\n",
        "---\n",
        "# Demo\n",
        "body text\n",
    );
    let mock = MockHttp::with_handler(|request| {
        if request.path.starts_with("/repos/o/r/contents/SKILL.md") {
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD.encode(SKILL_MD);
            MockResponse::json(
                200,
                &serde_json::to_string(&json!({ "content": encoded, "encoding": "base64" }))
                    .expect("encode"),
            )
        } else if request.path.starts_with("/repos/o/r/contents") {
            // URLs below are parser input only (the strict api.github.com
            // guard in pick_listing_entry); the test fetches the mock
            // equivalents by path, never these hosts.
            MockResponse::json(
                200,
                r#"[
                  {"name":"notes.txt","type":"file","url":"https://api.github.com/repos/o/r/contents/notes.txt"},
                  {"name":"SKILL.md","type":"file","url":"https://api.github.com/repos/o/r/contents/SKILL.md"},
                  {"name":"scripts","type":"dir","url":"https://api.github.com/repos/o/r/contents/scripts"}
                ]"#,
            )
        } else {
            MockResponse::text(404, "nope")
        }
    assert!(
        root_target.api_url.contains("/repos/o/r/contents"),
        "{}",
        root_target.api_url
    );
    assert!(
        tree_target.api_url.contains("/contents/skills/demo"),
        "{}",
        tree_target.api_url
    );
    assert_eq!(
        api_request.authorization.as_deref(),
        Some("Bearer pat-secret")
    );
    assert!(
        !raw_request.url.contains("pat-secret"),
        "token never in a URL"
    );
    let client = reqwest::Client::new();
    let listing_text = client
        .get(mock.url("/repos/o/r/contents"))
        .send()
        .await
        .expect("listing")
        .text()
        .await
        .expect("listing body");
    let entries = match api_skill_bytes(listing_text.as_bytes()).expect("listing parses") {
        ApiSkillBody::Listing(entries) => entries,
        other => panic!("expected listing, got {other:?}"),
    };
    let file_path = picked
        .url
        .strip_prefix("https://api.github.com")
        .expect("api url path");
        .await
        .expect("file fetch")
        .text()
        .await
        .expect("file body");
    let bytes = match api_skill_bytes(file_text.as_bytes()).expect("file parses") {
        ApiSkillBody::File(bytes) => bytes,
        other => panic!("expected file, got {other:?}"),
    };
    assert_eq!(String::from_utf8_lossy(&bytes), SKILL_MD);
    let parsed = parse_skill_md(&String::from_utf8_lossy(&bytes)).expect("skill parses");
    store
        .install("demo-skill", &parsed, &picked.url)
        .expect("install");
}

#[tokio::test]
async fn mcp_http_probe_against_mock() {
    let mock = MockHttp::with_handler(|request| {
        let body = request.body_text();
        if body.contains("\"id\":1") {
            MockResponse::json(
                200,
                r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18",
                    "capabilities":{},"serverInfo":{"name":"fake","version":"1"}}}"#,
            )
        } else {
            MockResponse::json(
                200,
                r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"a"},{"name":"b"}]}}"#,
            )
        }
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let rish_mock = Arc::new(MockRish::responding(|_| RishOutput::default()));
    let pilot = pilot_service_at(dir.path(), rish_mock);
    let request = mesa_daemon::mcp::probe::ProbeRequest {
        server: mesa_proto::McpServerConfig {
            id: "t-http".to_owned(),
            name: "fake".to_owned(),
            transport: mesa_proto::McpTransport::Http,
            command: String::new(),
            args: Vec::new(),
            url: mock.url("/mcp"),
            env: Vec::new(),
            headers: Vec::new(),
            enabled: true,
            builtin: false,
            project_id: None,
        },
        env: Vec::new(),
        headers: Vec::new(),
        launcher: None,
        pilot,
        workspace: None,
        guest_cwd: None,
        extra_env: Vec::new(),
    };
    let result = mesa_daemon::mcp::probe::probe(request).await;
    assert!(result.ok, "http probe ok: {}", result.detail);
    assert_eq!(result.tool_count, 2);
    assert_eq!(result.server_id, "t-http");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_stdio_probe_against_fake_server() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("fake_mcp.sh");
    fs::write(
        &script,
        "#!/bin/sh\n\
         while IFS= read -r line; do\n\
         case \"$line\" in\n\
         *'\"id\":1'*) echo '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"serverInfo\":{\"name\":\"fake\",\"version\":\"1\"}}}';;\n\
         *'\"id\":2'*) echo '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"a\"},{\"name\":\"b\"},{\"name\":\"c\"}]}}';;\n\
         esac\n\
         done\n",
    )
    .expect("fake server script");
    let mut permissions = fs::metadata(&script).expect("stat").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).expect("chmod");
    let rish_mock = Arc::new(MockRish::responding(|_| RishOutput::default()));
    let pilot = pilot_service_at(dir.path(), rish_mock);
    let request = mesa_daemon::mcp::probe::ProbeRequest {
        server: mesa_proto::McpServerConfig {
            id: "t-stdio".to_owned(),
            name: "fake".to_owned(),
            transport: mesa_proto::McpTransport::Stdio,
            command: script.to_string_lossy().into_owned(),
            args: Vec::new(),
            url: String::new(),
            env: Vec::new(),
            headers: Vec::new(),
            enabled: true,
            builtin: false,
            project_id: None,
        },
        env: Vec::new(),
        headers: Vec::new(),
        launcher: Some(direct_shell()),
        pilot,
        workspace: None,
        guest_cwd: None,
        extra_env: Vec::new(),
    };
    let result = mesa_daemon::mcp::probe::probe(request).await;
    assert!(result.ok, "stdio probe ok: {}", result.detail);
    assert_eq!(result.tool_count, 3);
}

#[tokio::test]
async fn updater_latest_404_list_fallback_download_and_tamper() {
    let mock = MockHttp::new();
    let apk_bytes = b"fake-apk-bytes".to_vec();
    let sums = format!("{}  mesa-arm64.apk\n", sha256_hex(&apk_bytes));
    let list_body = json!([{
        "tag_name": "v9.9.9",
        "draft": false,
        "body": "mesa-version-code: 999",
        "assets": [
            {
                "name": "mesa-arm64.apk",
                "url": mock.url("/asset/1"),
                "browser_download_url": mock.url("/asset/1")
            },
            {
                "name": "SHA256SUMS.txt",
                "url": mock.url("/sums"),
                "browser_download_url": mock.url("/sums")
            },
            {
                "name": "mesa-dev-arm64.apk",
                "url": mock.url("/asset-dev"),
                "browser_download_url": mock.url("/asset-dev")
            }
    mock.route(
        "/releases/latest",
        MockResponse::json(404, r#"{"message":"Not Found"}"#),
    );
    let found = fetch_release(&client, &mock.base_url(), Some("pat"), false)
        .await
        .expect("lookup");
    assert_eq!(info.tag, "v9.9.9");
    assert_eq!(info.version_code, Some(999));
    let sums_text = fetch_sums(&client, &mock.url("/sums"), None)
        .await
        .expect("sums");
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let dest = dir.path().join("mesa-arm64.apk");
    download_apk(&client, &mock.url("/asset/1"), None, &dest, |_, _| {})
    verify(&dest, &sha256_hex(&apk_bytes))
        .await
        .expect("checksum verifies");
    assert!(verify(&tampered, &sha256_hex(&apk_bytes)).await.is_err());
    assert!(!tampered.exists(), "tampered download deleted");

    // Empty repo shape: both endpoints 404 -> NoReleases (via list 404 -> error
    // is surfaced by fetch_release_list status mapping; accept either the
    // typed empty result or a clean error, never a panic or wrong release).
    let lookup = fetch_release(&client, &empty.base_url(), None, false)
        .await
        .expect("lookup");
#[tokio::test]
async fn updater_cross_origin_redirect_strips_authorization() {
    let signed = MockHttp::new();
    signed.route("/signed", MockResponse::text(200, "apk-bytes"));
    let api = MockHttp::new();
    api.route("/asset", MockResponse::redirect(&signed.url("/signed")));
    api.route("/target", MockResponse::text(200, "same-bytes"));
    api.route("/same", MockResponse::redirect(&api.url("/target")));

    let client = build_update_client();
    let response = client
        .get(api.url("/asset"))
        .header("authorization", "Bearer secret-token")
        .send()
        .await
        .expect("cross-origin download");
    assert_eq!(
        api_requests[0].header("authorization"),
        Some("Bearer secret-token")
    );
        signed_requests[0].header("authorization"),
        None,
        "Authorization stripped on cross-origin redirect"
    );

    let same = client
        .get(api.url("/same"))
        .header("authorization", "Bearer secret-token")
        .send()
        .await
        .expect("same-origin download");
    assert_eq!(same.text().await.expect("body"), "same-bytes");
    let target_requests = api.requests_to("/target");
    assert_eq!(
        target_requests[0].header("authorization"),
        Some("Bearer secret-token"),
        "same-origin redirect keeps Authorization"
    );
}
