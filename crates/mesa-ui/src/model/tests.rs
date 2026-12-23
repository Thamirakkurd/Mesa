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
        detail: String::new(),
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
        tool_places: Vec::new(),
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
        model_names: Vec::new(),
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
fn assistant_settings_patch_unlocks_the_disclosure_gate() {
    use mesa_proto::{AppPatch, AssistantBackendKind, AssistantSettings};

    let mut model = AppModel::default();
    model.assistant.settings.backend = AssistantBackendKind::OpenAiRealtime;
    assert!(!model.assistant.can_start(""), "nothing accepted yet");

    // What the daemon broadcasts after AcceptAssistantDisclosure.
    let accepted = AssistantSettings {
        disclosure_accepted: true,
        disclosed_providers: vec!["openai".to_owned()],
        backend: AssistantBackendKind::OpenAiRealtime,
        ..AssistantSettings::default()
    };
    model.apply_patch(AppPatch::SettingChanged {
        key: "assistant_settings".to_owned(),
        value_json: serde_json::to_string(&accepted).expect("serialize settings"),
    });

    assert!(model.assistant.settings.disclosure_accepted);
    assert_eq!(model.assistant.settings.disclosed_providers, ["openai"]);
    assert!(
        model.assistant.can_start(""),
        "the gate must open for the current backend right after accepting"
    );
}

#[test]
fn malformed_assistant_settings_patch_is_ignored() {
    use mesa_proto::{AppPatch, AssistantBackendKind};

    let mut model = AppModel::default();
    model.assistant.settings.backend = AssistantBackendKind::OpenAiRealtime;
    model.apply_patch(AppPatch::SettingChanged {
        key: "assistant_settings".to_owned(),
        value_json: "not json".to_owned(),
    });
    assert!(!model.assistant.settings.disclosure_accepted);
    assert!(!model.assistant.can_start(""));
}

#[test]
fn assistant_status_error_reaches_the_banner() {
    use mesa_proto::{AssistantBackendKind, AssistantStatus};

    let mut model = AppModel::default();
    model.assistant.apply_status(AssistantStatus {
        running: false,
        label: "Error".to_owned(),
        mode: Default::default(),
        backend: AssistantBackendKind::Planner,
        error: "No API key set for deepseek".to_owned(),
        ..AssistantStatus::default()
    });
    assert_eq!(model.assistant.status.error, "No API key set for deepseek");
    assert!(!model.assistant.status.running);
    // A fresh start clears the old error.
    model.assistant.apply_status(AssistantStatus {
        running: true,
        label: "Listening".to_owned(),
        mode: Default::default(),
        backend: AssistantBackendKind::Planner,
        error: String::new(),
        ..AssistantStatus::default()
    });
    assert!(model.assistant.status.error.is_empty());
}

#[test]
fn assistant_disclosure_matches_daemon_provider_ids() {
    use mesa_proto::{AssistantBackendKind, AssistantSettings};

    let mut model = AppModel::default();
    model.assistant.settings = AssistantSettings {
        disclosure_accepted: true,
        disclosed_providers: vec!["deepseek".to_owned()],
        backend: AssistantBackendKind::Planner,
        provider_id: "deepseek".to_owned(),
        ..AssistantSettings::default()
    };
    assert!(model.assistant.can_start(""), "cloud model disclosed");
    // Local GGUF stays on-device: no cloud consent is needed.
    model.assistant.settings.provider_id = "local-gguf".to_owned();
    assert!(model.assistant.can_start(""));
    // A realtime backend still needs its vendor.
    model.assistant.settings.backend = AssistantBackendKind::GeminiLive1;
    assert!(!model.assistant.can_start(""));
    model
        .assistant
        .settings
        .disclosed_providers
        .push("google".to_owned());
    assert!(model.assistant.can_start(""));
}

#[test]
fn assistant_model_pick_is_carried_by_the_settings_patch() {
    use mesa_proto::{AppPatch, AssistantBackendKind, AssistantSettings};

    let mut model = AppModel::default();
    let picked = AssistantSettings {
        backend: AssistantBackendKind::Planner,
        provider_id: "local-gguf".to_owned(),
        model_id: "qwen2.5-3b.gguf".to_owned(),
        ..AssistantSettings::default()
    };
    model.apply_patch(AppPatch::SettingChanged {
        key: "assistant_settings".to_owned(),
        value_json: serde_json::to_string(&picked).expect("serialize settings"),
    });
    assert_eq!(
        model.assistant.settings.backend,
        AssistantBackendKind::Planner
    );
    assert_eq!(model.assistant.settings.provider_id, "local-gguf");
    assert_eq!(model.assistant.settings.model_id, "qwen2.5-3b.gguf");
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
            model_names: Vec::new(),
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
            tool_places: Vec::new(),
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
        super::usage_footer_text(&msg(), None, 0).as_deref(),
        Some("1.2k in · 800 cached · 340 out · $0.0042")
    );
    let mut sub = msg();
    sub.usage_billing = "subscription".to_owned();
    sub.usage_cost_micro_usd = 0;
    assert_eq!(
        super::usage_footer_text(&sub, None, 0).as_deref(),
        Some("1.2k in · 800 cached · 340 out · $0.00 (Subscription)")
    );
    let limit = |key: &str, percent, resets_at_ms| mesa_proto::PlanLimit {
        key: key.to_owned(),
        percent,
        resets_at_ms,
    };
    let plan = mesa_proto::PlanUsage {
        limits: vec![
            limit("five_hour", 42, 100),
            limit("seven_day", 13, 900),
            limit("seven_day_opus", 7, 0),
        ],
        ..mesa_proto::PlanUsage::default()
    };
    // The 5 hours are over at 500: they start again with nothing used.
    assert_eq!(
        super::usage_footer_text(&sub, Some(&plan), 500).as_deref(),
        Some("1.2k in · 800 cached · 340 out\n5 hours 0% · Week 13%")
    );
    let mut bare = msg();
    bare.input_tokens = None;
    bare.output_tokens = None;
    bare.usage_billing = String::new();
    assert_eq!(super::usage_footer_text(&bare, None, 0), None);
    let mut free = msg();
    free.input_tokens = None;
    free.output_tokens = None;
    free.usage_billing = "free".to_owned();
    assert_eq!(
        super::usage_footer_text(&free, None, 0).as_deref(),
        Some("$0.00 (Free)")
    );
}

#[test]
fn an_opened_chat_has_its_steps_between_the_same_words() {
    let call = |id: &str| mesa_proto::ToolCallDelta {
        id: id.to_owned(),
        name: "Bash".to_owned(),
        arguments: String::new(),
        result: Some("ok".to_owned()),
        failed: false,
    };
    let mut msg = mesa_proto::ChatMessage {
        id: "m1".to_owned(),
        session_id: "s1".to_owned(),
        role: mesa_proto::MessageRole::Assistant,
        content: "First.\n\nThen this.\n\nThe end.".to_owned(),
        thinking: String::new(),
        status: mesa_proto::MessageStatus::Complete,
        error_text: None,
        input_tokens: None,
        output_tokens: None,
        created_at_ms: 1,
        attachment_names: Vec::new(),
        tool_trace: vec![call("a"), call("b"), call("c")],
        thinking_steps: Vec::new(),
        tool_places: vec![0, 8, 8],
        cached_input_tokens: 0,
        thinking_tokens: 0,
        vision_images: 0,
        usage_cost_micro_usd: 0,
        usage_billing: String::new(),
    };
    let view = super::message_view(msg.clone());
    let marks: Vec<_> = view
        .tool_marks
        .iter()
        .map(|(at, id)| (*at, id.as_str()))
        .collect();
    assert_eq!(marks, [(0, "a"), (1, "b"), (1, "c")]);
    assert_eq!(view.doc.completed_len(), 3);
    // An answer from before the places were kept, and one that lost its text.
    msg.tool_places.clear();
    assert!(super::message_view(msg.clone()).tool_marks.is_empty());
    msg.tool_places = vec![900, 900, 900];
    assert_eq!(super::message_view(msg).tool_marks.len(), 3);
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
