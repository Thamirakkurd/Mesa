//! Single-process daemon lifecycle and epoch-fenced frame pump.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use mesa_core::{SqliteStore, Store};
use mesa_proto::peek_epoch;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::mpsc;

use crate::config::{INBOUND_CAPACITY, OUTBOUND_CAPACITY};
use crate::error::DaemonError;
use crate::session::{Session, SessionCmd};
use crate::shared::Shared;
use crate::transport::Transport;
use crate::writer::{spawn_writer, WriterCmd};

/// Owns the writer thread, the Tokio runtime and the session actor.
pub struct MesaDaemon {
    shared: Arc<Shared>,
    cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    inbound_tx: mpsc::Sender<Vec<u8>>,
    writer_tx: std::sync::mpsc::Sender<WriterCmd>,
    runtime: Mutex<Option<Runtime>>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl MesaDaemon {
    /// Open the store, recover stale runs and start all background workers.
    pub fn start(db_path: &Path, transport: Arc<dyn Transport>) -> Result<Arc<Self>, DaemonError> {
        let mut store = SqliteStore::open(db_path)?;
        let interrupted = store.mark_stale_running_interrupted()?;
        if interrupted > 0 {
            log::info!("marked {interrupted} stale runs as interrupted");
        }
        let (writer_tx, writer_handle) = spawn_writer(store)?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mesa-tokio")
            .enable_time()
            .build()?;

        let shared = Arc::new(Shared::new(transport));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (inbound_tx, inbound_rx) = mpsc::channel(INBOUND_CAPACITY);
        let (outbound_tx, outbound_rx) = mpsc::channel(OUTBOUND_CAPACITY);

        let session = Session::new(Arc::clone(&shared), writer_tx.clone(), outbound_tx);
        runtime.spawn(session.run(cmd_rx, inbound_rx));

        let pump_shared = Arc::clone(&shared);
        runtime.spawn(pump_loop(pump_shared, outbound_rx));

        Ok(Arc::new(Self {
            shared,
            cmd_tx,
            inbound_tx,
            writer_tx,
            runtime: Mutex::new(Some(runtime)),
            writer: Mutex::new(Some(writer_handle)),
        }))
    }

    /// Begin a new client generation and trigger snapshot/ring replay.
    pub fn attach_client(&self) -> u64 {
        let epoch = self.shared.bump_epoch();
        let _ = self.cmd_tx.send(SessionCmd::Reattach { epoch });
        epoch
    }

    /// Non-blocking inbound handoff used directly on the JNI callback thread.
    pub fn on_message(&self, frame: Vec<u8>) -> bool {
        if self.inbound_tx.try_send(frame).is_ok() {
            return true;
        }
        self.shared.stats.note_dropped_inbound();
        false
    }

    pub fn epoch(&self) -> u64 {
        self.shared.current_epoch()
    }

    /// Stop actors first, then the writer, never holding a lock across work.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(SessionCmd::Shutdown);
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(runtime) = runtime {
            runtime.shutdown_timeout(Duration::from_millis(500));
        }
        let _ = self.writer_tx.send(WriterCmd::Shutdown);
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = writer {
            if handle.join().is_err() {
                log::error!("sqlite writer thread panicked");
            }
        }
    }
}

async fn pump_loop(shared: Arc<Shared>, mut outbound_rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(bytes) = outbound_rx.recv().await {
        let current = shared.current_epoch();
        let fresh = matches!(peek_epoch(&bytes), Some(epoch) if epoch == current && current != 0);
        if !fresh {
            shared.stats.note_dropped_outbound();
            continue;
        }
        match shared.transport.send(&bytes) {
            Ok(()) => shared.stats.note_outbound_frame(),
            Err(err) => {
                shared.stats.note_dropped_outbound();
                log::error!("outbound delivery failed: {err}");
            }
        }
    }
}
