use std::sync::Arc;

use mesa_proto::AssistantBackendKind;

use super::*;
use crate::session::assistant_ops::AssistantLifecycleState;
use crate::session::Session;
use crate::transport::RecordingTransport;

fn rig() -> (Session, Arc<RecordingTransport>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let transport = Arc::new(RecordingTransport::new());
    let folder = dir.path().to_path_buf();
    let shared = Arc::new(crate::shared::Shared::new(transport.clone(), folder));
    let (writer, _) = std::sync::mpsc::channel();
    let (outbound, frames) = tokio::sync::mpsc::channel(256);
    // Nobody reads the frames, but the channel must stay open.
    std::mem::forget(frames);
    let mut session = Session::new(shared, writer, outbound);
    session
        .assistant
        .begin(AssistantMode::Act, AssistantBackendKind::Planner);
    session
        .assistant
        .transition(AssistantLifecycleState::Ready, None, None);
    (session, transport, dir)
}

fn shown(transport: &RecordingTransport) -> Vec<String> {
    let requests = transport.host_requests();
    let of_game = requests
        .into_iter()
        .filter(|(kind, _)| kind == "assistant_game");
    of_game.map(|(_, line)| line).collect()
}

/// As if the game had started.
fn playing(session: &mut Session) -> CancellationToken {
    let stop = CancellationToken::new();
    session.assistant.game.stop = Some(stop.clone());
    session
        .assistant
        .game
        .playing
        .store(true, Ordering::Release);
    stop
}

#[tokio::test]
async fn only_stop_ends_it_while_the_game_talks() {
    let (mut session, transport, _dir) = rig();
    let stop = playing(&mut session);
    for heard in [
        "Welcome to the quiz!",
        "open youtube",
        "start the game mode",
    ] {
        assert!(session.is_about_game(heard).await, "{heard}");
        assert!(!stop.is_cancelled(), "{heard}");
    }
    session
        .on_game_news(GameNews::Plays {
            moves: 1,
            note: String::new(),
        })
        .await;
    assert!(session.is_about_game("Stop.").await);
    assert!(stop.is_cancelled() && !session.assistant.game.is_on());
    assert!(!session.assistant.game.flag().load(Ordering::Acquire));
    assert_eq!(shown(&transport), ["on\t1 move", ""]);
    // Late news of the game that is over.
    session.on_game_news(GameNews::Waits).await;
    assert_eq!(shown(&transport).len(), 2);
}

#[tokio::test]
async fn the_player_reads_what_the_user_types_and_the_stop_button_ends_it() {
    let (mut session, _transport, _dir) = rig();
    assert!(!session.tell_player("open youtube").await, "nobody plays");
    let stop = playing(&mut session);
    assert!(session.tell_player(" Tap the right answers ").await);
    assert!(!stop.is_cancelled());
    let wishes = session.assistant.game.wishes.lock().unwrap().clone();
    assert_eq!(wishes, ["Tap the right answers"]);
    assert!(session.tell_player("stop").await && stop.is_cancelled());
    let stop = playing(&mut session);
    session.cancel_assistant_task().await;
    assert!(stop.is_cancelled());
    assert!(!session.is_about_game("open youtube").await, "a task again");
    let stop = playing(&mut session);
    session.stop_assistant().await;
    assert!(stop.is_cancelled() && !session.assistant.game.is_on());
}
