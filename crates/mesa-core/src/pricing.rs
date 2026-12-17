//! USD rate cards and billing classification for token telemetry.
//!
//! Rates are micro-USD per 1M tokens from a deterministic prefix table
//! ([`DEFAULT_RATES`], most-specific prefix first) with user overrides from
//! the `pricing_overrides` `app_meta` JSON object (`{"<prefix>":[in,cached,out]}`).
//! `input_tokens` passed to [`cost_micro`] is the *total* prompt count
//! including cached reads (providers report it that way, or the runtime
//! normalizes Anthropic's split counts), so cached tokens are priced at the
//! cached rate instead of the input rate — never double-counted.

/// Per-1M-token rates in micro-USD (`$1` = `1_000_000`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RateCard {
    pub input: u64,
    pub cached_input: u64,
    pub output: u64,
}

/// How one turn is billed; persisted as the lowercase [`Billing::as_str`] in
/// `usage_events.billing` and replayed on `ChatMessage::usage_billing`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Billing {
    /// Metered API usage priced from the rate card.
    #[default]
    Metered,
    /// Free-tier model (provider model id carries the `:free` suffix).
    Free,
    /// On-device GGUF runtime (`local-gguf` provider).
    Local,
    /// Hosted CLI harness (agy/claude/dsh) on the user's subscription.
    Subscription,
    /// Metered usage whose model has no known price (no rate card and no
    /// override). The cost is unknown: it is never shown as `$0`, and it is
    /// never counted as free.
    Unpriced,
}

impl Billing {
    /// Stable lowercase value stored in SQLite and sent on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metered => "metered",
            Self::Free => "free",
            Self::Local => "local",
            Self::Subscription => "subscription",
            Self::Unpriced => "unpriced",
        }
    }

    /// Parse a persisted value, defaulting to `Metered` for unknown input.
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "free" => Self::Free,
            "local" => Self::Local,
            "subscription" => Self::Subscription,
            "unpriced" => Self::Unpriced,
            _ => Self::Metered,
        }
    }
}

/// Classify one turn's billing from its provider, harness and model ids.
///
/// CLI harnesses (`cli-agy`/`cli-claude`/`cli-deepseek`, or a bare harness
/// name) are subscription, `local-gguf` is local, and any model id ending in
/// `:free` (OpenRouter's free tier) is free; everything else is metered.
///
/// OpenCode serves its own model names, so a `:free` suffix there is not proof
/// of free use: the turn stays metered, and [`final_billing`] decides whether
/// its price is known.
pub fn billing_for(provider_id: &str, harness: &str, model_id: &str) -> Billing {
    let provider = provider_id.trim().to_ascii_lowercase();
    let harness = harness.trim().to_ascii_lowercase();
    if provider == mesa_proto::LOCAL_GGUF_PROVIDER_ID {
        return Billing::Local;
    }
    let is_harness = mesa_proto::is_harness_provider(&provider)
        || mesa_proto::HarnessId::parse(&harness).is_some()
        || mesa_proto::HarnessId::parse(&provider).is_some();
    if is_harness {
        return Billing::Subscription;
    }
    let free_suffix = model_id.trim().to_ascii_lowercase().ends_with(":free");
    if free_suffix && provider != "opencode" {
        return Billing::Free;
    }
    Billing::Metered
}

/// The billing recorded for one turn. Metered usage whose price is not known
/// (see [`price_is_known`]) is [`Billing::Unpriced`]: its cost is unknown, so
/// it is never shown as `$0`, and it is never counted as free. An explicit
/// override makes the price known.
pub fn final_billing(
    provider_id: &str,
    harness: &str,
    model_id: &str,
    overrides_json: Option<&str>,
) -> Billing {
    let billing = billing_for(provider_id, harness, model_id);
    if billing == Billing::Metered && !price_is_known(provider_id, model_id, overrides_json) {
        Billing::Unpriced
    } else {
        billing
    }
}

/// Default rate prefixes in match order (longest/most-specific first).
/// Values are public list prices in micro-USD per 1M tokens; unknown models
/// price at zero in the fallback card.
pub const DEFAULT_RATES: &[(&str, RateCard)] = &[
    // Anthropic
    (
        "claude-haiku",
        RateCard {
            input: 1_000_000,
            cached_input: 100_000,
            output: 5_000_000,
        },
    ),
    (
        "claude-opus",
        RateCard {
            input: 15_000_000,
            cached_input: 1_500_000,
            output: 75_000_000,
        },
    ),
    (
        "claude-sonnet",
        RateCard {
            input: 3_000_000,
            cached_input: 300_000,
            output: 15_000_000,
        },
    ),
    (
        "claude-3-5-sonnet",
        RateCard {
            input: 3_000_000,
            cached_input: 300_000,
            output: 15_000_000,
        },
    ),
    (
        "claude-3-5-haiku",
        RateCard {
            input: 800_000,
            cached_input: 80_000,
            output: 4_000_000,
        },
    ),
    (
        "claude-3.5-haiku",
        RateCard {
            input: 800_000,
            cached_input: 80_000,
            output: 4_000_000,
        },
    ),
    (
        "claude-3-opus",
        RateCard {
            input: 15_000_000,
            cached_input: 1_500_000,
            output: 75_000_000,
        },
    ),
    (
        "claude",
        RateCard {
            input: 3_000_000,
            cached_input: 300_000,
            output: 15_000_000,
        },
    ),
    // OpenAI
    (
        "gpt-4o-mini",
        RateCard {
            input: 150_000,
            cached_input: 75_000,
            output: 600_000,
        },
    ),
    (
        "gpt-4o",
        RateCard {
            input: 2_500_000,
            cached_input: 1_250_000,
            output: 10_000_000,
        },
    ),
    (
        "gpt-5-mini",
        RateCard {
            input: 250_000,
            cached_input: 25_000,
            output: 2_000_000,
        },
    ),
    (
        "gpt-5-nano",
        RateCard {
            input: 50_000,
            cached_input: 5_000,
            output: 400_000,
        },
    ),
    (
        "gpt-5",
        RateCard {
            input: 1_250_000,
            cached_input: 125_000,
            output: 10_000_000,
        },
    ),
    (
        "gpt-4.1-mini",
        RateCard {
            input: 400_000,
            cached_input: 100_000,
            output: 1_600_000,
        },
    ),
    (
        "gpt-4.1-nano",
        RateCard {
            input: 100_000,
            cached_input: 25_000,
            output: 400_000,
        },
    ),
    (
        "gpt-4.1",
        RateCard {
            input: 2_000_000,
            cached_input: 500_000,
            output: 8_000_000,
        },
    ),
    (
        "o4-",
        RateCard {
            input: 1_100_000,
            cached_input: 275_000,
            output: 4_400_000,
        },
    ),
    (
        "o3-",
        RateCard {
            input: 2_000_000,
            cached_input: 500_000,
            output: 8_000_000,
        },
    ),
    (
        "o1-",
        RateCard {
            input: 15_000_000,
            cached_input: 7_500_000,
            output: 60_000_000,
        },
    ),
    (
        "o3",
        RateCard {
            input: 2_000_000,
            cached_input: 500_000,
            output: 8_000_000,
        },
    ),
    (
        "o1",
        RateCard {
            input: 15_000_000,
            cached_input: 7_500_000,
            output: 60_000_000,
        },
    ),
    // Google Gemini
    (
        "gemini-3-pro",
        RateCard {
            input: 2_000_000,
            cached_input: 200_000,
            output: 12_000_000,
        },
    ),
    (
        "gemini-2.5-pro",
        RateCard {
            input: 1_250_000,
            cached_input: 315_000,
            output: 10_000_000,
        },
    ),
    (
        "gemini-2.5-flash-lite",
        RateCard {
            input: 100_000,
            cached_input: 10_000,
            output: 400_000,
        },
    ),
    (
        "gemini-2.5-flash",
        RateCard {
            input: 300_000,
            cached_input: 30_000,
            output: 2_500_000,
        },
    ),
    (
        "gemini-2.0-flash",
        RateCard {
            input: 100_000,
            cached_input: 25_000,
            output: 400_000,
        },
    ),
    (
        "gemini-1.5-pro",
        RateCard {
            input: 1_250_000,
            cached_input: 315_000,
            output: 5_000_000,
        },
    ),
    (
        "gemini-1.5-flash",
        RateCard {
            input: 75_000,
            cached_input: 19_000,
            output: 300_000,
        },
    ),
    (
        "gemini",
        RateCard {
            input: 300_000,
            cached_input: 30_000,
            output: 2_500_000,
        },
    ),
    // DeepSeek / other OpenAI-compatible gateways
    (
        "deepseek",
        RateCard {
            input: 270_000,
            cached_input: 70_000,
            output: 1_100_000,
        },
    ),
];

/// Parse one `pricing_overrides` JSON object into prefix/rate pairs.
/// Malformed entries are skipped; a non-object document yields no pairs.
fn parse_overrides(overrides_json: &str) -> Vec<(String, RateCard)> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(overrides_json) else {
        return Vec::new();
    };
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for (prefix, rates) in map {
        let Some(parts) = rates.as_array().filter(|parts| parts.len() == 3) else {
            continue;
        };
        let numbers: Option<Vec<u64>> = parts.iter().map(serde_json::Value::as_u64).collect();
        if let Some([input, cached_input, output]) = numbers.as_deref() {
            let prefix = prefix.trim().to_ascii_lowercase();
            if !prefix.is_empty() {
                let card = RateCard {
                    input: *input,
                    cached_input: *cached_input,
                    output: *output,
                };
                pairs.push((prefix, card));
            }
        }
    }
    pairs
}

/// Rate card for `model_id`: the longest matching override prefix wins,
/// then the first matching [`DEFAULT_RATES`] prefix, else the zero card. The
/// zero card is a placeholder, not a price: [`price_is_known`] tells them apart.
pub fn rates_for(model_id: &str, overrides_json: Option<&str>) -> RateCard {
    override_rate(model_id, overrides_json)
        .or_else(|| default_rate(model_id))
        .unwrap_or_default()
}

/// Whether the metered cost of `model_id` is a known price. An explicit
/// override always counts. A built-in default counts only for vendor model
/// ids: OpenCode Go serves its own model names, so a name there is no
/// evidence of a price, and its cost stays unknown.
pub fn price_is_known(provider_id: &str, model_id: &str, overrides_json: Option<&str>) -> bool {
    if override_rate(model_id, overrides_json).is_some() {
        return true;
    }
    let gateway = provider_id.trim().eq_ignore_ascii_case("opencode");
    !gateway && default_rate(model_id).is_some()
}

/// The override with the longest matching prefix, if one matches.
fn override_rate(model_id: &str, overrides_json: Option<&str>) -> Option<RateCard> {
    // Aggregators (OpenRouter-style `openai/gpt-5-mini`) price by the bare id.
    let lowered = model_id.trim().to_ascii_lowercase();
    let model = lowered.rsplit('/').next().unwrap_or_default();
    let json = overrides_json.filter(|json| !json.trim().is_empty())?;
    let mut best: Option<(usize, RateCard)> = None;
    for (prefix, card) in parse_overrides(json) {
        if model.starts_with(prefix.as_str()) {
            let len = prefix.len();
            if best.is_none_or(|(best_len, _)| len > best_len) {
                best = Some((len, card));
            }
        }
    }
    best.map(|(_, card)| card)
}

/// The first built-in price whose prefix matches the bare model id.
fn default_rate(model_id: &str) -> Option<RateCard> {
    let lowered = model_id.trim().to_ascii_lowercase();
    let model = lowered.rsplit('/').next().unwrap_or_default();
    DEFAULT_RATES
        .iter()
        .find(|entry| model.starts_with(entry.0))
        .map(|entry| entry.1)
}

/// Estimated cost in micro-USD for one turn. `input_tokens` is the total
/// prompt count *including* `cached_input_tokens`; reasoning tokens are
/// already inside `output_tokens` for every provider Mesa parses, so they
/// are never priced twice. Rounds half-up to the nearest micro-USD.
pub fn cost_micro(
    rates: &RateCard,
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
) -> u64 {
    let uncached = input_tokens.saturating_sub(cached_input_tokens);
    let total = u128::from(uncached) * u128::from(rates.input)
        + u128::from(cached_input_tokens) * u128::from(rates.cached_input)
        + u128::from(output_tokens) * u128::from(rates.output);
    let micro = (total + 500_000) / 1_000_000;
    u64::try_from(micro).unwrap_or(u64::MAX)
}

/// Micro-USD formatting lives in `mesa-proto` (shared with `mesa-ui`);
/// re-exported here so `mesa_core::format_usd` keeps its historic path.
pub use mesa_proto::format_usd;

#[cfg(test)]
mod tests {
    use super::{
        billing_for, cost_micro, final_billing, format_usd, price_is_known, rates_for, Billing,
        RateCard,
    };

    #[test]
    fn unknown_prices_are_unpriced_not_free_or_zero() {
        assert!(price_is_known("anthropic", "claude-sonnet-5-5", None));
        // OpenCode Go names are not price evidence, even when a prefix matches.
        assert!(!price_is_known("opencode", "gpt-5.6-luna", None));
        assert!(!price_is_known("opencode", "deepseek-v4-pro", None));
        assert!(!price_is_known("opencode", "muse-ember-1.1-free", None));
        assert!(!price_is_known("openai", "mystery-model", None));
        // An explicit override is a price the user entered.
        let json = r#"{"deepseek-v4":[1,2,3]}"#;
        assert!(price_is_known("opencode", "deepseek-v4-pro", Some(json)));
        assert_eq!(Billing::parse("unpriced"), Billing::Unpriced);
        assert_eq!(Billing::Unpriced.as_str(), "unpriced");
    }

    #[test]
    fn cost_micro_prices_cached_subset_at_cached_rate() {
        let card = RateCard {
            input: 3_000_000,
            cached_input: 300_000,
            output: 15_000_000,
        };
        // 1000 uncached in ($3/1M) + 500 cached ($0.30/1M) + 200 out ($15/1M).
        assert_eq!(cost_micro(&card, 1500, 500, 200), 3_000 + 150 + 3_000);
        // Cached can never exceed the priced input total.
        assert_eq!(cost_micro(&card, 100, 900, 0), 270);
        assert_eq!(cost_micro(&RateCard::default(), 10_000, 0, 10_000), 0);
    }

    #[test]
    fn usd_format_uses_four_decimals() {
        assert_eq!(format_usd(0), "$0.0000");
        assert_eq!(format_usd(4_200), "$0.0042");
        assert_eq!(format_usd(1_234_567), "$1.2345");
        assert_eq!(format_usd(1_000_000), "$1.0000");
        assert_eq!(format_usd(999), "$0.0009");
    }

    #[test]
    fn rates_match_longest_known_prefixes() {
        assert_eq!(rates_for("claude-sonnet-5-5", None).input, 3_000_000);
        assert_eq!(rates_for("claude-opus-4-1", None).output, 75_000_000);
        assert_eq!(rates_for("GPT-4O-MINI", None).input, 150_000);
        assert_eq!(rates_for("gemini-2.5-flash-lite", None).input, 100_000);
        assert_eq!(rates_for("gemini-2.5-flash", None).input, 300_000);
        assert_eq!(rates_for("gpt-5-mini", None).input, 250_000);
        assert_eq!(rates_for("gpt-5", None).input, 1_250_000);
        assert_eq!(rates_for("gpt-5-nano", None).input, 50_000);
        assert_eq!(rates_for("gpt-4.1-nano", None).input, 100_000);
        assert_eq!(rates_for("claude-3.5-haiku", None).output, 4_000_000);
        assert_eq!(rates_for("o3", None).input, 2_000_000);
        assert_eq!(rates_for("o1", None).output, 60_000_000);
        assert_eq!(rates_for("gemini-3-pro-preview", None).output, 12_000_000);
        assert_eq!(rates_for("openai/gpt-5-mini", None).output, 2_000_000);
        assert_eq!(
            rates_for("anthropic/claude-opus-4-1", None).output,
            75_000_000
        );
        assert_eq!(rates_for("deepseek-v4-pro", None).input, 270_000);
        assert_eq!(rates_for("llama-3.2-3b.gguf", None), RateCard::default());
        assert_eq!(rates_for("", None), RateCard::default());
    }

    #[test]
    fn overrides_win_by_longest_prefix_and_bad_json_is_ignored() {
        let json = r#"{"gpt-":[9,9,9],"gpt-5":[1,2,3],"bad":"x"}"#;
        assert_eq!(
            rates_for("gpt-5-mini", Some(json)),
            RateCard {
                input: 1,
                cached_input: 2,
                output: 3
            }
        );
        assert_eq!(rates_for("gpt-9", Some(json)).input, 9);
        // Malformed documents fall back to the built-in table.
        assert_eq!(rates_for("gpt-5", Some("not json")).input, 1_250_000);
        assert_eq!(rates_for("gpt-5", Some("[]")).input, 1_250_000);
    }

    #[test]
    fn billing_classification_covers_all_four_kinds() {
        assert_eq!(billing_for("local-gguf", "", "qwen.gguf"), Billing::Local);
        assert_eq!(billing_for("cli-agy", "", "default"), Billing::Subscription);
        assert_eq!(
            billing_for("anthropic", "claude", "default"),
            Billing::Subscription
        );
        assert_eq!(billing_for("agy", "", "default"), Billing::Subscription);
        assert_eq!(
            billing_for("custom", "", "vendor/model:free"),
            Billing::Free
        );
        assert_eq!(
            billing_for("anthropic", "", "claude-sonnet-5-5"),
            Billing::Metered
        );
        assert_eq!(billing_for("openai", "api", "gpt-5"), Billing::Metered);
        assert_eq!(Billing::parse("subscription"), Billing::Subscription);
        assert_eq!(Billing::parse("bogus"), Billing::Metered);
    }

    #[test]
    fn opencode_free_suffixes_are_metered_and_unpriced_unless_overridden() {
        // Both OpenCode spellings of a free name: no free proof and no price.
        for model in ["muse-ember-1.1:free", "muse-ember-1.1-free"] {
            assert_eq!(
                billing_for("opencode", "", model),
                Billing::Metered,
                "{model}"
            );
            assert_eq!(
                final_billing("opencode", "", model, None),
                Billing::Unpriced,
                "{model}"
            );
        }
        // An explicit rate override is the price the user entered: metered and
        // priced, so the cost is real rather than `$0` or `price unknown`.
        let overrides = r#"{"muse-ember":[1000000,100000,2000000]}"#;
        for model in ["muse-ember-1.1:free", "muse-ember-1.1-free"] {
            assert_eq!(
                final_billing("opencode", "", model, Some(overrides)),
                Billing::Metered,
                "{model}"
            );
            let rates = rates_for(model, Some(overrides));
            assert!(cost_micro(&rates, 1_000_000, 0, 1_000_000) > 0, "{model}");
        }
        // Outside OpenCode a `:free` id keeps the established free tier.
        assert_eq!(
            final_billing("custom", "", "vendor/model:free", None),
            Billing::Free
        );
    }
}
