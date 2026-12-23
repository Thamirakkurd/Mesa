//! Full-text session search (FTS5 with a `LIKE` fallback) and message forks.
//!
//! The V17 migration keeps `messages_fts` current through triggers on
//! `messages`, so inserts, streaming updates and deletions are searchable
//! immediately. When the bundled SQLite has no FTS5 module the migration
//! records `fts_available=false` in `app_meta` and search falls back to a
//! case-insensitive `LIKE` scan with Rust-built snippets.

use rusqlite::{params, OptionalExtension, TransactionBehavior};

use crate::clock::now_ms;
use crate::conversation::{ExportData, SearchHit};
use crate::error::StoreError;
use crate::ids::new_id;

use super::messages::{decode_message, message_row};
use super::schema::{
    COPY_MESSAGE_FILES, INSERT_FORK_MESSAGE, INSERT_SESSION, SELECT_FORK_CHECKPOINTS,
    SELECT_FORK_MESSAGES, SELECT_FTS_HITS, SELECT_MESSAGE_FOR_FORK, UPSERT_CHECKPOINT,
};
use super::SqliteStore;

/// `app_meta` key written by the V17 migration (see `migrate.rs`).
const FTS_AVAILABLE_KEY: &str = "fts_available";

/// One copied checkpoint row, in `SELECT_FORK_CHECKPOINTS` column order.
type CheckpointRow = (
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
    i64,
);

/// Sanitize free-text `q` into an FTS5 MATCH expression of quoted prefix
/// terms (`"parser"* "fix"*`): embedded quotes are doubled (FTS5 phrase
/// escaping), other operators (`*`, `-`, `^`, parentheses) stay inert
/// inside quotes, and at most eight whole terms are kept. The 200-char
/// budget is spent on whole terms only: a term is appended only while it
/// (plus its separator) still fits, so the expression never ends mid-term
/// or mid-quote. Long queries therefore degrade to fewer complete terms —
/// the same terms the `LIKE` fallback scans — instead of a truncated
/// term that FTS5 would match as a different prefix than the user typed.
pub fn fts_query(q: &str) -> String {
    let mut joined = String::new();
    for raw in q.split_whitespace().take(8) {
        let escaped: String = raw
            .chars()
            .filter(|ch| !ch.is_control() && *ch != '\\')
            .flat_map(|ch| {
                if ch == '"' {
                    "\"\"".chars().collect::<Vec<_>>()
                } else {
                    vec![ch]
                }
            })
            .collect::<String>()
            .trim_matches('*')
            .to_owned();
        let escaped = escaped.trim();
        if escaped.is_empty() {
            continue;
        }
        // `"<term>"*` plus the separating space when quoted onto a
        // non-empty expression. Only whole terms are ever appended.
        let term = format!("\"{escaped}\"*");
        let extra = if joined.is_empty() {
            term.len()
        } else {
            term.len() + 1
        };
        if joined.len() + extra > 200 {
            break;
        }
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(&term);
    }
    joined
}

/// Escape a term for a `LIKE … ESCAPE '\'` pattern.
fn like_escape(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for ch in term.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Map a byte offset in `text.to_lowercase()` back to a char boundary of
/// `text` (the start of the character that offset falls in), or `None` past
/// the end.
fn lowered_offset_to_boundary(text: &str, offset: usize) -> Option<usize> {
    let mut lowered_len = 0usize;
    for (index, ch) in text.char_indices() {
        if lowered_len >= offset {
            return Some(index);
        }
        lowered_len += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
    }
    (lowered_len >= offset).then_some(text.len())
}

/// Build a `[term]`-marked snippet window around the first match of any
/// term (case-insensitive); falls back to the content head.
fn like_snippet(content: &str, terms: &[String]) -> String {
    let lowered = content.to_lowercase();
    let mut best: Option<(usize, String)> = None;
    for term in terms {
        let lowered_term = term.to_lowercase();
        let Some(rel) = lowered.find(&lowered_term) else {
            continue;
        };
        // A lowered byte offset is meaningless in `content` when lowercasing
        // changes the byte length (e.g. "İ" → "i̇"): map it back to a real
        // char boundary before slicing.
        let Some(index) = lowered_offset_to_boundary(content, rel) else {
            continue;
        };
        if best.as_ref().is_none_or(|(at, _)| index < *at) {
            best = Some((index, term.clone()));
        }
    }
    let Some((at, term)) = best else {
        let end = ceil_char(content, 160.min(content.len()));
        let mut text = content[..end].to_owned();
        if end < content.len() {
            text.push('…');
        }
        return text;
    };
    // `at` is a real char boundary of `content`; the window around it is
    // clamped back onto boundaries by `floor_char` / `ceil_char`.
    let start = floor_char(content, at.saturating_sub(60));
    let end = ceil_char(content, (at + term.len() + 120).min(content.len()));
    let slice = &content[start..end];
    let mut text = String::new();
    if start > 0 {
        text.push('…');
    }
    text.push_str(&mark_term(slice, &term));
    if end < content.len() {
        text.push('…');
    }
    text
}

/// Largest char boundary at or below `index` (0 when out of range).
fn floor_char(text: &str, index: usize) -> usize {
    let mut at = index.min(text.len());
    while at > 0 && !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Smallest char boundary at or above `index`.
fn ceil_char(text: &str, index: usize) -> usize {
    let mut at = index.min(text.len());
    while at < text.len() && !text.is_char_boundary(at) {
        at += 1;
    }
    at
}

/// Wrap every case-insensitive occurrence of the (already lowercased)
/// `term` in `haystack` with `[` … `]`. Byte offsets come from a lowercased
/// copy; a length-changing lowercase simply stops marking that occurrence.
fn mark_term(haystack: &str, term_lower: &str) -> String {
    if term_lower.is_empty() {
        return haystack.to_owned();
    }
    let lowered = haystack.to_lowercase();
    let mut out = String::new();
    let mut rest_start = 0usize;
    let mut search_from = 0usize;
    while search_from + term_lower.len() <= lowered.len() {
        let Some(rel) = lowered[search_from..].find(term_lower) else {
            break;
        };
        let at = search_from + rel;
        let end = at + term_lower.len();
        if !haystack.is_char_boundary(at) || !haystack.is_char_boundary(end) || end > haystack.len()
        {
            break;
        }
        out.push_str(&haystack[rest_start..at]);
        out.push('[');
        out.push_str(&haystack[at..end]);
        out.push(']');
        rest_start = end;
        search_from = end;
    }
    out.push_str(&haystack[rest_start..]);
    out
}

impl SqliteStore {
    /// Whether the V17 FTS5 table exists and was not recorded unavailable.
    pub(crate) fn fts_available_impl(&self) -> Result<bool, StoreError> {
        if self.get_meta_impl(FTS_AVAILABLE_KEY)?.as_deref() == Some("0") {
            return Ok(false);
        }
        let present: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='messages_fts'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(present.is_some())
    }

    /// Search every message; FTS5 first, `LIKE` fallback when unavailable
    /// (or when the MATCH expression somehow fails to parse).
    pub(crate) fn search_messages_impl(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, StoreError> {
        let limit = limit.clamp(1, 500) as i64;
        let expression = fts_query(query);
        if expression.is_empty() {
            return Ok(Vec::new());
        }
        if self.fts_available_impl()? {
            // A MATCH that fails to parse falls back to the LIKE scan.
            if let Ok(hits) = self.search_fts(&expression, limit) {
                return Ok(hits);
            }
        }
        self.search_like(query, limit)
    }

    /// FTS5 MATCH search with `[term]` snippet markers from SQLite itself.
    fn search_fts(&self, expression: &str, limit: i64) -> Result<Vec<SearchHit>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_FTS_HITS)?;
        let rows = stmt.query_map(params![expression, limit], |row| {
            Ok(SearchHit {
                session_id: row.get(0)?,
                message_id: row.get(1)?,
                title: row.get(2)?,
                snippet: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// `LIKE` fallback: every term must match (AND, parity with FTS5);
    /// snippets are built in Rust.
    fn search_like(&self, query: &str, limit: i64) -> Result<Vec<SearchHit>, StoreError> {
        let terms: Vec<String> = query
            .split_whitespace()
            .take(8)
            .map(|term| term.to_lowercase())
            .filter(|term| !term.is_empty())
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let clauses: Vec<String> = terms
            .iter()
            .enumerate()
            .map(|(index, _)| format!("lower(m.content) LIKE ?{} ESCAPE '\\'", index + 1))
            .collect();
        let patterns: Vec<String> = terms
            .iter()
            .map(|term| format!("%{}%", like_escape(term)))
            .collect();
        let sql = format!(
            "SELECT m.session_id,m.id,s.title,m.content FROM messages m \
             JOIN sessions s ON s.id=m.session_id WHERE ({}) \
             ORDER BY m.created_at_ms DESC, m.rowid DESC LIMIT ?{}",
            clauses.join(" AND "),
            terms.len() + 1
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut params: Vec<rusqlite::types::Value> = patterns
            .iter()
            .map(|pattern| rusqlite::types::Value::Text(pattern.clone()))
            .collect();
        params.push(rusqlite::types::Value::Integer(limit));
        let rows = stmt.query_map(rusqlite::params_from_iter(params), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let (session_id, message_id, title, content) = row?;
            hits.push(SearchHit {
                session_id,
                message_id,
                title,
                snippet: like_snippet(&content, &terms),
            });
        }
        Ok(hits)
    }

    /// Clone the owning session up to `message_id` into a fork branch.
    pub(crate) fn fork_session_impl(
        &mut self,
        message_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let anchor: Option<(String, i64, i64)> = self
            .conn
            .query_row(SELECT_MESSAGE_FOR_FORK, params![message_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        let Some((source_session_id, created_ms, target_rowid)) = anchor else {
            return Ok(None);
        };
        let Some(source) = self.get_session_impl(&source_session_id)? else {
            return Ok(None);
        };
        let new_session_id = new_id("ses");
        let at_ms = now_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            INSERT_SESSION,
            params![
                new_session_id.as_str(),
                format!("{} (fork)", source.title),
                source.provider_id.as_str(),
                source.model_id.as_str(),
                source.thinking_level.as_str(),
                at_ms as i64,
                at_ms as i64,
                source.project_id.as_deref(),
            ],
        )?;
        let copied = {
            let mut stmt = tx.prepare(SELECT_FORK_MESSAGES)?;
            let rows = stmt
                .query_map(
                    params![source_session_id.as_str(), created_ms, target_rowid],
                    message_row,
                )?
                .collect::<Result<Vec<_>, _>>()?;
            rows
        };
        let mut id_map: Vec<(String, String)> = Vec::new();
        {
            let mut insert = tx.prepare(INSERT_FORK_MESSAGE)?;
            for raw in &copied {
                let message = decode_message(raw.clone())?;
                let fresh_id = new_id("msg");
                insert.execute(params![
                    fresh_id.as_str(),
                    new_session_id.as_str(),
                    message.role.as_str(),
                    message.content.as_str(),
                    message.thinking.as_str(),
                    message.status.as_str(),
                    message.error_text.as_deref(),
                    message.input_tokens.map(|value| value as i64),
                    message.output_tokens.map(|value| value as i64),
                    message.created_at_ms as i64,
                    raw.10.as_str(),
                    raw.11.as_str(),
                    raw.12,
                    raw.13,
                    raw.14,
                    raw.15,
                    raw.16.as_str(),
                ])?;
                id_map.push((message.id, fresh_id));
            }
        }
        for (old_id, fresh_id) in &id_map {
            tx.execute(COPY_MESSAGE_FILES, params![fresh_id, old_id])?;
            let checkpoint: Option<CheckpointRow> = tx
                .query_row(SELECT_FORK_CHECKPOINTS, params![old_id.as_str()], |row| {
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
                    ))
                })
                .optional()?;
            if let Some((_, _, project_id, pre, post, sha, files, ins, del, reverted, created)) =
                checkpoint
            {
                tx.execute(
                    UPSERT_CHECKPOINT,
                    params![
                        fresh_id.as_str(),
                        new_session_id.as_str(),
                        project_id.as_str(),
                        pre.as_str(),
                        post.as_str(),
                        sha.as_str(),
                        files,
                        ins,
                        del,
                        reverted,
                        created,
                    ],
                )?;
            }
        }
        tx.commit()?;
        Ok(Some(new_session_id))
    }

    /// Session, messages and both run tables for one Markdown export.
    pub(crate) fn export_data_impl(
        &self,
        session_id: &str,
    ) -> Result<Option<ExportData>, StoreError> {
        let Some(session) = self.get_session_impl(session_id)? else {
            return Ok(None);
        };
        Ok(Some(ExportData {
            messages: self.all_messages_impl(session_id)?,
            sectioned_runs: self.list_sectioned_runs_impl(session_id)?,
            table_runs: self.list_table_runs_impl(session_id)?,
            session,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{fts_query, like_snippet};

    #[test]
    fn fts_query_quotes_prefix_terms() {
        assert_eq!(fts_query("parser fix"), "\"parser\"* \"fix\"*");
        assert_eq!(fts_query("  one   two "), "\"one\"* \"two\"*");
        assert_eq!(fts_query(""), "");
        assert_eq!(fts_query("   "), "");
    }

    #[test]
    fn fts_query_never_truncates_mid_term_or_mid_quote() {
        // A 250-char single term fits whole terms only: it is dropped
        // rather than cut to a shorter (but different) FTS5 prefix.
        let lone = "x".repeat(250);
        assert_eq!(fts_query(&lone), "");
        // Terms accumulate until the 200-char budget would overflow; the
        // leftover term contributes nothing (no half-quoted fragment),
        // and every kept term is complete and balanced.
        let words: Vec<&str> = (0..8)
            .map(|_| "abcdefghij") // 10 chars → `"abcdefghij"*` is 13
            .collect();
        let expression = fts_query(&words.join(" "));
        // 15 terms of `"abcdefghij"*` (13) + separators would exceed 200;
        // capped at 8 by `take(8)`: 8×13 + 7 spaces = 111 ≤ 200.
        assert_eq!(expression, ["\"abcdefghij\"*"; 8].join(" "));
        // Many short terms: the budget stops whole terms, never mid-term.
        let many = "aa ".repeat(120);
        let expression = fts_query(many.trim_end());
        assert!(expression.len() <= 200, "{expression}");
        assert!(expression.ends_with("\"*"), "{expression}");
        assert_eq!(expression.matches('"').count() % 2, 0, "{expression}");
        let adaptive = (0..8).map(|_| "a".repeat(30)).collect::<Vec<_>>();
        let expression = fts_query(&adaptive.join(" "));
        // `"aaaa…a"*` is 33 chars; five terms + 4 spaces = 169 ≤ 200, a
        // sixth would reach 203, so exactly five whole terms survive.
        let kept = expression.split(' ').count();
        assert_eq!(kept, 5, "{expression}");
        assert!(expression.ends_with("\"*"), "{expression}");
    }

    #[test]
    fn fts_query_neutralizes_operators_and_quotes() {
        // FTS5 operators stay inert inside quoted phrases; embedded quotes
        // are doubled so the phrase can never break out.
        assert_eq!(fts_query("a OR b"), "\"a\"* \"OR\"* \"b\"*");
        assert_eq!(fts_query("say \"hi\""), "\"say\"* \"\"\"hi\"\"\"*");
        assert_eq!(fts_query("star*"), "\"star\"*");
        assert_eq!(
            fts_query("-minus NEAR( x )"),
            "\"-minus\"* \"NEAR(\"* \"x\"* \")\"*"
        );
    }

    #[test]
    fn like_snippet_marks_every_occurrence_of_the_earliest_term() {
        // Short content fits the window whole: no ellipses, case preserved.
        let marked = like_snippet(
            "the quick Parser handles tokens and parser again",
            &["parser".to_owned()],
        );
        assert_eq!(
            marked,
            "the quick [Parser] handles tokens and [parser] again"
        );
        // The earliest match in the text wins, whatever the term order.
        let earliest = like_snippet(
            "alpha first, beta second",
            &["beta".to_owned(), "alpha".to_owned()],
        );
        assert_eq!(earliest, "[alpha] first, beta second");
    }

    #[test]
    fn like_snippet_slices_multibyte_content_on_char_boundaries() {
        // Lowercasing "İ" changes the byte length, so byte offsets taken from
        // `to_lowercase()` would land mid-character and panic when slicing.
        let content = format!("{}İstanbul parser here", "ü".repeat(80));
        let marked = like_snippet(&content, &["parser".to_owned()]);
        // No panic, and the window still ends where the content does.
        assert!(marked.ends_with("here"), "{marked}");
        // A term matching only after lowercasing still finds a real boundary.
        let dotted = like_snippet("İstanbul Ünïcode", &["stanbul".to_owned()]);
        // Marking only ever inserts brackets; it never drops text.
        let stripped: String = dotted
            .chars()
            .filter(|ch| !matches!(ch, '[' | ']'))
            .collect();
        assert_eq!(stripped, "İstanbul Ünïcode");
    }

    #[test]
    fn like_snippet_without_a_match_falls_back_to_the_bounded_head() {
        let long = "a".repeat(200);
        let head = like_snippet(&long, &["zzz".to_owned()]);
        assert_eq!(head.chars().count(), 161);
        assert!(head.starts_with('a') && head.ends_with('…'), "{head}");
        // Short no-match content is returned whole, with no ellipsis.
        assert_eq!(
            like_snippet("short text", &["zzz".to_owned()]),
            "short text"
        );
    }
}
