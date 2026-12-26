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
