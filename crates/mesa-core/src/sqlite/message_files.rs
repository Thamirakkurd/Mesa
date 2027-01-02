//! The files that were sent with a message: where they are and a small preview of each.
//!
//! The rows are JSON that only the daemon writes and reads.

use pulldown_cmark::{Event, Parser, Tag};
use rusqlite::params;

use crate::error::StoreError;

use super::schema::{SELECT_MESSAGE_FILES, UPSERT_MESSAGE_FILES};
use super::SqliteStore;

/// Only the exact Markdown destination or inline path counts.
/// Use the same decoding and General working directory as the renderer.
fn links_to(content: &str, guest: &str) -> bool {
    Parser::new(content).any(|event| {
        let dest = match event {
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => dest_url,
            Event::Code(path) if path.starts_with(['/', '~']) => path,
            _ => return false,
        };
        mesa_proto::local_file(&dest)
            .is_some_and(|path| mesa_proto::made_guest_path(&path, None) == guest)
    })
}

impl SqliteStore {
    // Older General chats shared Ubuntu's /workspace. A path alone is
    // ambiguous. Require an answer naming the file and one unambiguous
    // chat running when it changed. The usage row records the turn end.
    pub(crate) fn owns_guest_output_impl(
        &self,
        session_id: &str,
        guest: &str,
        changed_ms: u64,
    ) -> Result<bool, StoreError> {
        let owner: bool = self.conn.query_row(
            "SELECT COUNT(DISTINCT u.session_id) = 1 AND MIN(u.session_id) = ?1
             FROM usage_events u JOIN messages m ON m.id = u.message_id AND m.session_id = u.session_id
             WHERE u.created_at_ms >= ?2 AND m.created_at_ms <= ?2 AND m.role = 'assistant'",
            params![session_id, changed_ms],
            |row| row.get(0),
        )?;
        if !owner {
            return Ok(false);
        }
        let name = guest.rsplit('/').next().unwrap_or(guest);
        let mut query = self.conn.prepare(
            "SELECT content FROM messages WHERE session_id = ?1 AND role = 'assistant'
             AND (instr(content, ?2) > 0 OR instr(content, '%') > 0)
             ORDER BY created_at_ms DESC",
        )?;
        let mut rows = query.query(params![session_id, name])?;
        while let Some(row) = rows.next()? {
            if links_to(&row.get::<_, String>(0)?, guest) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn set_message_files_impl(
        &mut self,
        message_id: &str,
        files: &str,
    ) -> Result<(), StoreError> {
        self.conn
            .execute(UPSERT_MESSAGE_FILES, params![message_id, files])?;
        Ok(())
    }

    pub(crate) fn message_files_impl(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_MESSAGE_FILES)?;
        let rows = stmt.query_map(params![session_id, limit as i64], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
