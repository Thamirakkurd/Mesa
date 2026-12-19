//! Tests for the assistant module's shared state.

use super::{pending_confirm_count, register_confirm, resolve_confirm, PENDING_CONFIRMS};
use std::sync::Mutex;

/// Tests share the process-wide registry, so they take turns.
fn lock() -> std::sync::MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
