//! A second model for when the first one is slow.
//!
//! Somebody stands in front of a text and waits. Services are full at times, or think for
//! long, so after a few seconds the same question also goes to another model. Whoever says a
//! word first, answers.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::{sleep, Instant};

use crate::assistant::planner::{BoxFuture, PlannerModel, PlannerPrompt};
use crate::assistant::ScreenFrame;

/// How long to wait.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    /// A quick model has begun to answer by then.
    patience: Duration,
    /// After so long without a word nobody waits any more.
    longest: Duration,
}

/// For somebody who reads.
pub const READING: Pace = Pace {
    patience: Duration::from_secs(4),
    longest: Duration::from_secs(25),
};
/// For a game. A quiz gives ten seconds for an answer.
pub const PLAYING: Pace = Pace {
    patience: Duration::from_millis(2_500),
    longest: Duration::from_secs(12),
};
/// After so many defeats in a row the second model is asked first.
const DEFEATS: u32 = 2;

pub struct WithSpare {
    first: Arc<dyn PlannerModel>,
    /// How the user knows it, for the message that it did not answer.
    name: String,
    second: Arc<dyn PlannerModel>,
    pace: Pace,
    /// How often in a row the second one was quicker.
    defeats: AtomicU32,
}

impl WithSpare {
    pub fn new(
        first: Arc<dyn PlannerModel>,
        name: String,
        second: Arc<dyn PlannerModel>,
        pace: Pace,
    ) -> Self {
        Self {
            first,
            name,
            second,
            pace,
            defeats: AtomicU32::new(0),
        }
    }

    /// Remember who answered, so that nobody waits for a slow model every time.
    fn note(&self, was_spare: bool) {
        if was_spare {
            self.defeats.fetch_add(1, Ordering::Relaxed);
        } else {
            self.defeats.store(0, Ordering::Relaxed);
        }
    }

    async fn answer(
        &self,
        prompt: PlannerPrompt,
        frame: Option<ScreenFrame>,
        on_delta: &mut (dyn FnMut(&str) + Send),
    ) -> Result<(), String> {
        let (say, mut said) = mpsc::unbounded_channel::<(usize, String)>();
        let ask = |number: usize, model: Arc<dyn PlannerModel>| {
            let (say, prompt, frame) = (say.clone(), prompt.clone(), frame.clone());
            async move {
                let mut hear = |delta: &str| {
                    let _ = say.send((number, delta.to_owned()));
                };
                model.stream_structured(prompt, frame, &mut hear).await
            }
        };
        let turned = self.defeats.load(Ordering::Relaxed) >= DEFEATS;
        let (first, second) = match turned {
            true => (&self.second, &self.first),
            false => (&self.first, &self.second),
        };
        let first = ask(0, Arc::clone(first));
        let second = ask(1, Arc::clone(second));
        tokio::pin!(first, second);
        let began = Instant::now();
        let mut late = self.pace.patience;
        // What went wrong, for each that has given up.
        let mut failed: [Option<String>; 2] = [None, None];
        let mut asked_second = false;
        let mut speaker: Option<usize> = None;
        loop {
            let (number, result) = tokio::select! {
                biased;
                Some((number, delta)) = said.recv() => {
                    if speaker.is_none() && !delta.trim().is_empty() {
                        speaker = Some(number);
                        self.note((number == 1) != turned);
                    }
                    if speaker == Some(number) {
                        on_delta(&delta);
                    }
                    continue;
                }
                result = &mut first, if failed[0].is_none() && speaker != Some(1) => (0, result),
                result = &mut second,
                    if asked_second && failed[1].is_none() && speaker != Some(0) => (1, result),
                () = sleep(late.saturating_sub(began.elapsed())), if speaker.is_none() => {
                    if asked_second {
                        return Err(format!(
                            "{} does not answer. Try again, or choose another model in Mesa \
                             Assistant under \"Translate and ask\".",
                            self.name
                        ));
                    }
                    log::info!("assistant: a model is slow, asking another one, too");
                    asked_second = true;
                    late = self.pace.longest;
                    continue;
                }
            };
            // Its last words may still be on their way to here.
            while let Ok((from, delta)) = said.try_recv() {
                if *speaker.get_or_insert(from) == from {
                    on_delta(&delta);
                }
            }
            match result {
                result if speaker == Some(number) => return result,
                Ok(()) => failed[number] = Some("The model gave no answer.".to_owned()),
                Err(error) => {
                    log::warn!("assistant: no answer from model {number}: {error}");
                    failed[number] = Some(error);
                }
            }
            if let [Some(error), Some(_)] = &failed {
                return Err(error.clone());
            }
            asked_second = true;
            late = self.pace.longest;
        }
    }
}

impl PlannerModel for WithSpare {
    fn stream<'a>(
        &'a self,
        prompt: String,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        let prompt = PlannerPrompt {
            user: prompt,
            ..PlannerPrompt::default()
        };
        Box::pin(self.answer(prompt, None, on_delta))
    }

    fn stream_structured<'a>(
        &'a self,
        prompt: PlannerPrompt,
        frame: Option<ScreenFrame>,
        on_delta: &'a mut (dyn FnMut(&str) + Send),
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(self.answer(prompt, frame, on_delta))
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

    use super::*;

    /// Waits, and then says something or gives up.
    struct Slow(u64, Result<&'static str, &'static str>);

    impl PlannerModel for Slow {
        fn stream<'a>(
            &'a self,
            _: String,
            on_delta: &'a mut (dyn FnMut(&str) + Send),
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                sleep(Duration::from_secs(self.0)).await;
                for word in self.1?.split_inclusive(' ') {
                    on_delta(word);
                    sleep(Duration::from_secs(1)).await;
                }
                Ok(())
            })
        }
    }

    async fn ask(first: Slow, second: Slow) -> (Result<(), String>, String, u64) {
        let (first, second) = (Arc::new(first), Arc::new(second));
        let model = WithSpare::new(first, "Helium".to_owned(), second, READING);
        let mut answer = String::new();
        let began = Instant::now();
        let mut hear = |delta: &str| answer.push_str(delta);
        let limit = Duration::from_secs(120);
        let asked = model.stream("Good morning".to_owned(), &mut hear);
        let result = timeout(limit, asked).await.expect("it always ends");
        (result, answer, began.elapsed().as_secs())
    }

    #[tokio::test(start_paused = true)]
    async fn a_quick_model_answers_alone() {
        let (result, answer, took) = ask(Slow(1, Ok("Roj bash")), Slow(0, Ok("no"))).await;
        assert_eq!((result, answer.as_str(), took), (Ok(()), "Roj bash", 3));
    }

    #[tokio::test(start_paused = true)]
    async fn the_second_answers_when_the_first_is_slow() {
        let (result, answer, took) = ask(Slow(60, Ok("late")), Slow(1, Ok("Roj bash"))).await;
        assert_eq!((result, answer.as_str(), took), (Ok(()), "Roj bash", 7));
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_may_still_win() {
        let (result, answer, _) = ask(Slow(5, Ok("Roj bash")), Slow(30, Ok("late"))).await;
        assert_eq!((result, answer.as_str()), (Ok(()), "Roj bash"));
    }

    #[tokio::test(start_paused = true)]
    async fn the_second_is_asked_at_once_when_the_first_is_full() {
        let full = Slow(0, Err("Rate limited (HTTP 429)"));
        let (result, answer, took) = ask(full, Slow(1, Ok("Roj"))).await;
        assert_eq!((result, answer.as_str(), took), (Ok(()), "Roj", 2));
    }

    #[tokio::test(start_paused = true)]
    async fn silence_and_two_failures_are_told() {
        let (result, _, took) = ask(Slow(99, Ok("late")), Slow(99, Ok("late"))).await;
        assert!(result.unwrap_err().starts_with("Helium does not answer"));
        assert_eq!(took, 25);
        let (result, ..) = ask(Slow(0, Err("wrong key")), Slow(0, Err("full"))).await;
        assert_eq!(result.unwrap_err(), "wrong key");
    }

    /// Nobody waits for the slow one again and again, and it may come back.
    #[tokio::test(start_paused = true)]
    async fn a_model_that_is_always_slow_is_not_asked_first_any_more() {
        let first = Arc::new(Slow(60, Ok("late")));
        let second = Arc::new(Slow(1, Ok("tap")));
        let model = WithSpare::new(first, "Helium".to_owned(), second, PLAYING);
        let mut took = Vec::new();
        for _ in 0..4 {
            let began = Instant::now();
            let mut hear = |_: &str| {};
            assert_eq!(model.stream("Go".to_owned(), &mut hear).await, Ok(()));
            took.push(began.elapsed().as_millis());
        }
        assert_eq!(took, [4_500, 4_500, 2_000, 2_000]);
        model.note(false);
        let began = Instant::now();
        let _ = model.stream("Go".to_owned(), &mut |_: &str| {}).await;
        assert_eq!(began.elapsed().as_millis(), 4_500);
    }
}
