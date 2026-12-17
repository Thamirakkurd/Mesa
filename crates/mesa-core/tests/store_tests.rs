use mesa_core::{
    now_ms, tail_on_char_boundary, ConversationStore, HarnessPrefRow, RunStatus, SessionSummary,
    SqliteStore, Store, StoreError, Transition, SCHEMA_VERSION,
};

fn transition(run_id: u64, to: RunStatus) -> Transition {
    Transition {
        run_id,
        to,
        at_ms: now_ms(),
    }
}

#[test]
fn push_delta_buffers_without_writing() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.push_delta(1, "hello ");
    store.push_delta(1, "world");
    assert_eq!(store.pending_len(), 2);
    assert!(store.debug_event_kinds(1).unwrap().is_empty());
}

#[test]
fn has_pending_deltas_tracks_push_flush_and_commit() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    assert!(!store.has_pending_deltas());
    store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap();
    store.push_delta(1, "hello ");
    assert!(store.has_pending_deltas());
    store.push_delta(1, "world");
    assert!(store.has_pending_deltas());
    assert_eq!(store.flush_deltas().unwrap(), 2);
    assert!(!store.has_pending_deltas());
    // A terminal transition flushes its deltas too, clearing the flag.
    store.push_delta(1, "tail");
    assert!(store.has_pending_deltas());
    store
        .commit_transition(&transition(1, RunStatus::Completed))
        .unwrap();
    assert!(!store.has_pending_deltas());
}

#[test]
fn flush_deltas_writes_and_clears() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap();
    store.push_delta(1, "a");
    store.push_delta(1, "b");
    assert_eq!(store.flush_deltas().unwrap(), 2);
    assert_eq!(store.pending_len(), 0);
    assert_eq!(
        store.debug_event_kinds(1).unwrap(),
        vec!["transition", "delta", "delta"]
    );
}

#[test]
fn commit_transition_preserves_delta_order() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap();
    store.push_delta(1, "first");
    store.push_delta(1, "second");
    store
        .commit_transition(&transition(1, RunStatus::Completed))
        .unwrap();
    assert_eq!(store.pending_len(), 0);
    assert_eq!(
        store.debug_event_kinds(1).unwrap(),
        vec!["transition", "delta", "delta", "transition"]
    );
}

#[test]
fn invalid_transition_keeps_pending_and_writes_nothing() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap();
    store
        .commit_transition(&transition(1, RunStatus::Completed))
        .unwrap();
    store.push_delta(1, "late");
    let err = store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap_err();
    assert!(matches!(err, StoreError::InvalidTransition { .. }));
    assert_eq!(store.pending_len(), 1);
    assert_eq!(
        store.debug_event_kinds(1).unwrap(),
        vec!["transition", "transition"]
    );
}

#[test]
fn foreign_key_failure_rolls_back_and_retains_pending() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.push_delta(1, "for run 1");
    store.push_delta(99, "orphan");
    let err = store
        .commit_transition(&transition(1, RunStatus::Running))
        .unwrap_err();
    assert!(matches!(err, StoreError::Sqlite(_)));
    assert_eq!(store.pending_len(), 2);
    assert!(store.debug_event_kinds(1).unwrap().is_empty());
    assert!(store.debug_event_kinds(99).unwrap().is_empty());
}

#[test]
fn crash_recovery_marks_running_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mesa.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        store
            .commit_transition(&transition(7, RunStatus::Running))
            .unwrap();
        store.push_delta(7, "flushed ");
        store.flush_deltas().unwrap();
        store.push_delta(7, "lost on crash");
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.mark_stale_running_interrupted().unwrap(), 1);
    let snapshot = store.load_snapshot().unwrap();
    assert_eq!(snapshot.runs.len(), 1);
    assert_eq!(snapshot.runs[0].run_id, 7);
    assert_eq!(snapshot.runs[0].status, RunStatus::Interrupted);
    assert_eq!(snapshot.runs[0].text, "flushed ");
}

#[test]
fn snapshot_includes_unflushed_pending_text() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .commit_transition(&transition(3, RunStatus::Running))
        .unwrap();
    store.push_delta(3, "persisted ");
    store.flush_deltas().unwrap();
    store.push_delta(3, "pending");
    let snapshot = store.load_snapshot().unwrap();
    assert_eq!(snapshot.runs[0].text, "persisted pending");
}

#[test]
fn tail_on_char_boundary_handles_multibyte() {
    assert_eq!(tail_on_char_boundary("héllo", 4), "llo");
    assert_eq!(tail_on_char_boundary("héllo", 5), "éllo");
    assert_eq!(tail_on_char_boundary("héllo", 99), "héllo");
    assert_eq!(tail_on_char_boundary("abc", 3), "abc");
}

fn sample_session() -> SessionSummary {
    let at = now_ms();
    SessionSummary {
        id: "ses-v5".to_owned(),
        title: "V5".to_owned(),
        provider_id: "cli-claude".to_owned(),
        model_id: "default".to_owned(),
        thinking_level: Default::default(),
        created_at_ms: at,
        updated_at_ms: at,
        project_id: None,
    }
}

#[test]
fn fresh_store_reaches_current_version() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 20);
}

#[test]
fn v4_upgrade_keeps_existing_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v4.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        store.create_session(&sample_session()).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("DROP TABLE harness_sessions; PRAGMA user_version=4;")
            .unwrap();
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(store.get_session("ses-v5").unwrap().is_some());
    store
        .set_harness_session("ses-v5", "claude", "cli-42", now_ms())
        .unwrap();
    assert_eq!(
        store
            .harness_session("ses-v5", "claude")
            .unwrap()
            .as_deref(),
        Some("cli-42")
    );
}

#[test]
fn deleting_session_cascades_harness_session() {
    let mut store = SqliteStore::open_in_memory().unwrap();
    store.create_session(&sample_session()).unwrap();
    store
        .set_harness_session("ses-v5", "claude", "cli-9", now_ms())
        .unwrap();
    assert!(store.harness_session("ses-v5", "claude").unwrap().is_some());
    assert!(store.delete_session("ses-v5").unwrap());
    assert!(store.harness_session("ses-v5", "claude").unwrap().is_none());
}

fn pref(harness: &str, mode: &str, model: &str) -> HarnessPrefRow {
    HarnessPrefRow {
        harness: harness.to_owned(),
        permission_mode: mode.to_owned(),
        model_override: model.to_owned(),
    }
}

#[test]
fn harness_prefs_round_trip_accept_edits_and_auto() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("prefs.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        assert!(store.harness_prefs().unwrap().is_empty());
        store
            .set_harness_pref(&pref("agy", "accept-edits", ""), now_ms())
            .unwrap();
        store
            .set_harness_pref(&pref("claude", "bypassPermissions", "opus"), now_ms())
            .unwrap();
    }
    {
        let mut store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.harness_prefs().unwrap(),
            vec![
                pref("agy", "accept-edits", ""),
                pref("claude", "bypassPermissions", "opus"),
            ]
        );
        store
            .set_harness_pref(&pref("agy", "auto", "gemini-3-pro"), now_ms())
            .unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store.harness_prefs().unwrap(),
        vec![
            pref("agy", "auto", "gemini-3-pro"),
            pref("claude", "bypassPermissions", "opus"),
        ]
    );
}

#[test]
fn sectioned_runs_and_sections_round_trip() {
    use mesa_proto::{SectionStatus, SectionSummary, SectionedRunStatus, SectionedRunSummary};

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("session-1", "Runs", 1))
        .unwrap();
    let run = SectionedRunSummary {
        id: "run-1".to_owned(),
        session_id: "session-1".to_owned(),
        prompt: "Investigate".to_owned(),
        status: SectionedRunStatus::Running,
        sections: Vec::new(),
        merged_output: String::new(),
        created_at_ms: now_ms(),
    };
    store.upsert_sectioned_run(&run, now_ms()).unwrap();
    let section = SectionSummary {
        id: "sec-1".to_owned(),
        run_id: run.id.clone(),
        session_id: run.session_id.clone(),
        title: "Review logs".to_owned(),
        status: SectionStatus::Completed,
        output: "clean".to_owned(),
        error: String::new(),
        provider_id: "cli-claude".to_owned(),
        model_id: "sonnet".to_owned(),
    };
    store.upsert_section(&section).unwrap();
    let rows = store.list_sectioned_runs("session-1").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, SectionedRunStatus::Running);
    assert_eq!(rows[0].sections.len(), 1);
    assert_eq!(rows[0].sections[0].status, SectionStatus::Completed);
    assert_eq!(rows[0].sections[0].output, "clean");
}

#[test]
fn interrupted_sectioned_runs_fail_on_recovery() {
    use mesa_proto::{SectionStatus, SectionSummary, SectionedRunStatus, SectionedRunSummary};

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("session-1", "Runs", 1))
        .unwrap();
    for (id, status) in [
        ("run-live", SectionedRunStatus::Running),
        ("run-waiting", SectionedRunStatus::AwaitingApproval),
        ("run-merging", SectionedRunStatus::Merging),
        ("run-done", SectionedRunStatus::Completed),
    ] {
        store
            .upsert_sectioned_run(
                &SectionedRunSummary {
                    id: id.to_owned(),
                    session_id: "session-1".to_owned(),
                    prompt: "Work".to_owned(),
                    status,
                    sections: Vec::new(),
                    merged_output: String::new(),
                    created_at_ms: now_ms(),
                },
                now_ms(),
            )
            .unwrap();
    }
    let section = |id: &str, run_id: &str, status: SectionStatus| SectionSummary {
        id: id.to_owned(),
        run_id: run_id.to_owned(),
        session_id: "session-1".to_owned(),
        title: "Step".to_owned(),
        status,
        output: String::new(),
        error: String::new(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-sonnet-4-5".to_owned(),
    };
    store
        .upsert_section(&section("sec-running", "run-live", SectionStatus::Running))
        .unwrap();
    store
        .upsert_section(&section(
            "sec-completed",
            "run-live",
            SectionStatus::Completed,
        ))
        .unwrap();
    store
        .upsert_section(&section("sec-done-run", "run-done", SectionStatus::Pending))
        .unwrap();

    assert_eq!(store.fail_interrupted_sectioned_runs().unwrap(), 3);

    let rows = store.list_sectioned_runs("session-1").unwrap();
    let status_of = |id: &str| {
        rows.iter()
            .find(|run| run.id == id)
            .map(|run| (run.status, &run.sections))
    };
    let (live_status, live_sections) = status_of("run-live").unwrap();
    assert_eq!(live_status, SectionedRunStatus::Failed);
    let running = live_sections
        .iter()
        .find(|row| row.id == "sec-running")
        .unwrap();
    assert_eq!(running.status, SectionStatus::Failed);
    assert_eq!(running.error, "Interrupted by restart");
    let completed = live_sections
        .iter()
        .find(|row| row.id == "sec-completed")
        .unwrap();
    assert_eq!(completed.status, SectionStatus::Completed);
    assert_eq!(
        status_of("run-waiting").unwrap().0,
        SectionedRunStatus::Failed
    );
    assert_eq!(
        status_of("run-merging").unwrap().0,
        SectionedRunStatus::Failed
    );
    let (done_status, done_sections) = status_of("run-done").unwrap();
    assert_eq!(done_status, SectionedRunStatus::Completed);
    assert_eq!(done_sections[0].status, SectionStatus::Pending);
    // Idempotent: a second recovery sweep finds nothing left mid-flight.
    assert_eq!(store.fail_interrupted_sectioned_runs().unwrap(), 0);
}

#[test]
fn interrupted_table_runs_fail_on_recovery() {
    use mesa_proto::{
        TableRunStatus, TableRunSummary, TableSeatRef, TableSeatStatus, TableSeatSummary,
    };

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("session-1", "Runs", 1))
        .unwrap();
    store
        .upsert_table_run(
            &TableRunSummary {
                id: "table-live".to_owned(),
                session_id: "session-1".to_owned(),
                prompt: "Discuss".to_owned(),
                chair: TableSeatRef {
                    provider_id: "anthropic".to_owned(),
                    model_id: "claude-sonnet-4-5".to_owned(),
                },
                read_only_ctx: true,
                cross_critique: false,
                status: TableRunStatus::CrossCritique,
                seats: Vec::new(),
                synthesis: String::new(),
                created_at_ms: now_ms(),
            },
            now_ms(),
        )
        .unwrap();
    store
        .upsert_table_seat(&TableSeatSummary {
            id: "seat-1".to_owned(),
            run_id: "table-live".to_owned(),
            session_id: "session-1".to_owned(),
            seat_index: 0,
            label: "Seat 1".to_owned(),
            provider_id: "anthropic".to_owned(),
            model_id: "claude-sonnet-4-5".to_owned(),
            round: 1,
            content: String::new(),
            error: String::new(),
            status: TableSeatStatus::Running,
        })
        .unwrap();

    assert_eq!(store.fail_interrupted_table_runs().unwrap(), 1);

    let rows = store.list_table_runs("session-1").unwrap();
    assert_eq!(rows[0].status, TableRunStatus::Failed);
    assert_eq!(rows[0].seats[0].status, TableSeatStatus::Failed);
    assert_eq!(rows[0].seats[0].error, "Interrupted by restart");
}

#[test]
fn orchestrator_settings_round_trip_new_fields() {
    use mesa_proto::{OrchestratorPipeline, SectionedSettings};

    for pipeline in OrchestratorPipeline::ALL {
        assert_eq!(OrchestratorPipeline::parse(pipeline.as_str()), pipeline);
    }
    assert_eq!(
        OrchestratorPipeline::parse("bogus"),
        OrchestratorPipeline::Sectioned
    );

    let mut store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(
        store.sectioned_settings().unwrap(),
        SectionedSettings::default()
    );
    let settings = SectionedSettings {
        pipeline: OrchestratorPipeline::PlannerExecutorReviewer,
        auto_fix: true,
        max_fix_cycles: 4,
        read_only: true,
        parallel_concurrency: 5,
        planner: Some("planner-x".to_owned()),
        executor: Some("executor-x".to_owned()),
        reviewer: Some("reviewer-x".to_owned()),
        fixer: Some("fixer-x".to_owned()),
        quota_fallback: Some("fallback-x".to_owned()),
        ..SectionedSettings::default()
    };
    store.set_sectioned_settings(&settings).unwrap();
    let loaded = store.sectioned_settings().unwrap();
    assert_eq!(
        loaded.pipeline,
        OrchestratorPipeline::PlannerExecutorReviewer
    );
    assert!(loaded.auto_fix);
    assert_eq!(loaded.max_fix_cycles, 4);
    assert!(loaded.read_only);
    assert_eq!(loaded.parallel_concurrency, 5);
    assert_eq!(loaded.concurrency, 5);
    assert_eq!(loaded.planner.as_deref(), Some("planner-x"));
    assert_eq!(loaded.executor.as_deref(), Some("executor-x"));
    assert_eq!(loaded.reviewer.as_deref(), Some("reviewer-x"));
    assert_eq!(loaded.fixer.as_deref(), Some("fixer-x"));
    assert_eq!(loaded.quota_fallback.as_deref(), Some("fallback-x"));
    assert_eq!(loaded.planner_model, "planner-x");
    assert_eq!(loaded.executor_model, "executor-x");
    assert_eq!(loaded.reviewer_model, "reviewer-x");
    assert_eq!(loaded.fallback_model, "fallback-x");
}

#[test]
fn orchestrator_settings_clamp_cycles_and_concurrency() {
    use mesa_proto::SectionedSettings;

    let mut store = SqliteStore::open_in_memory().unwrap();
    // A `0` canonical parallel value means "missing" (legacy payloads):
    // normalization falls back to legacy `concurrency` (the struct
    // default, 3) instead of clamping up to 1. Cycles still clamp 0 -> 1.
    for (given_parallel, given_cycles, want_parallel, want_cycles) in
        [(99_u32, 99_u32, 6_u32, 5_u32), (0, 0, 3, 1)]
    {
        let settings = SectionedSettings {
            parallel_concurrency: given_parallel,
            max_fix_cycles: given_cycles,
            ..SectionedSettings::default()
        };
        store.set_sectioned_settings(&settings).unwrap();
        let loaded = store.sectioned_settings().unwrap();
        assert_eq!(loaded.parallel_concurrency, want_parallel);
        assert_eq!(loaded.concurrency, want_parallel);
        assert_eq!(loaded.max_fix_cycles, want_cycles);
    }
}

#[test]
fn orchestrator_settings_old_payload_defaults_new_fields() {
    use mesa_proto::{OrchestratorPipeline, SectionedSettings};

    let old = r#"{
        "enabled": true,
        "concurrency": 4,
        "auto_run": true,
        "role_routing": true,
        "planner_model": "planner-x",
        "executor_model": "",
        "reviewer_model": "",
        "fallback_model": "fallback-x"
    }"#;
    let parsed: SectionedSettings = serde_json::from_str(old).unwrap();
    assert_eq!(parsed.pipeline, OrchestratorPipeline::Sectioned);
    assert!(!parsed.auto_fix);
    assert_eq!(parsed.max_fix_cycles, 2);
    assert!(!parsed.read_only);
    // Legacy mirrors round-trip, so a pre-V13 JSON payload keeps their raw
    // values until `normalized` promotes them into the canonical fields.
    assert_eq!(parsed.concurrency, 4);
    assert_eq!(parsed.planner_model, "planner-x");
    assert_eq!(parsed.parallel_concurrency, 0);
    assert_eq!(parsed.planner, None);
    let normalized = parsed.normalized();
    assert_eq!(normalized.parallel_concurrency, 4);
    assert_eq!(normalized.concurrency, 4);
    assert_eq!(normalized.planner.as_deref(), Some("planner-x"));
    assert_eq!(normalized.quota_fallback.as_deref(), Some("fallback-x"));
    assert_eq!(normalized.fixer, None);
}

#[test]
fn v12_database_migrates_to_v13_and_preserves_settings() {
    use mesa_proto::{OrchestratorPipeline, SectionedSettings};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v12.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        let settings = SectionedSettings {
            parallel_concurrency: 5,
            planner: Some("planner-x".to_owned()),
            fixer: Some("fixer-x".to_owned()),
            auto_fix: true,
            ..SectionedSettings::default()
        };
        store.set_sectioned_settings(&settings).unwrap();
    }
    {
        // Rewind the file to the genuine V12 shape: legacy columns only.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "ALTER TABLE sectioned_settings DROP COLUMN pipeline; \
             ALTER TABLE sectioned_settings DROP COLUMN auto_fix; \
             ALTER TABLE sectioned_settings DROP COLUMN max_fix_cycles; \
             ALTER TABLE sectioned_settings DROP COLUMN read_only; \
             ALTER TABLE sectioned_settings DROP COLUMN parallel_concurrency; \
             ALTER TABLE sectioned_settings DROP COLUMN role_planner; \
             ALTER TABLE sectioned_settings DROP COLUMN role_executor; \
             ALTER TABLE sectioned_settings DROP COLUMN role_reviewer; \
             ALTER TABLE sectioned_settings DROP COLUMN role_fixer; \
             ALTER TABLE sectioned_settings DROP COLUMN role_quota_fallback; \
             PRAGMA user_version=12;",
        )
        .unwrap();
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let loaded = store.sectioned_settings().unwrap();
    assert_eq!(loaded.pipeline, OrchestratorPipeline::Sectioned);
    assert!(!loaded.auto_fix);
    assert_eq!(loaded.max_fix_cycles, 2);
    assert!(!loaded.read_only);
    assert_eq!(loaded.parallel_concurrency, 5);
    assert_eq!(loaded.concurrency, 5);
    assert_eq!(loaded.planner.as_deref(), Some("planner-x"));
    assert_eq!(loaded.fixer, None);
    let mut next = loaded.clone();
    next.pipeline = OrchestratorPipeline::ExecutorReview;
    next.fixer = Some("fixer-x".to_owned());
    store.set_sectioned_settings(&next).unwrap();
    drop(store);
    {
        // Replaying V13 against a file that already has the columns is a no-op.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version=12;").unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let loaded = store.sectioned_settings().unwrap();
    assert_eq!(loaded.pipeline, OrchestratorPipeline::ExecutorReview);
    assert_eq!(loaded.fixer.as_deref(), Some("fixer-x"));
    assert_eq!(loaded.parallel_concurrency, 5);
}

/// One finished trace iteration as the runtime persists it.
fn sample_trace() -> (String, Vec<mesa_proto::ToolTraceIteration>) {
    let iterations = vec![mesa_proto::ToolTraceIteration {
        text: "checking".to_owned(),
        thinking: String::new(),
        calls: vec![mesa_proto::ToolTraceCall {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            arguments: "{\"path\":\"hello.txt\"}".to_owned(),
        }],
        results: vec![mesa_proto::ToolTraceResult {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            content: "hi from tools".to_owned(),
            is_error: false,
        }],
    }];
    (serde_json::to_string(&iterations).unwrap(), iterations)
}

/// Insert one streaming assistant placeholder for `ses-v5`.
fn insert_streaming_assistant(store: &mut SqliteStore) {
    use mesa_core::{ChatMessage, MessageRole, MessageStatus};

    store
        .insert_message(&ChatMessage {
            id: "m-trace".to_owned(),
            session_id: "ses-v5".to_owned(),
            role: MessageRole::Assistant,
            content: String::new(),
            thinking: String::new(),
            status: MessageStatus::Streaming,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            created_at_ms: now_ms(),
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        })
        .unwrap();
}

/// Finalize `m-trace` with the reasoning kept clean of tool lines.
fn finalize_with_trace(store: &mut SqliteStore, trace_json: &str) {
    use mesa_core::{MessageFinal, MessageStatus};

    store
        .finalize_message(&MessageFinal {
            id: "m-trace".to_owned(),
            content: "done".to_owned(),
            thinking: "real reasoning".to_owned(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: Some(10),
            output_tokens: Some(5),
            tool_trace: trace_json.to_owned(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
            at_ms: now_ms(),
        })
        .unwrap();
}

#[test]
fn trace_round_trips_through_finalize_and_load() {
    let (trace_json, iterations) = sample_trace();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trace.sqlite3");
    let mut store = SqliteStore::open(&path).unwrap();
    store.create_session(&sample_session()).unwrap();
    insert_streaming_assistant(&mut store);
    finalize_with_trace(&mut store, &trace_json);
    let loaded = store.latest_messages("ses-v5", 10).unwrap().messages;
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].content, "done");
    assert_eq!(loaded[0].thinking, "real reasoning");
    assert_eq!(
        loaded[0].tool_trace,
        vec![mesa_proto::ToolCallDelta {
            id: "c1".to_owned(),
            name: "read_file".to_owned(),
            arguments: "{\"path\":\"hello.txt\"}".to_owned(),
            result: Some("hi from tools".to_owned()),
            failed: false,
        }]
    );
    drop(store);
    // The column itself holds the compact iteration JSON verbatim.
    let conn = rusqlite::Connection::open(&path).unwrap();
    let raw: String = conn
        .query_row(
            "SELECT tool_trace FROM messages WHERE id='m-trace'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(raw, trace_json);
    let parsed: Vec<mesa_proto::ToolTraceIteration> = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed, iterations);
}

#[test]
fn v14_database_migrates_to_v15_and_keeps_rows() {
    let (trace_json, _) = sample_trace();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v14.sqlite3");
    {
        let mut store = SqliteStore::open(&path).unwrap();
        store.create_session(&sample_session()).unwrap();
        insert_streaming_assistant(&mut store);
        finalize_with_trace(&mut store, &trace_json);
    }
    {
        // Rewind the file to the genuine V14 shape: no trace column.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("ALTER TABLE messages DROP COLUMN tool_trace; PRAGMA user_version=14;")
            .unwrap();
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let loaded = store.latest_messages("ses-v5", 10).unwrap().messages;
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].content, "done");
    // The migrated column defaults to an empty trace, then round-trips.
    assert!(loaded[0].tool_trace.is_empty());
    finalize_with_trace(&mut store, &trace_json);
    let reloaded = store.latest_messages("ses-v5", 10).unwrap().messages;
    assert_eq!(reloaded[0].tool_trace.len(), 1);
    assert_eq!(reloaded[0].tool_trace[0].name, "read_file");
    drop(store);
    {
        // Replaying V15 against a file that already has the column is a no-op.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version=14;").unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let loaded = store.latest_messages("ses-v5", 10).unwrap().messages;
    assert_eq!(loaded[0].tool_trace.len(), 1);
}

#[test]
fn tool_trace_json_round_trip_and_legacy_message_default() {
    use mesa_proto::{flatten_tool_trace, ChatMessage, ToolTraceIteration};

    let (_, iterations) = sample_trace();
    let json = serde_json::to_string(&iterations).unwrap();
    let parsed: Vec<ToolTraceIteration> = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, iterations);
    // Flattening merges each call with its result by id.
    let flat = flatten_tool_trace(&parsed);
    assert_eq!(flat.len(), 1);
    assert_eq!(flat[0].result.as_deref(), Some("hi from tools"));
    assert!(!flat[0].failed);
    // A result without a call still flattens instead of being dropped.
    let orphan = vec![ToolTraceIteration {
        text: String::new(),
        thinking: String::new(),
        calls: Vec::new(),
        results: vec![mesa_proto::ToolTraceResult {
            id: "c9".to_owned(),
            name: "tap".to_owned(),
            content: "boom".to_owned(),
            is_error: true,
        }],
    }];
    let flat = flatten_tool_trace(&orphan);
    assert_eq!(flat.len(), 1);
    assert_eq!(flat[0].id, "c9");
    assert!(flat[0].failed);
    // Wire payloads written before the field existed default to no trace.
    let legacy = r#"{
        "id": "m1", "session_id": "s1", "role": "Assistant",
        "content": "hi", "thinking": "", "status": "Complete",
        "error_text": null, "input_tokens": null, "output_tokens": null,
        "created_at_ms": 1
    }"#;
    let message: ChatMessage = serde_json::from_str(legacy).unwrap();
    assert!(message.tool_trace.is_empty());
    assert!(message.attachment_names.is_empty());
}

#[test]
fn seven_trace_batches_replay_after_reload() {
    use mesa_core::{ChatMessage, MessageRole, MessageStatus};
    use mesa_proto::{ToolTraceCall, ToolTraceIteration, ToolTraceResult};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replay.sqlite3");
    let iterations: Vec<ToolTraceIteration> = (0..7)
        .map(|index| ToolTraceIteration {
            text: format!("step {index}"),
            thinking: format!("private reasoning {index}"),
            calls: vec![ToolTraceCall {
                id: format!("c{index}"),
                name: "read_file".to_owned(),
                arguments: format!("{{\"path\":\"f{index}.txt\"}}"),
            }],
            results: vec![ToolTraceResult {
                id: format!("c{index}"),
                name: "read_file".to_owned(),
                content: format!("body {index}"),
                is_error: false,
            }],
        })
        .collect();
    let trace_json = serde_json::to_string(&iterations).unwrap();
    let at = now_ms();
    {
        let mut store = SqliteStore::open(&path).unwrap();
        store.create_session(&sample_session()).unwrap();
        store
            .insert_message(&ChatMessage {
                id: "m-seven".to_owned(),
                session_id: "ses-v5".to_owned(),
                role: MessageRole::Assistant,
                content: String::new(),
                thinking: String::new(),
                status: MessageStatus::Streaming,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: at,
                attachment_names: Vec::new(),
                tool_trace: Vec::new(),
                thinking_steps: Vec::new(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            })
            .unwrap();
        store
            .finalize_message(&mesa_core::MessageFinal {
                id: "m-seven".to_owned(),
                content: "all done".to_owned(),
                thinking: "outer reasoning".to_owned(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: Some(1),
                output_tokens: Some(2),
                tool_trace: trace_json.clone(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
                at_ms: at,
            })
            .unwrap();
    }
    // Reopen: the boundaries come back one per stored batch, reasoning dropped.
    let store = SqliteStore::open(&path).unwrap();
    let page = store.latest_replay_messages("ses-v5", 10).unwrap();
    assert!(!page.has_more);
    assert_eq!(page.messages.len(), 1);
    let replay = &page.messages[0];
    assert_eq!(replay.iterations.len(), 7);
    for (index, iteration) in replay.iterations.iter().enumerate() {
        assert_eq!(iteration.text, format!("step {index}"));
        assert_eq!(iteration.calls.len(), 1);
        assert_eq!(iteration.calls[0].id, format!("c{index}"));
        assert_eq!(iteration.results.len(), 1);
        assert_eq!(iteration.results[0].id, format!("c{index}"));
        assert_eq!(iteration.results[0].content, format!("body {index}"));
    }
    // The flat UI projection, stored reasoning and exports stay unchanged.
    assert_eq!(replay.message.thinking, "outer reasoning");
    assert_eq!(replay.message.tool_trace.len(), 7);
    assert_eq!(
        page_flat(&store),
        store.latest_messages("ses-v5", 10).unwrap()
    );
    let exported = store.export_data("ses-v5").unwrap().unwrap();
    assert_eq!(exported.messages[0].tool_trace.len(), 7);
    // The export carries the flat projection only, never hidden reasoning.
    let trace_text: Vec<String> = exported.messages[0]
        .tool_trace
        .iter()
        .map(|delta| format!("{delta:?}"))
        .collect();
    assert!(trace_text
        .iter()
        .all(|text| !text.contains("private reasoning")));
}

/// The flat UI page, compared field by field against the replay page.
fn page_flat(store: &SqliteStore) -> mesa_core::MessagePageData {
    store.latest_messages("ses-v5", 10).unwrap()
}

#[test]
fn replay_tolerates_blank_and_malformed_traces() {
    use mesa_core::{ChatMessage, MessageRole, MessageStatus};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.sqlite3");
    let at = now_ms();
    let mut store = SqliteStore::open(&path).unwrap();
    store.create_session(&sample_session()).unwrap();
    for (id, trace) in [("m-blank", "   "), ("m-bad", "{not json")] {
        store
            .insert_message(&ChatMessage {
                id: id.to_owned(),
                session_id: "ses-v5".to_owned(),
                role: MessageRole::Assistant,
                content: "kept".to_owned(),
                thinking: String::new(),
                status: MessageStatus::Streaming,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: at,
                attachment_names: Vec::new(),
                tool_trace: Vec::new(),
                thinking_steps: Vec::new(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            })
            .unwrap();
        store
            .finalize_message(&mesa_core::MessageFinal {
                id: id.to_owned(),
                content: "kept".to_owned(),
                thinking: String::new(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                tool_trace: trace.to_owned(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
                at_ms: at,
            })
            .unwrap();
    }
    let page = store.latest_replay_messages("ses-v5", 10).unwrap();
    assert_eq!(page.messages.len(), 2);
    for replay in &page.messages {
        assert!(replay.iterations.is_empty());
        assert_eq!(replay.message.content, "kept");
    }
    assert!(!page.has_more);
    // One row max means the older of the two is reported as more.
    let one = store.latest_replay_messages("ses-v5", 1).unwrap();
    assert_eq!(one.messages.len(), 1);
    assert!(one.has_more);
    assert!(store
        .latest_replay_messages("ses-missing", 10)
        .unwrap()
        .messages
        .is_empty());
}

#[test]
fn older_context_is_bounded_and_same_chat_only() {
    use mesa_core::{ExcerptLimits, MessageRole};

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("s-old", "Long chat", 1))
        .unwrap();
    store
        .create_session(&hist_session("s-other", "Other", 1))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-goal",
            "s-old",
            MessageRole::User,
            "Build the parser end to end",
            10,
        ))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-reply",
            "s-old",
            MessageRole::Assistant,
            "On it",
            11,
        ))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-fix",
            "s-old",
            MessageRole::User,
            "Actually only the lexer, and keep tabs",
            12,
        ))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-other",
            "s-other",
            MessageRole::User,
            "unrelated chat",
            13,
        ))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-window",
            "s-old",
            MessageRole::User,
            "now",
            20,
        ))
        .unwrap();
    let limits = ExcerptLimits::default();
    let older = store.older_context("s-old", "m-window", &limits).unwrap();
    assert_eq!(older.older_rows, 3);
    assert_eq!(
        older.first_user.as_deref(),
        Some("Build the parser end to end")
    );
    // Newest first from SQL, oldest first here, with the goal also counted
    // as one of the recent user messages.
    assert_eq!(
        older.recent_users.first().map(String::as_str),
        Some("Build the parser end to end")
    );
    assert_eq!(
        older.recent_users.last().map(String::as_str),
        Some("Actually only the lexer, and keep tabs")
    );
    // Per-field and total caps cut on character boundaries.
    let tight = ExcerptLimits {
        max_recent_users: 1,
        per_field_bytes: 5,
        total_bytes: 8,
    };
    let older = store.older_context("s-old", "m-window", &tight).unwrap();
    assert_eq!(older.first_user.as_deref(), Some("Build"));
    // Budget 8 minus the 5 cut bytes for the goal leaves 3 for the correction.
    assert_eq!(older.recent_users, vec!["Act".to_owned()]);
    // Unicode is never split mid-character.
    store
        .insert_message(&hist_message(
            "m-ar",
            "s-old",
            MessageRole::User,
            "مرحبا يا Mesa",
            14,
        ))
        .unwrap();
    let wide = ExcerptLimits {
        max_recent_users: 2,
        per_field_bytes: 8,
        total_bytes: 40,
    };
    let older = store.older_context("s-old", "m-window", &wide).unwrap();
    assert_eq!(older.first_user.as_deref(), Some("Build th"));
    // Bounded, never split mid-character, and the newest correction is kept.
    assert!(older
        .recent_users
        .iter()
        .chain(older.first_user.iter())
        .all(|text| text.is_char_boundary(text.len()) && text.len() <= 8));
    assert!(
        older
            .recent_users
            .iter()
            .chain(older.first_user.iter())
            .map(String::len)
            .sum::<usize>()
            <= 40
    );
    assert!(older
        .recent_users
        .iter()
        .any(|text| text.starts_with("مرحب")));
    // No older rows, or an anchor from another chat, yields nothing.
    let none = store.older_context("s-old", "m-goal", &limits).unwrap();
    assert_eq!(none, mesa_core::OlderContext::default());
    let wrong = store.older_context("s-old", "m-other", &limits).unwrap();
    assert_eq!(wrong, mesa_core::OlderContext::default());
    assert_eq!(
        store
            .older_context("s-other", "m-other", &limits)
            .unwrap()
            .older_rows,
        0
    );
}

#[test]
fn older_context_flags_the_goal_row_not_its_text() {
    use mesa_core::{ExcerptLimits, MessageRole};

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("s-dup", "Repeats", 1))
        .unwrap();
    // Two distinct rows with identical text: the goal and a later repeat.
    for (id, text, at) in [
        ("m-goal", "yes", 10),
        ("m-repeat", "yes", 11),
        ("m-window", "now", 20),
    ] {
        store
            .insert_message(&hist_message(id, "s-dup", MessageRole::User, text, at))
            .unwrap();
    }
    let older = store
        .older_context("s-dup", "m-window", &ExcerptLimits::default())
        .unwrap();
    assert_eq!(older.first_user.as_deref(), Some("yes"));
    // The goal row is listed once in the recent list, so the flag is set and
    // the repeated instruction is still present as its own entry.
    assert!(older.first_user_in_recent);
    assert_eq!(older.recent_users, vec!["yes".to_owned(), "yes".to_owned()]);

    // With no older user rows the flag stays false.
    let none = store
        .older_context("s-dup", "m-goal", &ExcerptLimits::default())
        .unwrap();
    assert!(!none.first_user_in_recent);
}

fn hist_session(id: &str, title: &str, at_ms: u64) -> SessionSummary {
    use mesa_core::ThinkingLevel;

    SessionSummary {
        id: id.to_owned(),
        title: title.to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-sonnet-5-5".to_owned(),
        thinking_level: ThinkingLevel::Off,
        created_at_ms: at_ms,
        updated_at_ms: at_ms,
        project_id: None,
    }
}

fn hist_message(
    id: &str,
    session_id: &str,
    role: mesa_core::MessageRole,
    content: &str,
    at_ms: u64,
) -> mesa_core::ChatMessage {
    mesa_core::ChatMessage {
        id: id.to_owned(),
        session_id: session_id.to_owned(),
        role,
        content: content.to_owned(),
        thinking: String::new(),
        status: mesa_core::MessageStatus::Complete,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        created_at_ms: at_ms,
        attachment_names: Vec::new(),
        tool_trace: Vec::new(),
        thinking_steps: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    }
}

#[test]
fn schema_is_v17_and_search_tracks_updates_and_deletes() {
    use mesa_core::MessageRole;

    let mut store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(SCHEMA_VERSION, 20);
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    store
        .create_session(&hist_session("s-search", "Parser work", 10))
        .unwrap();
    // Streaming status: update_message_progress only rewrites live turns.
    let mut streaming = hist_message(
        "m-search-1",
        "s-search",
        MessageRole::Assistant,
        "the quick parser handles tokens",
        11,
    );
    streaming.status = mesa_core::MessageStatus::Streaming;
    store.insert_message(&streaming).unwrap();
    store
        .insert_message(&hist_message(
            "m-search-2",
            "s-search",
            MessageRole::User,
            "unrelated lunch plans",
            12,
        ))
        .unwrap();
    let hits = store.search_messages("parser", 50).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message_id, "m-search-1");
    assert_eq!(hits[0].title, "Parser work");
    assert!(hits[0].snippet.contains("[parser]"), "{}", hits[0].snippet);
    // Streaming progress rewrites content: the trigger must follow.
    store
        .update_message_progress("m-search-1", "rewritten zebra content", "")
        .unwrap();
    assert!(store.search_messages("parser", 50).unwrap().is_empty());
    let zebra = store.search_messages("zebra", 50).unwrap();
    assert_eq!(zebra.len(), 1);
    assert_eq!(zebra[0].message_id, "m-search-1");
    // Deleting the session cascade-deletes the message and its FTS row.
    store.delete_session("s-search").unwrap();
    assert!(store.search_messages("zebra", 50).unwrap().is_empty());
    assert!(store.search_messages("", 50).unwrap().is_empty());
    assert!(store.search_messages("   ", 50).unwrap().is_empty());
}

#[test]
fn fork_copies_turns_up_to_target_with_checkpoint() {
    use mesa_core::{MessageRole, TurnCheckpointSummary};

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("s-fork", "Branch me", 10))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-f1",
            "s-fork",
            MessageRole::User,
            "first",
            11,
        ))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-f2",
            "s-fork",
            MessageRole::Assistant,
            "second",
            12,
        ))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-f3",
            "s-fork",
            MessageRole::User,
            "third",
            13,
        ))
        .unwrap();
    store
        .upsert_checkpoint(
            &TurnCheckpointSummary {
                message_id: "m-f2".to_owned(),
                session_id: "s-fork".to_owned(),
                files_changed: 2,
                insertions: 10,
                deletions: 3,
                auto_commit_sha: "abc123".to_owned(),
                reverted: false,
            },
            "s-fork",
            "proj-1",
            "pre-ref",
            "post-ref",
            12,
        )
        .unwrap();
    let fork_id = store.fork_session("m-f2").unwrap().expect("fork id");
    assert_ne!(fork_id, "s-fork");
    let fork = store.get_session(&fork_id).unwrap().expect("fork session");
    assert_eq!(fork.title, "Branch me (fork)");
    assert_eq!(fork.provider_id, "anthropic");
    let messages = store.all_messages(&fork_id).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, "first");
    assert_eq!(messages[1].content, "second");
    assert!(messages.iter().all(|m| m.id != "m-f1" && m.id != "m-f2"));
    assert!(messages.iter().all(|m| m.session_id == fork_id));
    // Checkpoint copied onto the forked copy of m-f2, original untouched.
    let copied_id = messages[1].id.clone();
    let copied = store
        .get_checkpoint(&copied_id)
        .unwrap()
        .expect("checkpoint copied");
    assert_eq!(copied.auto_commit_sha, "abc123");
    assert_eq!(copied.files_changed, 2);
    let original = store
        .get_checkpoint("m-f2")
        .unwrap()
        .expect("original kept");
    assert_eq!(original.session_id, "s-fork");
    // The original session still holds all three turns.
    assert_eq!(store.all_messages("s-fork").unwrap().len(), 3);
    // Forked messages are searchable under the branch session.
    let hits = store.search_messages("second", 50).unwrap();
    assert!(hits.iter().any(|h| h.session_id == fork_id));
    assert!(store.fork_session("no-such-message").unwrap().is_none());
}

#[test]
fn usage_events_rollup_and_message_usage_round_trip() {
    use mesa_core::{
        billing_for, cost_micro, format_usd, Billing, MessageFinal, MessageRole, MessageStatus,
        UsageEvent,
    };

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("s-usage", "Metered", 10))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-u1",
            "s-usage",
            MessageRole::Assistant,
            "hi",
            11,
        ))
        .unwrap();
    // Finalize persists the denormalized footer columns.
    store
        .finalize_message(&MessageFinal {
            id: "m-u1".to_owned(),
            content: "hi".to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: Some(1500),
            output_tokens: Some(200),
            tool_trace: String::new(),
            cached_input_tokens: 500,
            thinking_tokens: 40,
            vision_images: 1,
            usage_cost_micro_usd: 6150,
            usage_billing: "metered".to_owned(),
            at_ms: 12,
        })
        .unwrap();
    let usage = store.message_usage("m-u1").unwrap().expect("usage row");
    assert_eq!(usage.input_tokens, 1500);
    assert_eq!(usage.cached_input_tokens, 500);
    assert_eq!(usage.thinking_tokens, 40);
    assert_eq!(usage.vision_images, 1);
    assert_eq!(usage.cost_micro_usd, 6150);
    assert_eq!(usage.billing, "metered");
    let loaded = store.latest_messages("s-usage", 10).unwrap().messages;
    assert_eq!(loaded[0].cached_input_tokens, 500);
    assert_eq!(loaded[0].usage_cost_micro_usd, 6150);
    // Ledger + rollup windows (windows are UTC days around `now`).
    let day = 86_400_000_u64;
    let now = 100 * day + 3_600_000;
    for (message_id, at_ms, cost, provider, harness, billing) in [
        (
            "m-u1",
            now - 1_000,
            6150,
            "anthropic",
            "api",
            Billing::Metered,
        ),
        ("m-u2", now - day, 100, "openai", "api", Billing::Metered),
        (
            "m-u3",
            now - 9 * day,
            0,
            "cli-agy",
            "agy",
            Billing::Subscription,
        ),
    ] {
        store
            .record_usage(&UsageEvent {
                message_id: message_id.to_owned(),
                session_id: "s-usage".to_owned(),
                provider_id: provider.to_owned(),
                model_id: "m".to_owned(),
                harness: harness.to_owned(),
                input_tokens: 1500,
                cached_input_tokens: 500,
                output_tokens: 200,
                thinking_tokens: 0,
                vision_images: 0,
                cost_micro_usd: cost,
                billing,
                created_at_ms: at_ms,
            })
            .unwrap();
    }
    let summary = store.usage_summary(now).unwrap();
    assert_eq!(summary.today.turns, 1);
    assert_eq!(summary.today.cost_micro_usd, 6150);
    assert_eq!(summary.last_7_days.turns, 2);
    assert_eq!(summary.total.turns, 3);
    assert_eq!(summary.total.cache_hit_percent(), 33);
    assert_eq!(summary.by_provider[0].key, "anthropic");
    assert!(summary.by_harness.iter().any(|row| row.key == "agy"));
    // Pricing primitives agree with the persisted numbers.
    let rates = mesa_core::rates_for("claude-sonnet-5-5", None);
    assert_eq!(cost_micro(&rates, 1500, 500, 200), 6150);
    assert_eq!(format_usd(6150), "$0.0061");
    assert_eq!(billing_for("cli-claude", "", "x"), Billing::Subscription);
    assert_eq!(billing_for("local-gguf", "", "x.gguf"), Billing::Local);
    assert_eq!(billing_for("custom", "", "m:free"), Billing::Free);
}

#[test]
fn export_data_feeds_markdown_export() {
    use mesa_core::MessageRole;

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("s-exp", "Export Me!", 10))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-e1",
            "s-exp",
            MessageRole::User,
            "question",
            11,
        ))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-e2",
            "s-exp",
            MessageRole::Assistant,
            "answer",
            12,
        ))
        .unwrap();
    let data = store.export_data("s-exp").unwrap().expect("export data");
    let markdown = mesa_core::export_markdown(
        &data.session,
        &data.messages,
        &data.sectioned_runs,
        &data.table_runs,
    );
    assert!(markdown.starts_with("# Export Me!\n"));
    assert!(markdown.contains("**User**\n\nquestion"));
    assert!(markdown.contains("**Assistant (claude-sonnet-5-5)**\n\nanswer"));
    assert_eq!(mesa_core::export_slug("Export Me!"), "export-me");
    assert!(store.export_data("missing").unwrap().is_none());
}

/// Checkpoint 4: a genuine V1 database (Spike schema only, `user_version=1`)
/// replays every migration step to `SCHEMA_VERSION` on open, preserving the
/// V1 run/event/proc-event history (V1 tables are never rewritten) and
/// leaving the store fully usable at the latest version.
#[test]
fn migration_v1_replays_to_latest_and_preserves_history() {
    use mesa_core::{MessageRole, ProcEventKind};

    // Byte-for-byte the V1 DDL from `sqlite/schema.rs::MIGRATION_V1`.
    const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS runs(
  id INTEGER PRIMARY KEY,
  status TEXT NOT NULL,
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS events(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id INTEGER NOT NULL REFERENCES runs(id),
  kind TEXT NOT NULL CHECK(kind IN ('delta','transition')),
  payload TEXT NOT NULL,
  at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS events_run ON events(run_id, id);
CREATE TABLE IF NOT EXISTS proc_events(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL CHECK(kind IN (
    'shell_spawned','shell_exited','teardown','unexpected_sigkill','os_exit_reason'
  )),
  pid INTEGER NOT NULL,
  code INTEGER NOT NULL,
  detail TEXT NOT NULL,
  at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS proc_events_kind ON proc_events(kind, id);
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.sqlite3");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(MIGRATION_V1).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO runs(id, status, created_ms, updated_ms) \
             VALUES (7, 'running', 100, 100)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events(run_id, kind, payload, at_ms) \
             VALUES (7, 'transition', 'Running', 100)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events(run_id, kind, payload, at_ms) \
             VALUES (7, 'delta', 'hello from v1', 101)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO proc_events(kind, pid, code, detail, at_ms) \
             VALUES ('shell_spawned', 42, 0, 'spawned-in-v1', 99)",
            [],
        )
        .unwrap();
    }
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 20);
    // V1 history survives untouched (the tables are never rewritten).
    assert_eq!(
        store.debug_event_kinds(7).unwrap(),
        vec!["transition", "delta"]
    );
    let proc_event = store
        .latest_proc_event(ProcEventKind::ShellSpawned)
        .unwrap()
        .expect("v1 proc event preserved");
    assert_eq!(proc_event.detail, "spawned-in-v1");
    assert_eq!(proc_event.pid, 42);
    // The migrated store is fully usable at the latest version.
    store
        .create_session(&hist_session("s-after-v1", "After V1", 200))
        .unwrap();
    store
        .insert_message(&hist_message(
            "m-after-v1",
            "s-after-v1",
            MessageRole::User,
            "post-migration token",
            201,
        ))
        .unwrap();
    let hits = store.search_messages("post-migration", 10).unwrap();
    assert!(hits.iter().any(|h| h.session_id == "s-after-v1"));
    drop(store);
    // Reopen is idempotent: still latest, data intact.
    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(reopened.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(reopened.list_sessions(10).unwrap().len(), 1);
}

/// The `LIKE` fallback (used when FTS5 is recorded unavailable) requires
/// every term to match, exactly like the FTS5 implicit-AND query.
#[test]
fn like_fallback_uses_and_semantics() {
    use mesa_core::MessageRole;

    let mut store = SqliteStore::open_in_memory().unwrap();
    store
        .create_session(&hist_session("s-like", "Like", 10))
        .unwrap();
    for (id, content, at) in [
        ("m-both", "alpha and beta together", 11),
        ("m-alpha", "only alpha here", 12),
        ("m-beta", "only beta here", 13),
    ] {
        store
            .insert_message(&hist_message(id, "s-like", MessageRole::User, content, at))
            .unwrap();
    }
    store.set_meta("fts_available", Some("0")).unwrap();
    let hits = store.search_messages("alpha beta", 50).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].message_id, "m-both");
    assert_eq!(store.search_messages("alpha", 50).unwrap().len(), 2);
}

/// A V19 file whose `ui_draft_revisions` has no foreign key replays V20
/// without losing a single (non-orphaned) row, and the rebuilt table then
/// cascades from `ui_drafts`.
#[test]
fn v19_to_v20_keeps_draft_revisions_and_adds_cascade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v19.sqlite3");
    drop(SqliteStore::open(&path).unwrap());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute_batch(
            "DROP TABLE ui_draft_revisions; \
             CREATE TABLE ui_draft_revisions (\
               project_id TEXT NOT NULL, rev INTEGER NOT NULL, \
               summary TEXT NOT NULL DEFAULT '', session_id TEXT NOT NULL DEFAULT '', \
               message_id TEXT NOT NULL DEFAULT '', files_changed INTEGER NOT NULL DEFAULT 0, \
               insertions INTEGER NOT NULL DEFAULT 0, deletions INTEGER NOT NULL DEFAULT 0, \
               screenshot_path TEXT NOT NULL DEFAULT '', \
               created_at_ms INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (project_id, rev)); \
             INSERT INTO projects(id,name,root_path,created_at,last_opened_at) \
               VALUES('p1','Proj','/tmp/p1',1,1); \
             INSERT INTO ui_drafts(project_id) VALUES('p1'); \
             INSERT INTO ui_draft_revisions(project_id,rev,summary,files_changed,created_at_ms) \
               VALUES('p1',0,'initial',0,5),('p1',1,'tweak',2,6);",
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 19).unwrap();
    }
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(SCHEMA_VERSION, 20);
    let revs = store.list_ui_draft_revisions("p1").unwrap();
    assert_eq!(revs.len(), 2);
    assert_eq!(revs[0].rev, 1);
    assert_eq!(revs[1].summary, "initial");
    drop(store);
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    conn.execute("DELETE FROM ui_drafts WHERE project_id='p1'", [])
        .unwrap();
    let left: i64 = conn
        .query_row("SELECT count(*) FROM ui_draft_revisions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(left, 0);
}

/// Test-only instrumentation on a raw connection: a probe table with a
/// trigger for `UPDATE OF content` (which fires for any statement that names
/// the column, so it counts the statements that re-index search) and one for
/// every `messages` row update.
fn install_progress_probe(path: &std::path::Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS progress_probe(kind TEXT NOT NULL);
         CREATE TRIGGER IF NOT EXISTS progress_probe_content AFTER UPDATE OF content ON messages
         BEGIN INSERT INTO progress_probe(kind) VALUES('content'); END;
         CREATE TRIGGER IF NOT EXISTS progress_probe_row AFTER UPDATE ON messages
         BEGIN INSERT INTO progress_probe(kind) VALUES('row'); END;",
    )
    .unwrap();
}

/// `(content-naming statements, changed message rows)` seen by the probe.
fn progress_probe(path: &std::path::Path) -> (i64, i64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    let count = |kind: &str| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM progress_probe WHERE kind=?1",
            [kind],
            |row| row.get(0),
        )
        .unwrap()
    };
    (count("content"), count("row"))
}

/// A file-backed store with one streaming assistant turn, and the probe.
fn progress_store(path: &std::path::Path) -> SqliteStore {
    let mut store = SqliteStore::open(path).unwrap();
    store.create_session(&sample_session()).unwrap();
    insert_streaming_assistant(&mut store);
    install_progress_probe(path);
    store
}

/// Search hits (message ids) for one word, through the store's public API.
fn progress_hits(store: &SqliteStore, word: &str) -> Vec<String> {
    store
        .search_messages(word, 10)
        .unwrap()
        .into_iter()
        .map(|hit| hit.message_id)
        .collect()
}

/// Progress indexing with FTS5 (`fts = true`) or with the `LIKE` fallback
/// (`fts = false`, recorded as `fts_available=0` in `app_meta`).
fn check_progress_indexing(fts: bool) {
    use mesa_core::MessageStatus;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progress.sqlite3");
    let mut store = progress_store(&path);
    if !fts {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO app_meta(key,value) VALUES('fts_available','0')",
                [],
            )
            .unwrap();
    }

    // Changed text is searchable while the turn is still streaming.
    store
        .update_message_progress("m-trace", "alpha ", "")
        .unwrap();
    assert_eq!(progress_hits(&store, "alpha"), vec!["m-trace"]);
    assert_eq!(progress_probe(&path), (1, 1));

    // An identical repeat changes no row and re-indexes nothing.
    store
        .update_message_progress("m-trace", "alpha ", "")
        .unwrap();
    assert_eq!(progress_probe(&path), (1, 1));

    // Thinking alone changes a row, but the content column is not named.
    store
        .update_message_progress("m-trace", "alpha ", "pondering")
        .unwrap();
    assert_eq!(progress_probe(&path), (1, 2));
    assert_eq!(progress_hits(&store, "alpha"), vec!["m-trace"]);

    // An equal-length correction replaces the old search hit.
    store
        .update_message_progress("m-trace", "bravo ", "pondering")
        .unwrap();
    assert_eq!(progress_probe(&path), (2, 3));
    assert!(progress_hits(&store, "alpha").is_empty());
    assert_eq!(progress_hits(&store, "bravo"), vec!["m-trace"]);

    // Thinking-only progress survives a reopen, and re-indexes nothing.
    store
        .update_message_progress("m-trace", "bravo ", "reasoned")
        .unwrap();
    assert_eq!(progress_probe(&path), (2, 4));
    drop(store);
    let mut store = SqliteStore::open(&path).unwrap();
    let loaded = store.latest_messages("ses-v5", 10).unwrap().messages;
    assert_eq!(loaded[0].content, "bravo ");
    assert_eq!(loaded[0].thinking, "reasoned");
    assert_eq!(loaded[0].status, MessageStatus::Streaming);
    assert_eq!(progress_hits(&store, "bravo"), vec!["m-trace"]);

    // Late progress cannot change a finalized row, nor its search entry.
    finalize_with_trace(&mut store, &sample_trace().0);
    let before = progress_probe(&path);
    store
        .update_message_progress("m-trace", "late", "late")
        .unwrap();
    assert_eq!(progress_probe(&path), before);
    let done = store.latest_messages("ses-v5", 10).unwrap().messages;
    assert_eq!(done[0].content, "done");
    assert_eq!(done[0].thinking, "real reasoning");
    assert!(progress_hits(&store, "late").is_empty());
}

#[test]
fn progress_indexes_changed_text_with_fts5() {
    check_progress_indexing(true);
}

#[test]
fn progress_indexes_changed_text_with_the_like_fallback() {
    check_progress_indexing(false);
}

#[test]
fn progress_repairs_persisted_content_that_drifted_from_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("drift.sqlite3");
    let mut store = progress_store(&path);
    store
        .update_message_progress("m-trace", "real ", "")
        .unwrap();
    // Simulate an earlier write that never reached the file.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE messages SET content='garbled' WHERE id='m-trace'",
            [],
        )
        .unwrap();
    // The same in-memory progress is written again: the persisted value
    // differs, so it is not skipped.
    store
        .update_message_progress("m-trace", "real ", "")
        .unwrap();
    let loaded = store.latest_messages("ses-v5", 10).unwrap().messages;
    assert_eq!(loaded[0].content, "real ");
    assert_eq!(progress_hits(&store, "real"), vec!["m-trace"]);
    assert!(progress_hits(&store, "garbled").is_empty());
}
