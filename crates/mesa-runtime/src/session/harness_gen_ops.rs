//! Headless harness turns wired into the normal assistant turn lifecycle.
//!
//! Both CLIs run as native ARM64 binaries inside the Ubuntu guest. Mesa
//! only relays their NDJSON deltas; it implements no tool loop of its own.

use mesa_proto::{HarnessId, HarnessState, ThinkingLevel, LIVE_HINT};
use tokio::sync::{mpsc, oneshot};

use super::handoff::{format_chat_handoff, format_unseen_runs};
use super::{CliSetup, Session};
use crate::attachments::{
    choose_video_strategy, guest_path_for, AttachmentKind, StagedAttachment, VideoStrategy,
};
use crate::conv_writer::ConvCmd;
use crate::harness::{self, HarnessRun, NextTurn, Steer};

fn harness_source_prefix(id: HarnessId) -> &'static str {
    match id {
        HarnessId::Agy => "Antigravity",
        HarnessId::Claude => "Claude",
        HarnessId::Deepseek => "DeepSeek",
        HarnessId::Codex => "ChatGPT",
    }
}

fn harness_effort(id: HarnessId, thinking: ThinkingLevel) -> Option<String> {
    if id == HarnessId::Claude {
        harness::claude_effort_value(thinking).map(str::to_owned)
    } else {
        None
    }
}

/// How to work with a user who talks while the work goes on.
pub(super) const WORK_HINT: &str = "The user may write to you while you work, and you read it \
between two steps. Answer first, in one or two sentences, then go on with your work together \
with what they ask for. Do not start over.";

/// For a CLI that was ended after a step, because it cannot read anything between two.
const BROKEN_OFF: &str = "[While you worked]\nThe user wrote this while you were still working. \
Mesa let your last step finish and paused you there. Answer first, in one or two sentences, then \
go on with your work together with what the user asks for. Do not start over.";

/// The first message of a CLI's conversation also tells what Mesa's chat can do. A command
/// of the CLI only works at the very beginning, so it stays alone.
fn with_hints(prompt: String) -> String {
    if prompt.starts_with('/') {
        return prompt;
    }
    let mark = if prompt.contains("[Current message]") {
        ""
    } else {
        "[Current message]\n"
    };
    format!("[About this chat]\n{LIVE_HINT}\n{WORK_HINT}\n\n{mark}{prompt}")
}

impl Session {
    /// Effort flag for a harness run outside the composer (Orchestrator
    /// sections, Table seats): reuse the chat session's persisted level.
    pub(super) async fn session_harness_effort(
        &self,
        id: HarnessId,
        session_id: &str,
    ) -> Option<String> {
        if id != HarnessId::Claude {
            return None;
        }
        let level = self.get_session(session_id).await?.thinking_level;
        harness_effort(id, level)
    }

    /// Begin one harness turn after the placeholder row is already inserted.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn on_send_harness_message(
        &mut self,
        session_id: &str,
        assistant_id: &str,
        provider_id: &str,
        model_id: &str,
        thinking: ThinkingLevel,
        text: &str,
        allow_pilot_arm: bool,
    ) {
        let Some(harness) = HarnessId::parse(provider_id) else {
            return;
        };
        let resolved_model =
            selected_harness_model(model_id, &self.harness_prefs.get(harness).model_override);
        // Chips claimed for this turn must not leak into the next one.
        let attachments = std::mem::take(&mut self.pending_turn_attachments);
        let mut prompt = self
            .harness_prompt(session_id, provider_id, &resolved_model, text, &attachments)
            .await;
        if let Some(note) = self.draft_note(session_id).await {
            prompt = format!("{prompt}\n\n{note}");
        }
        let info = &self.harnesses[harness.index()];
        let not_installed =
            !info.accepts_turns() && (!info.installed || info.state == HarnessState::NotInstalled);
        if !info.accepts_turns() {
            let error = if not_installed {
                format!(
                    "{} is not installed. Open Providers & Models to install it.",
                    harness.cli_name()
                )
            } else {
                format!(
                    "{} is still setting up. Try again shortly.",
                    harness.cli_name()
                )
            };
            self.fail_without_key(assistant_id, session_id, error).await;
            return;
        }
        if harness == HarnessId::Deepseek {
            // The key reaches the guest only through the mode-0600
            // credentials file, refreshed from the vault for this turn.
            self.apply_deepseek_credentials();
        }
        let mut prefs = self.harness_prefs.get(harness).clone();
        // "CLI default" means auto-approve inside Mesa: a per-command
        // approval sheet stalls unattended and backgrounded turns.
        if prefs.permission_mode.trim().is_empty() {
            prefs.permission_mode = "auto".to_owned();
        }
        // Both CLIs persist an opaque conversation/session id: agy sends it in
        // `init`/`result`, Claude in `system`/`result`. Resume on follow-ups.
        // When starting a fresh CLI session in an existing chat (e.g. after
        // switching models or from Orchestrator/API mode), prepend a bounded
        // transcript of the prior messages and runs so context is preserved.
        let resume = self.cli_session_id(session_id, harness).await;
        let with = |handoff: String| match handoff.as_str() {
            "" => prompt.clone(),
            handoff => format!("{handoff}\n\n[Current message]\n{prompt}"),
        };
        let fresh = self
            .prior_chat_context(session_id, provider_id, Some(assistant_id), Some(text))
            .await;
        let (prompt, fresh_prompt) = if resume.is_some() {
            let unseen = self
                .unseen_runs(session_id, provider_id, assistant_id)
                .await;
            // It made way for these words, and only knows that it was ended.
            let broken_off = self.broken_off.take().is_some_and(|id| id == session_id);
            let lead = [unseen.as_str(), if broken_off { BROKEN_OFF } else { "" }];
            let lead: Vec<&str> = lead.into_iter().filter(|part| !part.is_empty()).collect();
            (with(lead.join("\n\n")), Some(with_hints(with(fresh))))
        } else {
            (with_hints(with(fresh)), None)
        };
        let guest_cwd = self
            .project_of_chat(session_id)
            .await
            .map(|project| format!("/workspace/{}", project.root_path));
        if guest_cwd.is_none() {
            self.sync_legacy_general_attachments(session_id).await;
        }
        let Some(launcher) = self.shared.launcher() else {
            self.fail_without_key(
                assistant_id,
                session_id,
                "Shell launcher unavailable".to_owned(),
            )
            .await;
            return;
        };
        let model = selected_harness_model(model_id, &prefs.model_override);
        let pilot_capable = self.is_pilot_capable_harness().await;
        let read_only = self.section.settings.enabled && self.section.settings.read_only;
        let mut extra_env = crate::git::github_env(self.shared.provider_key("git_pat").as_deref());
        extra_env.extend(self.own_tasks_env(session_id));
        let before = self.begin_checkpoint(assistant_id, session_id).await;
        // Mesa does not see when a CLI writes, so the state is taken before it starts.
        if let Some(before) = &before {
            before.taken_soon().await;
        }
        let handle = self.insert_live_gen(assistant_id, session_id, provider_id, &model);
        let pilot = self.shared.pilot();
        if pilot_capable {
            pilot.register_harness(
                assistant_id,
                handle.generation_id,
                handle.token.clone(),
                allow_pilot_arm,
            );
        }
        // Registration can rotate the lease when starting after Stop. Never
        // reuse a client that still holds a socket from an earlier lease.
        let setup = CliSetup {
            harness,
            model: model.clone(),
            permission_mode: prefs.permission_mode.clone(),
            read_only,
            effort: harness_effort(harness, thinking),
            guest_cwd: guest_cwd.clone(),
            extra_env,
            pilot: pilot_capable.then(|| pilot.bridge_lease()),
        };
        let open = self
            .open_cli
            .take()
            .filter(|cli| cli.session_id == session_id && cli.setup == setup)
            .filter(|cli| {
                cli.setup
                    .pilot
                    .is_none_or(|lease| pilot.bridge_is_current(lease))
            })
            .map(|cli| cli.say)
            .filter(|say| !say.is_closed());
        let (say, steer) = mpsc::unbounded_channel();
        let next = NextTurn {
            message_id: assistant_id.to_owned(),
            generation_id: handle.generation_id,
            token: handle.token.clone(),
            prompt: prompt.clone(),
            fresh_prompt: fresh_prompt.clone(),
        };
        let went_on = open.filter(|open| open.send(Steer::Turn(Box::new(next))).is_ok());
        let is_open = went_on.is_some();
        let say = went_on.unwrap_or(say);
        let stays = match harness {
            HarnessId::Claude | HarnessId::Codex => true,
            HarnessId::Agy => !self.agy_one_prompt,
            // It ends with its answer.
            HarnessId::Deepseek => false,
        };
        if let Some(gen) = self.gens.get_mut(assistant_id) {
            gen.prompt_hint = text.to_owned();
            gen.before = before;
            gen.steer = stays.then_some(say);
            gen.cli = Some(setup.clone());
        }
        if is_open {
            return;
        }
        let plan_mode = read_only
            || crate::harness::effective_perm_mode(&prefs.permission_mode, false)
                == Some(crate::harness::PermMode::Plan);
        // With auto-approve, only the model's own questions come this way.
        let permission_tx = harness.asks().then(|| self.permission_tx());
        let model_label = selected_harness_model(model_id, &prefs.model_override);
        // General chats get a private /workspace in harness::run. Never
        // pass the parent directory containing all projects to them.
        let workspace = guest_cwd.as_ref().map(|_| self.shared.workspace_root());
        let run = HarnessRun {
            id: harness,
            message_id: assistant_id.to_owned(),
            generation_id: handle.generation_id,
            token: handle.token,
            events: self.gen_tx.clone(),
            launcher,
            workspace,
            guest_cwd,
            prompt,
            model: model_label.clone(),
            permission_mode: prefs.permission_mode,
            // Global Orchestrator safety switch: forces plan-equivalent flags.
            read_only,
            resume,
            fresh_prompt,
            steer: stays.then_some(steer),
            extra_env: setup.extra_env,
            permission_tx,
            chat_session_id: session_id.to_owned(),
            source_label: format!("{} · {model_label}", harness_source_prefix(harness)),
            plan_mode,
            effort: setup.effort,
            agy_settings: None,
            pilot: pilot_capable.then_some(pilot),
        };
        tokio::spawn(harness::run(run));
    }

    /// The user's words with the staged chips. CLIs like Claude and Gemini open `@<path>`
    /// mentions inline, so an image is read even when the user sent no text. Paths are
    /// guest-absolute (`/workspace/…`), as the footer lists.
    pub(super) async fn harness_prompt(
        &self,
        session_id: &str,
        provider_id: &str,
        model_id: &str,
        text: &str,
        attachments: &[StagedAttachment],
    ) -> String {
        if attachments.is_empty() {
            return text.to_owned();
        }
        let project = self
            .project_of_chat(session_id)
            .await
            .map(|project| project.root_path)
            .unwrap_or_default();
        let (expanded, needs_video_hint) =
            expand_harness_attachments(provider_id, model_id, attachments);
        let mentions: Vec<String> = expanded
            .iter()
            .map(|item| {
                let relative = crate::attachments::attachment_relative(&item.local_path);
                format!("@{}", guest_path_for(&project, &relative))
            })
            .collect();
        let mentions = mentions.join("\n");
        let footer = attachment_footer(&project, &expanded, needs_video_hint);
        let parts = [text, &mentions].map(str::trim);
        let words: Vec<&str> = parts.into_iter().filter(|part| !part.is_empty()).collect();
        format!("{}\n\n{footer}", words.join("\n"))
    }

    /// Read the persisted CLI id used for Claude's `--resume` or agy's
    /// `--conversation` on a follow-up turn in the same chat session.
    async fn cli_session_id(&self, session_id: &str, harness: HarnessId) -> Option<String> {
        let (reply, receiver) = oneshot::channel();
        self.conv(ConvCmd::GetHarnessSession {
            session_id: session_id.to_owned(),
            harness: harness.as_str().to_owned(),
            reply,
        });
        receiver.await.ok().and_then(|result| result.ok()).flatten()
    }

    /// Bounded transcript of recent chat messages and Orchestrator runs in
    /// `session_id`, used when switching models or modes inside the same chat.
    pub(super) async fn prior_chat_context(
        &self,
        session_id: &str,
        provider_id: &str,
        skip_assistant_id: Option<&str>,
        skip_latest_user: Option<&str>,
    ) -> String {
        let ctx = self.load_generation_context(session_id, provider_id).await;
        let runs = self.load_session_runs(session_id).await;
        format_chat_handoff(&ctx.history, &runs, skip_assistant_id, skip_latest_user)
    }

    /// The Orchestrator runs in this chat that a resumed CLI session has not seen: it holds
    /// its own history up to its last reply.
    async fn unseen_runs(&self, session_id: &str, provider_id: &str, assistant_id: &str) -> String {
        let runs = self.load_session_runs(session_id).await;
        if runs.is_empty() {
            return String::new();
        }
        let ctx = self.load_generation_context(session_id, provider_id).await;
        format_unseen_runs(&ctx.history, &runs, Some(assistant_id))
    }
}

/// Expand internal video keyframes only for CLIs/models that cannot read
/// video natively, keeping native-video models (e.g. `cli-agy` Gemini) clean.
fn expand_harness_attachments<'a>(
    provider_id: &str,
    model_id: &str,
    attachments: &'a [StagedAttachment],
) -> (Vec<&'a StagedAttachment>, bool) {
    let mut expanded = Vec::with_capacity(attachments.len());
    let mut needs_video_hint = false;
    for item in attachments {
        expanded.push(item);
        if item.kind == AttachmentKind::Video {
            let native = matches!(
                choose_video_strategy(provider_id, model_id, item.size_bytes, 0.0),
                VideoStrategy::NativeVideo
            );
            if !native {
                needs_video_hint = true;
                expanded.extend(item.video_frames.iter());
            }
        }
    }
    (expanded, needs_video_hint)
}

/// Reference staged chips by guest path; the CLI reads them itself.
fn attachment_footer(
    project: &str,
    attachments: &[&StagedAttachment],
    needs_video_hint: bool,
) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let mut lines = vec!["[Attached files]".to_owned()];
    for item in attachments {
        let relative = crate::attachments::attachment_relative(&item.local_path);
        lines.push(format!(
            "- {} ({}, {}): {}",
            item.name,
            item.kind,
            item.mime,
            guest_path_for(project, &relative)
        ));
    }
    if needs_video_hint {
        lines.push(VIDEO_HINT.to_owned());
    }
    lines.join("\n")
}

/// Footer guidance so any CLI agent can see video motion through still frames.
const VIDEO_HINT: &str = "Videos are pre-sampled into the evenly spaced `-frame-NN.jpg` \
     keyframes listed above: open them in order to follow motion, animation and UI changes. \
     If none are listed, sample frames yourself, e.g. \
     `ffmpeg -i <video> -vf fps=2,scale=768:-2 /tmp/frames/%02d.jpg` (create /tmp/frames first).";

/// Exact `--model` slug for one harness turn.
///
/// A selected discovered slug always reaches the CLI verbatim; `default` (or an
/// empty pick) falls back to the saved override, and only an empty result omits
/// `--model` so the CLI keeps its own default.
pub(crate) fn selected_harness_model(model_id: &str, override_model: &str) -> String {
    match model_id.trim() {
        "" | "default" => override_model.trim().to_owned(),
        picked => picked.to_owned(),
    }
}

#[cfg(test)]
#[path = "harness_gen_ops_tests.rs"]
mod open_cli_tests;

#[cfg(test)]
mod tests {
    use super::{attachment_footer, expand_harness_attachments, selected_harness_model};
    use crate::attachments::{AttachmentKind, StagedAttachment};

    fn sample_video_with_frame() -> StagedAttachment {
        let frame = StagedAttachment {
            id: "att-f1".to_owned(),
            name: "clip-frame-01.jpg".to_owned(),
            mime: "image/jpeg".to_owned(),
            size_bytes: 128,
            guest_path: String::new(),
            local_path: "/data/p/.mesa/attachments/s1/att-f1-clip-frame-01.jpg".to_owned(),
            thumbnail: String::new(),
            kind: AttachmentKind::Image,
            detail: String::new(),
            video_frames: Vec::new(),
        };
        StagedAttachment {
            id: "att-v1".to_owned(),
            name: "clip.mp4".to_owned(),
            mime: "video/mp4".to_owned(),
            size_bytes: 1024,
            guest_path: String::new(),
            local_path: "/data/p/.mesa/attachments/s1/att-v1-clip.mp4".to_owned(),
            thumbnail: String::new(),
            kind: AttachmentKind::Video,
            detail: "0:11".to_owned(),
            video_frames: vec![frame],
        }
    }

    #[test]
    fn harness_attachments_expand_video_frames_only_for_non_native_models() {
        let videos = [sample_video_with_frame()];
        let (agy_items, agy_hint) =
            expand_harness_attachments("cli-agy", "gemini-4-neon-xhigh", &videos);
        assert_eq!(agy_items.len(), 1);
        assert!(!agy_hint);
        let agy_footer = attachment_footer("mesa", &agy_items, agy_hint);
        assert!(agy_footer.contains("clip.mp4"));
        assert!(!agy_footer.contains("clip-frame-01.jpg"));
        assert!(!agy_footer.contains("pre-sampled"));

        let (claude_items, claude_hint) =
            expand_harness_attachments("cli-claude", "sonnet", &videos);
        assert_eq!(claude_items.len(), 2);
        assert!(claude_hint);
        let claude_footer = attachment_footer("mesa", &claude_items, claude_hint);
        assert!(claude_footer.contains("clip.mp4"));
        assert!(claude_footer.contains("clip-frame-01.jpg"));
        assert!(claude_footer.contains("pre-sampled"));
    }

    #[test]
    fn discovered_slugs_reach_the_cli_verbatim() {
        for slug in [
            "gemini-4-neon-xhigh",
            "claude-opus-5-5-high",
            "gemini-pro-orchestrator",
        ] {
            assert_eq!(selected_harness_model(slug, ""), slug);
        }
        let padded = selected_harness_model(" gemini-4-carbon-low ", "sonnet");
        assert_eq!(padded, "gemini-4-carbon-low");
    }

    #[test]
    fn explicit_default_falls_back_to_the_saved_override() {
        assert_eq!(selected_harness_model("default", ""), "");
        assert_eq!(selected_harness_model("", ""), "");
        assert_eq!(selected_harness_model("default", "sonnet"), "sonnet");
        assert_eq!(selected_harness_model("default", "  "), "");
    }
}
