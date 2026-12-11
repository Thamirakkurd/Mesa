//! Installed `SKILL.md` metadata: non-secret frontmatter only.
//!
//! The canonical skill folders (including `scripts/` and `references/`) live on
//! disk under the app-private skills directory. SQLite stores only the small
//! frontmatter needed to render lists and drive dual-harness sync, so a backup
//! of this table never carries skill body text or credentials.

use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};

use crate::conversation::SkillRow;
use crate::error::StoreError;

use super::schema::{DELETE_SKILL, SELECT_SKILL, SELECT_SKILLS, TOGGLE_SKILL, UPSERT_SKILL};
use super::SqliteStore;

/// Decode one `skills` row.
fn skill_row(row: &Row<'_>) -> Result<SkillRow, rusqlite::Error> {
    Ok(SkillRow {
        slug: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        category: row.get(3)?,
        source_url: row.get(4)?,
        enabled: row.get::<_, i64>(5)? != 0,
    })
}

impl SqliteStore {
    /// Every installed skill, slug order.
    pub(crate) fn list_skills_impl(&self) -> Result<Vec<SkillRow>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_SKILLS)?;
        let rows = stmt
            .query_map([], skill_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Look up one skill row by slug, or `None` when unknown.
    pub(crate) fn get_skill_impl(&self, slug: &str) -> Result<Option<SkillRow>, StoreError> {
        let row: Option<SkillRow> = self
            .conn
            .query_row(SELECT_SKILL, params![slug], skill_row)
            .optional()?;
        Ok(row)
    }

    /// Insert or update one skill row.
    pub(crate) fn save_skill_impl(
        &mut self,
        skill: &SkillRow,
        at_ms: u64,
    ) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            UPSERT_SKILL,
            params![
                skill.slug.as_str(),
                skill.name.as_str(),
                skill.description.as_str(),
                skill.category.as_str(),
                skill.source_url.as_str(),
                skill.enabled as i64,
                at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Enable or disable one skill; `false` means the slug is unknown.
    pub(crate) fn toggle_skill_impl(
        &mut self,
        slug: &str,
        enabled: bool,
        at_ms: u64,
    ) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(TOGGLE_SKILL, params![slug, enabled as i64, at_ms as i64])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Delete one skill row; `false` means the slug is unknown.
    pub(crate) fn delete_skill_impl(&mut self, slug: &str) -> Result<bool, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(DELETE_SKILL, params![slug])?;
        tx.commit()?;
        Ok(changed > 0)
    }
}
