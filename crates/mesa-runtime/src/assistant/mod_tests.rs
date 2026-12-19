//! Tests for the assistant module's shared state.

use super::{
    clear_user_texts, pending_confirm_count, register_confirm, resolve_confirm, send_user_text,
    wait_for_task, PENDING_CONFIRMS,
};
use std::sync::Mutex;

/// Tests share the process-wide registry, so they take turns.
fn lock() -> std::sync::MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The user-text queue is process-wide too, and these tests must hold the
/// turn across `.await`: an async mutex serializes them without deadlocking.
async fn task_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    TURN.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

fn clear() {
    PENDING_CONFIRMS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
}

// The registry is process-wide, so each test takes the turn lock for its
// synchronous section only: a guard must never be held across `.await`.
#[tokio::test]
async fn a_registered_confirm_receives_its_answer() {
    let rx = {
        let _turn = lock();
        clear();
        let rx = register_confirm("c1");
        assert_eq!(pending_confirm_count(), 1);
        assert!(resolve_confirm("c1", true));
        rx
    };
    assert!(rx.await.expect("answer"));
    assert_eq!(pending_confirm_count(), 0);
}

#[tokio::test]
async fn an_unknown_id_never_resolves() {
    let rx = {
        let _turn = lock();
        clear();
        assert!(
            !resolve_confirm("stale", true),
            "a late tap must not approve"
        );
        let rx = register_confirm("c2");
        assert!(resolve_confirm("c2", false));
        // A second tap on the same card is ignored.
        assert!(!resolve_confirm("c2", true));
        rx
    };
    assert!(!rx.await.expect("answer"));
}

#[tokio::test]
async fn dropping_the_receiver_still_forgets_the_entry() {
    let _turn = lock();
    clear();
    let rx = register_confirm("c3");
    drop(rx);
    // The sender is still registered; resolving it fails (no receiver) but
    // removes it, so nothing leaks.
    assert!(!resolve_confirm("c3", true));
    assert_eq!(pending_confirm_count(), 0);
}

/// An empty start has no task: the loop waits instead of running a turn.
#[tokio::test]
async fn an_empty_start_waits_for_the_first_task() {
    let _turn = task_lock().await;
    clear_user_texts();
    let cancel = tokio_util::sync::CancellationToken::new();
    // Nothing to do yet: a task that arrives later is what unblocks it.
    send_user_text("Describe what is on the screen right now.".to_owned());
    let task = wait_for_task(&cancel, None).await;
    assert_eq!(
        task.as_deref(),
        Some("Describe what is on the screen right now.")
    );
}

/// Typing a second task keeps the session alive for it.
#[tokio::test]
async fn the_next_task_is_taken_after_the_first() {
    let _turn = task_lock().await;
    clear_user_texts();
    send_user_text("open Settings".to_owned());
    send_user_text("now go back".to_owned());
    let cancel = tokio_util::sync::CancellationToken::new();
    assert_eq!(
        wait_for_task(&cancel, None).await.as_deref(),
        Some("open Settings")
    );
    assert_eq!(
        wait_for_task(&cancel, None).await.as_deref(),
        Some("now go back")
    );
    clear_user_texts();
}

/// Stop cancels the wait, so the dock is released promptly.
#[tokio::test]
async fn stopping_ends_the_wait() {
    let _turn = task_lock().await;
    clear_user_texts();
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    assert!(wait_for_task(&cancel, None).await.is_none());
}

/// A start prompt is the first task and is not re-read from the queue.
#[tokio::test]
async fn a_start_prompt_runs_immediately() {
    let _turn = task_lock().await;
    clear_user_texts();
    let cancel = tokio_util::sync::CancellationToken::new();
    assert_eq!(
        wait_for_task(&cancel, Some("open Settings".to_owned()))
            .await
            .as_deref(),
        Some("open Settings")
    );
}
