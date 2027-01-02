//! A chat with small stand-ins for the CLIs. What they say was recorded from Claude Code
//! 2.1.357, and is what Antigravity's documentation says about `--input-format stream-json`.

use std::sync::Arc;
use std::time::Duration;

use mesa_core::SqliteStore;
use mesa_proto::{ClientBody, DaemonBody, HarnessId, HarnessState, MessageRole, ThinkingLevel};
use tokio::sync::mpsc;

use super::super::Session;
use crate::generation::GenEvent;
use crate::shared::Shared;
use crate::shell::ShellLauncher;
use crate::transport::RecordingTransport;
use crate::writer::{spawn_writer, WriterCmd};

const CLAUDE: &str = r#"
say() { printf '%s\n' "$1"; }
text() { say "{\"type\":\"stream_event\",\"event\":{\"delta\":{\"type\":\"text_delta\",\"text\":\"$1\"}}}"; }
init='{"type":"system","subtype":"init","session_id":"s-1","capabilities":["msg_lifecycle_v1"]}'
result='{"type":"result","subtype":"success","result":"x","usage":{"input_tokens":2,"output_tokens":1}}'
while IFS= read -r line; do
  case "$line" in
    *control_request*) printf 'control\n' >> "$log" ;;
    *WORK*) say "$init"; text 'I start. ' ;;
    *LEFT*)
      id=$(printf '%s' "$line" | sed 's/.*"uuid":"\([^"]*\)".*/\1/')
      say "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$id\",\"state\":\"started\"}"
      text 'Now left.'; say "$result" ;;
    *) say "$init"; text 'Hello.'; say "$result" ;;
  esac
done
"#;

const AGY: &str = r#"
say() { printf '%s\n' "$1"; }
n=0
say '{"event":"init","conversation_id":"c-1","init":{}}'
while IFS= read -r line; do
  case "$line" in *'"event":"user"'*) ;; *) exit 1 ;; esac
  n=$((n + 1))
  say "{\"event\":\"step_update\",\"step_update\":{\"step_index\":$((n * 2)),\"state\":\"DONE\",\"step_type\":\"user_input\"}}"
  say "{\"event\":\"step_update\",\"step_update\":{\"step_index\":$((n * 2 + 1)),\"state\":\"DONE\",\"step_type\":\"agent_response\",\"text_delta\":\"Answer $n.\"}}"
  say "{\"event\":\"result\",\"result\":{\"conversation_id\":\"c-1\",\"status\":\"SUCCESS\",\"response\":\"Answer $n.\",\"usage\":{\"input_tokens\":$((n * 10)),\"output_tokens\":$n}}}"
done
"#;

/// It works in steps. Asked for more, it says what it was asked.
const AGY_WORKS: &str = r#"
say() { printf '%s\n' "$1"; }
step() { say "{\"event\":\"step_update\",\"step_update\":$1}"; }
say '{"event":"init","conversation_id":"c-1","init":{}}'
while IFS= read -r line; do
  case "$line" in
    *'While you worked'*) step '{"step_index":9,"state":"DONE","step_type":"agent_response","text_delta":"I go on, to the left."}'
      say '{"event":"result","result":{"conversation_id":"c-1","status":"SUCCESS","response":""}}' ;;
    *) step '{"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"I start."}'
      step '{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"make"}}}'
      while [ ! -e "$log.go" ]; do sleep 0.05; done
      step '{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"make"},"output":"made"}}'
      sleep 30 ;;
  esac
done
"#;

/// An older version: it knows nothing of prompts on stdin.
const OLD_AGY: &str = r#"
if [ "$(grep -c start "$log")" = 1 ]; then
  echo 'flags provided but not defined: -input-format' >&2
  exit 2
fi
printf '%s\n' '{"event":"init","conversation_id":"c-1","init":{}}' \
  '{"event":"result","result":{"conversation_id":"c-1","status":"SUCCESS","response":"Old answer."}}'
"#;

struct Chat {
    session: Session,
    events: mpsc::UnboundedReceiver<GenEvent>,
    frames: mpsc::Receiver<Vec<u8>>,
    seen: Vec<DaemonBody>,
    provider: String,
    id: String,
    dir: tempfile::TempDir,
    end: Option<Box<dyn FnOnce()>>,
}

impl Chat {
    fn new(harness: HarnessId, cli: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("mesa.db");
        let store = SqliteStore::open(&db).expect("open the database");
        let (writer, thread) = spawn_writer(store, db).expect("spawn the writer");
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::new(transport, dir.path().to_path_buf()));
        let script = dir.path().join("cli.sh");
        let log = dir.path().join("log");
        let text = format!(
            "log='{}'\necho start >> \"$log\"\n{cli}\necho end >> \"$log\"\n",
            log.display()
        );
        std::fs::write(&script, text).expect("write the stand-in");
        shared.set_launcher(ShellLauncher::Direct {
            program: "/bin/sh".into(),
            args: vec![script.display().to_string()],
        });
        let (out, frames) = mpsc::channel(4096);
        let mut session = Session::new(shared, writer.clone(), out);
        for info in &mut session.harnesses {
            info.installed = true;
            info.state = HarnessState::Ready;
            // Its plan is known: it is not started only to ask for that.
            info.plan.at_ms = mesa_core::now_ms();
        }
        let events = session.gen_rx.take().expect("the event channel");
        Self {
            session,
            events,
            frames,
            seen: Vec::new(),
            provider: format!("cli-{}", harness.as_str()),
            id: String::new(),
            dir,
            end: Some(Box::new(move || {
                let _ = writer.send(WriterCmd::Shutdown);
                let _ = thread.join();
            })),
        }
    }

    async fn send(&mut self, text: &str) {
        let body = ClientBody::SendUserMessage {
            session_id: self.id.clone(),
            text: text.to_owned(),
            provider_id: self.provider.clone(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
        };
        self.session.on_app_command(body).await;
        if let Some(gen) = self.session.gens.values().next() {
            self.id.clone_from(&gen.session_id);
        }
    }

    async fn steer(&mut self, text: &str) {
        let body = ClientBody::SteerGeneration {
            session_id: self.id.clone(),
            text: text.to_owned(),
            queue_id: None,
            provider_id: self.provider.clone(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
            attachment_ids: Vec::new(),
        };
        self.session.on_app_command(body).await;
    }

    /// Feed the session with what the CLI says until this is true.
    async fn until(&mut self, what: &str, done: impl Fn(&Session) -> bool) {
        while !done(&self.session) {
            let event = tokio::time::timeout(Duration::from_secs(20), self.events.recv());
            let event = event
                .await
                .unwrap_or_else(|_| panic!("waiting for: {what}"));
            self.session
                .on_gen_event(event.expect("the event channel is open"))
                .await;
        }
    }

    async fn answered(&mut self) {
        self.until("the answer", |session| session.gens.is_empty())
            .await;
    }

    fn look(&mut self) {
        while let Ok(frame) = self.frames.try_recv() {
            let frame = mesa_proto::decode_daemon_frame(&frame).expect("a frame");
            self.seen.push(frame.body);
        }
    }

    /// The chat as the user reads it. "…" stands for an answer that is not finished.
    fn messages(&mut self) -> Vec<String> {
        self.look();
        let mut messages: Vec<(String, String, bool)> = Vec::new();
        for body in &self.seen {
            match body {
                DaemonBody::MessageCreated(message) => {
                    let user = message.role == MessageRole::User;
                    let who = if user { "you: " } else { "" };
                    let text = format!("{who}{}", message.content);
                    messages.push((message.id.clone(), text, user));
                }
                DaemonBody::StreamDelta(delta) => {
                    for message in &mut messages {
                        if message.0 == delta.message_id {
                            message.1.push_str(&delta.text_delta);
                        }
                    }
                }
                DaemonBody::StreamFinished(end) => {
                    for message in &mut messages {
                        message.2 |= message.0 == end.message_id;
                    }
                }
                _ => {}
            }
        }
        let shown = |(_, text, done): (String, String, bool)| match done {
            true => text,
            false => format!("{text}…"),
        };
        messages.into_iter().map(shown).collect()
    }

    fn queue(&mut self) -> Vec<(String, bool)> {
        self.look();
        let last = self.seen.iter().rev().find_map(|body| match body {
            DaemonBody::QueueUpdated { items, .. } => Some(items),
            _ => None,
        });
        last.map_or_else(Vec::new, |items| {
            let row = |item: &mesa_proto::QueuedItemSummary| (item.text.clone(), item.handed_over);
            items.iter().map(row).collect()
        })
    }

    fn log(&self) -> String {
        let log = std::fs::read_to_string(self.dir.path().join("log"));
        log.unwrap_or_default().trim().replace('\n', " ")
    }

    /// Wait until so many CLIs were started, and so many have ended.
    async fn ran(&self, started: usize, ended: usize) {
        let count = |word: &str| self.log().matches(word).count();
        for _ in 0..400 {
            if (count("start"), count("end")) == (started, ended) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("expected {started} and {ended}, found {:?}", self.log());
    }

    async fn finish(mut self) {
        self.session.finalize_all_generations_cancelled().await;
        if let Some(end) = self.end.take() {
            end();
        }
    }
}

/// Nobody has to stop Claude to tell it something, and it does not start again for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn words_reach_claude_while_it_works() {
    let mut chat = Chat::new(HarnessId::Claude, CLAUDE);
    chat.send("WORK").await;
    chat.until("the first words", |session| {
        let writes = |gen: &super::super::LiveGen| gen.steerable && !gen.content.is_empty();
        session.gens.values().any(writes)
    })
    .await;
    chat.steer("go LEFT").await;
    assert_eq!(chat.queue(), [("go LEFT".to_owned(), true)]);
    chat.answered().await;
    assert!(chat.queue().is_empty());
    assert_eq!(
        chat.messages(),
        ["you: WORK", "I start. ", "you: go LEFT", "Now left."]
    );
    // It stays open, and takes the next message too.
    chat.send("and now?").await;
    chat.answered().await;
    assert_eq!(chat.messages()[4..], ["you: and now?", "Hello."]);
    assert_eq!(chat.log(), "start");
    // Until nobody needs it any more.
    assert!(chat.session.open_cli.is_some());
    chat.session.open_cli = None;
    chat.ran(1, 1).await;
    chat.finish().await;
}

/// Words that Claude has not read can be changed, or taken back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unread_words_can_be_taken_back() {
    let mut chat = Chat::new(HarnessId::Claude, CLAUDE);
    chat.send("WORK").await;
    // This comes before it has begun.
    chat.steer("wait").await;
    assert_eq!(chat.queue(), [("wait".to_owned(), false)]);
    chat.until("the words to be handed over", |session| {
        let mut rows = session.queued.values().flatten();
        rows.any(|row| row.handed_to.is_some())
    })
    .await;
    assert_eq!(chat.queue(), [("wait".to_owned(), true)]);
    let (session_id, rows) = chat.session.queued.iter().next().expect("a queue");
    let (session_id, queue_id) = (session_id.clone(), rows[0].id.clone());
    let body = ClientBody::CancelQueuedMessage {
        session_id,
        queue_id,
    };
    chat.session.on_app_command(body).await;
    assert!(chat.queue().is_empty());
    for _ in 0..400 {
        if chat.log().contains("control") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(chat.log(), "start control");
    chat.finish().await;
}

/// A CLI for another chat, or one that was started in another way, does not go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_cli_goes_on_only_with_its_own_chat() {
    let mut chat = Chat::new(HarnessId::Claude, CLAUDE);
    chat.send("hi").await;
    chat.answered().await;
    chat.id = String::new();
    chat.send("another chat").await;
    chat.answered().await;
    chat.ran(2, 1).await;
    // Its process has died since.
    let killed = std::process::Command::new("pkill")
        .args(["-f", &chat.dir.path().join("cli.sh").display().to_string()])
        .status();
    assert!(killed.is_ok_and(|status| status.success()));
    chat.send("still there?").await;
    chat.answered().await;
    assert_eq!(chat.messages()[4..], ["you: still there?", "Hello."]);
    chat.ran(3, 1).await;
    chat.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_stays_open_and_counts_each_answer() {
    let mut chat = Chat::new(HarnessId::Agy, AGY);
    chat.send("one").await;
    chat.answered().await;
    chat.send("two").await;
    chat.answered().await;
    assert_eq!(
        chat.messages(),
        ["you: one", "Answer 1.", "you: two", "Answer 2."]
    );
    assert_eq!(chat.log(), "start");
    let tokens: Vec<Option<u32>> = chat
        .seen
        .iter()
        .filter_map(|body| match body {
            DaemonBody::StreamFinished(end) => Some(end.input_tokens),
            _ => None,
        })
        .collect();
    assert_eq!(tokens, [Some(10), Some(10)], "agy counts them together");
    chat.finish().await;
}

/// Antigravity cannot read anything while it works. It finishes its step and goes on with
/// the words, in the same conversation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_makes_way_after_its_step() {
    let mut chat = Chat::new(HarnessId::Agy, AGY_WORKS);
    chat.send("WORK").await;
    chat.until("the step", |session| {
        session.gens.values().any(|gen| !gen.open_calls.is_empty())
    })
    .await;
    chat.steer("go left").await;
    assert_eq!(chat.queue(), [("go left".to_owned(), false)]);
    std::fs::write(chat.dir.path().join("log.go"), "").expect("end the step");
    chat.answered().await;
    assert!(chat.queue().is_empty());
    assert_eq!(
        chat.messages(),
        [
            "you: WORK",
            "I start.",
            "you: go left",
            "I go on, to the left."
        ]
    );
    // It was not stopped by the user.
    let cancelled = |body: &DaemonBody| {
        matches!(body, DaemonBody::StreamFinished(end)
            if end.status == mesa_proto::MessageStatus::Cancelled)
    };
    assert!(!chat.seen.iter().any(cancelled));
    chat.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_antigravity_is_started_for_every_message() {
    let mut chat = Chat::new(HarnessId::Agy, OLD_AGY);
    chat.send("one").await;
    chat.answered().await;
    chat.ran(2, 1).await;
    chat.send("two").await;
    chat.answered().await;
    // It is not tried again.
    chat.ran(3, 2).await;
    assert_eq!(
        chat.messages(),
        ["you: one", "Old answer.", "you: two", "Old answer."]
    );
    chat.finish().await;
}

/// Finishing a turn that used `mesa-pilot` rotates the bridge epoch so idle sockets cannot act
/// between turns; that CLI must close instead of being reused with a dead bridge socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cli_that_used_pilot_starts_fresh_next_turn() {
    use crate::pilot::CallScope;

    let mut chat = Chat::new(HarnessId::Agy, AGY);
    chat.session
        .on_app_command(ClientBody::ToggleMcpServer {
            id: "builtin-mesa-pilot".to_owned(),
            enabled: true,
        })
        .await;
    let pilot = chat.session.shared.pilot();
    let lease = pilot.bridge_lease();

    chat.send("one").await;
    let call = pilot.admit(&CallScope::Bridge(lease)).expect("admitted");
    drop(call);
    chat.answered().await;

    // The bridge epoch rotated at finalize, so turn 1's CLI is not parked in `open_cli`.
    assert!(chat.session.open_cli.is_none());
    assert!(pilot.admit(&CallScope::Bridge(lease)).is_err());
    chat.ran(1, 1).await;

    // Turn 2 spawns a fresh CLI process whose new socket gets the current epoch.
    chat.send("two").await;
    let next = pilot.bridge_lease();
    assert_ne!(lease, next);
    drop(
        pilot
            .admit(&CallScope::Bridge(next))
            .expect("second turn admitted"),
    );
    chat.answered().await;
    chat.ran(2, 2).await;
    assert!(pilot.admit(&CallScope::Bridge(next)).is_err());
    assert_eq!(
        chat.messages(),
        ["you: one", "Answer 1.", "you: two", "Answer 1."]
    );
    chat.finish().await;
}

/// Stand-in `libvroot.so` that records `-w` and every `-b host:guest` bind,
/// then runs a stand-in `agy` that resolves `/workspace/...` paths from the
/// user prompt strictly through the recorded `-b` mount table and replies with
/// the contents it read from disk.
const VROOT_BIND_CHECK_SH: &str = r#"#!/bin/sh
cwd=""
binds=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -w) cwd="$2"; shift 2 ;;
    -b) binds="$binds
$2"; shift 2 ;;
    -r) shift 2 ;;
    /bin/sh|/bin/bash) shift; break ;;
    *) shift ;;
  esac
done
export TEST_CWD="$cwd"
export TEST_BINDS="$binds"
PATH="$TEST_BIN:/usr/bin:/bin"
export PATH
exec /bin/sh "$@"
"#;

const VROOT_AGY_READER: &str = r#"#!/bin/sh
say() { printf '%s\n' "$1"; }
say '{"event":"init","conversation_id":"c-vroot","init":{}}'
n=0
while IFS= read -r line; do
  n=$((n + 1))
  printf '%s\n' "$line" >> "$TEST_PROMPTS"
  # Extract guest paths listed as "@<path>" or "/workspace/..." in the prompt.
  found=""
  for guest in $(printf '%s' "$line" | grep -oE '/workspace/[A-Za-z0-9._/-]+' | sort -u); do
    host=""
    best_len=0
    old_ifs="$IFS"
    IFS='
'
    for spec in $TEST_BINDS; do
      case "$spec" in
        *:*)
          h="${spec%:*}"
          g="${spec##*:}"
          case "$guest" in
            "$g"|"$g"/*)
              len=${#g}
              if [ "$len" -gt "$best_len" ]; then
                best_len="$len"
                rel="${guest#"$g"}"
                host="${h}${rel}"
              fi
              ;;
          esac
          ;;
      esac
    done
    IFS="$old_ifs"
    if [ -n "$host" ] && [ -f "$host" ]; then
      body=$(cat "$host")
      found="${found}${guest}=${body};"
    else
      found="${found}${guest}=MISSING;"
    fi
  done
  reply="cwd=${TEST_CWD}|${found}"
  say "{\"event\":\"step_update\",\"step_update\":{\"step_index\":$((n * 2)),\"state\":\"DONE\",\"step_type\":\"user_input\"}}"
  say "{\"event\":\"step_update\",\"step_update\":{\"step_index\":$((n * 2 + 1)),\"state\":\"DONE\",\"step_type\":\"agent_response\",\"text_delta\":\"${reply}\"}}"
  say "{\"event\":\"result\",\"result\":{\"conversation_id\":\"c-vroot\",\"status\":\"SUCCESS\",\"response\":\"${reply}\",\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}"
done
"#;

struct VrootChat {
    session: Session,
    events: mpsc::UnboundedReceiver<GenEvent>,
    frames: mpsc::Receiver<Vec<u8>>,
    seen: Vec<DaemonBody>,
    id: String,
    dir: tempfile::TempDir,
    end: Option<Box<dyn FnOnce()>>,
}

impl VrootChat {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let data = dir.path();
        let db = data.join("mesa.db");
        let store = SqliteStore::open(&db).expect("open db");
        let (writer, thread) = spawn_writer(store, db).expect("spawn writer");
        let transport = Arc::new(RecordingTransport::new());
        let shared = Arc::new(Shared::new(transport, data.to_path_buf()));

        let rootfs = data.join("ubuntu-26.04");
        std::fs::create_dir_all(rootfs.join("bin")).expect("rootfs bin");
        let bin = data.join("fake-bin");
        std::fs::create_dir_all(&bin).expect("fake bin");
        let prompts = data.join("prompts.log");
        let agy = bin.join("agy");
        std::fs::write(
            &agy,
            VROOT_AGY_READER.replace("$TEST_PROMPTS", &prompts.display().to_string()),
        )
        .expect("write agy");
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).expect("chmod agy");

        let vroot = data.join("fake-vroot");
        std::fs::write(
            &vroot,
            VROOT_BIND_CHECK_SH.replace("$TEST_BIN", &bin.display().to_string()),
        )
        .expect("write vroot");
        std::fs::set_permissions(&vroot, std::fs::Permissions::from_mode(0o755))
            .expect("chmod vroot");

        shared.set_launcher(ShellLauncher::Vroot { vroot, rootfs });
        let (out, frames) = mpsc::channel(4096);
        let mut session = Session::new(shared, writer.clone(), out);
        for info in &mut session.harnesses {
            info.installed = true;
            info.state = HarnessState::Ready;
            info.plan.at_ms = mesa_core::now_ms();
        }
        let events = session.gen_rx.take().expect("events");
        Self {
            session,
            events,
            frames,
            seen: Vec::new(),
            id: String::new(),
            dir,
            end: Some(Box::new(move || {
                let _ = writer.send(WriterCmd::Shutdown);
                let _ = thread.join();
            })),
        }
    }

    async fn stage_pick(&mut self, name: &str, mime: &str, bytes: &[u8]) -> String {
        let source = self.dir.path().join(format!("pick-{name}"));
        std::fs::write(&source, bytes).expect("write source");
        self.session.pending_pick = Some(("pick-1".to_owned(), "file".to_owned()));
        self.session
            .on_media_picked("pick-1", &source.to_string_lossy(), name, mime)
            .await;
        self.session
            .attachments
            .last()
            .expect("staged attachment")
            .id
            .clone()
    }

    async fn send_turn(&mut self, text: &str, attachment_ids: Vec<String>) {
        let body = ClientBody::SendTurn {
            session_id: self.id.clone(),
            text: text.to_owned(),
            provider_id: "cli-agy".to_owned(),
            model_id: "default".to_owned(),
            thinking_level: ThinkingLevel::Off,
            attachment_ids,
        };
        self.session.on_app_command(body).await;
        if let Some(gen) = self.session.gens.values().next() {
            self.id.clone_from(&gen.session_id);
        }
        while !self.session.gens.is_empty() {
            let event = tokio::time::timeout(Duration::from_secs(20), self.events.recv())
                .await
                .expect("turn finishes in time")
                .expect("event channel open");
            self.session.on_gen_event(event).await;
        }
    }

    fn assistant_replies(&mut self) -> Vec<String> {
        while let Ok(frame) = self.frames.try_recv() {
            let frame = mesa_proto::decode_daemon_frame(&frame).expect("frame");
            self.seen.push(frame.body);
        }
        let mut replies: Vec<(String, String)> = Vec::new();
        for body in &self.seen {
            match body {
                DaemonBody::MessageCreated(msg) if msg.role == MessageRole::Assistant => {
                    replies.push((msg.id.clone(), String::new()));
                }
                DaemonBody::StreamDelta(delta) => {
                    if let Some((_, text)) =
                        replies.iter_mut().find(|(id, _)| *id == delta.message_id)
                    {
                        text.push_str(&delta.text_delta);
                    }
                }
                _ => {}
            }
        }
        replies.into_iter().map(|(_, text)| text).collect()
    }

    async fn finish(mut self) {
        self.session.finalize_all_generations_cancelled().await;
        if let Some(end) = self.end.take() {
            end();
        }
    }
}

/// General chats run with `-w /` and a private `chat-files/<id>/workspace:/workspace`
/// bind. Both draft attachments staged before the first turn and attachments added on
/// later turns (including against a warm `open_cli`) must resolve through `/workspace`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn general_agy_chat_reads_draft_followup_and_legacy_attachments_in_guest() {
    let mut chat = VrootChat::new();

    // Turn 1: attach an audio file BEFORE the session exists (staged under draft_*).
    let target_before = chat
        .session
        .attachment_staging_target()
        .await
        .expect("general target");
    assert!(target_before.project_name.is_empty());
    assert!(
        target_before
            .guest_workspace
            .starts_with(chat.dir.path().join("chat-files")),
        "{:?}",
        target_before.guest_workspace
    );
    let audio_id = chat
        .stage_pick("Recorder 20270102-1149.m4a", "audio/mp4", b"AUDIO_DATA")
        .await;
    chat.send_turn("Transcribe this", vec![audio_id.clone()])
        .await;

    let session_id = chat.id.clone();
    assert!(session_id.starts_with("ses_"));
    let expected_audio_guest =
        format!("/workspace/.mesa/attachments/{session_id}/{audio_id}-Recorder_20270102-1149.m4a");
    let expected_audio_host = chat.dir.path().join(format!(
        "chat-files/{session_id}/workspace/.mesa/attachments/{session_id}/{audio_id}-Recorder_20270102-1149.m4a"
    ));
    assert!(expected_audio_host.is_file());
    assert!(!chat.dir.path().join("workspace/.mesa").exists());

    // SQLite message_files recorded the adopted path under chat-files/<session_id>.
    let saved = chat
        .session
        .find_file(&session_id, &audio_id)
        .await
        .expect("saved");
    assert_eq!(saved.local_path, expected_audio_host.to_string_lossy());

    // Turn 2: warm `open_cli` is still open; attach a video on the existing session.
    assert!(chat.session.open_cli.is_some());
    let video_id = chat
        .stage_pick("936582.mp4", "video/mp4", b"VIDEO_DATA")
        .await;
    chat.send_turn("Inspect this video", vec![video_id.clone()])
        .await;

    let expected_video_guest =
        format!("/workspace/.mesa/attachments/{session_id}/{video_id}-936582.mp4");
    let replies = chat.assistant_replies();
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert_eq!(
        replies[0],
        format!("cwd=/|{expected_audio_guest}=AUDIO_DATA;")
    );
    assert_eq!(
        replies[1],
        format!("cwd=/|{expected_video_guest}=VIDEO_DATA;")
    );

    // Turn 3: pre-isolation legacy attachment in workspace/.mesa/attachments/<session_id>
    // is mirrored into the chat's private workspace while another chat's file stays hidden.
    let legacy_own = chat.dir.path().join(format!(
        "workspace/.mesa/attachments/{session_id}/att_old-legacy.txt"
    ));
    let legacy_other = chat
        .dir
        .path()
        .join("workspace/.mesa/attachments/ses_other/att_secret-other.txt");
    std::fs::create_dir_all(legacy_own.parent().unwrap()).unwrap();
    std::fs::create_dir_all(legacy_other.parent().unwrap()).unwrap();
    std::fs::write(&legacy_own, b"LEGACY_OK").unwrap();
    std::fs::write(&legacy_other, b"OTHER_SECRET").unwrap();

    chat.send_turn(
        &format!(
            "Check /workspace/.mesa/attachments/{session_id}/att_old-legacy.txt \
             and /workspace/.mesa/attachments/ses_other/att_secret-other.txt"
        ),
        Vec::new(),
    )
    .await;
    let replies = chat.assistant_replies();
    assert_eq!(replies.len(), 3, "{replies:?}");
    assert!(
        replies[2].contains(&format!(
            "/workspace/.mesa/attachments/{session_id}/att_old-legacy.txt=LEGACY_OK;"
        )),
        "{}",
        replies[2]
    );
    assert!(
        replies[2].contains("/workspace/.mesa/attachments/ses_other/att_secret-other.txt=MISSING;"),
        "{}",
        replies[2]
    );
    assert!(legacy_own.is_file());
    chat.finish().await;
}

/// Named project chats keep staging inside `<workspace>/<project>/.mesa/attachments/<ses>`
/// and bind `/workspace/<project>`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_project_agy_chat_reads_attachments_under_project_workspace() {
    let mut chat = VrootChat::new();
    chat.session.create_project("demo".to_owned()).await;
    let att_id = chat
        .stage_pick("notes.txt", "text/plain", b"PROJECT_DATA")
        .await;
    chat.send_turn("Read notes", vec![att_id.clone()]).await;

    let session_id = chat.id.clone();
    let expected_guest =
        format!("/workspace/demo/.mesa/attachments/{session_id}/{att_id}-notes.txt");
    let expected_host = chat.dir.path().join(format!(
        "workspace/demo/.mesa/attachments/{session_id}/{att_id}-notes.txt"
    ));
    assert!(expected_host.is_file());
    let replies = chat.assistant_replies();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(
        replies[0],
        format!("cwd=/workspace/demo|{expected_guest}=PROJECT_DATA;")
    );
    chat.finish().await;
}
