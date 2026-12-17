//! Message rows: insertion, stream progress, finalization and replay paging.

use mesa_proto::flatten_tool_trace_with_thinking;
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use crate::conversation::{
    push_excerpt, ChatMessage, ExcerptLimits, MessageFinal, MessagePageData, MessageRole,
    MessageStatus, OlderContext, ReplayIteration, ReplayMessage, ReplayPage, ThinkingStep,
    ToolCallDelta, ToolTraceIteration, INTERRUPTED_TEXT,
};
use crate::error::StoreError;

use super::schema::{
    FINALIZE_MESSAGE, INSERT_MESSAGE, MARK_STREAMING_INTERRUPTED, SELECT_ALL_MESSAGES,
    SELECT_LATEST_MESSAGES, SELECT_MESSAGES_BEFORE, SELECT_MESSAGE_ANCHOR, SELECT_OLDER_FIRST_USER,
    SELECT_OLDER_RECENT_USERS, SELECT_OLDER_ROW_COUNT, SELECT_STREAMING_PROGRESS,
    TOUCH_SESSION_FOR_MESSAGE, TOUCH_SESSION_UPDATED, UPDATE_MESSAGE_PROGRESS,
    UPDATE_MESSAGE_THINKING_PROGRESS,
};
use super::SqliteStore;

/// Raw column tuple of one `messages` row, decoded after reading.
type RawMessage = (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    i64,
    String,
    String,
    i64,
    i64,
    i64,
    i64,
    String,
);

/// Read the seventeen persisted columns without interpreting the enum strings.
pub(super) fn message_row(row: &Row<'_>) -> Result<RawMessage, rusqlite::Error> {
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
        row.get(10)?,
        row.get(11)?,
        row.get(12)?,
        row.get(13)?,
        row.get(14)?,
        row.get(15)?,
        row.get(16)?,
    ))
}

/// Parse the stored trace JSON once into the flattened UI projection and,
/// when `keep_iterations` is set, the stored iteration boundaries for
/// generation replay (reasoning text is dropped, never carried).
///
/// Blank or malformed values decode to empty vectors: a damaged trace must
/// never brick history replay (the message text itself still loads).
fn decode_trace(
    raw: &str,
    keep_iterations: bool,
) -> (Vec<ToolCallDelta>, Vec<ThinkingStep>, Vec<ReplayIteration>) {
    let raw = raw.trim();
    if raw.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let iterations: Vec<ToolTraceIteration> = match serde_json::from_str(raw) {
        Ok(iterations) => iterations,
        Err(_) => return (Vec::new(), Vec::new(), Vec::new()),
    };
    let (deltas, steps) = flatten_tool_trace_with_thinking(&iterations);
    let replay = if keep_iterations {
        iterations
            .into_iter()
            .map(|iteration| ReplayIteration {
                text: iteration.text,
                calls: iteration.calls,
                results: iteration.results,
            })
            .collect()
    } else {
        Vec::new()
    };
    (deltas, steps, replay)
}

/// Decode a raw row, rejecting unknown role/status strings as corruption.
pub(super) fn decode_message(raw: RawMessage) -> Result<ChatMessage, StoreError> {
    decode_row(raw, false).map(|(message, _)| message)
}

/// Decode a raw row, optionally keeping its stored trace iterations.
fn decode_row(
    raw: RawMessage,
    keep_iterations: bool,
) -> Result<(ChatMessage, Vec<ReplayIteration>), StoreError> {
    let (
        id,
        session_id,
        role,
        content,
        thinking,
        status,
        error_text,
        input,
        output,
        created,
        attachment_names,
        tool_trace,
        cached,
        thinking_tokens,
        vision,
        cost,
        billing,
    ) = raw;
    let role = match MessageRole::parse(&role) {
        Some(role) => role,
        None => return Err(StoreError::Corrupt(role)),
    };
    let status = match MessageStatus::parse(&status) {
        Some(status) => status,
        None => return Err(StoreError::Corrupt(status)),
    };
    let (tool_trace, thinking_steps, iterations) = decode_trace(&tool_trace, keep_iterations);
    let message = ChatMessage {
        id,
        session_id,
        role,
        content,
        thinking,
        status,
        error_text,
        input_tokens: input.map(|value| value as u32),
        output_tokens: output.map(|value| value as u32),
        created_at_ms: created as u64,
        attachment_names: attachment_names
            .split('\n')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect(),
        tool_trace,
        thinking_steps,
        cached_input_tokens: cached.max(0) as u32,
        thinking_tokens: thinking_tokens.max(0) as u32,
        vision_images: vision.max(0) as u32,
        usage_cost_micro_usd: cost.max(0) as u64,
        usage_billing: billing,
    };
    Ok((message, iterations))
}

/// Flip newest-first rows into an oldest-first page and detect a further page.
fn page_from_rows(mut rows: Vec<RawMessage>, limit: usize) -> Result<MessagePageData, StoreError> {
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    let mut messages = rows
        .into_iter()
        .map(decode_message)
        .collect::<Result<Vec<_>, _>>()?;
    messages.reverse();
    Ok(MessagePageData { messages, has_more })
}

impl SqliteStore {
    /// Insert a message and advance its session's update time.
    pub(crate) fn insert_message_impl(&mut self, m: &ChatMessage) -> Result<(), StoreError> {
        let attachment_names = m.attachment_names.join("\n");
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            INSERT_MESSAGE,
            params![
                m.id.as_str(),
                m.session_id.as_str(),
                m.role.as_str(),
                m.content.as_str(),
                m.thinking.as_str(),
                m.status.as_str(),
                m.error_text.as_deref(),
                m.input_tokens.map(|value| value as i64),
                m.output_tokens.map(|value| value as i64),
                m.created_at_ms as i64,
                attachment_names.as_str(),
                // Placeholder rows start traceless; only finalize writes one.
                "",
            ],
        )?;
        tx.execute(
            TOUCH_SESSION_UPDATED,
            params![m.session_id.as_str(), m.created_at_ms as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Write coalesced deltas, but only while the turn is still streaming.
    ///
    /// The persisted fields are compared first, so an identical progress
    /// write changes no row, and a write that failed earlier is repeated.
    /// Changed content rewrites both fields (and re-indexes search). A change
    /// to thinking alone writes thinking only, so the search index is not
    /// touched. A finalized or missing row matches nothing.
    pub(crate) fn update_message_progress_impl(
        &mut self,
        id: &str,
        content: &str,
        thinking: &str,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let persisted: Option<(String, String)> = tx
            .query_row(SELECT_STREAMING_PROGRESS, params![id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        if let Some((stored_content, stored_thinking)) = persisted {
            if stored_content != content {
                tx.execute(UPDATE_MESSAGE_PROGRESS, params![id, content, thinking])?;
            } else if stored_thinking != thinking {
                tx.execute(UPDATE_MESSAGE_THINKING_PROGRESS, params![id, thinking])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Finalize one turn and touch its owning session in the same transaction.
    pub(crate) fn finalize_message_impl(&mut self, f: &MessageFinal) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            FINALIZE_MESSAGE,
            params![
                f.id.as_str(),
                f.content.as_str(),
                f.thinking.as_str(),
                f.status.as_str(),
                f.error_text.as_deref(),
                f.input_tokens.map(|value| value as i64),
                f.output_tokens.map(|value| value as i64),
                f.tool_trace.as_str(),
                f.cached_input_tokens as i64,
                f.thinking_tokens as i64,
                f.vision_images as i64,
                f.usage_cost_micro_usd as i64,
                f.usage_billing.as_str(),
            ],
        )?;
        tx.execute(
            TOUCH_SESSION_FOR_MESSAGE,
            params![f.id.as_str(), f.at_ms as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// The newest `limit` messages of a session, oldest first.
    pub(crate) fn latest_messages_impl(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<MessagePageData, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_LATEST_MESSAGES)?;
        let rows = stmt
            .query_map(
                params![session_id, limit.saturating_add(1) as i64],
                message_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        page_from_rows(rows, limit)
    }

    /// The newest `limit` messages with their stored trace iterations.
    pub(crate) fn latest_replay_messages_impl(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<ReplayPage, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_LATEST_MESSAGES)?;
        let mut rows = stmt
            .query_map(
                params![session_id, limit.saturating_add(1) as i64],
                message_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        let messages = rows
            .into_iter()
            .rev()
            .map(|raw| {
                decode_row(raw, true).map(|(message, iterations)| ReplayMessage {
                    message,
                    iterations,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ReplayPage { messages, has_more })
    }

    /// Bounded user-text excerpts older than an anchor, from this chat only.
    pub(crate) fn older_context_impl(
        &self,
        session_id: &str,
        before_message_id: &str,
        limits: &ExcerptLimits,
    ) -> Result<OlderContext, StoreError> {
        let anchor: Option<(i64, i64)> = self
            .conn
            .query_row(
                SELECT_MESSAGE_ANCHOR,
                params![before_message_id, session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (created_ms, rowid) = match anchor {
            Some(anchor) => anchor,
            None => return Ok(OlderContext::default()),
        };
        let older_rows: i64 = self.conn.query_row(
            SELECT_OLDER_ROW_COUNT,
            params![session_id, created_ms, rowid],
            |row| row.get(0),
        )?;
        let mut budget = limits.total_bytes;
        let mut first_user = Vec::new();
        let first: Option<(String, String)> = self
            .conn
            .query_row(
                SELECT_OLDER_FIRST_USER,
                params![session_id, created_ms, rowid],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        // Row id of the goal once it has actually been excerpted.
        let mut goal_row: Option<String> = None;
        if let Some((id, text)) = first {
            if push_excerpt(&mut first_user, &text, limits.per_field_bytes, &mut budget) {
                goal_row = Some(id);
            }
        }
        // Newest first from SQL, so cutting mid-list keeps the newest. The
        // goal row is the oldest user row, so when it is kept it is the last
        // one pushed here and lands first once the list is reversed.
        let mut stmt = self.conn.prepare(SELECT_OLDER_RECENT_USERS)?;
        let recent: Vec<(String, String)> = stmt
            .query_map(
                params![
                    session_id,
                    created_ms,
                    rowid,
                    limits.max_recent_users as i64
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let mut recent_users = Vec::new();
        let mut first_user_in_recent = false;
        for (id, text) in recent {
            let kept = push_excerpt(
                &mut recent_users,
                &text,
                limits.per_field_bytes,
                &mut budget,
            );
            if kept && goal_row.as_deref() == Some(id.as_str()) {
                first_user_in_recent = true;
            }
        }
        recent_users.reverse();
        Ok(OlderContext {
            older_rows: usize::try_from(older_rows).unwrap_or(0),
            first_user: first_user.pop(),
            recent_users,
            first_user_in_recent,
        })
    }

    /// The `limit` messages strictly older than an anchor, oldest first.
    pub(crate) fn messages_before_impl(
        &self,
        session_id: &str,
        before_message_id: &str,
        limit: usize,
    ) -> Result<MessagePageData, StoreError> {
        let anchor: Option<(i64, i64)> = self
            .conn
            .query_row(
                SELECT_MESSAGE_ANCHOR,
                params![before_message_id, session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (created_ms, rowid) = match anchor {
            Some(anchor) => anchor,
            None => return Ok(MessagePageData::default()),
        };
        let mut stmt = self.conn.prepare(SELECT_MESSAGES_BEFORE)?;
        let rows = stmt
            .query_map(
                params![
                    session_id,
                    created_ms,
                    rowid,
                    limit.saturating_add(1) as i64
                ],
                message_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        page_from_rows(rows, limit)
    }

    /// Every message of one session, oldest first (export source).
    pub(crate) fn all_messages_impl(
        &self,
        session_id: &str,
    ) -> Result<Vec<ChatMessage>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_ALL_MESSAGES)?;
        let rows = stmt
            .query_map(params![session_id], message_row)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(decode_message).collect()
    }

    /// Mark every streaming turn errored after a daemon restart.
    pub(crate) fn mark_streaming_messages_interrupted_impl(&mut self) -> Result<usize, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(MARK_STREAMING_INTERRUPTED, params![INTERRUPTED_TEXT])?;
        tx.commit()?;
        Ok(changed)
    }
}
