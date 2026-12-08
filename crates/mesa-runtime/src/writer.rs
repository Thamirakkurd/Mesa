//! Dedicated SQLite writer thread.
//!
//! All store mutations happen on one `std::thread` so `mesa-core` stays
//! synchronous and no Tokio worker ever blocks on SQLite.

use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use mesa_core::{ConversationStore, ProcEvent, RunId, Store, StoreError, Transition};
use mesa_proto::StateSnapshot;
use tokio::sync::oneshot;

use crate::config::FLUSH_INTERVAL;
use crate::conv_writer::{handle_conv, ConvCmd};

/// Commands accepted by the writer thread.
pub enum WriterCmd {
    Delta {
        run_id: RunId,
        text: String,
    },
    Commit(Transition),
    Flush,
    Snapshot(oneshot::Sender<Result<StateSnapshot, StoreError>>),
    /// Persist one PPK observation immediately, without touching run deltas.
    ProcEvent(ProcEvent),
    /// Mutate or load Phase 1 conversation state on this same thread.
    Conv(ConvCmd),
    Shutdown,
}

/// Spawn the named writer thread with an unbounded inbound channel.
pub fn spawn_writer<S>(store: S) -> io::Result<(Sender<WriterCmd>, JoinHandle<()>)>
where
    S: Store + ConversationStore + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let handle = thread::Builder::new()
        .name("mesa-sqlite-writer".to_owned())
        .spawn(move || writer_loop(store, rx))?;
    Ok((tx, handle))
}

fn writer_loop<S>(mut store: S, rx: Receiver<WriterCmd>)
where
    S: Store + ConversationStore + Send + 'static,
{
    let mut next_flush = Instant::now() + FLUSH_INTERVAL;
    loop {
        let wait = next_flush.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(WriterCmd::Shutdown) => break,
            Ok(cmd) => handle_command(&mut store, cmd),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= next_flush {
            flush_store(&mut store);
            next_flush = Instant::now() + FLUSH_INTERVAL;
        }
    }
    flush_store(&mut store);
}

fn handle_command<S>(store: &mut S, cmd: WriterCmd)
where
    S: Store + ConversationStore + Send + 'static,
{
    match cmd {
        WriterCmd::Delta { run_id, text } => store.push_delta(run_id, &text),
        WriterCmd::Commit(t) => {
            if let Err(err) = store.commit_transition(&t) {
                log::error!("writer commit failed: {err}");
            }
        }
        WriterCmd::Flush => flush_store(store),
        WriterCmd::Snapshot(reply) => {
            let snapshot = store.load_snapshot();
            if reply.send(snapshot).is_err() {
                log::debug!("snapshot receiver was dropped");
            }
        }
        WriterCmd::ProcEvent(ev) => {
            if let Err(err) = store.record_proc_event(&ev) {
                log::error!("writer proc event failed: {err}");
            }
        }
        WriterCmd::Conv(cmd) => handle_conv(store, cmd),
        WriterCmd::Shutdown => {}
    }
}

fn flush_store<S: Store>(store: &mut S) {
    if let Err(err) = store.flush_deltas() {
        log::error!("writer flush failed: {err}");
    }
}
