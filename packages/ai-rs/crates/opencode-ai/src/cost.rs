//! Model cost estimation matching `@opencode/ai`'s `cost.ts` (models.dev v2 pricing).

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::schema::events::{Usage, UsageFlow};
use crate::schema::options::{
    CachePrice, CacheWritePrice, CostBound, CostCondition, CostFactor, CostMultiplier, CostValue,
    CostWhen, ModelCost, TextCost, TokenPrice, TokenPriceOverride, UnitCost,
};

/// What a request ran with, keyed by models.dev condition name.
///
/// A rule naming a key absent from this map is skipped.
pub(crate) type CostFacts = BTreeMap<String, CostValue>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Modality {
    Text,
    Image,
    Audio,
    Video,
}

impl Modality {
    fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
        }
    }

    fn cost(self, model_cost: &ModelCost) -> Option<&TextCost> {
        match self {
            Self::Text => model_cost.text.as_ref(),
            Self::Image => model_cost.image.as_ref(),
            Self::Audio => model_cost.audio.as_ref(),
            Self::Video => model_cost.video.as_ref(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Input,
    Output,
}

impl Side {
    fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }

    fn price(self, modality_cost: &TextCost) -> Option<&TokenPrice> {
        match self {
            Self::Input => modality_cost.input.as_ref(),
            Self::Output => modality_cost.output.as_ref(),
        }
    }

    fn meter<T>(self, flow: &UsageFlow<T>) -> Option<&T> {
        match self {
            Self::Input => flow.input.as_ref(),
            Self::Output => flow.output.as_ref(),
        }
    }
}

struct Priced<'a> {
    side: Side,
    unit: &'a str,
    quantity: f64,
    usd: f64,
}

/// Estimate the USD cost of a call using models.dev v2 pricing.
///
/// Matching overrides merge over each side's prices in order, then every matching multiplier
/// scales them. Prices are per million tokens or characters, per 1,000 web searches, and per unit
/// otherwise.
pub(crate) fn estimate_cost(cost: &ModelCost, usage: &Usage, facts: &CostFacts) -> f64 {
    let multipliers: Vec<&CostMultiplier> = cost
        .multipliers
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|rule| matches_when(&rule.when, facts) == Some(true))
        .collect();
    let factor = |path: &[&str]| {
        multipliers
            .iter()
            .fold(1.0, |product, rule| product * factor_at(&rule.factor, path))
    };

    let media = [
        (Modality::Image, Side::Input),
        (Modality::Image, Side::Output),
        (Modality::Audio, Side::Input),
        (Modality::Audio, Side::Output),
        (Modality::Video, Side::Input),
        (Modality::Video, Side::Output),
    ]
    .map(|(modality, side)| price_side(cost, usage, facts, &factor, modality, side, 0.0));

    // Tokens a modality prices on its own leave the text count.
    let tokens = |side: Side| {
        media
            .iter()
            .filter(|item| item.side == side && item.unit == "token")
            .fold(0.0, |sum, item| sum + item.quantity)
    };

    let text = [Side::Input, Side::Output].map(|side| {
        price_side(
            cost,
            usage,
            facts,
            &factor,
            Modality::Text,
            side,
            tokens(side),
        )
    });

    let search_price = cost
        .web_search
        .as_ref()
        .and_then(|ws| resolve_unit_price(ws, facts))
        .unwrap_or(0.0);

    let total = text
        .iter()
        .chain(media.iter())
        .fold(0.0, |sum, item| sum + item.usd);
    let searches = usage.web_searches.unwrap_or(0) as f64;
    total + (searches * search_price * factor(&["webSearch", "price"])) / 1000.0
}

fn price_side<'a>(
    cost: &'a ModelCost,
    usage: &Usage,
    facts: &CostFacts,
    factor: &impl Fn(&[&str]) -> f64,
    modality: Modality,
    side: Side,
    priced_elsewhere: f64,
) -> Priced<'a> {
    let Some(source) = modality.cost(cost).and_then(|m| side.price(m)) else {
        return Priced {
            side,
            unit: "token",
            quantity: 0.0,
            usd: 0.0,
        };
    };
    let unit = source.unit.as_deref().unwrap_or("token");
    let prices = apply_overrides(source, facts);
    let per_unit = if unit == "token" || unit == "character" {
        1_000_000.0
    } else {
        1.0
    };
    let m = modality.as_str();
    let s = side.as_str();
    let at = |amount: f64, value: Option<f64>, full_path: &[&str]| {
        (amount * value.unwrap_or(0.0) * factor(full_path)) / per_unit
    };

    if modality != Modality::Text || unit != "token" {
        let quantity = quantity_of(usage, modality, side, unit);
        return Priced {
            side,
            unit,
            quantity,
            usd: at(quantity, prices.price, &[m, s, "price"]),
        };
    }

    if side == Side::Output {
        let reasoning = usage.reasoning_tokens.unwrap_or(0) as f64;
        let visible =
            ((usage.output_tokens.unwrap_or(0) as f64) - reasoning - priced_elsewhere).max(0.0);
        let reasoning_path = if prices.reasoning.is_none() {
            [m, s, "price"]
        } else {
            [m, s, "reasoning"]
        };
        let usd = at(visible, prices.price, &[m, s, "price"])
            + at(
                reasoning,
                prices.reasoning.or(prices.price),
                &reasoning_path,
            );
        return Priced {
            side,
            unit,
            quantity: visible + reasoning,
            usd,
        };
    }

    let cache = prices.cache.as_ref();
    let read = usage.cache_read_input_tokens.unwrap_or(0) as f64;
    let write = usage.cache_write_input_tokens.unwrap_or(0) as f64;
    let base_fresh = match usage.non_cached_input_tokens {
        Some(non_cached) => non_cached as f64,
        None => (usage.input_tokens.unwrap_or(0) as f64) - read - write,
    };
    let fresh = (base_fresh - priced_elsewhere).max(0.0);

    let read_price = cache
        .and_then(|c| {
            c.read
                .or_else(|| c.explicit.as_deref().and_then(|e| e.read))
        })
        .or(prices.price);
    let write_price = cache.and_then(|c| {
        c.write
            .as_ref()
            .or_else(|| c.explicit.as_deref().and_then(|e| e.write.as_ref()))
    });
    let ttl = match facts.get("cacheTTL") {
        Some(CostValue::String(ttl)) => Some(ttl.as_str()),
        _ => None,
    };
    // Match the request's cache lifetime when listed; otherwise fall back to the first listed
    // lifetime. An empty TTL map resolves to `None` (0.0), not `prices.price`.
    let (write_rate, matched_ttl) = match write_price {
        Some(CacheWritePrice::ByTtl(by_ttl)) => {
            match ttl.and_then(|key| by_ttl.get(key).map(|&rate| (key, rate))) {
                Some((key, rate)) => (Some(rate), Some(key)),
                None => (by_ttl.values().next().copied(), None),
            }
        }
        Some(CacheWritePrice::Flat(rate)) => (Some(*rate), None),
        None => (prices.price, None),
    };
    let write_usd = match matched_ttl {
        Some(key) => at(write, write_rate, &[m, s, "cache", "write", key]),
        None => at(write, write_rate, &[m, s, "cache", "write"]),
    };
    let usd = at(fresh, prices.price, &[m, s, "price"])
        + at(read, read_price, &[m, s, "cache", "read"])
        + write_usd;
    Priced {
        side,
        unit,
        quantity: fresh + read + write,
        usd,
    }
}

fn quantity_of(usage: &Usage, modality: Modality, side: Side, unit: &str) -> f64 {
    match modality {
        Modality::Text => {
            if unit == "character" && side == Side::Input {
                usage
                    .experimental
                    .as_ref()
                    .and_then(|e| e.input_characters)
                    .unwrap_or(0) as f64
            } else {
                0.0
            }
        }
        Modality::Image => {
            let Some(meter) = usage.image.as_ref().and_then(|flow| side.meter(flow)) else {
                return 0.0;
            };
            match unit {
                "token" => meter.tokens.unwrap_or(0) as f64,
                "image" => meter.images.unwrap_or(0) as f64,
                "megapixel" => meter.megapixels.unwrap_or(0.0),
                _ => 0.0,
            }
        }
        Modality::Audio => {
            let Some(meter) = usage.audio.as_ref().and_then(|flow| side.meter(flow)) else {
                return 0.0;
            };
            match unit {
                "token" => meter.tokens.unwrap_or(0) as f64,
                "second" => meter.seconds.unwrap_or(0.0),
                "minute" => meter.seconds.unwrap_or(0.0) / 60.0,
                _ => 0.0,
            }
        }
        Modality::Video => {
            let Some(meter) = usage.video.as_ref().and_then(|flow| side.meter(flow)) else {
                return 0.0;
            };
            match unit {
                "token" => meter.tokens.unwrap_or(0) as f64,
                "second" => meter.seconds.unwrap_or(0.0),
                "minute" => meter.seconds.unwrap_or(0.0) / 60.0,
                _ => 0.0,
            }
        }
    }
}

struct ResolvedPrices {
    price: Option<f64>,
    cache: Option<CachePrice>,
    reasoning: Option<f64>,
}

// Matching overrides merge field by field, nested objects included, in order.
fn apply_overrides(source: &TokenPrice, facts: &CostFacts) -> ResolvedPrices {
    let base = ResolvedPrices {
        price: source.price,
        cache: source.cache.clone(),
        reasoning: source.reasoning,
    };
    source
        .overrides
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|item| matches_when(&item.when, facts) == Some(true))
        .fold(base, merge_override)
}

fn merge_override(mut base: ResolvedPrices, patch: &TokenPriceOverride) -> ResolvedPrices {
    if let Some(price) = patch.price {
        base.price = Some(price);
    }
    if let Some(reasoning) = patch.reasoning {
        base.reasoning = Some(reasoning);
    }
    if let Some(patch_cache) = &patch.cache {
        base.cache = Some(match base.cache {
            Some(existing) => merge_cache(existing, patch_cache),
            None => patch_cache.clone(),
        });
    }
    base
}

fn merge_cache(mut base: CachePrice, patch: &CachePrice) -> CachePrice {
    if let Some(read) = patch.read {
        base.read = Some(read);
    }
    if let Some(storage) = patch.storage {
        base.storage = Some(storage);
    }
    if let Some(patch_write) = &patch.write {
        base.write = Some(match (base.write, patch_write) {
            (Some(CacheWritePrice::ByTtl(mut left)), CacheWritePrice::ByTtl(right)) => {
                for (ttl, &rate) in right {
                    left.insert(ttl.clone(), rate);
                }
                CacheWritePrice::ByTtl(left)
            }
            (_, replacement) => replacement.clone(),
        });
    }
    if let Some(patch_explicit) = &patch.explicit {
        base.explicit = Some(Box::new(match base.explicit {
            Some(existing) => merge_cache(*existing, patch_explicit),
            None => (**patch_explicit).clone(),
        }));
    }
    base
}

fn resolve_unit_price(source: &UnitCost, facts: &CostFacts) -> Option<f64> {
    source
        .overrides
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|item| matches_when(&item.when, facts) == Some(true))
        .fold(source.price, |price, item| item.price.or(price))
}

// `Some(true)` or `Some(false)` when every key it names has a fact; `None` otherwise, which skips
// the rule. Deliberately does not short-circuit on `Some(false)`/`Some(true)` before checking
// remaining branches for missing facts.
fn matches_when(when: &CostWhen, facts: &CostFacts) -> Option<bool> {
    let all_ok = when
        .all
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .try_fold(true, |acc, item| {
            matches_when(item, facts).map(|v| acc && v)
        })?;
    let any_ok = match &when.any {
        Some(items) => items.iter().try_fold(false, |acc, item| {
            matches_when(item, facts).map(|v| acc || v)
        })?,
        None => true,
    };
    let not_ok = match &when.not {
        Some(inner) => !matches_when(inner, facts)?,
        None => true,
    };
    let conds_ok = when
        .conditions
        .iter()
        .try_fold(true, |acc, (key, condition)| {
            facts.get(key).map(|fact| acc && holds(condition, fact))
        })?;
    Some(all_ok && any_ok && not_ok && conds_ok)
}

fn holds(condition: &CostCondition, fact: &CostValue) -> bool {
    match condition {
        CostCondition::Equals(expected) => fact == expected,
        CostCondition::In(values) => values.iter().any(|value| same_value_zero(value, fact)),
        CostCondition::Gt(bound) => order(fact, bound) > 0.0,
        CostCondition::Gte(bound) => order(fact, bound) >= 0.0,
        CostCondition::Lt(bound) => order(fact, bound) < 0.0,
        CostCondition::Lte(bound) => order(fact, bound) <= 0.0,
        CostCondition::MinItems(_) => false,
    }
}

fn same_value_zero(left: &CostValue, right: &CostValue) -> bool {
    match (left, right) {
        (CostValue::Number(a), CostValue::Number(b)) => a == b || (a.is_nan() && b.is_nan()),
        _ => left == right,
    }
}

// Strings compare lexicographically by UTF-16 code unit, so ISO dates and "HH:MM" times work.
// Mixed types never match.
fn order(fact: &CostValue, bound: &CostBound) -> f64 {
    match (fact, bound) {
        (CostValue::Number(a), CostBound::Number(b)) => a - b,
        (CostValue::String(a), CostBound::String(b)) => {
            match a.encode_utf16().cmp(b.encode_utf16()) {
                Ordering::Less => -1.0,
                Ordering::Equal => 0.0,
                Ordering::Greater => 1.0,
            }
        }
        _ => f64::NAN,
    }
}

// A scalar scales every price; a map scales the ones its path names, a cache write by its first
// listed lifetime.
fn factor_at(factor: &CostFactor, path: &[&str]) -> f64 {
    let mut node = factor;
    for &key in path {
        match node {
            CostFactor::Scalar(value) => return *value,
            CostFactor::Map(map) => match map.get(key) {
                Some(next) => node = next,
                None => return 1.0,
            },
        }
    }
    match node {
        CostFactor::Scalar(value) => *value,
        CostFactor::Map(map) => match map.values().next() {
            Some(CostFactor::Scalar(first)) => *first,
            _ => 1.0,
        },
    }
}

/// Extract the service tier requested in a compiled JSON request body (`service_tier`, or `"fast"`
/// when `speed == "fast"`).
pub(crate) fn body_service_tier(body: &serde_json::Map<String, Value>) -> Option<&str> {
    if let Some(tier) = body.get("service_tier").and_then(Value::as_str) {
        return Some(tier);
    }
    (body.get("speed").and_then(Value::as_str) == Some("fast")).then_some("fast")
}

/// Build the [`CostFacts`] a finished call ran with from an already-extracted `service_tier`,
/// avoiding retaining or cloning the full compiled request body across a stream.
pub(crate) fn cost_facts_for_tier(
    usage: &Usage,
    service_tier: Option<&str>,
    now: SystemTime,
    cache_ttl: Option<&str>,
) -> CostFacts {
    let mut facts = CostFacts::new();
    if let Some(context) = usage.context_tokens.or(usage.input_tokens) {
        facts.insert("context".into(), CostValue::Number(context as f64));
    }
    if let Some(tier) = service_tier {
        facts.insert("serviceTier".into(), CostValue::String(tier.to_owned()));
    }
    if let Some(ttl) = cache_ttl {
        facts.insert("cacheTTL".into(), CostValue::String(ttl.to_owned()));
    }
    facts.insert("batch".into(), CostValue::Bool(false));

    let (date, weekday, hours) = format_utc_parts(now);
    facts.insert("date".into(), CostValue::String(date));
    facts.insert("utcDays".into(), CostValue::String(weekday.to_owned()));
    facts.insert("utcHours".into(), CostValue::String(hours));
    facts
}

/// Build the [`CostFacts`] a finished call ran with: its context size, UTC date/day/time, optional
/// cache TTL, and the service tier requested in `body`.
#[cfg(test)]
pub(crate) fn cost_facts(
    usage: &Usage,
    body: Option<&Value>,
    now: SystemTime,
    cache_ttl: Option<&str>,
) -> CostFacts {
    let tier = body.and_then(Value::as_object).and_then(body_service_tier);
    cost_facts_for_tier(usage, tier, now, cache_ttl)
}

// Howard Hinnant's civil-from-days algorithm, matching `Date.prototype.toISOString` and
// `getUTCDay` for standard 4-digit UTC years (including pre-epoch timestamps).
fn format_utc_parts(now: SystemTime) -> (String, &'static str, String) {
    const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
    let epoch_secs = match now.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(err) => {
            let d = err.duration();
            let secs = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            if d.subsec_nanos() > 0 {
                secs.saturating_neg().saturating_sub(1)
            } else {
                secs.saturating_neg()
            }
        }
    };
    let days = epoch_secs.div_euclid(86_400);
    let rem = epoch_secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    let weekday = WEEKDAYS[(days + 4).rem_euclid(7) as usize];

    (
        format!("{year:04}-{month:02}-{day:02}"),
        weekday,
        format!("{hour:02}:{minute:02}"),
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CostFixture {
        estimate: Vec<EstimateVector>,
        facts: Vec<FactsVector>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct EstimateVector {
        name: String,
        cost: ModelCost,
        usage: Usage,
        facts: CostFacts,
        expected_usd: f64,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FactsVector {
        name: String,
        usage: Usage,
        body: Option<Value>,
        now_epoch_ms: i64,
        #[serde(rename = "cacheTTL")]
        cache_ttl: Option<String>,
        expected: CostFacts,
    }

    fn system_time_from_epoch_ms(ms: i64) -> SystemTime {
        if ms >= 0 {
            UNIX_EPOCH + Duration::from_millis(ms as u64)
        } else {
            UNIX_EPOCH - Duration::from_millis(ms.unsigned_abs())
        }
    }

    #[test]
    fn cost_conformance_vectors() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ai/test/fixtures/conformance/cost.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let fixture: CostFixture = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        assert!(!fixture.estimate.is_empty(), "expected estimate vectors");
        assert!(!fixture.facts.is_empty(), "expected facts vectors");

        for case in fixture.estimate {
            let actual = estimate_cost(&case.cost, &case.usage, &case.facts);
            assert!(
                (actual - case.expected_usd).abs() < 0.5e-12,
                "estimate conformance case {:?} failed: got {actual:?}, expected {:?}",
                case.name,
                case.expected_usd
            );
        }

        for case in fixture.facts {
            let actual = cost_facts(
                &case.usage,
                case.body.as_ref(),
                system_time_from_epoch_ms(case.now_epoch_ms),
                case.cache_ttl.as_deref(),
            );
            assert_eq!(
                actual, case.expected,
                "facts conformance case {:?} failed",
                case.name
            );
        }
    }

    #[test]
    fn non_finite_condition_semantics_match_js() {
        assert!(!holds(
            &CostCondition::Equals(CostValue::Number(f64::NAN)),
            &CostValue::Number(f64::NAN),
        ));
        assert!(holds(
            &CostCondition::In(vec![CostValue::Number(f64::NAN)]),
            &CostValue::Number(f64::NAN),
        ));
        assert!(holds(
            &CostCondition::Equals(CostValue::Number(0.0)),
            &CostValue::Number(-0.0),
        ));
        // `Infinity - Infinity` is `NaN` in JS, so `gte` is `false`.
        assert!(!holds(
            &CostCondition::Gte(CostBound::Number(f64::INFINITY)),
            &CostValue::Number(f64::INFINITY),
        ));
    }

    #[cfg(all(feature = "catalog", feature = "anthropic"))]
    #[test]
    fn bundled_anthropic_catalog_preserves_ttl_order_and_overrides() {
        let model = crate::providers::anthropic::Anthropic::from_env()
            .api_key("test")
            .model("claude-haiku-5-5");
        let cost = model.cost().expect("claude-haiku-5-5 has bundled cost");
        let usage = Usage {
            input_tokens: Some(1_000_000),
            cache_write_input_tokens: Some(1_000_000),
            ..Usage::default()
        };
        // Without cacheTTL, picks the first-listed "5m" rate (not "1h").
        let base_facts = CostFacts::from([("context".into(), 50_000_u64.into())]);
        let usd_default = estimate_cost(cost, &usage, &base_facts);
        assert!((usd_default - 0.125).abs() < 1e-12, "got {usd_default}");

        let mut ttl_facts = base_facts;
        ttl_facts.insert("cacheTTL".into(), "1h".into());
        let usd_1h = estimate_cost(cost, &usage, &ttl_facts);
        assert!((usd_1h - 0.2).abs() < 1e-12, "got {usd_1h}");

        // Over 100k context triggers the override.
        let long_facts = CostFacts::from([("context".into(), 200_000_u64.into())]);
        let usd_long = estimate_cost(cost, &usage, &long_facts);
        assert!((usd_long - 0.625).abs() < 1e-12, "got {usd_long}");
    }
}
