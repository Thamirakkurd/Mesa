//! Model refresh through the real actor and a file-backed writer thread.
//!
//! Refresh results are fed to the actor as `AuxEvent::ModelsRefreshed`; no
//! HTTP request is made. The only key ever set is the empty one, because a
//! non-empty OpenCode key starts a live refresh. Each test reopens the same
//! database file when it models a restart.

use std::path::Path;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;

use mesa_core::{ConversationStore, SqliteStore};
use mesa_proto::{ClientBody, DaemonBody};
use tokio::sync::mpsc;

use super::models_ops::{endpoint_key, live_remote_models, REMOTE_CATALOG_META_KEY};
use super::{AuxEvent, Session};
use crate::conv_writer::ConvCmd;
use crate::shared::Shared;
use crate::transport::RecordingTransport;
use crate::writer::{spawn_writer, WriterCmd};

const OPENCODE: &str = "https://opencode.ai/zen/go";
const ANTHROPIC: &str = "https://api.anthropic.com";
const MOVED: &str = "https://example.test/zen/go";

fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// The database file every stack in one test shares.
fn db_path(dir: &Path) -> std::path::PathBuf {
    dir.join("mesa.db")
}

/// Make SQLite refuse every write to the catalog row, or lift that refusal.
fn reject_catalog_writes(path: &Path, reject: bool) {
    let conn = rusqlite::Connection::open(path).expect("open the database directly");
    let sql = if reject {
        "CREATE TRIGGER IF NOT EXISTS reject_catalog_insert BEFORE INSERT ON app_meta \
         WHEN NEW.key = 'remote_model_catalogs' BEGIN SELECT RAISE(ABORT, 'rejected'); END; \
         CREATE TRIGGER IF NOT EXISTS reject_catalog_update BEFORE UPDATE ON app_meta \
         WHEN NEW.key = 'remote_model_catalogs' BEGIN SELECT RAISE(ABORT, 'rejected'); END;"
    } else {
        "DROP TRIGGER IF EXISTS reject_catalog_insert; \
         DROP TRIGGER IF EXISTS reject_catalog_update;"
    };
    conn.execute_batch(sql).expect("change the write trigger");
}

/// One daemon-like stack over `dir`: the actor and its writer thread.
struct Stack {
    session: Session,
    writer: std_mpsc::Sender<WriterCmd>,
    thread: Option<JoinHandle<()>>,
    outbound: mpsc::Receiver<Vec<u8>>,
}

fn start(dir: &Path) -> Stack {
    let store = SqliteStore::open(&db_path(dir)).expect("open the store");
    let (writer, thread) = spawn_writer(store, db_path(dir)).expect("start the writer");
    let transport = Arc::new(RecordingTransport::new());
    let shared = Arc::new(Shared::new(transport, dir.to_path_buf()));
    let (outbound_tx, outbound) = mpsc::channel(4096);
    let session = Session::new(shared, writer.clone(), outbound_tx);
    Stack {
        session,
        writer,
        thread: Some(thread),
        outbound,
    }
}

impl Stack {
    /// Stop the writer once everything queued before this call is applied.
    fn stop(mut self) {
        let _ = self.writer.send(WriterCmd::Shutdown);
        if let Some(thread) = self.thread.take() {
            thread.join().expect("writer thread exits");
        }
    }

    async fn save_config(&mut self, provider_id: &str, base_url: &str) {
        self.session
            .on_app_command(ClientBody::SaveProviderConfig {
                provider_id: provider_id.to_owned(),
                base_url: base_url.to_owned(),
                default_model: String::new(),
                custom_models: Vec::new(),
                enabled: true,
            })
            .await;
    }

    /// Clear a provider key. An empty key never starts a live refresh.
    async fn clear_key(&mut self, provider_id: &str) {
        self.session
            .on_app_command(ClientBody::SetProviderApiKey {
                provider_id: provider_id.to_owned(),
                api_key: String::new(),
            })
            .await;
    }

    /// Start a refresh request, as the spawned fetch would have.
    fn begin(&mut self, provider_id: &str) -> u64 {
        self.session.refresh_guard.begin(provider_id)
    }

    async fn deliver(
        &mut self,
        provider_id: &str,
        request: u64,
        endpoint: &str,
        result: Result<Vec<String>, String>,
    ) {
        self.session
            .on_aux_event(AuxEvent::ModelsRefreshed {
                provider_id: provider_id.to_owned(),
                request,
                endpoint: endpoint.to_owned(),
                result,
            })
            .await;
    }

    /// Every `models` notice published so far, as `(ok, text)`.
    fn model_notices(&mut self) -> Vec<(bool, String)> {
        let mut notices = Vec::new();
        while let Ok(bytes) = self.outbound.try_recv() {
            if let Ok(frame) = mesa_proto::decode_daemon_frame(&bytes) {
                if let DaemonBody::Notice(notice) = frame.body {
                    if notice.scope == "models" {
                        notices.push((notice.ok, notice.text));
                    }
                }
            }
        }
        notices
    }
}

#[tokio::test]
async fn a_result_delayed_past_a_key_clear_is_dropped_and_saves_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut stack = start(dir.path());
    stack.save_config("opencode", OPENCODE).await;
    let endpoint = endpoint_key("opencode", OPENCODE);

    // A refresh starts, then the key is cleared with no replacement request.
    let request = stack.begin("opencode");
    stack.clear_key("opencode").await;
    stack
        .deliver("opencode", request, &endpoint, Ok(ids(&["late-a"])))
        .await;

    assert!(stack.session.load_remote_catalogs().await.is_empty());
    assert!(
        stack.model_notices().is_empty(),
        "an obsolete result is silent"
    );
    stack.stop();
}

#[tokio::test]
async fn saved_refreshes_are_announced_for_both_providers_and_survive_a_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let oc = endpoint_key("opencode", OPENCODE);
    let an = endpoint_key("anthropic", ANTHROPIC);
    let mut stack = start(dir.path());
    stack.save_config("opencode", OPENCODE).await;
    stack.save_config("anthropic", ANTHROPIC).await;

    let request = stack.begin("opencode");
    stack
        .deliver("opencode", request, &oc, Ok(ids(&["oc-a", "oc-b"])))
        .await;
    let request = stack.begin("anthropic");
    stack
        .deliver("anthropic", request, &an, Ok(ids(&["claude-x"])))
        .await;

    let notices = stack.model_notices();
    assert_eq!(notices.len(), 2);
    assert!(notices.iter().all(|(ok, _)| *ok), "{notices:?}");
    stack.stop();

    // A new actor on the same file reads both lists back.
    let restarted = start(dir.path());
    let catalogs = restarted.session.load_remote_catalogs().await;
    assert_eq!(
        live_remote_models(&catalogs, "opencode", OPENCODE),
        Some(ids(&["oc-a", "oc-b"]))
    );
    assert_eq!(
        live_remote_models(&catalogs, "anthropic", ANTHROPIC),
        Some(ids(&["claude-x"]))
    );
    restarted.stop();
}

#[tokio::test]
async fn a_rejected_save_is_announced_as_unsaved_and_a_retry_saves() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = db_path(dir.path());
    let oc = endpoint_key("opencode", OPENCODE);
    let mut stack = start(dir.path());
    stack.save_config("opencode", OPENCODE).await;

    reject_catalog_writes(&path, true);
    let request = stack.begin("opencode");
    stack
        .deliver("opencode", request, &oc, Ok(ids(&["oc-a"])))
        .await;
    let notices = stack.model_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        !notices[0].0,
        "a rejected save must not be announced as saved"
    );
    assert!(notices[0].1.contains("rejected"), "{}", notices[0].1);
    assert!(stack.session.load_remote_catalogs().await.is_empty());
    reject_catalog_writes(&path, false);

    let request = stack.begin("opencode");
    stack
        .deliver("opencode", request, &oc, Ok(ids(&["oc-a"])))
        .await;
    let notices = stack.model_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].0, "the retry is saved and announced");
    let catalogs = stack.session.load_remote_catalogs().await;
    assert_eq!(
        live_remote_models(&catalogs, "opencode", OPENCODE),
        Some(ids(&["oc-a"]))
    );
    stack.stop();
}

#[tokio::test]
async fn an_unreadable_catalog_is_announced_as_unsaved_and_left_in_place() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = db_path(dir.path());
    let oc = endpoint_key("opencode", OPENCODE);
    let an = endpoint_key("anthropic", ANTHROPIC);
    let mut stack = start(dir.path());
    stack.save_config("opencode", OPENCODE).await;
    stack.save_config("anthropic", ANTHROPIC).await;
    let request = stack.begin("opencode");
    stack
        .deliver("opencode", request, &oc, Ok(ids(&["oc-a"])))
        .await;
    stack.model_notices();

    // The stored value becomes undecodable. The next writer command runs
    // after this one (FIFO), so the refresh below reads the corrupt value.
    stack.session.conv(ConvCmd::SetMeta {
        key: REMOTE_CATALOG_META_KEY.to_owned(),
        value: Some("{not a catalog".to_owned()),
    });
    let request = stack.begin("anthropic");
    stack
        .deliver("anthropic", request, &an, Ok(ids(&["claude-x"])))
        .await;

    let notices = stack.model_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        !notices[0].0,
        "an unreadable catalog is never announced as saved"
    );
    assert!(notices[0].1.contains("are unreadable"), "{}", notices[0].1);
    // Display falls back to the bundled list while the stored value is bad.
    assert!(stack.session.load_remote_catalogs().await.is_empty());
    stack.stop();

    let reopened = SqliteStore::open(&path).expect("reopen the store");
    assert_eq!(
        reopened.get_meta(REMOTE_CATALOG_META_KEY).expect("read"),
        Some("{not a catalog".to_owned()),
        "the other provider's refresh must not overwrite the unreadable value"
    );
}

#[tokio::test]
async fn a_base_url_change_drops_a_result_for_the_old_endpoint() {
    let dir = tempfile::tempdir().expect("tempdir");
    let old = endpoint_key("opencode", OPENCODE);
    let mut stack = start(dir.path());
    stack.save_config("opencode", OPENCODE).await;
    stack.save_config("opencode", MOVED).await;

    // A request for the new configuration is current, but its result carries
    // the old endpoint fingerprint: the endpoint check drops it silently.
    let request = stack.begin("opencode");
    stack
        .deliver("opencode", request, &old, Ok(ids(&["old-a"])))
        .await;
    assert!(stack.model_notices().is_empty());
    assert!(stack.session.load_remote_catalogs().await.is_empty());
    stack.stop();
}
