//! Knowing when the screen has changed, and when it has stopped changing.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{timeout, timeout_at, Instant};

/// How long to wait for a screen after acting on it.
#[derive(Debug, Clone, Copy)]
pub struct Settle {
    /// Give up when nothing has changed by then.
    pub first: Duration,
    /// The screen counts as ready after this long without a change.
    pub quiet: Duration,
    /// Never wait longer than this for a screen that keeps moving.
    pub longest: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Latest {
    count: u64,
    at: Instant,
}

/// Counts the screen changes a helper on the phone reports.
pub struct ScreenChanges {
    latest: watch::Sender<Latest>,
    /// The helper's own number, which starts again whenever the helper does.
    reported: Mutex<Option<u64>>,
    /// How often the page was scrolled, or another one came.
    moves: watch::Sender<u64>,
}

impl Default for ScreenChanges {
    fn default() -> Self {
        Self {
            latest: watch::Sender::new(Latest {
                count: 0,
                at: Instant::now(),
            }),
            reported: Mutex::new(None),
            moves: watch::Sender::new(0),
        }
    }
}

impl ScreenChanges {
    /// Where the screen is now. Take this before acting, so that even an instant
    /// reaction counts as a change.
    pub fn mark(&self) -> u64 {
        self.latest.borrow().count
    }

    /// The helper restarted: its next number is a starting point, not a change.
    pub fn restart(&self) {
        *self.reported.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Take the change number the helper reports.
    pub fn report(&self, version: u64) {
        let previous = self
            .reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(version);
        if previous.is_some_and(|previous| previous != version) {
            self.latest.send_modify(|latest| {
                latest.count += 1;
                latest.at = Instant::now();
            });
        }
    }

    /// The page has moved: what lies on top of it is out of place now.
    pub fn report_move(&self) {
        self.moves.send_modify(|count| *count += 1);
    }

    /// Follow these movements from now on.
    pub fn moves(&self) -> watch::Receiver<u64> {
        self.moves.subscribe()
    }

    /// Wait until the screen has changed since `mark` and then come to rest.
    ///
    /// Returns `false` when nothing changed.
    pub async fn settle(&self, mark: u64, wait: Settle) -> bool {
        let started = Instant::now();
        let mut latest = self.latest.subscribe();
        let first = latest.wait_for(|now| now.count > mark);
        if !matches!(timeout(wait.first, first).await, Ok(Ok(_))) {
            return false;
        }
        loop {
            let last = latest.borrow_and_update().at;
            let until = (last + wait.quiet).min(started + wait.longest);
            if !matches!(timeout_at(until, latest.changed()).await, Ok(Ok(()))) {
                return true;
            }
        }
    }

    /// Wait for the next change after `mark`, or until `limit` has passed.
    pub async fn next(&self, mark: u64, limit: Duration) {
        let mut latest = self.latest.subscribe();
        let _ = timeout(limit, latest.wait_for(|now| now.count > mark)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    const WAIT: Settle = Settle {
        first: Duration::from_millis(400),
        quiet: Duration::from_millis(100),
        longest: Duration::from_millis(900),
    };

    #[tokio::test(start_paused = true)]
    async fn a_still_screen_is_no_change() {
        let changes = ScreenChanges::default();
        changes.report(7);
        assert!(!changes.settle(changes.mark(), WAIT).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_before_the_wait_still_counts() {
        let changes = ScreenChanges::default();
        changes.report(1);
        let mark = changes.mark();
        changes.report(2);
        assert!(changes.settle(mark, WAIT).await);
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_ends_when_the_screen_is_quiet() {
        let changes = Arc::new(ScreenChanges::default());
        changes.report(1);
        let mark = changes.mark();
        let source = Arc::clone(&changes);
        tokio::spawn(async move {
            for version in 2..5 {
                tokio::time::sleep(Duration::from_millis(60)).await;
                source.report(version);
            }
        });
        let started = Instant::now();
        assert!(changes.settle(mark, WAIT).await);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(280), "{took:?}");
        assert!(took < Duration::from_millis(330), "{took:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_playing_video_does_not_hold_the_assistant_up() {
        let changes = Arc::new(ScreenChanges::default());
        changes.report(1);
        let mark = changes.mark();
        let source = Arc::clone(&changes);
        tokio::spawn(async move {
            for version in 2.. {
                tokio::time::sleep(Duration::from_millis(30)).await;
                source.report(version);
            }
        });
        let started = Instant::now();
        assert!(changes.settle(mark, WAIT).await);
        assert!(started.elapsed() < Duration::from_millis(950));
    }

    #[tokio::test(start_paused = true)]
    async fn a_restarted_helper_is_not_a_change() {
        let changes = ScreenChanges::default();
        changes.report(90);
        let mark = changes.mark();
        changes.restart();
        changes.report(1);
        assert_eq!(changes.mark(), mark);
    }
}
