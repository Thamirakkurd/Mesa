use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use futures_core::Stream;

use mesa_core::{AgentBackend, AgentEvent, BackendError, EventStream, RunHandle, RunRequest};

/// A minimal synchronous stream that hands out queued events without pending.
struct VecStream {
    items: VecDeque<AgentEvent>,
}

impl Unpin for VecStream {}

impl Stream for VecStream {
    type Item = AgentEvent;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.get_mut().items.pop_front())
    }
}

/// Backend stub used to prove the trait is synchronous and object-safe.
struct DummyBackend;

impl AgentBackend for DummyBackend {
    fn start_run(&self, req: RunRequest) -> Result<(RunHandle, EventStream), BackendError> {
        if req.prompt == "unavailable" {
            return Err(BackendError::Unavailable(String::from("no worker")));
        }
        let items = VecDeque::from(vec![
            AgentEvent::Delta(String::from("hello")),
            AgentEvent::Delta(String::from(" world")),
            AgentEvent::Completed,
        ]);
        let stream = Box::pin(VecStream { items });
        Ok((RunHandle { run_id: req.run_id }, stream))
    }
}

#[test]
fn object_safe_backend_streams_events() {
    let backend: Box<dyn AgentBackend> = Box::new(DummyBackend);
    let (handle, mut stream) = backend
        .start_run(RunRequest {
            run_id: 9,
            prompt: String::from("go"),
        })
        .unwrap();
    assert_eq!(handle.run_id, 9);

    let mut cx = Context::from_waker(Waker::noop());
    let mut seen = Vec::new();
    loop {
        match stream.as_mut().poll_next(&mut cx) {
            Poll::Ready(Some(event)) => seen.push(event),
            Poll::Ready(None) => break,
            Poll::Pending => panic!("dummy stream never pends"),
        }
    }
    assert_eq!(seen.len(), 3);
    assert!(matches!(&seen[0], AgentEvent::Delta(t) if t == "hello"));
    assert!(matches!(&seen[1], AgentEvent::Delta(t) if t == " world"));
    assert!(matches!(&seen[2], AgentEvent::Completed));
}

#[test]
fn object_safe_backend_reports_unavailable() {
    let backend: Box<dyn AgentBackend> = Box::new(DummyBackend);
    let result = backend.start_run(RunRequest {
        run_id: 1,
        prompt: String::from("unavailable"),
    });
    assert!(matches!(result, Err(BackendError::Unavailable(_))));
}
