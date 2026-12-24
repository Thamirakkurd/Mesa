use std::collections::VecDeque;
use std::sync::Mutex;

use mesa_core::assistant::ElementNode;
use mesa_proto::AssistantMode;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::assistant::planner::{BoxFuture, ExecOutcome, PlannerDevice, PlannerModel};

const GAME: &str = "org.quiz/.Main";

/// A phone with a game. `apps` are those that come to the front, one for each look.
#[derive(Default)]
struct Phone {
    apps: Mutex<VecDeque<&'static str>>,
    buttons: Vec<&'static str>,
    /// The name that developers gave to all of them.
    resource_id: &'static str,
    /// Nothing that is pressed has an effect.
    is_stuck: bool,
    /// It paints its own picture, and Android notices no change in it.
    paints: bool,
    done: Mutex<Vec<String>>,
}

impl Phone {
    /// Without any button and any picture there would be nothing to see.
    fn with_board() -> Self {
        Self {
            buttons: vec!["Board"],
            ..Self::default()
        }
    }
}

impl PlannerDevice for Phone {
    fn activity(&self) -> BoxFuture<'_, String> {
        let app = self.apps.lock().unwrap().pop_front().unwrap_or(GAME);
        Box::pin(async move { app.to_owned() })
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        let numbered = (1..).zip(&self.buttons);
        let all = numbered.map(|(index, text)| ElementNode {
            index,
            text: (*text).to_owned(),
            resource_id: self.resource_id.to_owned(),
            clickable: true,
            enabled: true,
            cx: 540,
            cy: 240 * index as i32,
            width: 400,
            height: 100,
            ..ElementNode::default()
        });
        let all = all.collect();
        Box::pin(async move { all })
    }

    fn execute(&self, cmd: AssistantCmd) -> BoxFuture<'_, ExecOutcome> {
        self.done.lock().unwrap().push(cmd.to_canonical());
        Box::pin(async { ExecOutcome::Executed })
    }

    fn confirm(&self, _: String, summary: String, _: String) -> BoxFuture<'_, bool> {
        panic!("nobody is there to say yes to {summary:?}");
    }

    fn frame_seq(&self) -> u64 {
        1
    }

    fn wait_screen_change(&self, _: u64) -> BoxFuture<'_, bool> {
        let changes = !self.is_stuck && !self.paints;
        Box::pin(async move { changes })
    }

    /// Every step makes it lighter, unless it is stuck.
    fn capture_fresh_frame(&self) -> BoxFuture<'_, Option<ScreenFrame>> {
        let steps = match self.is_stuck {
            true => 0,
            false => self.done.lock().unwrap().len() as u8 % 8,
        };
        let picture = image::RgbImage::from_pixel(216, 480, image::Rgb([steps * 30; 3]));
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode_image(&picture)
            .unwrap();
        let frame = self.paints.then(|| ScreenFrame {
            seq: 2,
            width: 216,
            height: 480,
            jpeg,
            captured_at: std::time::Instant::now(),
            changed: true,
            diff_score: 0.0,
            activity: String::new(),
            hold_generation: 0,
        });
        Box::pin(async move { frame })
    }
}

/// Answers with these, and then always with the last one.
struct Player {
    replies: Mutex<VecDeque<Result<&'static str, &'static str>>>,
    asked: Mutex<Vec<String>>,
}

impl Player {
    fn new<const N: usize>(replies: [Result<&'static str, &'static str>; N]) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            asked: Mutex::default(),
        }
    }
}

impl PlannerModel for Player {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        self.asked.lock().unwrap().push(prompt);
        let mut replies = self.replies.lock().unwrap();
        let reply = match replies.len() {
            1 => replies[0],
            _ => replies.pop_front().expect("a reply"),
        };
        Box::pin(async move {
            sleep(Duration::from_secs(2)).await;
            on_delta(reply?);
            Ok(())
        })
    }
}

/// Play for some seconds. Comes back with the news, and why it ended by itself.
async fn play_for(phone: &Phone, player: &Player, seconds: u64) -> (Vec<GameNews>, Option<String>) {
    let ctx = PlannerContext {
        mode: AssistantMode::Act,
        device: phone,
        model: player,
        ring: None,
        cancel: CancellationToken::new(),
        width: 1080,
        height: 2400,
        task: None,
    };
    let mut state = PlannerState::new();
    let mut news = Vec::new();
    let mut tell = |one: GameNews| news.push(one);
    let playing = play(ctx, &mut state, &mut tell);
    let ended = timeout(Duration::from_secs(seconds), playing).await.ok();
    (news, ended)
}

#[tokio::test(start_paused = true)]
async fn it_plays_on_and_on() {
    let phone = Phone {
        buttons: vec!["Paris", "Play again"],
        ..Phone::default()
    };
    let player = Player::new([
        Ok("say \"Three lives\"\ntap #1"),
        Ok("I won! The game is over."),
        Ok("done \"I won\""),
        Ok("tap 500 200"),
    ]);
    let (news, ended) = play_for(&phone, &player, 600).await;
    assert_eq!(ended, None, "no turn and no time limit");
    let done = phone.done.lock().unwrap();
    assert_eq!(done[0], "tap 540 240", "the first button");
    assert!(done.len() > 60, "{}", done.len());
    let last = news.last().expect("news");
    assert!(matches!(last, GameNews::Plays { moves, .. } if *moves as usize >= done.len() - 1));
    let asked = player.asked.lock().unwrap();
    assert!(asked[1].contains("Three lives"), "its own notes");
    assert!(asked[1].contains("tap #1 -> done"));
    assert!(asked[2].contains("You wrote no move"));
    assert!(asked[3].contains("this leads out of the game"));
}

#[tokio::test(start_paused = true)]
async fn it_never_buys_and_never_asks() {
    let phone = Phone {
        buttons: vec!["Buy 100 coins", "Next question"],
        ..Phone::default()
    };
    let player = Player::new([Ok("tap #1"), Ok("tap #2")]);
    play_for(&phone, &player, 20).await;
    let done = phone.done.lock().unwrap();
    assert!(done.iter().all(|step| step == "tap 540 480"), "{done:?}");
    assert!(player.asked.lock().unwrap()[1].contains("never buys"));
}

#[tokio::test(start_paused = true)]
async fn it_goes_back_from_a_shop_and_waits_for_the_user() {
    let shop = "com.android.vending/.Store";
    let phone = Phone {
        apps: Mutex::new([GAME, shop, GAME].into()),
        ..Phone::with_board()
    };
    let player = Player::new([Ok("tap 500 500"), Ok("wait 9000")]);
    let (news, _) = play_for(&phone, &player, 8).await;
    assert_eq!(
        phone.done.lock().unwrap()[..2],
        ["tap 540 1200", "key BACK"]
    );
    assert!(!news.contains(&GameNews::Waits));

    // Long after the last move it was the user who opened something else.
    let phone = Phone::with_board();
    let player = Player::new([Ok("wait 1000")]);
    play_for(&phone, &player, 1).await;
    phone
        .apps
        .lock()
        .unwrap()
        .extend([GAME, "org.chat/.Main", "org.chat/.Main", GAME]);
    let player = Player::new([Err("busy"), Ok("wait 1000")]);
    let (news, ended) = play_for(&phone, &player, 40).await;
    assert_eq!(ended, None);
    let waited = news.iter().position(|one| *one == GameNews::Waits);
    let on = news
        .iter()
        .rposition(|one| matches!(one, GameNews::Plays { .. }));
    assert!(waited.is_some() && waited < on, "{news:?}");
    assert!(!phone.done.lock().unwrap().contains(&"key BACK".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn it_closes_androids_hint_and_leaves_its_other_windows_alone() {
    let system = "com.android.systemui/.Window";
    let hint = Phone {
        apps: Mutex::new([system, GAME].into()),
        buttons: vec!["Got it"],
        resource_id: HINT_BUTTON,
        ..Phone::default()
    };
    let player = Player::new([Ok("wait 1000")]);
    let (news, ended) = play_for(&hint, &player, 20).await;
    assert_eq!(ended, None);
    assert_eq!(hint.done.lock().unwrap()[0], "tap 540 240");
    assert!(!news.contains(&GameNews::Waits));
    assert!(!player.asked.lock().unwrap().is_empty());

    // The notifications are the user's.
    let notifications = Phone {
        apps: Mutex::new([GAME, system, system, system, GAME].into()),
        ..Phone::with_board()
    };
    let player = Player::new([Ok("wait 1000")]);
    let (news, _) = play_for(&notifications, &player, 20).await;
    assert!(news.contains(&GameNews::Waits));
    let done = notifications.done.lock().unwrap();
    assert!(done.iter().all(|step| step.starts_with("wait")), "{done:?}");
}

#[tokio::test(start_paused = true)]
async fn what_changes_nothing_is_told_and_costs_less() {
    let phone = Phone {
        is_stuck: true,
        ..Phone::with_board()
    };
    let player = Player::new([Ok("tap 500 500")]);
    play_for(&phone, &player, 600).await;
    let asked = player.asked.lock().unwrap();
    assert!(asked[2].contains("2 moves changed nothing"), "{}", asked[2]);
    assert!(asked.len() < 80, "it slows down: {}", asked.len());
}

/// Most games: a move shows only in the picture.
#[tokio::test(start_paused = true)]
async fn a_game_that_paints_itself_is_seen_to_change() {
    let phone = Phone {
        paints: true,
        ..Phone::with_board()
    };
    let player = Player::new([Ok("tap 500 500")]);
    play_for(&phone, &player, 60).await;
    let asked = player.asked.lock().unwrap();
    assert!(asked.len() > 12, "it keeps its pace: {}", asked.len());
    let last = asked.last().unwrap();
    assert!(last.contains("tap 500 500 -> done"), "{last}");
    assert!(!last.contains("moves changed nothing"), "{last}");
}

#[tokio::test(start_paused = true)]
async fn a_picture_that_stays_the_same_tells_that_nothing_changed() {
    let phone = Phone {
        paints: true,
        is_stuck: true,
        ..Phone::with_board()
    };
    let player = Player::new([Ok("tap 500 500")]);
    play_for(&phone, &player, 60).await;
    let asked = player.asked.lock().unwrap();
    assert!(asked[2].contains("tap 500 500 -> nothing changed"));
    assert!(asked[2].contains("2 moves changed nothing"));
}

#[tokio::test(start_paused = true)]
async fn it_ends_only_when_it_cannot_go_on() {
    let home = Phone {
        apps: Mutex::new(["com.android.launcher3/.Home"].into()),
        ..Phone::with_board()
    };
    let player = Player::new([Ok("tap 500 500")]);
    let (_, ended) = play_for(&home, &player, 60).await;
    assert!(ended
        .expect("nothing to play")
        .starts_with("Open a game first"));

    let phone = Phone::with_board();
    let busy = "Rate limited (HTTP 429)";
    let player = Player::new([Err(busy), Err(busy), Ok("tap 500 500")]);
    let (news, ended) = play_for(&phone, &player, 60).await;
    assert_eq!(ended, None);
    assert!(matches!(&news[0], GameNews::Plays { note, .. } if note.contains("Trying again")));
    let player = Player::new([Err("Invalid credentials (HTTP 401)")]);
    let (_, ended) = play_for(&phone, &player, 60).await;
    assert_eq!(ended.as_deref(), Some("Invalid credentials (HTTP 401)"));
}
