//! Usage telemetry ledger (`usage_events`) and the pure rollup behind the
//! Settings → Usage & Quota summary (today / 7-day / total, USD, cache %).

use std::collections::BTreeMap;

use mesa_proto::{UsageBreakdown, UsageBucket, UsageSummary};
use rusqlite::{params, OptionalExtension, TransactionBehavior};

use crate::conversation::{MessageUsage, UsageEvent};
use crate::error::StoreError;
use crate::pricing::Billing;

use super::schema::{INSERT_USAGE_EVENT, SELECT_MESSAGE_USAGE, SELECT_USAGE_EVENTS};
use super::SqliteStore;

const DAY_MS: u64 = 86_400_000;

/// One message-usage row, in `SELECT_MESSAGE_USAGE` column order.
type MessageUsageRow = (String, Option<i64>, i64, Option<i64>, i64, i64, i64, String);

/// Fold one row into a bucket.
fn add(bucket: &mut UsageBucket, row: &UsageEvent) {
    bucket.input_tokens += row.input_tokens;
    bucket.cached_input_tokens += row.cached_input_tokens;
    bucket.output_tokens += row.output_tokens;
    bucket.thinking_tokens += row.thinking_tokens;
    bucket.vision_images += row.vision_images;
    bucket.cost_micro_usd += row.cost_micro_usd;
    bucket.turns += 1;
}

/// Fold one row into a breakdown group.
fn add_breakdown(group: &mut UsageBreakdown, row: &UsageEvent) {
    group.input_tokens += row.input_tokens;
    group.cached_input_tokens += row.cached_input_tokens;
    group.output_tokens += row.output_tokens;
    group.cost_micro_usd += row.cost_micro_usd;
    group.turns += 1;
}

/// Sort breakdowns by estimated cost (USD) descending, then key ascending.
fn sort_breakdowns(groups: &mut [UsageBreakdown]) {
    groups.sort_by(|a, b| {
        b.cost_micro_usd
            .cmp(&a.cost_micro_usd)
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// Pure rollup of ledger rows as of `now_ms`: UTC today (`now` floored to
/// the day boundary), the trailing 7 days, and all time, plus provider and
/// harness breakdowns sorted by USD descending. Rows dated in the future
/// count toward the 7-day/total windows only.
pub fn usage_rollup(rows: &[UsageEvent], now_ms: u64) -> UsageSummary {
    let today_start = now_ms - (now_ms % DAY_MS);
    let week_start = now_ms.saturating_sub(7 * DAY_MS);
    let mut summary = UsageSummary::default();
    let mut providers: BTreeMap<String, UsageBreakdown> = BTreeMap::new();
    let mut harnesses: BTreeMap<String, UsageBreakdown> = BTreeMap::new();
    for row in rows {
        add(&mut summary.total, row);
        if row.created_at_ms >= week_start && row.created_at_ms <= now_ms {
            add(&mut summary.last_7_days, row);
        }
        if row.created_at_ms >= today_start && row.created_at_ms <= now_ms {
            add(&mut summary.today, row);
        }
        let provider_key = if row.provider_id.is_empty() {
            "(unknown)".to_owned()
        } else {
            row.provider_id.clone()
        };
        add_breakdown(
            providers
                .entry(provider_key.clone())
                .or_insert(UsageBreakdown {
                    key: provider_key,
                    ..UsageBreakdown::default()
                }),
            row,
        );
        let harness_key = if row.harness.is_empty() {
            "api".to_owned()
        } else {
            row.harness.clone()
        };
        add_breakdown(
            harnesses
                .entry(harness_key.clone())
                .or_insert(UsageBreakdown {
                    key: harness_key,
                    ..UsageBreakdown::default()
                }),
            row,
        );
    }
    summary.by_provider = providers.into_values().collect();
    summary.by_harness = harnesses.into_values().collect();
    sort_breakdowns(&mut summary.by_provider);
    sort_breakdowns(&mut summary.by_harness);
    summary
}

impl SqliteStore {
    /// Append one usage row in an immediate transaction.
    pub(crate) fn record_usage_impl(&mut self, event: &UsageEvent) -> Result<(), StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            INSERT_USAGE_EVENT,
            params![
                event.message_id.as_str(),
                event.session_id.as_str(),
                event.provider_id.as_str(),
                event.model_id.as_str(),
                event.harness.as_str(),
                event.input_tokens as i64,
                event.cached_input_tokens as i64,
                event.output_tokens as i64,
                event.thinking_tokens as i64,
                event.vision_images as i64,
                event.cost_micro_usd as i64,
                event.billing.as_str(),
                event.created_at_ms as i64,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Every ledger row, oldest first (the rollup is pure over this set).
    pub(crate) fn list_usage_events_impl(&self) -> Result<Vec<UsageEvent>, StoreError> {
        let mut stmt = self.conn.prepare(SELECT_USAGE_EVENTS)?;
        let rows = stmt.query_map([], |row| {
            Ok(UsageEvent {
                message_id: row.get(0)?,
                session_id: row.get(1)?,
                provider_id: row.get(2)?,
                model_id: row.get(3)?,
                harness: row.get(4)?,
                input_tokens: row.get::<_, i64>(5)?.max(0) as u64,
                cached_input_tokens: row.get::<_, i64>(6)?.max(0) as u64,
                output_tokens: row.get::<_, i64>(7)?.max(0) as u64,
                thinking_tokens: row.get::<_, i64>(8)?.max(0) as u64,
                vision_images: row.get::<_, i64>(9)?.max(0) as u64,
                cost_micro_usd: row.get::<_, i64>(10)?.max(0) as u64,
                billing: Billing::parse(&row.get::<_, String>(11)?),
                created_at_ms: row.get::<_, i64>(12)?.max(0) as u64,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    /// Persisted per-turn usage from the message row itself.
    pub(crate) fn message_usage_impl(
        &self,
        message_id: &str,
    ) -> Result<Option<MessageUsage>, StoreError> {
        let row: Option<MessageUsageRow> = self
            .conn
            .query_row(SELECT_MESSAGE_USAGE, params![message_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            })
            .optional()?;
        Ok(row.map(
            |(session_id, input, cached, output, thinking, vision, cost, billing)| MessageUsage {
                message_id: message_id.to_owned(),
                session_id,
                input_tokens: input.unwrap_or(0).max(0) as u32,
                cached_input_tokens: cached.max(0) as u32,
                output_tokens: output.unwrap_or(0).max(0) as u32,
                thinking_tokens: thinking.max(0) as u32,
                vision_images: vision.max(0) as u32,
                cost_micro_usd: cost.max(0) as u64,
                billing,
            },
        ))
    }

    /// Rollup over the whole ledger as of `now_ms`.
    pub(crate) fn usage_summary_impl(&self, now_ms: u64) -> Result<UsageSummary, StoreError> {
        Ok(usage_rollup(&self.list_usage_events_impl()?, now_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::usage_rollup;
    use crate::conversation::UsageEvent;
    use crate::pricing::Billing;

    fn row(at_ms: u64, provider: &str, cost: u64) -> UsageEvent {
        UsageEvent {
            message_id: "m".to_owned(),
            session_id: "s".to_owned(),
            provider_id: provider.to_owned(),
            model_id: "model".to_owned(),
            harness: "api".to_owned(),
            input_tokens: 1000,
            cached_input_tokens: 250,
            output_tokens: 100,
            thinking_tokens: 0,
            vision_images: 0,
            cost_micro_usd: cost,
            billing: Billing::Metered,
            created_at_ms: at_ms,
        }
    }

    #[test]
    fn rollup_windows_and_cache_hit_rate() {
        let day = 86_400_000;
        let now = 100 * day + 3_600_000;
        let rows = vec![
            row(now - 1_000, "anthropic", 100),
            row(now - day, "anthropic", 200),
            row(now - 8 * day, "openai", 400),
        ];
        let summary = usage_rollup(&rows, now);
        assert_eq!(summary.today.turns, 1);
        assert_eq!(summary.today.cost_micro_usd, 100);
        assert_eq!(summary.last_7_days.turns, 2);
        assert_eq!(summary.total.turns, 3);
        assert_eq!(summary.total.input_tokens, 3000);
        assert_eq!(summary.total.cache_hit_percent(), 25);
        // USD descending: openai (400) before anthropic (300).
        assert_eq!(summary.by_provider[0].key, "openai");
        assert_eq!(summary.by_provider[1].cost_micro_usd, 300);
        assert_eq!(summary.by_harness[0].key, "api");
        assert_eq!(summary.by_harness[0].turns, 3);
    }

    #[test]
    fn rollup_empty_is_zeroed() {
        let summary = usage_rollup(&[], 1_700_000_000_000);
        assert_eq!(summary.total.turns, 0);
        assert_eq!(summary.total.cache_hit_percent(), 0);
        assert!(summary.by_provider.is_empty());
    }
}
