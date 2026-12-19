//! Tests for the assistant module's per-run task and worker event contracts.

use super::{wait_for_task, AssistantWorkerEvent, ASSISTANT_TASK_CAPACITY};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// An empty start has no task: the loop waits instead of running a turn.
#[tokio::test]
async fn an_empty_start_waits_for_the_first_task() {
    let cancel = CancellationToken::new();
    let (tx, mut rx) = mpsc::channel(ASSISTANT_TASK_CAPACITY);
    tx.send("Describe what is on the screen right now.".to_owned())
        .await
        .expect("send task");
    let task = wait_for_task(&cancel, &mut rx, None).await;
    assert_eq!(
        task.as_deref(),
        Some("Describe what is on the screen right now.")
    );
}

/// Typing a second task keeps the session alive and delivers in FIFO order.
#[tokio::test]
async fn the_next_task_is_taken_after_the_first() {
    let (tx, mut rx) = mpsc::channel(ASSISTANT_TASK_CAPACITY);
    tx.send("open Settings".to_owned()).await.expect("first");
    tx.send("now go back".to_owned()).await.expect("second");
    let cancel = CancellationToken::new();
    assert_eq!(
        wait_for_task(&cancel, &mut rx, None).await.as_deref(),
        Some("open Settings")
    );
    assert_eq!(
        wait_for_task(&cancel, &mut rx, None).await.as_deref(),
        Some("now go back")
    );
}

/// Stop cancels the wait immediately, without polling.
#[tokio::test]
async fn stopping_ends_the_wait() {
    let (_tx, mut rx) = mpsc::channel(ASSISTANT_TASK_CAPACITY);
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(wait_for_task(&cancel, &mut rx, None).await.is_none());
}

/// Dropping the task sender ends the wait cleanly.
#[tokio::test]
async fn closing_the_task_channel_ends_the_wait() {
    let (tx, mut rx) = mpsc::channel(ASSISTANT_TASK_CAPACITY);
    drop(tx);
    let cancel = CancellationToken::new();
    assert!(wait_for_task(&cancel, &mut rx, None).await.is_none());
}

/// A start prompt is the first task and is not re-read from the queue.
#[tokio::test]
async fn a_start_prompt_runs_immediately() {
    let (_tx, mut rx) = mpsc::channel(ASSISTANT_TASK_CAPACITY);
    let cancel = CancellationToken::new();
    assert_eq!(
        wait_for_task(&cancel, &mut rx, Some("open Settings".to_owned()))
            .await
            .as_deref(),
        Some("open Settings")
    );
}

/// Whitespace-only initial prompts are ignored so Start makes zero model calls.
#[tokio::test]
async fn a_whitespace_initial_prompt_waits_for_real_input() {
    let (tx, mut rx) = mpsc::channel(ASSISTANT_TASK_CAPACITY);
    tx.send("hello".to_owned()).await.expect("send");
    let cancel = CancellationToken::new();
    assert_eq!(
        wait_for_task(&cancel, &mut rx, Some("   \n\t ".to_owned()))
            .await
            .as_deref(),
        Some("hello")
    );
}

/// Every worker event reports the run identity it belongs to.
#[test]
fn worker_events_carry_their_run_id() {
    let ev = AssistantWorkerEvent::TaskStarted {
        run_id: 42,
        task_id: 7,
    };
    assert_eq!(ev.run_id(), 42);
    let exit = AssistantWorkerEvent::WorkerExited { run_id: 99 };
    assert_eq!(exit.run_id(), 99);
}
