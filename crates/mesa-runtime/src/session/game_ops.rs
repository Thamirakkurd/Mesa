//! Game mode: starts and stops it, and shows how it goes.
//!
//! The playing itself is in [`crate::assistant::planner::play`]. It is silent: only the
//! floating button tells that Mesa plays, and how many moves it made.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

use mesa_core::assistant::game;
use mesa_core::assistant::lens::Wish;
use mesa_core::assistant::safety::is_spoken_stop;
use mesa_proto::AssistantMode;
use tokio_util::sync::CancellationToken;

use super::lens_ops::Choice;
use crate::assistant::lens::spare::PLAYING;
use crate::assistant::lens::{Job, Link};
use crate::assistant::planner::{
    play, Forbidden, GameNews, PlannerContext, PlannerDevice, PlannerState, Wishes,
};
use crate::assistant::{AssistantWorkerEvent, PilotPlannerDevice};
use crate::conv_writer::ConvCmd;

/// The user was told once what games against people may do.
const TOLD_KEY: &str = "game_mode_told";
const ONLINE: &str = "Games against people can ban you for this";
/// Only a CLI is there, and its answers take many seconds.
const SLOW: &str = "Mesa plays with your CLI, which needs many seconds for each move. For a \
                    game with a clock it is too slow: add an API key for that.";

#[derive(Default)]
pub struct GameMode {
    /// Ends the game that is being played.
    stop: Option<CancellationToken>,
    moves: u32,
    /// The same for those that are not part of the session.
    playing: Arc<AtomicBool>,
    /// What the user has written about this game.
    wishes: Wishes,
    /// The games and sites that do not allow AI.
    forbidden: Forbidden,
}

impl GameMode {
    pub fn is_on(&self) -> bool {
        self.stop.is_some()
    }

    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.playing)
    }

    /// False: nothing was being played.
    pub fn end(&mut self) -> bool {
        self.playing.store(false, Ordering::Release);
        let stop = self.stop.take();
        stop.inspect(CancellationToken::cancel).is_some()
    }
}

impl super::Session {
    /// Whether `text` starts or ends a game, or belongs to one. While Mesa plays, the
    /// microphone also hears the game, so nothing but "stop" counts.
    pub(super) async fn is_about_game(&mut self, text: &str) -> bool {
        if self.assistant.game.is_on() {
            if is_spoken_stop(text) || game::stops(text) {
                self.stop_game().await;
            }
            return true;
        }
        if !self.assistant.is_running() || !game::starts(text) {
            return false;
        }
        self.emit_assistant_transcript("user", text.to_owned(), true)
            .await;
        self.start_game().await;
        true
    }

    /// The user has written this. While Mesa plays it is meant for the player, who reads it
    /// before the next move. False: nothing is being played.
    pub(super) async fn tell_player(&mut self, text: &str) -> bool {
        const MOST: usize = 6;
        if !self.assistant.game.is_on() || text.trim().is_empty() {
            return false;
        }
        self.emit_assistant_transcript("user", text.trim().to_owned(), true)
            .await;
        if is_spoken_stop(text) || game::stops(text) {
            return self.stop_game().await;
        }
        {
            let wishes = &self.assistant.game.wishes;
            let mut wishes = wishes.lock().unwrap_or_else(PoisonError::into_inner);
            wishes.push(text.trim().chars().take(300).collect());
            if wishes.len() > MOST {
                wishes.remove(0);
            }
        }
        let answer = "Mesa keeps this in mind while it plays.".to_owned();
        self.emit_assistant_transcript("system", answer, true).await;
        true
    }

    pub(super) async fn start_game(&mut self) {
        if !self.assistant.is_running() || self.assistant.game.is_on() {
            return;
        }
        // What lies on the page would be in the way.
        self.assistant.words.marked.take();
        let _ = self.shared.transport.host_request("lens_select", "");
        self.grant(Wish::Original, true).await;
        self.begin_job(Job::Play).await;
    }

    /// The user has stopped it. False: nothing was being played.
    pub(super) async fn stop_game(&mut self) -> bool {
        if !self.assistant.game.end() {
            return false;
        }
        self.show_game("");
        let moves = match self.assistant.game.moves {
            1 => "1 move".to_owned(),
            moves => format!("{moves} moves"),
        };
        self.emit_assistant_transcript("system", format!("Stopped after {moves}"), true)
            .await;
        true
    }

    fn show_game(&self, line: &str) {
        let _ = self.shared.transport.host_request("assistant_game", line);
    }

    /// Begin with this model. The first time the user is told about online games.
    pub(super) async fn play(&mut self, choice: &Choice, link: Link) {
        let model = if choice.is_api() {
            self.with_spare(choice, &link.stop, PLAYING, true).await
        } else {
            self.words_model(choice, link.stop.clone()).await
        };
        let model = match model {
            Ok(model) => model,
            Err(error) => return self.game_over(error).await,
        };
        let note = if self.stored(TOLD_KEY).await.is_none() {
            self.conv(ConvCmd::SetMeta {
                key: TOLD_KEY.to_owned(),
                value: Some("1".to_owned()),
            });
            ONLINE
        } else {
            "0 moves"
        };
        log::info!(
            "assistant: playing with {}/{}",
            choice.provider,
            choice.model
        );
        self.assistant.game.end();
        self.assistant.game.moves = 0;
        self.assistant.game.wishes = Wishes::default();
        let wishes = Arc::clone(&self.assistant.game.wishes);
        let forbidden = Arc::clone(&self.assistant.game.forbidden);
        self.assistant.game.stop = Some(link.stop.clone());
        self.assistant.game.playing.store(true, Ordering::Release);
        self.show_game(&format!("on\t{note}"));
        if !choice.is_api() {
            self.emit_assistant_transcript("system", SLOW.to_owned(), true)
                .await;
        }
        let ring = self.assistant.active_ring().unwrap_or_default();
        let run_id = link.run_id;
        let events = link.events.clone();
        let device = PilotPlannerDevice::new(Arc::clone(&link.pilot)).with_run(
            run_id,
            ring.clone(),
            events.clone(),
            link.stop.clone(),
        );
        let (width, height) = super::assistant_handlers::USUAL_SCREEN;
        tokio::spawn(async move {
            let ctx = PlannerContext {
                mode: AssistantMode::Act,
                device: &device,
                model: model.as_ref(),
                ring: Some(&ring),
                cancel: link.stop.clone(),
                width,
                height,
                task: None,
            };
            let mut state = PlannerState::new();
            let mut tell = |news: GameNews| {
                let _ = events.try_send(AssistantWorkerEvent::Game { run_id, news });
            };
            let error = tokio::select! {
                biased;
                () = link.stop.cancelled() => return,
                error = play(ctx, &mut state, wishes, forbidden, &mut tell) => error,
            };
            let news = GameNews::Ended { error };
            let event = AssistantWorkerEvent::Game { run_id, news }.scoped(&link.stop);
            let _ = events.send(event).await;
        });
    }

    pub(super) async fn on_game_news(&mut self, news: GameNews) {
        if !self.assistant.game.is_on() {
            return;
        }
        match news {
            GameNews::Plays { moves, note } => {
                self.assistant.game.moves = moves;
                let note = match (note.is_empty(), moves) {
                    (false, _) => note,
                    (true, 1) => "1 move".to_owned(),
                    (true, moves) => format!("{moves} moves"),
                };
                self.show_game(&format!("on\t{note}"));
            }
            GameNews::Waits => self.show_game("away\tOpen the game to go on"),
            GameNews::Ended { error } => self.game_over(error).await,
        }
    }

    async fn game_over(&mut self, error: String) {
        log::info!("assistant: the game mode ended: {error}");
        self.assistant.game.end();
        self.show_game("");
        self.words_done(error);
    }

    /// Tell the floating assistant which app is open. For a game it offers to play it.
    pub(super) fn tell_open_app(&self) {
        let pilot = self.shared.pilot();
        tokio::spawn(async move {
            let device = PilotPlannerDevice::new(Arc::clone(&pilot));
            let activity = device.activity().await;
            let app = mesa_core::assistant::extract_package(&activity);
            pilot.emit_host_request("assistant_app", &app);
        });
    }
}

#[cfg(test)]
#[path = "game_ops_tests.rs"]
mod tests;
