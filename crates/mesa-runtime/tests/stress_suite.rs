//! Checkpoint 4 stress suite: deterministic, zero-network torture tests
//! for the full daemon (`MesaDaemon` + `SqliteStore` + loopback mock
//! providers/rish). Every server is a `127.0.0.1` [`MockHttp`] from
//! `tests/support`; no test fetches an external host (any `https://`
//! string below is parser input only, never dialed).
//!
//! Group map (see `docs/reports/PRE_UI_HARDENING_REPORT.md` Checkpoint 4):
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
use std::thread;
use std::time::{Duration, Instant};

use mesa_core::{
    ConversationStore, MessageFinal, MessageRole, MessageStatus, SessionSummary, SqliteStore,
};
use mesa_daemon::files::{read_file as tree_read_file, safe_join, write_file as tree_write_file};
use mesa_daemon::git::checkpoint::GitContext;
use mesa_daemon::local_llm::models::{hf_model_file, range_header, resume_offset};
use mesa_daemon::local_llm::LocalLlmSettings;
use mesa_daemon::pilot::apps;
use mesa_daemon::pilot::burst::fallback_trigger_index;
use mesa_daemon::pilot::ci_tools::{pick_asset, rank_artifact_ids};
use mesa_daemon::pilot::framing::{new_marker, split_output, wrap_command};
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
use mesa_daemon::provider::{
    normalize_turns, AnthropicAdapter, ChatTurn, Dialect, GenerationRequest,
    OpenAiCompatibleAdapter, ParsedToolCall, ProviderAdapter, ThinkingBlock, ToolResultData,
    ToolSet, ToolWorkspace,
};
use mesa_daemon::sectioned::{
    effective_max_cycles, is_quota_error, merge_section_branch, next_after_review,
    parse_planner_sections, parse_verdict, pauses_for_approval, resolve_quota_fallback,
    resolve_role, resolver_prompt, steps, steps_for, Dispatch, MergeOutcome, ModelRef, Role, Stage,
};
use mesa_daemon::shell::ShellLauncher;
use mesa_daemon::skills::import::{
    api_skill_bytes, import_request, normalize_url, pick_listing_entry, ApiSkillBody,
};
use mesa_daemon::skills::{parse_skill_md, SkillStore};
use mesa_daemon::update::{
    build_update_client, download_apk, fetch_release, fetch_sums, verify, ReleaseLookup,
};
use mesa_daemon::{MesaDaemon, RecordingTransport};
use mesa_proto::{
    decode_daemon_frame, encode_client_frame, AppPatch, AppSnapshot, ChatMessage, ClientBody,
    ClientFrame, DaemonBody, OrchestratorPipeline, OwnTaskKind, OwnTaskState, OwnTasks, OwnTasksOp,
    QueuedItemSummary, SectionedRunStatus, SectionedSettings, StreamFinished, TableHandoff,
    TableHandoffTarget, TableRunStatus, TableSeatRef, TableSeatStatus, TableSeatSummary,
    TableStart, ThinkingLevel,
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
    }

    fn snapshots(&self) -> Vec<AppSnapshot> {
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::AppSnapshot(snapshot) => Some(snapshot),
                _ => None,
            })
            .collect()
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
    }

    /// Latest `AppPatch::SettingChanged` JSON value for `key`, if any.
    fn latest_setting(&self, key: &str) -> Option<String> {
        self.bodies().into_iter().rev().find_map(|body| match body {
            DaemonBody::AppPatch(AppPatch::SettingChanged { key: k, value_json }) if k == key => {
                Some(value_json)
            }
            _ => None,
        })
    }

    /// Latest `AppPatch::ProviderUpdated` info for `provider_id`, if any.
    fn latest_provider(&self, provider_id: &str) -> Option<mesa_proto::ProviderInfo> {
        self.bodies().into_iter().rev().find_map(|body| match body {
            DaemonBody::AppPatch(AppPatch::ProviderUpdated(info))
                if info.config.provider_id == provider_id =>
            {
                Some(info)
            }
            _ => None,
        })
    }

    fn finished(&self) -> Vec<StreamFinished> {
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::StreamFinished(event) => Some(event),
                _ => None,
            })
            .collect()
    }

    fn delta_text(&self, message_id: &str) -> String {
        let mut text = String::new();
        for body in self.bodies() {
            if let DaemonBody::StreamDelta(delta) = body {
                if delta.message_id == message_id {
                    text.push_str(&delta.text_delta);
                }
            }
        }
        text
    }

    fn any_delta_text(&self) -> String {
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::StreamDelta(delta) => Some(delta.text_delta),
                _ => None,
            })
            .collect()
    }

    fn notices(&self) -> Vec<mesa_proto::Notice> {
        self.bodies()
            .into_iter()
            .filter_map(|body| match body {
                DaemonBody::Notice(notice) => Some(notice),
                _ => None,
            })
            .collect()
    }

    fn shutdown(self) {
        self.daemon.shutdown();
    }
}

fn configure_custom(harness: &mut Harness, mock: &MockHttp) {
    configure_provider(harness, mock, "custom");
}

fn configure_provider(harness: &mut Harness, mock: &MockHttp, id: &str) {
    let base_url = mock.url("/v1");
    harness.send(ClientBody::SaveProviderConfig {
        provider_id: id.to_owned(),
        base_url: base_url.clone(),
        default_model: "m".to_owned(),
        custom_models: Vec::new(),
        enabled: true,
    });
    // The `biased` session loop drains the priority command channel (where
    // `set_provider_key`'s snapshot publish lands) ahead of the inbound
    // `SaveProviderConfig`. Wait for the config's `ProviderUpdated` patch first
    // so the subsequent key-triggered snapshot sees the persisted base_url.
    assert!(
        wait_for(
            || {
                harness
                    .latest_provider(id)
                    .is_some_and(|info| info.config.base_url == base_url)
            },
            WAIT,
        ),
        "the provider config applied"
    );
    assert!(harness.daemon.set_provider_key(id, "stress-key"));
    assert!(
        harness
            .wait_snapshot_where(|s| {
                s.providers.iter().any(|p| {
                    p.config.provider_id == id && p.config.base_url == base_url && p.has_api_key
                })
            })
            .is_some(),
        "the provider published"
    );
}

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
    harness.send(ClientBody::CreateSession {
        title: "stress".to_owned(),
        provider_id: provider_id.to_owned(),
        model_id: model_id.to_owned(),
        thinking_level: ThinkingLevel::Off,
    });
    // Session creation now emits `AppPatch::ActiveSession` instead of a full
    // snapshot; accept either wire shape so the helper stays harness-agnostic.
    let mut id: Option<String> = None;
    let _ = wait_for(
        || {
            for body in harness.bodies().into_iter().rev() {
                match body {
                    DaemonBody::AppSnapshot(s) => {
                        if let Some(sid) = &s.active_session_id {
                            if s.sessions.iter().any(|row| row.id == *sid) {
                                id = Some(sid.clone());
                                return true;
                            }
                        }
                    }
                    DaemonBody::AppPatch(AppPatch::ActiveSession {
                        active_session_id: Some(sid),
                        session: Some(row),
                        ..
                    }) => {
                        if row.id == sid {
                            id = Some(sid);
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            false
        },
        WAIT,
    );
    id.expect("session created")
}

/// Create a project and return its host directory under `<data>/workspace`.
fn create_project(harness: &mut Harness, name: &str) -> PathBuf {
    let workspace = harness.data_dir().join("workspace");
    let before: Vec<PathBuf> = workspace
        .read_dir()
        .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    harness.send(ClientBody::CreateProject {
        name: name.to_owned(),
    });
    assert!(
        harness
            .wait_snapshot_where(|s| !s.projects.is_empty())
            .is_some(),
        "project created"
    );
    let dirs: Vec<PathBuf> = workspace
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
        thinking_steps: Vec::new(),
        tool_places: Vec::new(),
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
fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("repo dir");
    assert!(run_git(dir, &["init", "-q", "-b", "main"]), "git init");
    assert!(
        run_git(dir, &["config", "user.email", "t@example.com"]),
        "git email"
    );
    assert!(run_git(dir, &["config", "user.name", "Stress"]), "git name");
    fs::write(dir.join("code.rs"), "line-one\nline-two\n").expect("seed file");
    assert!(run_git(dir, &["add", "-A"]), "git add");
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
    assert!(
        wait_for(
            || {
                harness
                    .bodies()
                    .iter()
                    .map(|body| match body {
                        DaemonBody::ChatDeltaBatch(batch) => u64::from(batch.token_count),
                        _ => 0,
                    })
                    .sum::<u64>()
                    >= 10_000
            },
            WAIT,
        ),
        "10k flood tokens arrive"
    );
    let mut intervals: Vec<(u64, u64)> = harness
        .bodies()
        .iter()
        .filter_map(|body| match body {
            DaemonBody::ChatDeltaBatch(batch) => Some((
                batch.first_token,
                batch.first_token + u64::from(batch.token_count),
            )),
            _ => None,
        })
        .collect();
    intervals.sort_unstable();
    let start = intervals.first().expect("batches").0;
    let mut covered_end = start;
    for (begin, end) in &intervals {
        assert!(
            *begin <= covered_end,
            "gap before token {begin}, covered to {covered_end}"
        );
        covered_end = covered_end.max(*end);
    }
    assert_eq!(
        covered_end,
        start + 10_000,
        "exactly 10,000 tokens, none dropped"
    );
    harness.shutdown();
}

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
            max_tokens: 1000,
        },
    };
    let _ = harness
        .daemon
        .on_message(encode_client_frame(&stale).expect("encode"));
    thread::sleep(Duration::from_millis(250));
    assert!(
        !harness
            .bodies()
            .iter()
            .any(|b| matches!(b, DaemonBody::ChatDeltaBatch(_))),
        "stale epoch frame dropped"
    );
    // Flood 10,000 alternating stale/current frames. `on_message` is a
    // non-blocking `try_send`, so bounded-queue drops under flood are
    // expected; fencing is about the epoch staying intact and current-epoch
    // frames still flowing afterwards, not about every frame being accepted.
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
        for _ in 0..200 {
            if harness.daemon.on_message(bytes.clone()) {
                accepted += 1;
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        if i % 500 == 499 {
            thread::sleep(Duration::from_millis(2));
        }
    }
    assert!(accepted > 0, "pump accepted frames before/under flood");
    assert_eq!(
        harness.daemon.epoch(),
        epoch,
        "epoch untouched by stale frames"
    );
    let snapshots_before = harness.snapshots().len();
    // RequestSnapshot emits StateSnapshot (CLI runs), not an AppSnapshot;
    // a fresh attach is what publishes authoritative app state.
    harness.attach();
    assert!(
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
        "first chunk streamed"
    );
    let epoch2 = harness.attach();
    assert_eq!(
        epoch2,
        epoch + 1,
        "reattach increments client_epoch exactly"
    );
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
            WAIT,
        ),
        "stream completes across reattach"
    );
    let event = harness.finished().into_iter().last().expect("finished");
    assert_eq!(
        harness.delta_text(&event.message_id),
        "Hello",
        "zero dropped deltas"
    );
    harness.shutdown();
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

/// Seed a DB file with the six settings groups a restore must preserve.
fn seed_backup_db(db_path: &Path) {
    let mut store = SqliteStore::open(db_path).expect("seed store");
    store
        .create_session(&seed_session("s-backup", "Backup Me", 10))
        .expect("session");
    // AppSnapshot only carries runs for the *active* session; a cold start
    // must replay the seeded table run alongside the settings below.
    store
        .set_active_session(Some("s-backup"))
        .expect("active session");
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
        12,
    );
    store.insert_message(&m2).expect("m2");
    store
        .set_meta("pilot_overlay", Some("1"))
        .expect("pilot overlay");
    store
        .set_meta("usage_footer", Some("0"))
        .expect("usage footer");
    store
        .set_meta("voice_engine", Some("whisper"))
        .expect("voice");
    let pricing = r#"{"claude":[100,50,300]}"#;
    store
        .set_meta("pricing_overrides", Some(pricing))
        .expect("pricing");
    let mut settings = LocalLlmSettings {
        model: "tiny.gguf".to_owned(),
        ..LocalLlmSettings::default()
    };
    settings.tuning.ctx = 8192;
    settings.tuning.threads = 4;
    let settings = settings.normalized();
    let llm_key = mesa_daemon::local_llm::SETTINGS_META_KEY;
    store
        .set_meta(llm_key, Some(&settings.encode()))
        .expect("local llm");
    store
        .upsert_table_run(&seeded_table_run(), 42)
        .expect("table run");
}

#[test]
fn backup_round_trip_preserves_all_settings_and_corrupt_rollback() {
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
    assert_eq!(seeded.local_llm.tuning.ctx, 8192);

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
        ),
        "backup exported"
    );
    let archive_path = harness
        .bodies()
        .iter()
        .find_map(|body| match body {
            DaemonBody::BackupExported(file) => Some(file.path.clone()),
            _ => None,
        })
        .expect("archive path");

    // Mutate live settings, then restore: every seeded value must return.
    harness.send(ClientBody::SetPilotOverlay { enabled: false });
    harness.send(ClientBody::SetUsageFooter { enabled: true });
    harness.send(ClientBody::SetVoiceEngine {
        engine: "speech".to_owned(),
    });
    // Settings changes now emit targeted `SettingChanged` patches rather than a
    // full snapshot; confirm the mutations by observing those patches directly.
    assert!(
        wait_for(
            || {
                harness.latest_setting("pilot_overlay").as_deref() == Some("false")
                    && harness.latest_setting("usage_footer").as_deref() == Some("true")
            },
            WAIT,
        ),
        "mutations published"
    );
    harness.send(ClientBody::RestoreBackup { path: archive_path });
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
    assert_eq!(restored.local_llm.tuning.ctx, 8192);

    // Corrupt archive: rejected, no BackupRestored, live DB untouched.
    let backups_dir = harness.data_dir().join("backups");
    fs::create_dir_all(&backups_dir).expect("backups dir");
    let corrupt = backups_dir.join("corrupt.tar.gz");
    fs::write(&corrupt, b"not a gzip archive at all").expect("corrupt file");
    let restored_before = harness
        .bodies()
        .iter()
        .filter(|b| matches!(b, DaemonBody::BackupRestored(_)))
        .count();
    harness.send(ClientBody::RestoreBackup {
        path: corrupt.to_string_lossy().into_owned(),
    });
    assert!(
        wait_for(
            || harness
                .notices()
                .iter()
                .any(|n| !n.ok && n.scope == "backup"),
            WAIT
        ),
        "corrupt restore refused with a notice"
    );
    thread::sleep(Duration::from_millis(150));
    let restored_after = harness
        .bodies()
        .iter()
        .filter(|b| matches!(b, DaemonBody::BackupRestored(_)))
        .count();
    assert_eq!(
        restored_after, restored_before,
        "corrupt archive never restores"
    );
    // RequestSnapshot emits StateSnapshot (CLI runs), not an AppSnapshot;
    // a fresh attach is what publishes authoritative app state.
    harness.attach();
    let live = harness
        .wait_snapshot_where(|s| s.sessions.iter().any(|row| row.id == "s-backup"))
        .expect("live DB untouched by corrupt restore");
    assert!(live.pilot_overlay, "settings still the restored ones");
    // Shut the daemon down without consuming the harness: `Harness::shutdown`
    // owns the TempDir, so consuming it would delete the data dir before the
    // reopen below.
    harness.daemon.shutdown();
    let store = SqliteStore::open(&db_path).expect("reopen");
    assert_eq!(
        store
            .get_setting("pricing_overrides")
            .expect("pricing")
            .as_deref(),
        Some(r#"{"claude":[100,50,300]}"#),
        "pricing overrides survive the round trip"
    );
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
        auto_continue_limit: mesa_daemon::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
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
fn openai_multi_tool_image_ordering() {
    let mut assistant = ChatTurn::new(MessageRole::Assistant, "");
    assistant.tool_calls = vec![
        tool_call("c1", "read_file", json!({ "path": "a.txt" })),
        tool_call("c2", "screenshot", json!({})),
    ];
    let mut results = ChatTurn::new(MessageRole::User, "");
    results.tool_results = vec![
        tool_result("c1", "read_file", "plain text", Vec::new()),
        tool_result(
            "c2",
            "screenshot",
            "shot",
            vec![("image/jpeg".to_owned(), "QUJD".to_owned())],
        ),
        tool_result("c3", "read_file", "tail", Vec::new()),
    ];
    let request = generation_request(
        "custom",
        "gpt-4o",
        ThinkingLevel::Off,
        vec![ChatTurn::new(MessageRole::User, "hi"), assistant, results],
    );
    let spec = OpenAiCompatibleAdapter
        .build_request(&request)
        .expect("builds");
    let messages = spec.body["messages"].as_array().expect("messages");
    let roles: Vec<&str> = messages.iter().filter_map(|m| m["role"].as_str()).collect();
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
        })
        .count();
    assert_eq!(
        image_parts, 1,
        "images only in the single trailing user message"
    );
    assert_eq!(
        messages[3]["content"], "shot",
        "image tool result stays text in its tool slot"
    );
}

#[test]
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
    let request = generation_request(
        "anthropic",
        "claude-sonnet-4-5",
        ThinkingLevel::High,
        vec![
            ChatTurn::new(MessageRole::User, "hi"),
            signed(),
            results.clone(),
        ],
    );
    let spec = AnthropicAdapter.build_request(&request).expect("builds");
    assert_eq!(
        spec.body["thinking"]["type"], "enabled",
        "thinking survives tool use"
    );
    let assistant_msg = spec.body["messages"].as_array().expect("messages")[1].clone();
    assert_eq!(assistant_msg["content"][0]["type"], "thinking");
    assert_eq!(assistant_msg["content"][0]["signature"], "sig-1");
    assert_eq!(assistant_msg["content"][1]["type"], "tool_use");

    // Fresh tool-using turn (no unsigned history): thinking stays on.
    let fresh = generation_request(
        "anthropic",
        "claude-sonnet-4-5",
        ThinkingLevel::High,
        vec![ChatTurn::new(MessageRole::User, "hi")],
    );
    let spec = AnthropicAdapter.build_request(&fresh).expect("builds");
    assert_eq!(spec.body["thinking"]["type"], "enabled");

    // Unsigned historical tool turn: thinking omitted, never replayed broken.
    let mut unsigned_assistant = ChatTurn::new(MessageRole::Assistant, "");
    unsigned_assistant.tool_calls = vec![tool_call("toolu_1", "list_dir", json!({ "path": "." }))];
    let mut unsigned = generation_request(
        "anthropic",
        "claude-sonnet-4-5",
        ThinkingLevel::High,
        vec![
            ChatTurn::new(MessageRole::User, "hi"),
            unsigned_assistant,
            results,
        ],
    );
    unsigned.tool_set = Some(ToolSet::read_only());
    let spec = AnthropicAdapter.build_request(&unsigned).expect("builds");
    assert!(
        spec.body.get("thinking").is_none(),
        "unsigned history omits thinking: {}",
        spec.body
    );
}

#[test]
fn anthropic_cancelled_tool_history_placeholder_via_daemon() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("placeholder.sqlite3");
    {
        let mut store = SqliteStore::open(&db_path).expect("seed store");
        store
            .create_session(&seed_session("s-ph", "Placeholder", 10))
            .expect("session");
        let mp1 = seed_message(
            "mp-1",
            "s-ph",
            MessageRole::User,
            "q1",
            MessageStatus::Complete,
            11,
        );
        store.insert_message(&mp1).expect("m1");
        let cancelled = seed_message(
            "mp-2",
            "s-ph",
            MessageRole::Assistant,
            "",
            MessageStatus::Cancelled,
            12,
        );
        store.insert_message(&cancelled).expect("m2");
        // InsertMessage always writes an empty trace; only finalization
        // persists tool calls, so seed the cancelled turn through that path.
        store
            .finalize_message(&MessageFinal {
                id: "mp-2".to_owned(),
                content: String::new(),
                thinking: String::new(),
                status: MessageStatus::Cancelled,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                tool_trace: serde_json::to_string(&[mesa_proto::ToolTraceIteration {
                    calls: vec![mesa_proto::ToolTraceCall {
                        id: "c1".to_owned(),
                        name: "read_file".to_owned(),
                        arguments: r#"{"path":"a.txt"}"#.to_owned(),
                        at: None,
                    }],
                    results: vec![mesa_proto::ToolTraceResult {
                        id: "c1".to_owned(),
                        name: "read_file".to_owned(),
                        content: "file body".to_owned(),
                        is_error: false,
                    }],
                    ..Default::default()
                }])
                .expect("trace json"),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
                at_ms: 12,
            })
            .expect("finalize trace");
        let mp3 = seed_message(
            "mp-3",
            "s-ph",
            MessageRole::User,
            "q2",
            MessageStatus::Complete,
            13,
        );
        store.insert_message(&mp3).expect("m3");
    }
    let mock = MockHttp::new();
    mock.route(
        "/v1/messages",
        MockResponse::sse(&support::anthropic_text_sse("ok")),
    );
    let mut harness = Harness::start_at(dir, db_path);
    let epoch = harness.attach();
    let _ = epoch;
    let base_url = mock.url("/v1");
    harness.send(ClientBody::SaveProviderConfig {
        provider_id: "anthropic".to_owned(),
        base_url: base_url.clone(),
        default_model: "claude-sonnet-4-5".to_owned(),
        custom_models: Vec::new(),
        enabled: true,
    });
    assert!(harness.daemon.set_provider_key("anthropic", "stress-key"));
    send_chat(&mut harness, "s-ph", "q3", "anthropic", "claude-sonnet-4-5");
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
            WAIT,
        ),
        "turn completes: {:?}",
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

/// Daemon with a guest shell, one attached project holding `hello.txt`,
/// the custom provider pointed at `mock`, and a fresh chat session in it.
fn tool_loop_harness(name: &str, mock: &MockHttp) -> (Harness, String) {
    let mut harness = Harness::start(name);
    harness.attach();
    harness.daemon.configure_shell(direct_shell());
    let project_dir = create_project(&mut harness, "Tool Repo");
    fs::write(project_dir.join("hello.txt"), "hi from tools").expect("seed file");
    configure_custom(&mut harness, mock);
    let session_id = create_session(&mut harness, "custom", "m");
    (harness, session_id)
}

/// OpenAI-compatible SSE chunk carrying `text` with an explicit finish.
fn openai_finish_sse(text: &str, finish_reason: &str) -> String {
    let chunk = json!({
        "choices": [{ "delta": { "content": text }, "finish_reason": finish_reason }]
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

/// The builtin tool names offered in one recorded OpenAI-shaped body.
fn offered_tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn attached_workspace_tool_loop_runs_past_the_old_cap() {
    // 45 tool iterations — past the pre-restore cap of 40 — then a final
    // text answer. Every request must offer the workspace tools.
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let mock = MockHttp::with_handler(move |_request| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        if n < 45 {
            MockResponse::sse(&support::openai_tool_sse(
                &format!("c{n}"),
                "read_file",
                json!({ "path": "hello.txt" }),
            ))
        } else {
            MockResponse::sse(&support::openai_text_sse("all reads done"))
        }
    });
    let (mut harness, session_id) = tool_loop_harness("tool45.sqlite3", &mock);
    send_chat(
        &mut harness,
        &session_id,
        "read it again and again",
        "custom",
        "m",
    );
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete && !e.capped),
            WAIT,
        ),
        "45-iteration turn completes uncapped"
    );
    assert_eq!(mock.request_count(), 46, "45 tool reads + final answer");
    for body in mock.bodies_json_to("/v1/chat/completions") {
        let names = offered_tool_names(&body);
        for expected in ["read_file", "write_file", "edit_file", "run_command"] {
            assert!(
                names.iter().any(|name| name == expected),
                "attached workspace must offer {expected}: {names:?}"
            );
        }
    }
    let event = harness.finished().into_iter().last().expect("finished");
    let text = harness.delta_text(&event.message_id);
    assert!(
        text.contains("all reads done"),
        "final answer streamed: {text}"
    );
    harness.shutdown();
}

#[test]
fn length_truncation_auto_continues_seamlessly() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let mock = MockHttp::with_handler(move |_request| {
        if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            MockResponse::sse(&openai_finish_sse("partial-", "length"))
        } else {
            MockResponse::sse(&openai_finish_sse("rest", "stop"))
        }
    });
    let (mut harness, session_id) = tool_loop_harness("trunc_auto.sqlite3", &mock);
    send_chat(
        &mut harness,
        &session_id,
        "long answer please",
        "custom",
        "m",
    );
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete && !e.capped),
            WAIT,
        ),
        "truncated turn stitches itself and finishes"
    );
    assert_eq!(mock.request_count(), 2, "one stitch request");
    let event = harness.finished().into_iter().last().expect("finished");
    let text = harness.delta_text(&event.message_id);
    assert!(
        text.contains("partial-") && text.contains("rest"),
        "both halves streamed into one reply: {text}"
    );
    harness.shutdown();
}

#[test]
fn spent_auto_continue_pauses_then_continue_turn_resumes() {
    let paused = Arc::new(AtomicBool::new(true));
    let flag = paused.clone();
    let mock = MockHttp::with_handler(move |_request| {
        if flag.load(Ordering::SeqCst) {
            MockResponse::sse(&openai_finish_sse("chunk-", "length"))
        } else {
            MockResponse::sse(&openai_finish_sse("continued and done", "stop"))
        }
    });
    let (mut harness, session_id) = tool_loop_harness("trunc_pause.sqlite3", &mock);
    send_chat(&mut harness, &session_id, "keep going", "custom", "m");
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete && e.capped),
            WAIT,
        ),
        "turn pauses for the Continue chip once the budget is spent"
    );
    let first = harness.finished().into_iter().last().expect("paused turn");
    let paused_text = harness.delta_text(&first.message_id);
    assert!(
        paused_text.contains("[Output truncated at max tokens — tap Continue to resume]"),
        "pause is visible in the turn: {paused_text}"
    );
    assert_eq!(
        mock.request_count(),
        1 + mesa_daemon::provider::tool_loop::DEFAULT_AUTO_CONTINUE_LIMIT,
        "initial request plus the auto-continue budget"
    );
    paused.store(false, Ordering::SeqCst);
    harness.send(ClientBody::ContinueTurn {
        session_id: session_id.clone(),
    });
    assert!(
        wait_for(
            || harness.finished().iter().any(|e| {
                e.message_id != first.message_id && e.status == MessageStatus::Complete && !e.capped
            }),
            WAIT,
        ),
        "ContinueTurn resumes the paused turn end to end"
    );
    let resumed = harness.finished().into_iter().last().expect("resumed turn");
    let text = harness.delta_text(&resumed.message_id);
    assert!(text.contains("continued and done"), "resumed reply: {text}");
    harness.shutdown();
}

#[test]
fn thinking_tools_400_retries_with_tools_intact() {
    let tool_calls = Arc::new(AtomicUsize::new(0));
    let counter = tool_calls.clone();
    let mock = MockHttp::with_handler(move |request| {
        let body = request.body_text();
        if body.contains("reasoning_effort") {
            MockResponse::json(
                400,
                r#"{"error":{"message":"thinking may not be combined with tools"}}"#,
            )
        } else if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            MockResponse::sse(&support::openai_tool_sse(
                "c1",
                "read_file",
                json!({ "path": "hello.txt" }),
            ))
        } else {
            MockResponse::sse(&support::openai_text_sse("done with tools"))
        }
    });
    let (mut harness, session_id) = tool_loop_harness("think400.sqlite3", &mock);
    harness.send(ClientBody::SendUserMessage {
        session_id: session_id.clone(),
        text: "read the file".to_owned(),
        provider_id: "custom".to_owned(),
        model_id: "m".to_owned(),
        thinking_level: ThinkingLevel::High,
    });
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete && !e.capped),
            WAIT,
        ),
        "thinking+tools 400 recovers and completes"
    );
    let bodies = mock.bodies_json_to("/v1/chat/completions");
    assert_eq!(bodies.len(), 3, "400 + tools retry + final answer");
    assert!(
        bodies[0].get("reasoning_effort").is_some(),
        "thinking was on"
    );
    assert!(
        bodies[1].get("reasoning_effort").is_none(),
        "only thinking was dropped"
    );
    assert!(
        !offered_tool_names(&bodies[1]).is_empty(),
        "tools survived the retry"
    );
    let event = harness.finished().into_iter().last().expect("finished");
    let text = harness.delta_text(&event.message_id);
    assert!(
        text.contains("Extended thinking disabled for this turn"),
        "the drop is noted in the turn: {text}"
    );
    assert!(text.contains("done with tools"), "answer streamed: {text}");
    harness.shutdown();
}

#[test]
fn genuine_tools_400_surfaces_banner_never_silent_strip() {
    const BODY400: &str = r#"{"error":{"message":"tools are not supported by this model"}}"#;
    let mock = MockHttp::with_handler(|request| {
        if request.body_text().contains("\"tools\"") {
            MockResponse::json(400, BODY400)
        } else {
            MockResponse::sse(&support::openai_text_sse("answering without tools"))
        }
    });
    let (mut harness, session_id) = tool_loop_harness("tools400.sqlite3", &mock);
    send_chat(&mut harness, &session_id, "edit the file", "custom", "m");
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
            WAIT,
        ),
        "bannered retry completes instead of failing silently"
    );
    let bodies = mock.bodies_json_to("/v1/chat/completions");
    assert_eq!(bodies.len(), 2, "rejected offer + bannered retry");
    assert!(
        bodies[1].get("tools").is_none(),
        "tools stripped only after the rejection"
    );
    let event = harness.finished().into_iter().last().expect("finished");
    let text = harness.delta_text(&event.message_id);
    assert!(
        text.contains("Tools disabled: provider rejected tool schema (HTTP 400:"),
        "visible banner in the turn: {text}"
    );
    assert!(
        text.contains(BODY400),
        "banner carries the exact provider body: {text}"
    );
    harness.shutdown();
}

#[test]
fn provider_normalize_turns_folds_neighbours() {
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
    send_chat(&mut harness, "", "hi", "custom", "m");
    assert!(
        wait_for(
            || harness
                .finished()
                .iter()
                .any(|e| e.status == MessageStatus::Complete),
            WAIT,
        ),
        "503 retried (1s backoff) then streamed: {:?}",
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
        mesa_daemon::provider::tools::run_command_async(
            &call,
            &ToolSet::writable(),
            Some(&workspace),
            &cancel,
        )
        .await
    });
    let read_pid = |name: &str| -> Option<u32> {
        fs::read_to_string(project.join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let mut leader = None;
    let mut background = None;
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
        .expect("tool call settles")
        .expect("join");
    let latency = cancelled_at.elapsed();
    assert!(
        latency < Duration::from_millis(500),
        "cancel latency {latency:?} must be <500ms"
    );
    assert!(results.is_error, "{}", results.content);
    assert!(
        results.content.contains("[cancelled]"),
        "{}",
        results.content
    );
    // Zero survivors: neither the leader nor its backgrounded child lives.
    let alive = |pid: u32| Path::new(&format!("/proc/{pid}")).exists();
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline && (alive(leader) || alive(background)) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!alive(leader), "leader {leader} survived cancellation");
    assert!(
        !alive(background),
        "background child {background} survived cancellation"
    );
}

#[cfg(unix)]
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
    let results = [mesa_daemon::provider::tools::run_command_async(
        &call,
        &ToolSet::writable(),
        Some(&workspace),
        &token,
    )
    .await];
    assert!(
        !results[0].content.contains("ghp_SECRETVALUE123"),
        "secret leaked: {}",
        results[0].content
    );
    assert!(
        results[0].content.contains("token="),
        "command ran: {}",
        results[0].content
    );
}

fn count_cache_controls(value: &Value) -> usize {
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
    let request = generation_request(
        "anthropic",
        "claude-sonnet-4-5",
        ThinkingLevel::Off,
        vec![
            ChatTurn::new(MessageRole::System, "system prompt"),
            ChatTurn::new(MessageRole::User, "hi"),
            results,
        ],
    );
    let mut spec = AnthropicAdapter.build_request(&request).expect("builds");
    apply_cache_breakpoints(&mut spec.body, Dialect::Anthropic);
    let count = count_cache_controls(&spec.body);
    assert!(
        (1..=4).contains(&count),
        "within the 4-breakpoint budget: {count}"
    );
    assert!(
        image_blocks_carry_no_breakpoint(&spec.body),
        "images never carry breakpoints"
    );

    // OpenAI plain model: no markers. Cache-capable gateway model: markers.
    let plain = generation_request(
        "custom",
        "gpt-4o",
        ThinkingLevel::Off,
        vec![ChatTurn::new(MessageRole::User, "hi")],
    );
    let mut body = OpenAiCompatibleAdapter
        .build_request(&plain)
        .expect("builds")
        .body;
    apply_cache_breakpoints(&mut body, Dialect::OpenAi);
    assert_eq!(count_cache_controls(&body), 0, "gpt-4o gets no breakpoints");

    let gateway = generation_request(
        "custom",
        "anthropic/claude-sonnet-4-5",
        ThinkingLevel::Off,
        vec![ChatTurn::new(MessageRole::User, "hi")],
    );
    let mut body = OpenAiCompatibleAdapter
        .build_request(&gateway)
        .expect("builds")
        .body;
    apply_cache_breakpoints(&mut body, Dialect::OpenAi);
    assert!(
        count_cache_controls(&body) >= 1,
        "gateway anthropic model gets breakpoints"
    );
}

#[test]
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
    ];
    prune_history_images(&mut turns, 2);
    assert!(turns[0].tool_results[0].images.is_empty());
    assert!(turns[0].tool_results[0]
        .content
        .contains("[Earlier screenshot omitted to save quota"));
    assert!(turns[1].tool_results[0].images.is_empty());
    assert_eq!(
        turns[3].tool_results[0].images.len(),
        1,
        "newest images kept"
    );

    // Rolling digests: older than 6 tool turns collapse to one line.
    let mut turns: Vec<ChatTurn> = (0..8)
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
        .collect();
    apply_tool_digest(&mut turns, 6);
    let digested = turns[0].tool_results[0].content.clone();
    assert!(
        !digested.contains('\n') && digested.starts_with("[read_file"),
        "{digested}"
    );
    assert_eq!(
        turns[7].tool_results[0].content.lines().count(),
        30,
        "recent kept verbatim"
    );
    apply_tool_digest(&mut turns, 6);
    assert_eq!(
        turns[0].tool_results[0].content, digested,
        "digest is idempotent"
    );

    // Deterministic stat-only commit message.
    let stat = "src/a.rs | 5 ++++-\n1 file changed, 4 insertions(+), 1 deletion(-)\n";
    assert_eq!(
        commit_message_from_stat(stat),
        "mesa: update 1 file (+4/-1): src/a.rs"
    );
}

// ---------------------------------------------------------------------------
// Group 4: queue, steer, Orchestrator & Table Mode
// ---------------------------------------------------------------------------

fn latest_queue_items(harness: &Harness) -> Vec<QueuedItemSummary> {
    harness
        .bodies()
        .into_iter()
        .rev()
        .find_map(|body| match body {
            DaemonBody::QueueUpdated { items, .. } => Some(items),
            _ => None,
        })
        .unwrap_or_default()
}

fn created_session_id(harness: &Harness) -> String {
    harness
        .bodies()
        .into_iter()
        .find_map(|body| match body {
            DaemonBody::MessageCreated(message) => Some(message.session_id),
            _ => None,
        })
        .expect("a created message carries the session id")
}

/// Pick a picture as the user does, and give the id of its chip.
fn attach_picture(harness: &mut Harness, name: &str) -> String {
    // The smallest PNG there is: one dot.
    const DOT: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R', 0,
        0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89, 0, 0, 0, 0x0d, b'I', b'D',
        b'A', b'T', 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0, 5, 0, 1, 0xff, 0x56, 0xc7,
        0x2f, 0x0d, 0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ];
    harness.send(ClientBody::PickFile);
    let asked = |harness: &Harness| {
        let mut requests = harness.transport.host_requests().into_iter();
        requests.find_map(|(kind, id)| (kind == "pick_file").then_some(id))
    };
    assert!(
        wait_for(|| asked(harness).is_some(), WAIT),
        "Android is asked for a file"
    );
    let file = harness.data_dir().join(name);
    std::fs::write(&file, DOT).expect("a picture");
    harness.daemon.report_file_picked(
        asked(harness).expect("its id"),
        file.to_string_lossy().into_owned(),
        name.to_owned(),
        "image/png".to_owned(),
    );
    let chip = |harness: &Harness| {
        harness
            .bodies()
            .into_iter()
            .rev()
            .find_map(|body| match body {
                DaemonBody::AttachmentsUpdated { items } => {
                    items.first().map(|item| item.id.clone())
                }
                _ => None,
            })
    };
    assert!(
        wait_for(|| chip(harness).is_some(), WAIT),
        "the picture is attached"
    );
    chip(harness).expect("its chip")
}

#[test]
fn a_picture_without_words_is_sent_and_the_next_question_can_be_about_it() {
    let answers = ["A cat.", "Blue and gold."];
    let answers = answers.map(|text| MockResponse::sse(&support::openai_text_sse(text)));
    let mock = MockHttp::scripted(answers.into());
    let mut harness = Harness::start("picture.sqlite3");
    harness.attach();
    configure_provider(&mut harness, &mock, "openai");
    let picture = attach_picture(&mut harness, "cat.png");
    let turn = |session_id: String, text: &str, ids: Vec<String>| ClientBody::SendTurn {
        session_id,
        text: text.to_owned(),
        provider_id: "openai".to_owned(),
        model_id: "m".to_owned(),
        thinking_level: ThinkingLevel::Off,
        attachment_ids: ids,
    };
    harness.send(turn(String::new(), "", vec![picture]));
    assert!(mock.wait_for_requests(1, WAIT), "the lone picture is sent");
    let done = |harness: &Harness| harness.finished().len();
    assert!(wait_for(|| done(&harness) == 1, WAIT));
    let session_id = created_session_id(&harness);
    harness.send(turn(session_id, "What colour are its eyes?", Vec::new()));
    assert!(wait_for(|| done(&harness) == 2, WAIT));

    let bodies = mock.bodies_json_to("/v1/chat/completions");
    let pictures = |body: &Value| {
        let messages = body["messages"].as_array().expect("messages");
        let parts = messages
            .iter()
            .filter_map(|message| message["content"].as_array());
        parts
            .flatten()
            .filter(|part| part["type"] == "image_url")
            .count()
    };
    assert_eq!(bodies.iter().map(pictures).collect::<Vec<_>>(), [1, 1]);
    let text = bodies[1].to_string();
    assert!(text.contains("Sent without words: cat.png"), "{text}");
    assert!(text.contains("What colour are its eyes?"), "{text}");

    // The page asks for the files again after a restart, and then for the large picture.
    let session_id = created_session_id(&harness);
    harness.send(ClientBody::ShowFiles {
        session_id: session_id.clone(),
    });
    let shown = |harness: &Harness| {
        let found = harness.bodies().into_iter().filter_map(|body| match body {
            DaemonBody::SentFiles { messages } => Some(messages),
            _ => None,
        });
        found.collect::<Vec<_>>()
    };
    // The first time was when it was sent.
    assert!(wait_for(|| shown(&harness).len() == 2, WAIT));
    let sent = shown(&harness);
    assert_eq!(sent[0], sent[1]);
    let file = &sent[0][0].files[0];
    assert_eq!(
        (file.name.as_str(), file.kind.as_str()),
        ("cat.png", "image")
    );
    harness.send(ClientBody::OpenPicture {
        session_id,
        id: file.id.clone(),
    });
    let large = |harness: &Harness| {
        harness.bodies().into_iter().find_map(|body| match body {
            DaemonBody::Picture { mime, data, .. } => Some((mime, data)),
            _ => None,
        })
    };
    assert!(wait_for(|| large(&harness).is_some(), WAIT));
    let (mime, data) = large(&harness).expect("the picture");
    assert_eq!(mime, "image/png");
    assert!(!data.is_empty());
    harness.daemon.shutdown();
}

#[test]
fn a_queue_goes_on_in_its_order_without_what_was_taken_back() {
    let gate = Gate::new();
    let mock = MockHttp::scripted(vec![
        MockResponse::sse(&support::openai_text_sse("first-answer")).gated(gate.clone()),
        MockResponse::sse(&support::openai_text_sse("answer-a")),
        MockResponse::sse(&support::openai_text_sse("answer-b")),
        MockResponse::sse(&support::openai_text_sse("answer-c")),
        MockResponse::sse(&support::openai_text_sse("answer-d")),
    ]);
    let mut harness = Harness::start("queue.sqlite3");
    harness.attach();
    configure_custom(&mut harness, &mock);
    send_chat(&mut harness, "", "hi", "custom", "m");
    assert!(
        mock.wait_for_requests(1, WAIT),
        "first generation in flight (gated)"
    );
    let session_id = created_session_id(&harness);
    for i in 1..=5 {
        harness.send(ClientBody::QueueUserMessage {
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
        latest_queue_items(&harness)
    );
    let items = latest_queue_items(&harness);
    harness.send(ClientBody::CancelQueuedMessage {
        session_id: session_id.clone(),
        queue_id: items[2].id.clone(),
    });
    assert!(
        wait_for(
            || latest_queue_items(&harness)
                .iter()
                .map(|i| i.text.as_str())
                .collect::<Vec<_>>()
                == ["q1", "q2", "q4", "q5"],
            WAIT,
        ),
        "the third is gone: {:?}",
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
        ),
        "queue drains to completion"
    );
    assert!(
        wait_for(|| latest_queue_items(&harness).is_empty(), WAIT),
        "queue empty at end"
    );
    // RequestSnapshot emits StateSnapshot (CLI runs), not an AppSnapshot;
    // a fresh attach is what publishes authoritative app state.
    harness.attach();
    let snapshot = harness
        .wait_snapshot_where(|s| s.messages.iter().any(|m| m.content == "q5"))
        .expect("the queue persisted");
    assert!(
        !snapshot.messages.iter().any(|m| m.content == "q3"),
        "cancelled queued turn never persisted"
    );
    harness.shutdown();
}

/// A pretend service whose model sets up what `wish` says, and else only talks.
fn model_with_own_tasks(wish: &'static str, arguments: Value) -> MockHttp {
    MockHttp::with_handler(move |request| {
        let body = request.json();
        let last = body["messages"].as_array().and_then(|all| all.last());
        let last = last.cloned().unwrap_or_default();
        let words = last["content"].as_str().unwrap_or_default();
        let answer = match last["role"].as_str() {
            Some("tool") => "It is set up".to_owned(),
            _ if words.starts_with("[Task: ") => "214 texts are done".to_owned(),
            _ if words.starts_with("[Woke up: ") => "I am awake".to_owned(),
            _ => {
                return MockResponse::sse(&support::openai_tool_sse("c1", wish, arguments.clone()))
            }
        };
        MockResponse::sse(&support::openai_text_sse(&answer))
    })
}

fn own_tasks(harness: &Harness) -> OwnTasks {
    let newest = harness
        .bodies()
        .into_iter()
        .rev()
        .find_map(|body| match body {
            DaemonBody::OwnTasks(all) => Some(all),
            _ => None,
        });
    newest.unwrap_or_default()
}

/// The words that Mesa gave a model in the place of the user.
fn woken(harness: &Harness) -> Vec<ChatMessage> {
    let created = harness.bodies().into_iter().filter_map(|body| match body {
        DaemonBody::MessageCreated(message) => Some(message),
        _ => None,
    });
    let is_it = |message: &ChatMessage| message.content.starts_with("[Woke up: ");
    created.filter(is_it).collect()
}

#[test]
fn a_model_starts_a_task_and_wakes_up_with_its_answer() {
    let task = json!({ "name": "Texts", "what": "Translate all", "wake_me": true });
    let mock = model_with_own_tasks("start_task", task);
    let mut harness = Harness::start("own-task.sqlite3");
    harness.attach();
    configure_custom(&mut harness, &mock);
    send_chat(&mut harness, "", "Translate the texts", "custom", "m");
    assert!(
        wait_for(|| own_tasks(&harness).rows.len() == 1, WAIT),
        "the task is in the list"
    );
    // The keys of the services are not there yet, so it does not begin.
    assert_eq!(own_tasks(&harness).rows[0].state, OwnTaskState::Waiting);
    harness
        .daemon
        .report_host_notice("own_tasks".to_owned(), true, String::new());
    assert!(
        wait_for(|| !woken(&harness).is_empty(), WAIT),
        "the model wakes up: {:?}",
        own_tasks(&harness)
    );
    assert!(
        wait_for(|| own_tasks(&harness).used_today == 2, WAIT),
        "the task and waking up count"
    );
    let all = own_tasks(&harness);
    let row = &all.rows[0];
    assert_eq!(row.state, OwnTaskState::Done);
    let words = &woken(&harness)[0];
    assert_eq!(words.session_id, row.session_id);
    assert!(
        words.content.contains("214 texts are done"),
        "{}",
        words.content
    );
    let OwnTaskKind::Task(run) = &row.kind else {
        panic!("{row:?}");
    };
    assert_ne!(run.runs_in, row.session_id, "it has a chat of its own");
    // A task gets no tools to start others.
    let requests = mock.requests();
    let of_task = requests.iter().find(|one| {
        let body = one.json();
        let all = body["messages"].as_array().cloned().unwrap_or_default();
        let last = all
            .last()
            .and_then(|one| one["content"].as_str().map(str::to_owned));
        last.is_some_and(|words| words.starts_with("[Task: "))
    });
    assert!(of_task.expect("the task asked").json()["tools"].is_null());
    harness.shutdown();
}

#[test]
fn a_check_gives_no_commands_to_a_model_that_has_none() {
    let trigger = json!({ "name": "Wait", "what": "Look", "check": "id" });
    let mock = model_with_own_tasks("set_trigger", trigger);
    let mut harness = Harness::start("own-check.sqlite3");
    harness.attach();
    configure_custom(&mut harness, &mock);
    send_chat(&mut harness, "", "Tell me when it is done", "custom", "m");
    assert!(wait_for(|| harness.finished().len() == 1, WAIT), "answered");
    let asked = mock.requests().last().expect("asked twice").body_text();
    assert!(asked.contains("this chat can't run any"), "{asked}");
    assert!(own_tasks(&harness).rows.is_empty());
    harness.shutdown();
}

#[test]
fn a_trigger_outlives_mesa_and_the_user_can_let_it_run() {
    let trigger = json!({ "name": "Garden", "what": "Water it", "in_minutes": 30 });
    let mock = model_with_own_tasks("set_trigger", trigger);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().to_path_buf();
    let mut harness = Harness::start_at(dir, path.join("trigger.sqlite3"));
    harness.attach();
    configure_custom(&mut harness, &mock);
    send_chat(&mut harness, "", "Think of the garden", "custom", "m");
    assert!(
        wait_for(|| own_tasks(&harness).rows.len() == 1, WAIT),
        "the trigger is in the list"
    );
    let alarms = |harness: &Harness| {
        let asked = harness.transport.host_requests();
        asked.iter().filter(|(kind, _)| kind == "wake_at").count()
    };
    assert!(
        wait_for(|| alarms(&harness) == 1, WAIT),
        "the phone knows it"
    );
    assert!(wait_for(|| harness.finished().len() == 1, WAIT), "answered");

    let Harness {
        _dir: dir,
        db_path,
        daemon,
        ..
    } = harness;
    daemon.shutdown();
    drop(daemon);
    let mut harness = Harness::start_at(dir, db_path);
    harness.attach();
    configure_custom(&mut harness, &mock);
    harness
        .daemon
        .report_host_notice("own_tasks".to_owned(), true, String::new());
    assert!(
        wait_for(|| own_tasks(&harness).rows.len() == 1, WAIT),
        "it is there again"
    );
    assert!(
        wait_for(|| alarms(&harness) == 1, WAIT),
        "and the phone knows it"
    );
    assert!(woken(&harness).is_empty(), "it is not time yet");
    let id = own_tasks(&harness).rows[0].id.clone();
    harness.send(ClientBody::OwnTasks(OwnTasksOp::RunNow { id }));
    assert!(wait_for(|| woken(&harness).len() == 1, WAIT), "it wakes up");
    assert!(
        wait_for(|| own_tasks(&harness).rows.is_empty(), WAIT),
        "once was asked for"
    );
    // Nobody looks at Mesa: the answer comes as a notification, and a tap opens its chat.
    let chat = woken(&harness)[0].session_id.clone();
    let notice = ("notify".to_owned(), format!("Garden\nI am awake\n{chat}"));
    let is_told = || harness.transport.host_requests().contains(&notice);
    assert!(wait_for(is_told, WAIT), "the answer is on the phone");
    harness.daemon.pilot_action(&format!("open_chat\t{chat}"));
    let is_shown = || harness.bodies().contains(&DaemonBody::ShowChat);
    assert!(wait_for(is_shown, WAIT), "a tap opens it");
    harness.shutdown();
}

#[test]
fn words_for_a_model_without_steps_wait_for_its_answer() {
    let gate = Gate::new();
    let mock = MockHttp::scripted(vec![
        MockResponse::sse(&support::openai_text_sse("first")).gated(gate.clone()),
        MockResponse::sse(&support::openai_text_sse("second")),
    ]);
    let mut harness = Harness::start("steer.sqlite3");
    harness.attach();
    configure_custom(&mut harness, &mock);
    send_chat(&mut harness, "", "hi", "custom", "m");
    assert!(
        mock.wait_for_requests(1, WAIT),
        "first generation held at the gate"
    );
    let session_id = created_session_id(&harness);
    harness.send(ClientBody::SteerGeneration {
        session_id: session_id.clone(),
        text: "and now this".to_owned(),
        queue_id: None,
        provider_id: "custom".to_owned(),
        model_id: "m".to_owned(),
        thinking_level: ThinkingLevel::Off,
        attachment_ids: Vec::new(),
    });
    let waits = || {
        let items = latest_queue_items(&harness);
        items.len() == 1 && items[0].now && !items[0].handed_over
    };
    assert!(wait_for(waits, WAIT), "the words are shown as waiting");
    gate.open();
    assert!(
        wait_for(|| harness.finished().len() == 2, WAIT),
        "both are answered: {:?}",
        harness.finished()
    );
    let answers: Vec<String> = harness
        .finished()
        .iter()
        .map(|end| {
            assert_eq!(end.status, MessageStatus::Complete);
            harness.delta_text(&end.message_id)
        })
        .collect();
    assert_eq!(answers, ["first", "second"]);
    harness.shutdown();
}

#[test]
fn orchestrator_pure_pipelines_roles_and_autofix() {
    assert_pipeline_stages();
    assert_role_dispatch();
    assert_autofix_and_planner();
}

fn assert_pipeline_stages() {
    // All four pipeline stage sequences.
    assert_eq!(
        steps(OrchestratorPipeline::ExecutorReview, true),
        [Stage::Execute, Stage::Review]
    );
    assert_eq!(
        steps(OrchestratorPipeline::PlannerExecutor, true),
        [Stage::Plan, Stage::Execute]
    );
    assert_eq!(
        steps(OrchestratorPipeline::PlannerExecutorReviewer, true),
        [Stage::Plan, Stage::Execute, Stage::Review]
    );
    assert_eq!(
        steps(OrchestratorPipeline::Sectioned, true),
        [Stage::Plan, Stage::Execute, Stage::Merge]
    );
    // Plan Approval inserted only with auto_run off and a Plan stage.
    assert!(pauses_for_approval(
        OrchestratorPipeline::PlannerExecutor,
        false
    ));
    assert!(!pauses_for_approval(
        OrchestratorPipeline::ExecutorReview,
        false
    ));
    // Read-only drops Merge (nothing to merge).
    assert_eq!(
        steps_for(OrchestratorPipeline::Sectioned, true, true),
        [Stage::Plan, Stage::Execute]
    );
}

fn assert_role_dispatch() {
    // Every picker candidate dispatches: harness slugs to harnesses, every
    // API provider (incl. keyless local-gguf) to the API tool loop.
    assert_eq!(ModelRef::new("custom", "m").dispatch(), Dispatch::Api);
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

    // Role routing honors explicit slugs per role; routing off = active model.
    let active = ModelRef::new("custom", "active-m");
    let mut settings = SectionedSettings {
        role_routing: true,
        planner: Some("custom::plan-m".to_owned()),
        executor: Some("bare-exec".to_owned()),
        reviewer: Some("anthropic::rev-m".to_owned()),
        fixer: Some("openai::fix-m".to_owned()),
        ..Default::default()
    };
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
    assert_eq!(resolve_role(&settings, Role::Fixer, &active).model, "fix-m");
    settings.role_routing = false;
    assert_eq!(resolve_role(&settings, Role::Planner, &active), active);

    // Quota fallback resolution.
    settings.quota_fallback = Some("custom::fallback-m".to_owned());
    let current = ModelRef::new("custom", "primary");
    assert_eq!(
        resolve_quota_fallback(&settings, &current, false),
        Some(ModelRef::new("custom", "fallback-m"))
    );
    assert!(
        resolve_quota_fallback(&settings, &current, true).is_none(),
        "one-shot only"
    );
    let same = ModelRef::new("custom", "fallback-m");
    assert!(
        resolve_quota_fallback(&settings, &same, false).is_none(),
        "never to itself"
    );
    assert!(is_quota_error("HTTP 429 Too Many Requests"));
    assert!(is_quota_error("resource_exhausted: quota"));
    assert!(!is_quota_error("HTTP 500 internal"));
}

fn assert_autofix_and_planner() {
    use mesa_daemon::sectioned::dependency_waves;

    // Auto-fix cycle arithmetic stops at the cap.
    let pass = parse_verdict(r#"{"pass":true,"issues":[]}"#);
    assert!(pass.is_pass());
    let fail = parse_verdict("Verdict: FAIL — broken auth");
    assert!(!fail.is_pass() && !fail.issues().is_empty());
    // An empty reviewer answer is incomplete: it never reaches the Fixer.
    let silent = parse_verdict("");
    assert_eq!(next_after_review(&silent, 0, 2), Stage::Done);
    assert_eq!(next_after_review(&pass, 0, 2), Stage::Done);
    assert_eq!(next_after_review(&fail, 0, 2), Stage::Fix);
    assert_eq!(next_after_review(&fail, 1, 2), Stage::Fix);
    assert_eq!(
        next_after_review(&fail, 2, 2),
        Stage::Done,
        "max cycles stop"
    );
    assert_eq!(next_after_review(&fail, 0, 0), Stage::Done, "auto-fix off");
    let mut autofix = SectionedSettings::default();
    assert_eq!(effective_max_cycles(&autofix), 0);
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
    assert_eq!(waves.len(), 2);
    assert_eq!(waves[0], ["s1"]);
    assert_eq!(waves[1], ["s2"]);
    assert!(
        parse_planner_sections("not json", 6).is_none(),
        "bullet fallback handles junk"
    );
}

#[cfg(unix)]
#[test]
fn read_only_toolset_refuses_mutation_with_zero_diff() {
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
        "write_file",
        json!({ "path": "evil.txt", "content": "x" }),
    );
    let result =
        mesa_daemon::provider::execute_builtin(&call, &ToolSet::read_only(), Some(&workspace));
    assert!(result.is_error, "{}", result.content);
    assert!(result.content.contains("read-only"), "{}", result.content);
    assert!(
        !project.join("evil.txt").exists(),
        "0-byte diff: nothing written"
    );
}

fn section_settings(
    pipeline: OrchestratorPipeline,
    executor: Option<&str>,
    reviewer: Option<&str>,
) -> SectionedSettings {
    SectionedSettings {
        enabled: true,
        auto_run: true,
        role_routing: true,
        pipeline,
        executor: executor.map(str::to_owned),
        reviewer: reviewer.map(str::to_owned),
        ..Default::default()
    }
}

fn latest_section_run(harness: &Harness) -> Option<mesa_proto::SectionedRunSummary> {
    harness
        .bodies()
        .into_iter()
        .rev()
        .find_map(|body| match body {
            DaemonBody::SectionedRunUpdated(run) => Some(run),
            _ => None,
        })
}

fn wait_section_run(
    harness: &Harness,
    status: SectionedRunStatus,
) -> Option<mesa_proto::SectionedRunSummary> {
    let mut found = None;
    let _ = wait_for(
        || {
            found = harness
                .bodies()
                .into_iter()
                .rev()
                .find_map(|body| match body {
                    DaemonBody::SectionedRunUpdated(run) if run.status == status => Some(run),
                    _ => None,
                });
            found.is_some()
        },
        WAIT,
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
    let run = wait_section_run(&harness, SectionedRunStatus::Completed)
        .expect("Executor+Review run completes on API roles");
    assert!(
        run.sections
            .iter()
            .any(|s| s.output.contains("executor-output")),
        "executor output recorded: {:?}",
        run.sections
            .iter()
            .map(|s| s.title.clone())
            .collect::<Vec<_>>()
    );
    let models: Vec<String> = mock
        .bodies_json_to("/v1/chat/completions")
        .iter()
        .filter_map(|b| b["model"].as_str().map(str::to_owned))
        .collect();
    assert!(
        models.iter().any(|m| m == "exec-model"),
        "executor role honored: {models:?}"
    );
    assert!(
        models.iter().any(|m| m == "rev-model"),
        "reviewer role honored: {models:?}"
    );
    harness.shutdown();
}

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
    let _ = run;
    let requests = mock.requests_to("/v1/chat/completions");
    assert!(
        requests
            .iter()
            .any(|r| r.body_text().contains("Fix exactly the blocking")),
        "fixer stage ran with fixer prompt"
    );
    assert_eq!(
        reviewer_calls.load(Ordering::SeqCst),
        2,
        "review -> fix -> re-review"
    );
    harness.shutdown();
}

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
    let run = wait_section_run(&harness, SectionedRunStatus::Completed)
        .expect("quota fallback run completes");
    assert!(
        run.sections
            .iter()
            .any(|s| s.output.contains("fallback-output")),
        "fallback model produced the section output"
    );
    let models: Vec<String> = mock
        .bodies_json_to("/v1/chat/completions")
        .iter()
        .filter_map(|b| b["model"].as_str().map(str::to_owned))
        .collect();
    assert!(
        models.iter().any(|m| m == "fallback-model"),
        "fallback dispatched: {models:?}"
    );
    harness.shutdown();
}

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
        model_id: "m".to_owned(),
        section_count: 1,
    });
    assert!(
        mock.wait_for_requests(1, WAIT),
        "executor stage in flight (gated)"
    );
    let run_id = latest_section_run(&harness).expect("run row").id;
    harness.send(ClientBody::CancelSectionedRun { run_id });
    assert!(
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
    // Divergent edits to the same line on a section branch vs main.
    assert!(run_git(&repo, &["checkout", "-qb", "mesa-sec-x"]), "branch");
    fs::write(repo.join("code.rs"), "section edit\nline-two\n").expect("edit");
    assert!(
        run_git(&repo, &["commit", "-qam", "section edit"]),
        "section commit"
    );
    assert!(run_git(&repo, &["checkout", "-q", "main"]), "main");
    fs::write(repo.join("code.rs"), "main edit\nline-two\n").expect("edit");
    assert!(
        run_git(&repo, &["commit", "-qam", "main edit"]),
        "main commit"
    );
    let ctx = GitContext::new(direct_shell(), dir.path().to_path_buf());
    let dummy = dir.path().join("wt-unused");
    let outcome =
        merge_section_branch(&ctx, &repo, &dummy, "mesa-sec-x", "Task X").expect("merge attempted");
    let MergeOutcome::Conflict { files, hunks } = outcome else {
        panic!("expected conflict, got {outcome:?}");
    };
    assert!(
        files.iter().any(|f| f == "code.rs"),
        "conflicted files: {files:?}"
    );
    let prompt = resolver_prompt("mesa-sec-x", &files, &hunks);
    assert!(prompt.contains("[mesa-resolver]"), "{prompt}");
    assert!(
        prompt.contains("mesa-sec-x") && prompt.contains("code.rs"),
        "{prompt}"
    );
    // The daemon accepts the ai-strategy frame shape without panicking.
    let mut harness = Harness::start("conflict_frame.sqlite3");
    harness.attach();
    harness.send(ClientBody::ResolveSectionConflict {
        run_id: "missing-run".to_owned(),
        section_id: "missing-section".to_owned(),
        strategy: "ai".to_owned(),
    });
    // RequestSnapshot emits StateSnapshot (CLI runs), not an AppSnapshot;
    // a fresh attach is what publishes authoritative app state.
    harness.attach();
    assert!(
        harness.wait_snapshot_where(|_| true).is_some(),
        "daemon alive after ai-resolve frame"
    );
    harness.shutdown();
}

fn latest_table_run(harness: &Harness) -> Option<mesa_proto::TableRunSummary> {
    harness
        .bodies()
        .into_iter()
        .rev()
        .find_map(|body| match body {
            DaemonBody::TableRunUpdated(run) => Some(run),
            _ => None,
        })
}

#[test]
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
    );
    let run = latest_table_run(&harness).expect("run");
    assert_eq!(run.seats.len(), 5);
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
    harness.send(ClientBody::TableHandoff(TableHandoff {
        run_id: run.id.clone(),
        target: TableHandoffTarget::Chat,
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
            cross_critique: false,
        },
    });
    assert!(
        mock.wait_for_requests(2, WAIT),
        "both seats in flight (gated)"
    );
    let run_id = latest_table_run(&harness).expect("run row").id;
    harness.send(ClientBody::CancelTableRun { run_id });
    assert!(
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
    let db_path = dir.path().join("recover.sqlite3");
    {
        let mut store = SqliteStore::open(&db_path).expect("seed store");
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
        let mut live_table = seeded_table_run();
        live_table.id = "tbl-live".to_owned();
        live_table.session_id = "s-rec".to_owned();
        live_table.status = TableRunStatus::Running;
        store
            .upsert_table_run(&live_table, 42)
            .expect("live table run");
        let mut done_table = seeded_table_run();
        done_table.id = "tbl-done".to_owned();
        done_table.session_id = "s-rec".to_owned();
        store
            .upsert_table_run(&done_table, 42)
            .expect("done table run");
    }
    let mut harness = Harness::start_at(dir, db_path);
    harness.attach();
    harness.send(ClientBody::SelectSession {
        session_id: "s-rec".to_owned(),
    });
    let snapshot = harness
        .wait_snapshot_where(|s| {
            s.sectioned_runs.iter().any(|r| r.id == "run-live")
                && s.table_runs.iter().any(|r| r.id == "tbl-live")
        })
        .expect("runs replayed after recovery");
    let sectioned = snapshot
        .sectioned_runs
        .iter()
        .find(|r| r.id == "run-live")
        .expect("run");
    assert_eq!(
        sectioned.status,
        SectionedRunStatus::Failed,
        "running sectioned run recovered as Failed"
    );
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
    harness.shutdown();
}

// ---------------------------------------------------------------------------
// Group 5: mesa-pilot & persistent shell (MockRish via with_runner)
// ---------------------------------------------------------------------------

fn pilot_service_at(dir: &Path, mock: Arc<MockRish>) -> Arc<PilotService> {
    let runner: Arc<dyn mesa_daemon::pilot::rish::RishRunner> = mock;
    Arc::new(PilotService::with_runner(dir, DEFAULT_APP_ID, runner))
}

async fn pilot_line(server: &PilotServer, request: &str) -> Value {
    let text = server
        .handle_line(request)
        .await
        .expect("request gets a response");
    serde_json::from_str(&text).expect("response is JSON")
}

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
        let wrapped = wrap_command("echo hi", &marker, 20, false);
        assert!(wrapped.contains(&marker));
        let stream = format!("payload\n{marker}:0\noops\n\n{marker}\n").into_bytes();
        let output = split_output(&stream, &marker).expect("splits");
        assert_eq!(output.stdout, b"payload");
        assert_eq!(output.stderr, "oops");
        assert_eq!(output.code, 0);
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
    stream.extend_from_slice(format!("\n{marker}:7\n\n\n{marker}\n").as_bytes());
    let output = split_output(&stream, &marker).expect("splits 1MiB");
    assert_eq!(output.stdout, pattern);
    assert_eq!(output.code, 7);
}

#[tokio::test]
async fn pilot_fast_stage_server_transfers_and_verifies() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let bytes: Vec<u8> = (0..256 * 1024).map(|i| ((i * 7) % 256) as u8).collect();
    let server = StageServer::bind()
        .await
        .expect("stage server binds loopback");
    assert!(
        stage_download_command("tok", 9999, "/data/local/tmp/mesa-pilot-install.apk")
            .contains("nc 127.0.0.1 9999")
    );
    let port = server.port();
    let token = server.token().to_owned();
    let seen = Arc::new(AtomicUsize::new(0));
    let progress_seen = seen.clone();
    let progress: Arc<dyn Fn(u64, u64) + Send + Sync> =
        Arc::new(move |sent, _total| progress_seen.store(sent as usize, Ordering::SeqCst));
    let stage_cancel = CancellationToken::new();
    let stage_progress = progress.clone();
    let stage_bytes = bytes.clone();
    let served = tokio::spawn(async move {
        server
            .serve_once(
                stage_bytes,
                Duration::from_secs(5),
                &stage_cancel,
                &stage_progress,
            )
            .await
    });
    // Wrong token first: dropped, server keeps waiting for the real peer.
    let mut wrong = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .expect("connect");
    wrong.write_all(b"wrong-token\n").await.expect("write");
    drop(wrong);
    let mut client = tokio::net::TcpStream::connect(format!("127.0.0.1:{port}"))
        .await
        .expect("connect");
    client
        .write_all(format!("{token}\n").as_bytes())
        .await
        .expect("token");
    let mut received = Vec::new();
    client.read_to_end(&mut received).await.expect("read");
    let sent = served.await.expect("serve task").expect("serve completes");
    assert_eq!(received, bytes);
    assert_eq!(sent as usize, bytes.len());
    assert_eq!(
        seen.load(Ordering::SeqCst),
        bytes.len(),
        "progress ticks reached total"
    );
    assert_eq!(sha256_hex(&received), sha256_hex(&bytes));
    let verify_line = format!(
        "{}\n{}  /data/local/tmp/mesa-pilot-install.apk\n",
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
    // A conflicting package is installed: `pm install` fails with a signature
    // mismatch until the replace path runs `pm uninstall`, after which it
    // succeeds. This drives the real retry (detect → uninstall → re-stage →
    // reinstall) rather than flipping a flag between the two RPCs.
    let conflicting = Arc::new(AtomicBool::new(true));
    let still_conflicting = conflicting.clone();
    let mock = Arc::new(MockRish::new(move |cmd| {
        if cmd.contains("pm uninstall") {
            still_conflicting.store(false, Ordering::SeqCst);
            MockOutcome::ok("Success\n")
        } else if cmd.contains("pm install") {
            if still_conflicting.load(Ordering::SeqCst) {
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
    )
    .await;
    assert_eq!(failed["result"]["isError"], true);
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
    assert!(!mock.calls().iter().any(|c| c.contains("pm uninstall")));

    let replaced = pilot_line(
        &server,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"install_apk","arguments":{
                "path":"/workspace/app.apk","replace_on_signature_mismatch":true}}}"#,
    )
    .await;
    assert_eq!(replaced["result"]["isError"], false, "{replaced}");
    let text = replaced["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("replaced com.example.app"), "{text}");
    assert!(text.contains("versionName=9.8.7"), "{text}");
    assert!(
        mock.calls().iter().any(|c| c.contains("pm uninstall")),
        "conflicting package uninstalled"
    );
    // Three stdin stages total: the first RPC's attempt, then the second RPC's
    // initial (signature-mismatch) attempt and its post-uninstall retry.
    let stdin_calls = mock.stdin_calls();
    assert_eq!(stdin_calls.len(), 3, "bytes re-staged for the retry");
    assert_eq!(
        stdin_calls.last().expect("retry stage").1,
        b"fake-apk-bytes".to_vec()
    );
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
        "warm-up publishes Connected status (Section 1 fix)"
    );
    service.set_app_id("com.thamir.mesa.dev");
    assert_eq!(
        mock.reset_count(),
        1,
        "app-id change recycles the persistent shell"
    );

    let call = service.begin_call();
    let result = service
        .run_with_timeout(&call, "sleep 99", Duration::from_millis(60))
        .await;
    assert!(result.is_err(), "per-call timeout fires: {result:?}");

    let returned = service
        .return_to_mesa(Duration::from_secs(2))
        .await
        .expect("priority return runs");
    let _ = returned;
    assert!(
        mock.calls()
            .iter()
            .any(|c| c == &apps::return_to_mesa_command("com.thamir.mesa.dev")),
        "return command issued after timeout: {:?}",
        mock.calls()
    );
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
    let call = service.begin_call();
    let dump = "timeout 6 uiautomator dump /data/local/tmp/window_dump.xml";
    assert!(
        service
            .run_with_timeout(&call, dump, Duration::from_millis(60))
            .await
            .is_err(),
        "hung dump times out"
    );
    fast.store(true, Ordering::SeqCst);
    let recovered = service
        .run_with_timeout(&call, dump, Duration::from_secs(2))
        .await
        .expect("recycled bridge answers again");
    assert!(recovered.stdout_text().contains("hierarchy"));
}

#[tokio::test]
async fn pilot_watch_logs_single_multi_and_zero_pid() {
    use mesa_daemon::pilot::apps::watch_logs_command;
    // Builder shapes for all three pid cases (Section 2 fix).
    let single = watch_logs_command("com.example.app", &[111], 50);
    assert!(
        single.contains("--pid=111") && single.contains("-b crash"),
        "{single}"
    );
    let multi = watch_logs_command("com.example.app", &[111, 222], 50);
    assert!(
        multi.contains("--- pid 111 ---") && multi.contains("--pid=222"),
        "{multi}"
    );
    let zero = watch_logs_command("com.example.app", &[], 50);
    assert!(
        zero.contains("not running") && zero.contains("-b crash"),
        "{zero}"
    );
    for cmd in [&single, &multi, &zero] {
        assert!(
            !cmd.contains("2>/dev/null"),
            "errors never suppressed: {cmd}"
        );
    }

    let dir = tempfile::tempdir().expect("tempdir");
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
    )
    .await;
    assert_eq!(response["result"]["isError"], false, "{response}");
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("main-log-line"), "{text}");
    let calls = mock.calls();
    assert!(calls[0].contains("pidof"), "{calls:?}");
    assert!(
        calls[1].contains("--pid=111") && calls[1].contains("--pid=222"),
        "{calls:?}"
    );

    // Zero pids (app already crashed): crash buffer + package filter path.
    let dir2 = tempfile::tempdir().expect("tempdir");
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
    .await;
    assert_eq!(response2["result"]["isError"], false, "{response2}");
    let calls2 = mock2.calls();
    assert!(
        calls2[1].contains("not running") && calls2[1].contains("-b crash"),
        "{calls2:?}"
    );
    let text2 = response2["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text2.contains("crash-buffer-line"), "{text2}");
}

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
    )
    .await;
    assert_eq!(response["result"]["isError"], false, "{response}");
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("frames kept"), "{text}");
    let calls = mock.calls();
    let screencaps: Vec<usize> = calls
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
        ]
    });
    let ranked = rank_artifact_ids(&artifacts, Some("*arm64*.apk"));
    assert_eq!(
        ranked,
        [14, 15],
        "expired + non-APK artifacts skipped, APKs first"
    );
    let release = json!({
        "assets": [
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
        "com.android.settings",
        "android",
    ] {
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
    }
    assert!(apps::uninstall_command("com.example.app")
        .expect("allowed")
        .contains("pm uninstall"));
    assert!(
        apps::uninstall_command("com.thamir.mesafoo").is_ok(),
        "prefix string is not the package"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let mock = Arc::new(MockRish::responding(|_| RishOutput::default()));
    let service = pilot_service_at(dir.path(), mock.clone());
    let server = PilotServer::new(service);
    let response = pilot_line(
        &server,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"uninstall_app","arguments":{"package":"com.thamir.mesa.dev"}}}"#,
    )
    .await;
    assert_eq!(response["result"]["isError"], true);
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
}

// ---------------------------------------------------------------------------
// Group 6: files, local GGUF, Skills Hub, MCP & updater
// ---------------------------------------------------------------------------

#[test]
fn files_safe_join_fuzz_and_stale_mtime_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("proj");
    fs::create_dir_all(root.join("src")).expect("seed tree");
    fs::write(root.join("src/main.rs"), "fn main() {}\n").expect("seed file");
    let canon = root.canonicalize().expect("canon");
    assert_eq!(
        safe_join(&root, "src/main.rs").expect("inside"),
        canon.join("src/main.rs")
    );
    assert_eq!(safe_join(&root, "").expect("root"), canon);
    assert_eq!(
        safe_join(&root, "new/deep/file.txt").expect("uncreated nested"),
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
        fs::create_dir_all(&outside).expect("outside dir");
        fs::write(outside.join("secret.txt"), "secret").expect("secret");
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("escape symlink");
        assert!(
            safe_join(&root, "link/secret.txt").is_err(),
            "symlink escape refused"
        );
        assert!(
            safe_join(&root, "link").is_err(),
            "symlink dir itself refused"
        );
        fs::create_dir_all(root.join("real")).expect("real dir");
        fs::write(root.join("real/file.txt"), "real").expect("real file");
        std::os::unix::fs::symlink(root.join("real"), root.join("alias")).expect("inside symlink");
        assert_eq!(
            safe_join(&root, "alias/file.txt").expect("inside symlink ok"),
            canon.join("real/file.txt")
        );
    }
    // Stale-fingerprint optimistic-concurrency writes.
    let created = tree_write_file("p1", &root, "note.txt", "v1", 0, "", 0).expect("create");
    let opened_mtime = created.mtime_ns;
    let opened_hash = created.content_sha256.clone();
    let opened_size = created.size_bytes;
    assert!(opened_mtime > 0);
    assert_eq!(opened_hash.len(), 64, "create returns the content hash");
    // External edit with distinct content/length. It may land inside the
    // same coarse timestamp tick as the create, so detection must come
    // from the fingerprint, not the mtime alone.
    fs::write(root.join("note.txt"), "v2-external-longer").expect("external edit");
    let stale = tree_write_file(
        "p1",
        &root,
        "note.txt",
        "v3-stale",
        opened_mtime,
        &opened_hash,
        opened_size,
    );
    assert!(stale.is_err(), "stale write refused");
    assert_eq!(
        fs::read_to_string(root.join("note.txt")).expect("content"),
        "v2-external-longer",
        "stale write left the file untouched"
    );
    // Reloading captures the external fingerprint; saving against it lands.
    let fresh = tree_read_file("p1", &root, "note.txt").expect("re-read");
    let saved = tree_write_file(
        "p1",
        &root,
        "note.txt",
        "v3",
        fresh.mtime_ns,
        &fresh.content_sha256,
        fresh.size_bytes,
    )
    .expect("fresh write");
    assert_eq!(saved.content, "v3");
    assert_eq!(saved.content_sha256.len(), 64);
    // New file with a nonzero expectation is refused; nested create works.
    assert!(tree_write_file("p1", &root, "ghost.txt", "x", 123, "", 0).is_err());
    assert!(tree_write_file("p1", &root, "deep/nested/new.txt", "made", 0, "", 0).is_ok());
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
    assert_eq!(resume_offset(0, 100), 0);
    assert_eq!(resume_offset(40, 100), 40, "partial resumes");
    assert_eq!(resume_offset(40, 0), 40, "unknown total still resumes");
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
    assert_eq!(range_header(0), None);
    assert_eq!(range_header(40).as_deref(), Some("bytes=40-"));
}

#[test]
fn local_llm_stderr_tail_utf8_boundaries() {
    // The trimmer contract behind spawn_stderr_drain's multibyte fix:
    // tails never split a char, even mid-emoji.
    let crabs = "🦀".repeat(100);
    let tail = mesa_core::tail_on_char_boundary(&crabs, 10);
    assert!(
        tail.len() <= 10 && !tail.is_empty(),
        "tail {tail:?} len {}",
        tail.len()
    );
    assert!(crabs.ends_with(tail));
    let mixed = "prefix wörld ünïcode tail-end";
    let tail = mesa_core::tail_on_char_boundary(mixed, 8);
    assert!(mixed.ends_with(tail) && tail.len() <= 8, "{tail:?}");
    let short = mesa_core::tail_on_char_boundary("short", 100);
    assert_eq!(short, "short");
    // models.rs import/sanitize helpers exercise the same guarded names.
    assert_eq!(
        mesa_daemon::local_llm::models::sanitize_model_name("tiny.gguf").as_deref(),
        Some("tiny.gguf")
    );
    let stripped = mesa_daemon::local_llm::models::sanitize_model_name("../evil.gguf");
    assert_eq!(stripped.as_deref(), Some("evil.gguf"));
    assert_eq!(
        mesa_daemon::local_llm::models::sanitize_model_name("notes.txt"),
        None
    );
}

#[tokio::test]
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
    });
    // URL normalization: repo root, tree subdir, raw direct.
    let root_target = normalize_url("o/r").expect("owner/repo");
    assert!(
        root_target.api_url.contains("/repos/o/r/contents"),
        "{}",
        root_target.api_url
    );
    let tree_target =
        normalize_url("https://github.com/o/r/tree/main/skills/demo").expect("tree url");
    assert!(
        tree_target.api_url.contains("/contents/skills/demo"),
        "{}",
        tree_target.api_url
    );
    assert_eq!(tree_target.subdir, "skills/demo");
    // PAT goes only to api.github.com targets, never to raw hosts.
    let api_request = import_request(&root_target, Some("pat-secret"));
    assert_eq!(
        api_request.authorization.as_deref(),
        Some("Bearer pat-secret")
    );
    assert!(api_request.uses_api);
    let raw_target =
        normalize_url("https://raw.githubusercontent.com/o/r/main/SKILL.md").expect("raw");
    let raw_request = import_request(&raw_target, Some("pat-secret"));
    assert_eq!(raw_request.authorization, None, "no PAT to raw hosts");
    assert!(
        !raw_request.url.contains("pat-secret"),
        "token never in a URL"
    );

    // Caller traversal against the mock: listing array -> SKILL.md entry ->
    // base64 file body -> parsed + installed skill.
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
    assert_eq!(entries.len(), 3);
    let picked = pick_listing_entry(&entries).expect("SKILL.md picked over dir");
    assert_eq!(picked.name, "SKILL.md");
    let file_path = picked
        .url
        .strip_prefix("https://api.github.com")
        .expect("api url path");
    let file_text = client
        .get(mock.url(file_path))
        .send()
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
    assert_eq!(parsed.name, "Demo Skill");
    let dir = tempfile::tempdir().expect("tempdir");
    let store = SkillStore::new(dir.path().join("skills"));
    store
        .install("demo-skill", &parsed, &picked.url)
        .expect("install");
    let detail = store.detail("demo-skill").expect("detail");
    assert!(detail.raw_markdown.contains("Demo Skill"));
    assert!(detail.raw_markdown.contains("body text"));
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
        // A Direct launcher ignores `exec.script`, so spawn the fake server
        // itself; `probe_stdio` writes the handshake to its stdin.
        launcher: Some(ShellLauncher::Direct {
            program: script.clone(),
            args: Vec::new(),
        }),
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
        ]
    }])
    .to_string();
    mock.route(
        "/releases/latest",
        MockResponse::json(404, r#"{"message":"Not Found"}"#),
    );
    mock.route("/releases", MockResponse::json(200, &list_body));
    mock.route("/sums", MockResponse::text(200, &sums));
    mock.route("/asset/1", MockResponse::new(200, apk_bytes.clone()));

    let client = build_update_client();
    let found = fetch_release(&client, mock.base_url(), Some("pat"), false)
        .await
        .expect("lookup");
    let ReleaseLookup::Found(info) = &found else {
        panic!("expected Found after latest-404 fallback, got {found:?}");
    };
    assert_eq!(info.tag, "v9.9.9");
    assert_eq!(info.version_code, Some(999));
    assert!(info.has_apk(false));
    assert_eq!(info.apk_name(false), "mesa-arm64.apk");

    let sums_text = fetch_sums(&client, &mock.url("/sums"), None)
        .await
        .expect("sums");
    assert_eq!(
        mesa_daemon::update::parse_sha256sums(&sums_text, "mesa-arm64.apk").as_deref(),
        Some(sha256_hex(&apk_bytes).as_str())
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let dest = dir.path().join("mesa-arm64.apk");
    download_apk(&client, &mock.url("/asset/1"), None, &dest, |_, _| {})
        .await
        .expect("download");
    assert_eq!(fs::read(&dest).expect("downloaded"), apk_bytes);
    verify(&dest, &sha256_hex(&apk_bytes))
        .await
        .expect("checksum verifies");

    let tampered = dir.path().join("tampered.apk");
    fs::write(&tampered, b"evil-bytes").expect("tampered seed");
    assert!(verify(&tampered, &sha256_hex(&apk_bytes)).await.is_err());
    assert!(!tampered.exists(), "tampered download deleted");

    // Empty repo shape: both endpoints 404 -> NoReleases (via list 404 -> error
    // is surfaced by fetch_release_list status mapping; accept either the
    // typed empty result or a clean error, never a panic or wrong release).
    let empty = MockHttp::new();
    empty.route("/releases/latest", MockResponse::json(404, "{}"));
    empty.route("/releases", MockResponse::json(200, "[]"));
    let lookup = fetch_release(&client, empty.base_url(), None, false)
        .await
        .expect("lookup");
    assert_eq!(lookup, ReleaseLookup::NoReleases);
}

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
    assert!(response.status().is_success());
    assert_eq!(response.text().await.expect("body"), "apk-bytes");
    let api_requests = api.requests_to("/asset");
    assert_eq!(
        api_requests[0].header("authorization"),
        Some("Bearer secret-token")
    );
    let signed_requests = signed.requests_to("/signed");
    assert_eq!(signed_requests.len(), 1);
    assert_eq!(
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
