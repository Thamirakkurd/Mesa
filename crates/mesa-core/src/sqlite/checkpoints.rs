//! Per-turn Git checkpoint rows: pre/post refs and deterministic commit ids.

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use mesa_proto::TurnCheckpointSummary;

use crate::error::StoreError;

use super::schema::{
    MARK_CHECKPOINT_REVERTED, SELECT_CHECKPOINT, SELECT_SESSION_CHECKPOINTS,
    SET_PROJECT_AUTO_COMMIT, UPSERT_CHECKPOINT,
};
use super::SqliteStore;

type RawCheckpoint = (
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    i64,
    i64,
    i64,
);

fn checkpoint_row(row: &Row<'_>) -> Result<RawCheckpoint, rusqlite::Error> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get(9)?,
    ))
}

fn decode(raw: RawCheckpoint) -> TurnCheckpointSummary {
    let (message_id, session_id, _project, _pre, _post, sha, files, ins, del, reverted) = raw;
    TurnCheckpointSummary {
        message_id,
        session_id,
        files_changed: files.max(0) as u32,
        insertions: ins.max(0) as u32,
        deletions: del.max(0) as u32,
        auto_commit_sha: sha,
        reverted: reverted != 0,
        files: Vec::new(),
    }
}

impl SqliteStore {
    pub(crate) fn upsert_checkpoint_impl(
        &mut self,
        checkpoint: &TurnCheckpointSummary,
        session_id: &str,
        project_id: &str,
        pre_ref: &str,
        post_ref: &str,
        created_at_ms: u64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_CHECKPOINT,
            params![
                checkpoint.message_id.as_str(),
                session_id,
                project_id,
                pre_ref,
                post_ref,
                checkpoint.auto_commit_sha.as_str(),
                checkpoint.files_changed as i64,
                checkpoint.insertions as i64,
                checkpoint.deletions as i64,
                i64::from(checkpoint.reverted),
                created_at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn get_checkpoint_impl(
        &self,
        message_id: &str,
    ) -> Result<Option<TurnCheckpointSummary>, StoreError> {
        let raw: Option<RawCheckpoint> = self
            .conn
            .query_row(SELECT_CHECKPOINT, params![message_id], checkpoint_row)
            .optional()?;
        Ok(raw.map(decode))
    }

    /// Return `(pre_ref, post_ref, project_id)` for one checkpoint.
    pub(crate) fn checkpoint_refs_impl(
        &self,
        message_id: &str,
    ) -> Result<Option<(String, String, String)>, StoreError> {
        let row: Option<(String, String, String)> = self
            .conn
            .query_row(SELECT_CHECKPOINT, params![message_id], |row| {
                Ok((row.get(3)?, row.get(4)?, row.get(2)?))
            })
            .optional()?;
        Ok(row)
    }

    pub(crate) fn list_session_checkpoints_impl(
        &self,
        session_id: &str,
    ) -> Result<Vec<TurnCheckpointSummary>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_SESSION_CHECKPOINTS)?;
        let rows = stmt
            .query_map(params![session_id], checkpoint_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().map(decode).collect())
    }

    pub(crate) fn mark_checkpoint_reverted_impl(
        &mut self,
        message_id: &str,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(MARK_CHECKPOINT_REVERTED, params![message_id])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn set_project_auto_commit_impl(
        &mut self,
        project_id: &str,
        mode: Option<bool>,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            SET_PROJECT_AUTO_COMMIT,
            params![project_id, mode.map(i64::from)],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use mesa_proto::{ChatMessage, MessageRole, MessageStatus, ProjectSummary, SessionSummary};

    use super::*;
    use crate::{now_ms, ConversationStore};

    fn sample_checkpoint(id: &str) -> TurnCheckpointSummary {
        TurnCheckpointSummary {
            message_id: id.to_owned(),
            session_id: "session-1".to_owned(),
            files_changed: 3,
            insertions: 42,
            deletions: 11,
            auto_commit_sha: String::new(),
            reverted: false,
            files: Vec::new(),
        }
    }

    #[test]
    fn checkpoint_rows_round_trip_and_mark_reverted() {
        let mut store = SqliteStore::open_in_memory().expect("store");
        let at = now_ms();
        store
            .create_session(&SessionSummary {
                id: "session-1".to_owned(),
                title: "Session".to_owned(),
                provider_id: "anthropic".to_owned(),
                model_id: "claude-sonnet-5-5".to_owned(),
                thinking_level: Default::default(),
                created_at_ms: at,
                updated_at_ms: at,
                project_id: None,
            })
            .expect("create session");
        store
            .insert_message(&ChatMessage {
                id: "m-1".to_owned(),
                session_id: "session-1".to_owned(),
                role: MessageRole::User,
                content: "hello".to_owned(),
                thinking: String::new(),
                status: MessageStatus::Complete,
                error_text: None,
                input_tokens: None,
                output_tokens: None,
                created_at_ms: at,
                attachment_names: Vec::new(),
                tool_trace: Vec::new(),
                thinking_steps: Vec::new(),
                tool_places: Vec::new(),
                cached_input_tokens: 0,
                thinking_tokens: 0,
                vision_images: 0,
                usage_cost_micro_usd: 0,
                usage_billing: String::new(),
            })
            .expect("insert message");
        store
            .upsert_checkpoint(
                &sample_checkpoint("m-1"),
                "session-1",
                "project-1",
                "refs/mesa/checkpoints/pre",
                "refs/mesa/checkpoints/post",
                now_ms(),
            )
            .expect("upsert");
        let row = store.get_checkpoint("m-1").expect("get").expect("present");
        assert_eq!(row.files_changed, 3);
        assert_eq!(row.insertions, 42);
        assert_eq!(row.deletions, 11);
        assert!(!row.reverted);
        let refs = store
            .checkpoint_refs("m-1")
            .expect("refs")
            .expect("present");
        assert_eq!(refs.0, "refs/mesa/checkpoints/pre");
        assert_eq!(refs.1, "refs/mesa/checkpoints/post");
        assert_eq!(refs.2, "project-1");
        store.mark_checkpoint_reverted("m-1").expect("revert");
        assert!(
            store
                .get_checkpoint("m-1")
                .expect("get")
                .expect("row")
                .reverted
        );
        assert_eq!(
            store
                .list_session_checkpoints("session-1")
                .expect("list")
                .len(),
            1
        );
    }

    #[test]
    fn project_auto_commit_override_round_trips() {
        let mut store = SqliteStore::open_in_memory().expect("store");
        store
            .create_project(&ProjectSummary {
                id: "p-1".to_owned(),
                name: "Mesa".to_owned(),
                ..Default::default()
            })
            .expect("create");
        assert_eq!(store.list_projects().expect("list")[0].auto_commit, None);
        store
            .set_project_auto_commit("p-1", Some(true))
            .expect("set on");
        assert_eq!(
            store.list_projects().expect("list")[0].auto_commit,
            Some(true)
        );
        store
            .set_project_auto_commit("p-1", None)
            .expect("set inherit");
        assert_eq!(store.list_projects().expect("list")[0].auto_commit, None);
    }
}
