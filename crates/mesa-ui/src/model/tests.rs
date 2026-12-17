use super::{paused_note, AppModel};
use mesa_proto::{AttachmentSummary, FileContent};

#[test]
fn paused_notes_resurrect_the_continue_chip_on_cold_replay() {
    assert!(paused_note(
        "work\n\n[Tool loop paused after 40 iterations — tap Continue]"
    ));
    assert!(paused_note(
        "work\n\n[Tool loop paused: repeated identical failing tool calls — tap Continue]"
    ));
    assert!(paused_note(
        "partial\n\n[Output truncated at max tokens — tap Continue to resume]"
    ));
    assert!(paused_note(
        "work\n\nPaused after repeated reads returned the same results. Tap Continue to resume."
    ));
    assert!(!paused_note("a finished reply"));
    assert!(!paused_note(""));
}

fn summary(id: &str) -> AttachmentSummary {
    AttachmentSummary {
        id: id.to_owned(),
        name: format!("{id}.png"),
        kind: "image".to_owned(),
        size_bytes: 10,
        thumbnail: String::new(),
    }
}

#[test]
fn submitted_attachments_clear_immediately_and_never_resend() {
    let mut model = AppModel::default();
    model.apply_attachments(vec![summary("a"), summary("b"), summary("c")]);
    assert_eq!(model.attachments.len(), 3);
    // The composer clears exactly the submitted ids on send.
    model.clear_submitted_attachments(&["a".to_owned(), "c".to_owned()]);
    let remaining: Vec<&str> = model
        .attachments
        .iter()
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(remaining, vec!["b"]);
    // Unknown ids are a no-op and clearing the rest empties the strip.
    model.clear_submitted_attachments(&["missing".to_owned()]);
    assert_eq!(model.attachments.len(), 1);
    model.clear_submitted_attachments(&["b".to_owned()]);
    assert!(model.attachments.is_empty());
}

#[test]
fn draft_survives_stream_finish_and_snapshot_replay() {
    use mesa_proto::{AppSnapshot, MessageStatus, StreamFinished};

    let mut model = AppModel {
        draft: "half-written follow-up".to_owned(),
        ..AppModel::default()
    };
    // A finished stream must never wipe text typed while it ran.
    model.apply_finished(
        StreamFinished {
            session_id: "s1".to_owned(),
            message_id: "m1".to_owned(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: None,
            output_tokens: None,
            capped: false,
            cached_input_tokens: None,
            thinking_tokens: None,
            vision_images: None,
            usage_cost_micro_usd: 0,
            usage_billing: String::new(),
        },
        None,
    );
    assert_eq!(model.draft, "half-written follow-up");
    // Snapshot replay (attach/reattach) preserves it too.
    model.apply_snapshot(AppSnapshot::default());
    assert_eq!(model.draft, "half-written follow-up");
    // Only the explicit clear used by submit/queue/steer empties it.
    model.clear_draft();
    assert!(model.draft.is_empty());
}

#[test]
fn stream_deltas_live_outside_app_model_until_finished_merges() {
    use super::{message_view, ActiveStreamState};
    use mesa_proto::{
        ChatMessage, MessageRole, MessageStatus, StreamDelta, StreamFinished, ToolCallDelta,
    };

    // Static placeholder created by MessageCreated (empty streaming row).
    let placeholder = ChatMessage {
        id: "m1".to_owned(),
        session_id: "s1".to_owned(),
        role: MessageRole::Assistant,
        content: String::new(),
        thinking: String::new(),
        status: MessageStatus::Streaming,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        created_at_ms: 1,
        attachment_names: Vec::new(),
        tool_trace: Vec::new(),
        thinking_steps: Vec::new(),
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    };
    let mut model = AppModel {
        active_session_id: Some("s1".to_owned()),
        messages: vec![message_view(placeholder.clone())],
        draft: "typed mid-stream".to_owned(),
        ..AppModel::default()
    };
    let delta = |text: &str, thinking: &str| StreamDelta {
        session_id: "s1".to_owned(),
        message_id: "m1".to_owned(),
        text_delta: text.to_owned(),
        thinking_delta: thinking.to_owned(),
        tool_call: None,
    };
    let mut stream = ActiveStreamState::default();
    stream.apply_delta(delta("Hel", "t"), Some(&model.messages[0]));
    stream.apply_delta(
        StreamDelta {
            tool_call: Some(ToolCallDelta {
                id: "c1".to_owned(),
                name: "list_dir".to_owned(),
                arguments: "{}".to_owned(),
                result: None,
                failed: false,
            }),
            ..delta("lo", "h")
        },
        None,
    );
    // Deltas never touched the static model.
    assert!(model.messages[0].msg.content.is_empty());
    assert!(model.messages[0].msg.tool_trace.is_empty());
    let entry = stream.by_id.get("m1").expect("stream entry");
    assert_eq!(entry.content, "Hello");
    assert_eq!(entry.thinking, "th");
    assert_eq!(entry.tool_trace.len(), 1);
    assert_eq!(entry.tool_trace[0].name, "list_dir");
    assert!(!entry.tool_marks.is_empty());
    // Finished folds the entry into the static view and removes it.
    let finished = StreamFinished {
        session_id: "s1".to_owned(),
        message_id: "m1".to_owned(),
        status: MessageStatus::Complete,
        error_text: None,
        input_tokens: Some(10),
        output_tokens: Some(5),
        capped: false,
        cached_input_tokens: None,
        thinking_tokens: None,
        vision_images: None,
        usage_cost_micro_usd: 42,
        usage_billing: "metered".to_owned(),
    };
    let entry = stream.take("m1");
    assert!(!stream.contains("m1"));
    model.apply_finished(finished, entry.as_ref());
    let view = &model.messages[0];
    assert_eq!(view.msg.content, "Hello");
    assert_eq!(view.msg.thinking, "th");
    assert_eq!(view.msg.tool_trace.len(), 1);
    assert_eq!(view.msg.status, MessageStatus::Complete);
    assert_eq!(view.msg.usage_cost_micro_usd, 42);
    assert_eq!(model.draft, "typed mid-stream");
    // A reattach-seeded view keeps its flushed prefix on later deltas.
    let mut replayed = placeholder.clone();
    replayed.content = "prefix ".to_owned();
    let seeded_view = message_view(replayed);
    let mut stream2 = ActiveStreamState::default();
    stream2.apply_delta(delta("rest", ""), Some(&seeded_view));
    assert_eq!(stream2.by_id["m1"].content, "prefix rest");
}

#[test]
fn app_patch_settings_provider_and_sessions_apply() {
    use mesa_proto::{
        AppPatch, ProviderConfig, ProviderInfo, SectionedRunSummary, SessionSummary, SkillSummary,
        TableRunSummary, ThinkingLevel,
    };

    let mut model = AppModel::default();
    model.apply_patch(AppPatch::SettingChanged {
        key: "auto_commit_global".to_owned(),
        value_json: "true".to_owned(),
    });
    assert!(model.auto_commit_global);
    model.apply_patch(AppPatch::SettingChanged {
        key: "has_git_pat".to_owned(),
        value_json: "false".to_owned(),
    });
    assert!(!model.has_git_pat);
    // Unknown keys are tolerated for forward compatibility.
    model.apply_patch(AppPatch::SettingChanged {
        key: "from_the_future".to_owned(),
        value_json: "{}".to_owned(),
    });

    let session = SessionSummary {
        id: "s1".to_owned(),
        title: "One".to_owned(),
        provider_id: "anthropic".to_owned(),
        model_id: "claude-test".to_owned(),
        thinking_level: ThinkingLevel::Low,
        created_at_ms: 1,
        updated_at_ms: 2,
        project_id: None,
    };
    model.apply_patch(AppPatch::ActiveSession {
        active_session_id: Some("s1".to_owned()),
        session: Some(session.clone()),
        messages: Vec::new(),
        has_more: false,
        sectioned_runs: vec![SectionedRunSummary {
            id: "run-1".to_owned(),
            session_id: "s1".to_owned(),
            ..SectionedRunSummary::default()
        }],
        checkpoints: Vec::new(),
        table_runs: vec![TableRunSummary {
            id: "table-1".to_owned(),
            session_id: "s1".to_owned(),
            ..TableRunSummary::default()
        }],
    });
    assert_eq!(model.table_runs.len(), 1);
    assert_eq!(model.active_session_id.as_deref(), Some("s1"));
    assert_eq!(model.sessions.len(), 1);
    // A session switch replaces the inline Orchestrator runs too.
    assert_eq!(model.sectioned_runs.len(), 1);
    assert_eq!(model.sectioned_runs[0].session_id, "s1");
    let mut renamed = session.clone();
    renamed.title = "Renamed".to_owned();
    model.apply_patch(AppPatch::SessionUpdated(renamed));
    assert_eq!(model.sessions[0].title, "Renamed");
    model.apply_patch(AppPatch::SessionRemoved {
        session_id: "s1".to_owned(),
    });
    assert!(model.sessions.is_empty());
    assert!(model.active_session_id.is_none());

    model.apply_patch(AppPatch::ProviderUpdated(ProviderInfo {
        config: ProviderConfig {
            provider_id: "anthropic".to_owned(),
            display_name: "Anthropic".to_owned(),
            base_url: String::new(),
            enabled: true,
            default_model: "claude-test".to_owned(),
            custom_models: Vec::new(),
        },
        catalog_models: Vec::new(),
        has_api_key: true,
    }));
    assert!(model
        .providers
        .iter()
        .any(|row| row.config.provider_id == "anthropic" && row.has_api_key));

    model.apply_patch(AppPatch::SkillUpdated(SkillSummary {
        slug: "kept".to_owned(),
        name: "Kept".to_owned(),
        description: String::new(),
        category: "General".to_owned(),
        source_url: String::new(),
        enabled: true,
        has_scripts: false,
        has_references: false,
    }));
    assert_eq!(model.skills.len(), 1);
    model.apply_patch(AppPatch::SkillRemoved {
        slug: "kept".to_owned(),
    });
    assert!(model.skills.is_empty());
}

#[test]
fn voice_final_appends_without_clearing_and_partial_only_ghosts() {
    let mut model = AppModel {
        draft: "hello ".to_owned(),
        voice_listening: true,
        ..AppModel::default()
    };
    // A partial feeds the ghost line only; the draft stays untouched.
    model.apply_voice_transcript(true, "wor".to_owned(), String::new());
    assert_eq!(model.voice_partial, "wor");
    assert_eq!(model.draft, "hello ");
    assert!(model.voice_listening);
    // The final appends with exactly one space and stops listening.
    model.apply_voice_transcript(false, "world".to_owned(), String::new());
    assert_eq!(model.draft, "hello world");
    assert!(!model.voice_listening);
    assert!(model.voice_partial.is_empty());
    // Kurdish text appends verbatim; errors never touch the draft.
    model.apply_voice_transcript(false, "سڵاو".to_owned(), String::new());
    assert_eq!(model.draft, "hello world سڵاو");
    model.apply_voice_transcript(false, String::new(), "denied".to_owned());
    assert_eq!(model.draft, "hello world سڵاو");
    assert!(!model.voice_listening);
}

/// One API provider (default + catalog + custom models) and one ready
/// harness with a discovered XHigh slug, mirroring a phone snapshot.
fn role_test_model() -> AppModel {
    use mesa_proto::{
        HarnessId, HarnessInfo, HarnessModelEntry, HarnessState, ProviderConfig, ProviderInfo,
    };

    let mut model = AppModel {
        providers: vec![ProviderInfo {
            config: ProviderConfig {
                provider_id: "openai".to_owned(),
                display_name: "OpenRouter".to_owned(),
                base_url: "https://openrouter.ai/api/v1".to_owned(),
                enabled: true,
                default_model: "openai/gpt-5".to_owned(),
                custom_models: vec!["acme/tuned-1".to_owned()],
            },
            catalog_models: vec!["anthropic/claude-sonnet-4".to_owned()],
            has_api_key: true,
        }],
        ..AppModel::default()
    };
    model.harnesses.insert(
        HarnessId::Agy,
        HarnessInfo {
            id: HarnessId::Agy,
            state: HarnessState::Ready,
            installed: true,
            discovered_models: vec![HarnessModelEntry {
                slug: "gemini-4-neon-xhigh".to_owned(),
                display_name: "Gemini 4 Neon (XHigh)".to_owned(),
            }],
            ..HarnessInfo::default()
        },
    );
    model.selection.provider_id = "cli-agy".to_owned();
    model.selection.model_id = "default".to_owned();
    model
}

#[test]
fn role_options_offer_default_plus_provider_and_harness_models() {
    let options = role_test_model().role_model_options();
    // Default is first and names the row the runtime falls back to.
    assert_eq!(
        options.first().map(|row| row.1.as_str()),
        Some("Default (active chat model)")
    );
    assert_eq!(options[0].0, "");
    // Every header-picker model is routable, encoded with its provider.
    for value in [
        "openai::openai/gpt-5",
        "openai::anthropic/claude-sonnet-4",
        "openai::acme/tuned-1",
        "cli-agy::gemini-4-neon-xhigh",
    ] {
        assert!(
            options.iter().any(|(candidate, _)| candidate == value),
            "missing role option {value}"
        );
    }
    // Harness rows keep the friendly grouped label, thinking level and all.
    let (_, label) = options
        .iter()
        .find(|(value, _)| value == "cli-agy::gemini-4-neon-xhigh")
        .expect("harness role option");
    assert!(label.contains("XHigh"), "{label}");
}

#[test]
fn resolve_role_value_binds_bare_slugs_like_the_runtime() {
    let model = role_test_model();
    assert_eq!(model.resolve_role_value(""), "");
    assert_eq!(model.resolve_role_value("  "), "");
    // Encoded values pass through untouched.
    assert_eq!(
        model.resolve_role_value("openai::acme/tuned-1"),
        "openai::acme/tuned-1"
    );
    // Bare slugs bind to the active chat provider (cli-agy) first.
    assert_eq!(
        model.resolve_role_value("gemini-4-neon-xhigh"),
        "cli-agy::gemini-4-neon-xhigh"
    );
    // ...and otherwise to the provider offering that model.
    assert_eq!(
        model.resolve_role_value("acme/tuned-1"),
        "openai::acme/tuned-1"
    );
    // Unknown slugs survive verbatim so the picker can show them.
    assert_eq!(model.resolve_role_value("retired-model"), "retired-model");
}

fn file_content(rel: &str, content: &str, mtime_ns: u64) -> FileContent {
    FileContent {
        project_id: "p1".to_owned(),
        rel: rel.to_owned(),
        content: content.to_owned(),
        size_bytes: content.len() as u64,
        mtime_ns,
        content_sha256: "hash".to_owned(),
        binary: false,
    }
}

#[test]
fn file_content_save_and_stale_reemit_edit_semantics() {
    let mut model = AppModel::default();
    model.apply_file_content(file_content("a.rs", "one\n", 10));
    assert_eq!(model.files_draft, "one\n");
    assert!(!model.files_editing);

    // Editing the draft, then our own saved copy landing exits edit mode.
    model.files_editing = true;
    model.files_draft = "two\n".to_owned();
    model.apply_file_content(file_content("a.rs", "two\n", 20));
    assert!(!model.files_editing);
    assert_eq!(model.files_file.as_ref().expect("file").mtime_ns, 20);

    // Editing again: a differing re-emit (stale guard) keeps the draft
    // and edit mode, but refreshes the viewed file/mtime.
    model.files_editing = true;
    model.files_draft = "mine\n".to_owned();
    model.apply_file_content(file_content("a.rs", "theirs\n", 30));
    assert!(model.files_editing);
    assert_eq!(model.files_draft, "mine\n");
    assert_eq!(model.files_file.as_ref().expect("file").content, "theirs\n");

    // A different file always replaces the draft.
    model.apply_file_content(file_content("b.rs", "other\n", 40));
    assert!(!model.files_editing);
    assert_eq!(model.files_draft, "other\n");
}

#[test]
fn preview_console_is_bounded_to_500_lines() {
    let mut model = AppModel::default();
    let lines: Vec<String> = (0..520).map(|n| format!("line {n}")).collect();
    model.apply_preview_console(lines);
    assert_eq!(model.preview_console.len(), 500);
    assert_eq!(
        model.preview_console.first().map(String::as_str),
        Some("line 20")
    );
    model.apply_preview_console(vec!["line 520".to_owned()]);
    assert_eq!(model.preview_console.len(), 500);
    assert_eq!(
        model.preview_console.last().map(String::as_str),
        Some("line 520")
    );
}

#[test]
fn usage_footer_and_formatting() {
    use mesa_proto::{ChatMessage, MessageRole, MessageStatus};
    fn msg() -> ChatMessage {
        ChatMessage {
            id: "m1".to_owned(),
            session_id: "s1".to_owned(),
            role: MessageRole::Assistant,
            content: "hi".to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: Some(1200),
            output_tokens: Some(340),
            created_at_ms: 1,
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            cached_input_tokens: 800,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: 4200,
            usage_billing: "metered".to_owned(),
        }
    }
    assert_eq!(super::format_usd(4200), "$0.0042");
    assert_eq!(super::compact_tokens(999), "999");
    assert_eq!(super::compact_tokens(1200), "1.2k");
    assert_eq!(super::compact_tokens(3_400_000), "3.4M");
    assert_eq!(
        super::usage_footer_text(&msg()).as_deref(),
        Some("1.2k in · 800 cached · 340 out · $0.0042")
    );
    let mut sub = msg();
    sub.usage_billing = "subscription".to_owned();
    sub.usage_cost_micro_usd = 0;
    assert_eq!(
        super::usage_footer_text(&sub).as_deref(),
        Some("1.2k in · 800 cached · 340 out · $0.00 (Subscription)")
    );
    let mut bare = msg();
    bare.input_tokens = None;
    bare.output_tokens = None;
    bare.usage_billing = String::new();
    assert_eq!(super::usage_footer_text(&bare), None);
    let mut free = msg();
    free.input_tokens = None;
    free.output_tokens = None;
    free.usage_billing = "free".to_owned();
    assert_eq!(
        super::usage_footer_text(&free).as_deref(),
        Some("$0.00 (Free)")
    );
}

/// The footer for each billing class the runtime records. An OpenCode `:free`
/// turn with no price is `price unknown` (never `$0.00 (Free)`), and a priced
/// turn (an explicit override) shows its real cost. `mesa-ui` cannot depend on
/// `mesa-core`, so the classification itself is pinned in `mesa-core`.
#[test]
fn unpriced_turns_read_price_unknown_and_a_priced_turn_shows_its_cost() {
    use mesa_proto::{ChatMessage, MessageRole, MessageStatus};

    fn billed(billing: &str, cost: u64) -> ChatMessage {
        ChatMessage {
            id: "m1".to_owned(),
            session_id: "s1".to_owned(),
            role: MessageRole::Assistant,
            content: "hi".to_owned(),
            thinking: String::new(),
            status: MessageStatus::Complete,
            error_text: None,
            input_tokens: Some(1200),
            output_tokens: Some(340),
            created_at_ms: 1,
            attachment_names: Vec::new(),
            tool_trace: Vec::new(),
            thinking_steps: Vec::new(),
            cached_input_tokens: 0,
            thinking_tokens: 0,
            vision_images: 0,
            usage_cost_micro_usd: cost,
            usage_billing: billing.to_owned(),
        }
    }
    assert_eq!(
        super::usage_footer_text(&billed("unpriced", 0)).as_deref(),
        Some("1.2k in · 340 out · price unknown")
    );
    assert_eq!(
        super::usage_footer_text(&billed("metered", 4200)).as_deref(),
        Some("1.2k in · 340 out · $0.0042")
    );
}

#[test]
fn pilot_selftest_applier_stores_report_and_clears_running() {
    use mesa_proto::{PilotSelfTestReport, PilotSelfTestStep};

    let mut model = AppModel {
        pilot_selftest_running: true,
        ..AppModel::default()
    };
    let report = PilotSelfTestReport {
        passed: false,
        fgs_active: true,
        steps: vec![PilotSelfTestStep {
            name: "bg_screenshot".to_owned(),
            ok: false,
            ms: 42,
            detail: "mesa-pilot command_timeout after 42ms: boom".to_owned(),
        }],
    };
    model.apply_pilot_selftest(report.clone());
    assert!(!model.pilot_selftest_running);
    assert_eq!(model.pilot_selftest, Some(report));
}

#[test]
fn device_selftest_appliers_upsert_steps_and_store_report() {
    use mesa_proto::{DeviceSelfTestReport, DeviceSelfTestStatus, DeviceSelfTestStep};

    let mut model = AppModel::default();
    let running = DeviceSelfTestStep {
        step: "keystore".to_owned(),
        status: DeviceSelfTestStatus::Running,
        ms: 0,
        detail: String::new(),
    };
    model.apply_device_selftest_step(running);
    assert!(model.device_selftest_running);
    assert_eq!(model.device_selftest_steps.len(), 1);
    model.apply_device_selftest_step(DeviceSelfTestStep {
        step: "keystore".to_owned(),
        status: DeviceSelfTestStatus::Pass,
        ms: 42,
        detail: "sentinel ok".to_owned(),
    });
    assert_eq!(model.device_selftest_steps.len(), 1);
    assert_eq!(
        model.device_selftest_steps[0].status,
        DeviceSelfTestStatus::Pass
    );
    model.apply_device_selftest_report(DeviceSelfTestReport {
        markdown: "# Mesa Full Device Self-Test\n".to_owned(),
    });
    assert!(!model.device_selftest_running);
    assert_eq!(
        model.device_selftest_markdown.as_deref(),
        Some("# Mesa Full Device Self-Test\n")
    );
}

#[test]
fn table_live_text_streams_in_the_stream_signal_and_drops_when_settled() {
    use super::{table_status_settled, ActiveStreamState};
    use mesa_proto::{TableRunStatus, TableSeatDelta};

    let delta = |seat: &str, round: u32, text: &str| TableSeatDelta {
        run_id: "t1".to_owned(),
        seat_id: seat.to_owned(),
        round,
        text_delta: text.to_owned(),
        ..TableSeatDelta::default()
    };
    let mut stream = ActiveStreamState::default();
    stream.apply_table_delta(&delta("a", 1, "Hel"));
    stream.apply_table_delta(&delta("a", 1, "lo"));
    stream.apply_table_delta(&delta("chair", 3, "Verdict"));
    stream.apply_table_delta(&delta("a", 1, ""));
    assert_eq!(stream.table_live_text("t1", "a", 1), "Hello");
    assert_eq!(stream.table_live_text("t1", "a", 2), "");
    assert_eq!(stream.table_chair_live("t1"), "Verdict");
    // Another run is untouched by a settle.
    let mut other = delta("a", 1, "keep");
    other.run_id = "t2".to_owned();
    stream.apply_table_delta(&other);
    stream.drop_table_run("t1");
    assert_eq!(stream.table_live_text("t1", "a", 1), "");
    assert_eq!(stream.table_chair_live("t1"), "");
    assert_eq!(stream.table_live_text("t2", "a", 1), "keep");
    assert!(table_status_settled(TableRunStatus::Completed));
    assert!(!table_status_settled(TableRunStatus::Running));
    stream.clear();
    assert!(stream.table_live.is_empty());
}

fn prompt(request_id: &str, message_id: &str) -> mesa_proto::PermissionPrompt {
    mesa_proto::PermissionPrompt {
        request_id: request_id.to_owned(),
        session_id: message_id.to_owned(),
        source_label: "Claude".to_owned(),
        tool_name: "Bash".to_owned(),
        summary: String::new(),
        command_or_target: String::new(),
        input_preview: String::new(),
        session_rule_label: None,
        questions: Vec::new(),
    }
}

#[test]
fn permission_waiting_is_scoped_to_the_owning_message() {
    use super::{ActiveStreamState, QUIET_WARN_MS};
    let mut model = AppModel::default();
    let mut stream = ActiveStreamState::default();
    stream.begin_turn("A", 0);
    stream.begin_turn("B", 0);
    // B asks for permission 95 s in; A has been quiet the whole time.
    model.apply_permission_request(prompt("r1", "B"));
    model.apply_permission_request(prompt("r1", "B"));
    model.apply_permission_request(prompt("r2", "B"));
    assert!(model.is_waiting_on("B"));
    assert!(!model.is_waiting_on("A"));
    stream.sync_permission_waiting(&model.waiting_owners(), 95_000);
    assert_eq!(stream.clocks["A"].quiet_ms(95_000), Some(95_000));
    assert!(stream.clocks["A"].quiet_ms(95_000) >= Some(QUIET_WARN_MS));
    assert_eq!(stream.clocks["B"].quiet_ms(95_000), Some(0));
    // One of two prompts resolves: B still waits and is not restarted.
    model.apply_permission_resolved("r1");
    stream.sync_permission_waiting(&model.waiting_owners(), 100_000);
    assert_eq!(stream.clocks["B"].quiet_ms(100_000), Some(5_000));
    // Unknown resolution changes nothing.
    model.apply_permission_resolved("nope");
    stream.sync_permission_waiting(&model.waiting_owners(), 101_000);
    assert_eq!(stream.clocks["B"].quiet_ms(101_000), Some(6_000));
    // The last prompt resolving starts B's quiet time afresh; A is untouched.
    model.apply_permission_resolved("r2");
    stream.sync_permission_waiting(&model.waiting_owners(), 110_000);
    assert_eq!(stream.clocks["B"].quiet_ms(110_000), Some(0));
    assert_eq!(stream.clocks["A"].quiet_ms(110_000), Some(110_000));
}

#[test]
fn permission_sync_never_resurrects_a_finished_turn_and_survives_reattach() {
    use super::ActiveStreamState;
    let mut model = AppModel::default();
    let mut stream = ActiveStreamState::default();
    stream.begin_turn("B", 0);
    model.apply_permission_request(prompt("r1", "B"));
    stream.sync_permission_waiting(&model.waiting_owners(), 1_000);
    // Finishing the turn removes its clock; the clock is not recreated.
    let _ = stream.take("B");
    model.apply_permission_resolved("r1");
    stream.sync_permission_waiting(&model.waiting_owners(), 2_000);
    assert!(stream.clocks.is_empty());
    // Reattach while B is still waiting: the anchor adopts the state, and a
    // later resolution restarts the quiet time afresh.
    model.apply_permission_request(prompt("r3", "B"));
    stream.anchor_clock("B", 30_000, 500, model.is_waiting_on("B"));
    stream.sync_permission_waiting(&model.waiting_owners(), 600);
    assert_eq!(stream.clocks["B"].quiet_ms(600), Some(30_100));
    model.apply_permission_resolved("r3");
    stream.sync_permission_waiting(&model.waiting_owners(), 700);
    assert_eq!(stream.clocks["B"].quiet_ms(700), Some(0));
}

/// A chat row for the paging and streaming tests above.
fn chat_row(id: &str, at: u64, status: mesa_proto::MessageStatus) -> mesa_proto::ChatMessage {
    use mesa_proto::{ChatMessage, MessageRole};
    ChatMessage {
        id: id.to_owned(),
        session_id: "s1".to_owned(),
        role: MessageRole::Assistant,
        content: String::new(),
        thinking: String::new(),
        status,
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
    }
}

#[test]
fn apply_page_prepends_only_unloaded_rows_at_every_size() {
    use super::message_view;
    use mesa_proto::{MessagePage, MessageStatus};

    for count in [10, 100, 500] {
        // Loaded: the newer half. The page: everything, so the loaded half
        // overlaps and must not be duplicated or replaced.
        let loaded = (count..2 * count)
            .map(|i| {
                message_view(chat_row(
                    &format!("m{i}"),
                    i as u64,
                    MessageStatus::Complete,
                ))
            })
            .collect();
        let mut model = AppModel {
            active_session_id: Some("s1".to_owned()),
            messages: loaded,
            has_more: true,
            ..AppModel::default()
        };
        let page = MessagePage {
            session_id: "s1".to_owned(),
            messages: (0..2 * count)
                .map(|i| chat_row(&format!("m{i}"), i as u64, MessageStatus::Complete))
                .collect(),
            has_more: false,
        };
        model.apply_page(page);
        let ids: Vec<String> = model
            .messages
            .iter()
            .map(|view| view.msg.id.clone())
            .collect();
        let expected: Vec<String> = (0..2 * count).map(|i| format!("m{i}")).collect();
        assert_eq!(ids, expected, "{count} rows");
        assert!(!model.has_more);
        // A page for another session never touches the active list.
        let stray = MessagePage {
            session_id: "other".to_owned(),
            messages: vec![chat_row("x", 0, MessageStatus::Complete)],
            has_more: true,
        };
        model.apply_page(stray);
        assert_eq!(model.messages.len(), 2 * count);
        assert!(!model.has_more);
    }
}

#[test]
fn a_reply_streams_while_history_changes_and_settles_once() {
    use std::sync::Arc;

    use super::{message_view, ActiveStreamState};
    use mesa_proto::{MessagePage, MessageStatus, StreamDelta, StreamFinished, ToolCallDelta};

    let mut model = AppModel {
        active_session_id: Some("s1".to_owned()),
        messages: vec![
            message_view(chat_row("old", 1, MessageStatus::Complete)),
            message_view(chat_row("m1", 2, MessageStatus::Streaming)),
        ],
        ..AppModel::default()
    };
    let mut stream = ActiveStreamState::default();
    let delta = |text: &str, thinking: &str| StreamDelta {
        session_id: "s1".to_owned(),
        message_id: "m1".to_owned(),
        text_delta: text.to_owned(),
        thinking_delta: thinking.to_owned(),
        tool_call: None,
    };
    let call = |id: &str, result: Option<&str>, failed: bool| StreamDelta {
        tool_call: Some(ToolCallDelta {
            id: id.to_owned(),
            name: "read_file".to_owned(),
            arguments: "{}".to_owned(),
            result: result.map(str::to_owned),
            failed,
        }),
        ..delta("", "")
    };
    let finish = |status: MessageStatus| StreamFinished {
        session_id: "s1".to_owned(),
        message_id: "m1".to_owned(),
        status,
        error_text: None,
        input_tokens: Some(10),
        output_tokens: Some(5),
        capped: false,
        cached_input_tokens: None,
        thinking_tokens: None,
        vision_images: None,
        usage_cost_micro_usd: 42,
        usage_billing: "metered".to_owned(),
    };

    // Thinking-only updates: no block, no text, no tool.
    stream.apply_delta(delta("", "pondering"), Some(&model.messages[1]));
    stream.apply_delta(delta("", " on"), None);
    assert_eq!(stream.by_id["m1"].thinking, "pondering on");
    assert!(stream.by_id["m1"].content.is_empty());
    assert_eq!(stream.by_id["m1"].doc.completed_len(), 0);

    // Prose, then an unfinished fence: the fence waits in the tail.
    stream.apply_delta(delta("Intro\n\n```rust\nfn main() {}\n", ""), None);
    assert_eq!(stream.by_id["m1"].doc.completed_len(), 1);
    assert!(stream.by_id["m1"].doc.tail_view().open_fence.is_some());

    // A text delta reuses the settled block (same shared allocation).
    let block = stream.by_id["m1"].doc.completed[0].clone();
    stream.apply_delta(delta("More prose", ""), None);
    assert!(Arc::ptr_eq(&block, &stream.by_id["m1"].doc.completed[0]));

    // Tools start, then a text delta keeps the shared trace untouched.
    stream.apply_delta(call("c1", None, false), None);
    stream.apply_delta(call("c2", None, false), None);
    let held = Arc::clone(&stream.by_id["m1"].tool_trace);
    stream.apply_delta(delta("text after tools", ""), None);
    assert!(Arc::ptr_eq(&held, &stream.by_id["m1"].tool_trace));
    drop(held);

    // Results arrive out of order and update by id; trace order is kept.
    stream.apply_delta(call("c2", Some("ok"), false), None);
    stream.apply_delta(call("c1", Some("boom"), true), None);
    let trace = &stream.by_id["m1"].tool_trace;
    let order: Vec<&str> = trace.iter().map(|call| call.id.as_str()).collect();
    assert_eq!(order, ["c1", "c2"]);
    assert_eq!(trace[0].result.as_deref(), Some("boom"));
    assert!(trace[0].failed);
    assert_eq!(trace[1].result.as_deref(), Some("ok"));

    // History changes mid-stream: an older page lands above the reply.
    model.apply_page(MessagePage {
        session_id: "s1".to_owned(),
        messages: vec![chat_row("older", 0, MessageStatus::Complete)],
        has_more: false,
    });
    assert_eq!(model.messages[0].msg.id, "older");
    stream.apply_delta(delta(" end", ""), None);

    // Finish once: the entry leaves the stream and folds into the row.
    let taken = stream.take("m1");
    assert!(stream.take("m1").is_none());
    model.apply_finished(finish(MessageStatus::Complete), taken.as_ref());
    // A duplicate finish (reattach replay) has no entry left to merge.
    model.apply_finished(finish(MessageStatus::Complete), None);
    let view = model
        .messages
        .iter()
        .find(|view| view.msg.id == "m1")
        .expect("settled row");
    assert!(view.msg.content.contains("More prose"));
    assert!(view.msg.content.ends_with(" end"));
    assert_eq!(view.msg.thinking, "pondering on");
    assert_eq!(view.msg.status, MessageStatus::Complete);
    assert!(view.live_trace.is_none());
    assert_eq!(view.tool_calls().len(), 2);
    assert_eq!(view.tool_calls()[0].result.as_deref(), Some("boom"));
    assert_eq!(model.messages.len(), 3);
}
