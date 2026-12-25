use std::collections::VecDeque;
use std::sync::Mutex;

use mesa_core::assistant::ElementNode;
use mesa_proto::AssistantMode;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::assistant::planner::{BoxFuture, ExecOutcome, PlannerDevice, PlannerModel};

const GAME: &str = "org.quiz/.Main";

/// What is open, by what was done so far and the time since the start in milliseconds.
type Front = fn(&[String], u64) -> &'static str;

/// A phone with a game.
#[derive(Default)]
struct Phone {
    front: Option<Front>,
    buttons: Vec<&'static str>,
    /// Its buttons after a second.
    later: Option<Vec<&'static str>>,
    /// The name that developers gave to all of them.
    resource_id: &'static str,
    /// Nothing that is pressed has an effect.
    is_stuck: bool,
    /// It paints its own picture, and Android notices no change in it.
    paints: bool,
    /// Its picture is another one after a second, without a move.
    repaints: bool,
    /// Something small in it moves by itself. Counts the pictures that were taken.
    flickers: Option<Mutex<u32>>,
    done: Mutex<Vec<String>>,
    /// How often Mesa's own button was moved away.
    uncovered: Mutex<u32>,
    began: Mutex<Option<Instant>>,
}

impl Phone {
    /// Without any button and any picture there would be nothing to see.
    fn with_board() -> Self {
        Self {
            buttons: vec!["Board"],
            ..Self::default()
        }
    }

    fn millis(&self) -> u64 {
        let mut began = self.began.lock().unwrap();
        began.get_or_insert_with(Instant::now).elapsed().as_millis() as u64
    }
}

impl PlannerDevice for Phone {
    fn activity(&self) -> BoxFuture<'_, String> {
        let done = self.done.lock().unwrap();
        let app = self.front.map_or(GAME, |front| front(&done, self.millis()));
        Box::pin(async move { app.to_owned() })
    }

    fn elements(&self) -> BoxFuture<'_, Vec<ElementNode>> {
        let later = self.later.as_ref().filter(|_| self.millis() > 1_000);
        let numbered = (1..).zip(later.unwrap_or(&self.buttons));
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

    fn uncover(&self) -> BoxFuture<'_, ()> {
        *self.uncovered.lock().unwrap() += 1;
        Box::pin(async {})
    }

    /// Every step makes it lighter, unless it is stuck.
    fn capture_fresh_frame(&self) -> BoxFuture<'_, Option<ScreenFrame>> {
        let steps = match self.is_stuck {
            true => 0,
            false => self.done.lock().unwrap().len() as u8 % 8,
        };
        let shade = match self.repaints && self.millis() > 1_000 {
            true => 240,
            false => steps * 30,
        };
        let mut picture = image::RgbImage::from_pixel(216, 480, image::Rgb([shade; 3]));
        if let Some(count) = &self.flickers {
            let mut count = count.lock().unwrap();
            *count += 1;
            let light = image::Rgb([(*count % 2) as u8 * 200; 3]);
            for point in 0..24 * 24 {
                picture.put_pixel(point % 24, point / 24, light);
            }
        }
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
    /// How many seconds it thinks.
    thinks: u64,
    replies: Mutex<VecDeque<Result<&'static str, &'static str>>>,
    asked: Mutex<Vec<String>>,
}

impl Player {
    fn new<const N: usize>(replies: [Result<&'static str, &'static str>; N]) -> Self {
        Self {
            thinks: 2,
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
            sleep(Duration::from_secs(self.thinks)).await;
            on_delta(reply?);
            Ok(())
        })
    }
}

/// Play for some seconds. Comes back with the news, and why it ended by itself.
async fn play_for(phone: &Phone, player: &Player, seconds: u64) -> (Vec<GameNews>, Option<String>) {
    play_knowing(phone, player, seconds, Forbidden::default()).await
}

async fn play_knowing(
    phone: &Phone,
    player: &Player,
    seconds: u64,
    forbidden: Forbidden,
) -> (Vec<GameNews>, Option<String>) {
    let wishes = Wishes::default();
    wishes
        .lock()
        .unwrap()
        .push("Tap the right answers".to_owned());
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
    let playing = play(ctx, &mut state, wishes, forbidden, &mut tell);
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
    assert!(asked[0].contains("Your user wrote to you:\nTap the right answers"));
    assert!(asked[1].contains("Three lives"), "its own notes");
    assert!(asked[1].contains("tap #1 \"Paris\" -> done"));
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

/// Plays on a phone where this is open. Returns what was done, and whether Mesa waited.
async fn play_with(front: Front, says: &'static str) -> (String, bool) {
    let phone = Phone {
        front: Some(front),
        ..Phone::with_board()
    };
    let player = Player::new([Ok(says), Ok("wait 1000")]);
    let (news, ended) = play_for(&phone, &player, 20).await;
    assert_eq!(ended, None);
    let done = phone.done.lock().unwrap();
    let done = done.iter().filter(|step| !step.starts_with("wait"));
    let done = done.cloned().collect::<Vec<_>>().join(", ");
    (done, news.contains(&GameNews::Waits))
}

const HOME_PAGE: &str = "com.android.launcher3/.Home";
const SHOP: &str = "com.android.vending/.Store";
const CHAT: &str = "org.chat/.Main";
const PANEL: &str = "com.thamir.mesa/.Assistant";

fn last_was(done: &[String], step: &str) -> bool {
    done.last().is_some_and(|last| last.starts_with(step))
}

#[tokio::test(start_paused = true)]
async fn it_comes_back_from_where_its_own_moves_lead() {
    let back = "tap 540 1200, key BACK".to_owned();
    let at_once: Front = |done, _| if last_was(done, "tap") { SHOP } else { GAME };
    let slowly: Front = |done, ms| match last_was(done, "tap") && ms > 3_000 {
        true => SHOP,
        false => GAME,
    };
    for front in [at_once, slowly] {
        let (done, waited) = play_with(front, "tap 500 500").await;
        assert_eq!((done, waited), (back.clone(), false));
    }
    let closed: Front = |done, _| match last_was(done, "key BACK") {
        true => HOME_PAGE,
        false => GAME,
    };
    let (done, waited) = play_with(closed, "key BACK").await;
    assert_eq!((done.as_str(), waited), ("key BACK, open org.quiz", false));
}

/// The game was just opened, and Android still names what was there before.
#[tokio::test(start_paused = true)]
async fn it_waits_a_moment_for_the_game() {
    let front: Front = |_, ms| if ms < 2_500 { HOME_PAGE } else { GAME };
    let (done, waited) = play_with(front, "tap 500 500").await;
    assert_eq!((done.as_str(), waited), ("tap 540 1200", false));
}

#[tokio::test(start_paused = true)]
async fn it_touches_nothing_after_the_user_has_left() {
    // Gone while the model was thinking: the answer is for the game only.
    let early: Front = |_, ms| {
        if (1_000..9_000).contains(&ms) {
            CHAT
        } else {
            GAME
        }
    };
    let (done, waited) = play_with(early, "tap 500 500").await;
    assert_eq!((done.as_str(), waited), ("", true));
    // Gone right after a move, by way of the home screen.
    let late: Front = |done, ms| match (done.is_empty(), ms) {
        (true, _) | (_, 9_000..) => GAME,
        (_, ..3_000) => HOME_PAGE,
        _ => CHAT,
    };
    let (done, waited) = play_with(late, "tap 500 500").await;
    assert_eq!((done.as_str(), waited), ("tap 540 1200", true));
    // Mesa's own panel, to write something. It must stay open.
    let panel: Front = |done, ms| match !done.is_empty() && ms < 8_000 {
        true => PANEL,
        false => GAME,
    };
    let (done, waited) = play_with(panel, "tap 500 500").await;
    assert_eq!((done.as_str(), waited), ("tap 540 1200", false));
}

/// The next question comes while the model thinks about the last one. It has its answers in
/// the same places, or even the same answers.
#[tokio::test(start_paused = true)]
async fn an_answer_that_comes_too_late_is_not_given() {
    let quizzes = [
        (["Paris", "Rome"], ["Oslo", "Bern"]),
        (
            ["Is the sky blue at noon?", "True"],
            ["Do fish have warm blood?", "True"],
        ),
    ];
    for (now, later) in quizzes {
        for says in ["tap #2", "tap 500 200"] {
            let phone = Phone {
                buttons: now.to_vec(),
                later: Some(later.to_vec()),
                ..Phone::default()
            };
            let mut player = Player::new([Ok(says), Ok("wait 1000")]);
            player.thinks = 4;
            play_for(&phone, &player, 3).await;
            let asked = player.asked.lock().unwrap();
            assert_eq!(asked.len(), 2, "it does not wait for the old answer");
            assert!(asked[1].contains(later[0]), "{}", asked[1]);
            assert!(phone.done.lock().unwrap().is_empty(), "{says}");
        }
    }
}

/// The same in a game that paints its own picture.
#[tokio::test(start_paused = true)]
async fn the_next_question_is_seen_in_the_picture_alone() {
    let phone = Phone {
        paints: true,
        repaints: true,
        ..Phone::default()
    };
    let mut player = Player::new([Ok("tap 500 200")]);
    player.thinks = 5;
    play_for(&phone, &player, 4).await;
    assert_eq!(player.asked.lock().unwrap().len(), 2);
    assert!(phone.done.lock().unwrap().is_empty());
}

/// A flag turns by itself on the page where the next round begins. That is not the work of
/// the wrong button.
#[tokio::test(start_paused = true)]
async fn a_wrong_button_is_told_from_one_that_works() {
    let phone = Phone {
        buttons: vec!["Play", "Play a stranger"],
        paints: true,
        is_stuck: true,
        flickers: Some(Mutex::default()),
        ..Phone::default()
    };
    let player = Player::new([Ok("tap #1")]);
    play_for(&phone, &player, 20).await;
    let asked = player.asked.lock().unwrap();
    let small = "tap #1 \"Play\" -> only a small part of the picture changed";
    assert!(asked[1].contains(small), "{}", asked[1]);
    assert!(!asked[1].contains("it is the wrong button"));
    let twice = "You pressed \"Play\" 2 times in a row";
    assert!(asked[2].contains(twice), "{}", asked[2]);
}

/// Only one page of a site tells its rules.
#[tokio::test(start_paused = true)]
async fn a_game_that_forbids_ai_is_remembered() {
    let forbidden = Forbidden::default();
    let rules = Phone {
        buttons: vec!["Fair play: no AI or outside help.", "Play"],
        ..Phone::default()
    };
    let question = Phone {
        buttons: vec!["Paris", "Rome"],
        ..Phone::default()
    };
    let player = Player::new([Ok("tap #1")]);
    let (_, ended) = play_for(&question, &player, 9).await;
    assert_eq!(ended, None);
    for phone in [&rules, &question] {
        let (_, ended) = play_knowing(phone, &player, 9, Arc::clone(&forbidden)).await;
        assert_eq!(ended.as_deref(), Some(FORBIDDEN));
    }
}

#[tokio::test(start_paused = true)]
async fn it_tells_what_it_waits_for_and_leaves_games_without_ai_alone() {
    let mut player = Player::new([Ok("tap 500 500")]);
    player.thinks = 10;
    let (news, _) = play_for(&Phone::with_board(), &player, 9).await;
    assert!(matches!(&news[..], [GameNews::Plays { note, .. }] if note == "Waiting for the AI"));

    let fair = Phone {
        buttons: vec!["Paris", "Fair play: no AI or outside help."],
        ..Phone::default()
    };
    let player = Player::new([Ok("tap #1")]);
    let (_, ended) = play_for(&fair, &player, 9).await;
    assert!(ended
        .expect("a rule")
        .starts_with("This game does not allow AI"));
    assert!(fair.done.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn it_closes_androids_hint_and_leaves_its_other_windows_alone() {
    const SYSTEM_WINDOW: &str = "com.android.systemui/.Window";
    let hint = Phone {
        front: Some(|done, _| if done.is_empty() { SYSTEM_WINDOW } else { GAME }),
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
        front: Some(|_, ms| match (2_500..7_000).contains(&ms) {
            true => SYSTEM_WINDOW,
            false => GAME,
        }),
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
    assert!(last.contains("tap 500 500 \"Board\" -> done"), "{last}");
    assert!(!last.contains("moves changed nothing"), "{last}");
}

/// Mesa's own button may lie over what the game needs.
#[tokio::test(start_paused = true)]
async fn the_model_can_look_under_mesas_button() {
    let phone = Phone::with_board();
    let player = Player::new([Ok("uncover"), Ok("tap 500 500")]);
    play_for(&phone, &player, 10).await;
    assert_eq!(*phone.uncovered.lock().unwrap(), 1);
    assert!(player.asked.lock().unwrap()[1].contains("uncover -> done"));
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
    assert!(asked[2].contains("tap 500 500 \"Board\" -> nothing changed"));
    assert!(asked[2].contains("2 moves changed nothing"));
}

#[tokio::test(start_paused = true)]
async fn it_ends_only_when_it_cannot_go_on() {
    let home = Phone {
        front: Some(|_, _| HOME_PAGE),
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
