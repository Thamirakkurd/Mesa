//! Search results and usage / quota rollups.

use super::*;

/// Compact token count: `999`, `1.2k`, `3.4M`.
pub fn compact_tokens(count: u64) -> String {
    if count < 1_000 {
        return count.to_string();
    }
    if count < 1_000_000 {
        return trim_tenths(count as f64 / 1_000.0, "k");
    }
    trim_tenths(count as f64 / 1_000_000.0, "M")
}

pub(super) fn trim_tenths(value: f64, suffix: &str) -> String {
    let text = format!("{value:.1}");
    let text = text.strip_suffix(".0").unwrap_or(&text);
    format!("{text}{suffix}")
}

/// One-line per-turn usage footer: `1.2k in · 800 cached · 340 out · $0.0042`,
/// or `$0.00 (Subscription)` / `(Free)` / `(Local)` for non-metered billing.
/// With a plan, its limits stand where the cost is. `None` when the turn
/// recorded no usage at all.
pub fn usage_footer_text(msg: &ChatMessage, plan: Option<&PlanUsage>, now: u64) -> Option<String> {
    let billing = msg.usage_billing.as_str();
    let has_tokens = msg.input_tokens.is_some() || msg.output_tokens.is_some();
    if !has_tokens && billing.is_empty() {
        return None;
    }
    let limits = plan.map_or(&[][..], |plan| &plan.limits);
    // The limits of single models are on the Usage page.
    let limits = limits
        .iter()
        .filter(|one| matches!(one.key.as_str(), "five_hour" | "seven_day"))
        .map(|one| format!("{} {}%", one.name(), one.used(now)))
        .collect::<Vec<_>>()
        .join(" · ");
    let on_a_plan = billing == "subscription" && !limits.is_empty();
    let cost = match billing {
        "subscription" if on_a_plan => limits,
        "subscription" => "$0.00 (Subscription)".to_owned(),
        "free" => "$0.00 (Free)".to_owned(),
        "local" => "$0.00 (Local)".to_owned(),
        _ => format_usd(msg.usage_cost_micro_usd),
    };
    if !has_tokens {
        return Some(cost);
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(input) = msg.input_tokens {
        parts.push(format!("{} in", compact_tokens(u64::from(input))));
    }
    if msg.cached_input_tokens > 0 {
        parts.push(format!(
            "{} cached",
            compact_tokens(u64::from(msg.cached_input_tokens))
        ));
    }
    if let Some(output) = msg.output_tokens {
        parts.push(format!("{} out", compact_tokens(u64::from(output))));
    }
    if msg.thinking_tokens > 0 {
        parts.push(format!(
            "{} thinking",
            compact_tokens(u64::from(msg.thinking_tokens))
        ));
    }
    if msg.vision_images > 0 {
        parts.push(format!("{} img", msg.vision_images));
    }
    if on_a_plan {
        return Some(format!("{}\n{cost}", parts.join(" · ")));
    }
    parts.push(cost);
    Some(parts.join(" · "))
}

/// One Usage & Quota bucket line (today / 7-day / total).
pub fn usage_bucket_line(label: &str, bucket: &UsageBucket) -> String {
    format!(
        "{label} — {} in · {} cached · {} out · {}",
        compact_tokens(bucket.input_tokens),
        compact_tokens(bucket.cached_input_tokens),
        compact_tokens(bucket.output_tokens),
        format_usd(bucket.cost_micro_usd)
    )
}

impl AppModel {
    /// Store one drawer search answer.
    pub fn apply_search_results(&mut self, query: String, hits: Vec<SearchHit>, fts: bool) {
        self.search_query = query;
        self.search_hits = hits;
        self.search_fts_available = fts;
    }

    /// Mirror per-turn usage onto the matching message view (footer data).
    pub fn apply_message_usage(&mut self, usage: MessageUsage) {
        for view in &mut self.messages {
            if view.msg.id == usage.message_id && view.msg.session_id == usage.session_id {
                view.msg.input_tokens = Some(usage.input_tokens);
                view.msg.cached_input_tokens = usage.cached_input_tokens;
                view.msg.output_tokens = Some(usage.output_tokens);
                view.msg.thinking_tokens = usage.thinking_tokens;
                view.msg.vision_images = usage.vision_images;
                view.msg.usage_cost_micro_usd = usage.cost_micro_usd;
                view.msg.usage_billing = usage.billing;
                return;
            }
        }
    }

    /// Store the latest Usage & Quota rollup for the Settings panel.
    pub fn apply_usage_summary(&mut self, summary: UsageSummary) {
        self.usage_summary = Some(summary);
    }
}
