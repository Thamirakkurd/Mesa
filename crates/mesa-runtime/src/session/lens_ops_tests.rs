use std::sync::Arc;

use mesa_proto::{AssistantBackendKind, AssistantMode};

use super::*;
use crate::session::Session;
use crate::transport::RecordingTransport;

/// A running assistant whose texts would go to a service at an address where nobody is.
fn rig() -> (Session, Arc<RecordingTransport>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(RecordingTransport::new());
    let shared = Arc::new(crate::shared::Shared::new(
        transport.clone(),
        dir.path().to_path_buf(),
    ));
    let (writer_tx, _) = std::sync::mpsc::channel();
    let (outbound_tx, outbound) = tokio::sync::mpsc::channel(256);
    // Nobody reads the frames, but the channel must stay open.
    std::mem::forget(outbound);
    let mut session = Session::new(shared, writer_tx, outbound_tx);
    session.assistant.settings.disclosure_accepted = true;
    session.assistant.settings.words_provider = "openai".to_owned();
    session.assistant.settings.words_model = "gpt-6-luna".to_owned();
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    session
        .assistant
        .transition(AssistantLifecycleState::Ready, None, None);
    (session, transport, dir)
}

fn news(session: &mut Session) -> &mut tokio::sync::mpsc::Receiver<AssistantWorkerEvent> {
    let news = session.assistant_worker_rx.as_mut();
    news.expect("the session was not started")
}

fn told(transport: &RecordingTransport, kind: &str) -> Vec<String> {
    let requests = transport.host_requests();
    let of_kind = requests.into_iter().filter(|(name, _)| name == kind);
    of_kind.map(|(_, payload)| payload).collect()
}

#[test]
fn short_texts_go_to_the_small_model() {
    let offered: Vec<String> = [
        "gemini-4-neon",
        "gemini-3.1-flash-lite",
        "gemini-3.5-flash-lite",
        "gemini-3.6-flash-lite-preview",
        "gemini-3.8-flash",
    ]
    .map(str::to_owned)
    .to_vec();
    assert_eq!(
        quick_model("gemini", &offered, false).as_deref(),
        Some("gemini-3.5-flash-lite")
    );
    assert_eq!(
        quick_model("anthropic", &catalog_models("anthropic"), false).as_deref(),
        Some("claude-haiku-5-5")
    );
    assert_eq!(
        quick_model("openai", &catalog_models("openai"), false).as_deref(),
        Some("gpt-6-luna")
    );
    assert_eq!(quick_model("custom", &offered, false), None);
    assert_eq!(quick_model("gemini", &[], false), None);
}

#[test]
fn a_service_is_told_from_a_cli_and_the_phone() {
    assert!(Choice::new("gemini", "x").is_api());
    assert!(!Choice::new("cli-claude", "x").is_api());
    assert!(!Choice::new("local-gguf", "x").is_api());
}

#[test]
fn a_game_is_not_played_by_a_cli_when_a_service_can() {
    let cli = || Choice::new("cli-claude", "x");
    let (openai, gemini) = (Choice::new("openai", "a"), Choice::new("gemini", "b"));
    let apis = || vec![openai.clone(), gemini.clone()];
    let google = ["google".to_owned()];
    let provider = |choice: Choice| choice.provider;
    assert_eq!(provider(quick_enough(cli(), apis(), &google)), "gemini");
    assert_eq!(provider(quick_enough(cli(), apis(), &[])), "openai");
    assert_eq!(
        provider(quick_enough(cli(), Vec::new(), &google)),
        "cli-claude"
    );
    assert_eq!(
        provider(quick_enough(openai.clone(), apis(), &google)),
        "openai"
    );
}

#[tokio::test]
async fn without_a_language_the_user_chooses_one() {
    let (mut session, transport, _dir) = rig();
    session.on_lens_action("phone\tar-IQ,ku-IQ,en-US").await;
    session.on_lens_action("translate").await;
    let offered = told(&transport, "assistant_chips");
    let first: Vec<&str> = offered[0].lines().take(3).collect();
    assert_eq!(
        first,
        [
            "العربية\tlens\tto\tar",
            "کوردی\tlens\tto\tckb",
            "English\tlens\tto\ten"
        ]
    );
    assert!(told(&transport, "assistant_confirm").is_empty());
}

#[tokio::test]
async fn texts_only_leave_the_phone_after_a_yes() {
    let (mut session, _transport, _dir) = rig();
    session.on_lens_action("to\tfr").await;
    assert_eq!(session.assistant.settings.words_language, "fr");
    assert!(session.assistant.words.translation.is_none(), "not yet");
    let card = news(&mut session).try_recv().expect("a card");
    let AssistantWorkerEvent::ConfirmRequested { summary, reply, .. } = card else {
        panic!("{card:?}");
    };
    assert!(summary.starts_with("Send words from your screen to"));
    reply.send(true).expect("somebody waits for the answer");
    let told = news(&mut session).recv().await.expect("news");
    let AssistantWorkerEvent::Lens {
        news: News::Allowed { vendor, job },
        ..
    } = told
    else {
        panic!("{told:?}");
    };
    assert_eq!(vendor, "openai");
    assert!(matches!(job, Job::Translate(to) if to.id == "fr"));
}

#[tokio::test]
async fn the_same_error_is_told_again() {
    let (mut session, transport, _dir) = rig();
    session.assistant.status.error = "No network".to_owned();
    session.on_lens_action("summarise").await;
    let status = told(&transport, "assistant_status");
    assert!(status[0].contains(r#""error":"""#), "{status:?}");
}

#[tokio::test]
async fn a_no_ends_it() {
    let (mut session, _transport, _dir) = rig();
    session.on_lens_action("summarise").await;
    let card = news(&mut session).try_recv().expect("a card");
    let AssistantWorkerEvent::ConfirmRequested { reply, .. } = card else {
        panic!("{card:?}");
    };
    drop(reply);
    tokio::task::yield_now().await;
    assert!(news(&mut session).try_recv().is_err());
    assert!(session.assistant.words.talk.is_none());
}

#[tokio::test]
async fn a_wish_about_the_screen_is_no_task() {
    let (mut session, _transport, _dir) = rig();
    assert!(session.is_about_words("Translate this to French").await);
    assert!(session.is_about_words("select text").await);
    assert!(!session.is_about_words("open YouTube").await);
    assert!(
        !session.is_about_words("when does it open?").await,
        "nothing to go on with"
    );
    session
        .on_lens_action("marked\tIt opens on Saturday.")
        .await;
    assert!(session.is_about_words("when does it open?").await);
    assert!(session.is_about_words("make it shorter").await);
    assert!(!session.is_about_words("send this to Azad").await);
    let task = session.with_marked_words("send this to Azad".to_owned());
    assert!(task.ends_with("\"It opens on Saturday.\""), "{task}");
    // The marking would lie over the page that the task works on.
    assert!(session.assistant.words.marked.get().is_empty());
    assert_eq!(session.with_marked_words("open it".to_owned()), "open it");
}

#[tokio::test]
async fn stopping_the_assistant_takes_everything_off_the_page() {
    let (mut session, transport, _dir) = rig();
    let stop = CancellationToken::new();
    session.assistant.words.translation = Some(stop.clone());
    session.on_lens_action("original").await;
    assert!(stop.is_cancelled());
    session.on_lens_action("marked\tSome words").await;
    session.stop_assistant().await;
    assert!(session.assistant.words.marked.get().is_empty());
    assert_eq!(told(&transport, "lens_hide").len(), 2);
}

#[tokio::test]
async fn the_power_button_needs_a_page_when_something_is_missing() {
    let (mut session, transport, _dir) = rig();
    session.stop_assistant().await;
    session.assistant.settings.disclosure_accepted = false;
    session.open_assistant().await;
    assert!(!session.assistant.is_running());
    let page = told(&transport, "assistant_page");
    assert_eq!(page.len(), 1);
    assert!(!page[0].is_empty(), "it says why");
}

#[tokio::test]
async fn an_answer_waits_for_its_language_but_not_for_ever() {
    let (mut session, transport, _dir) = rig();
    session.on_lens_action("turn\tIt opens on Saturday.").await;
    assert_eq!(told(&transport, "assistant_chips").len(), 1);
    assert!(session.assistant.words.turning.is_some());
    // The user wants something else: the page, not the old answer.
    assert!(session.is_about_words("translate this to French").await);
    let card = news(&mut session).try_recv();
    assert!(card.is_ok(), "asks whether the page may be sent");
    assert!(session.assistant.words.turning.is_none());
}
