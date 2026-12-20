//! Model preset menu with speeds and offers (`packages/app/src/providers/models/presets.ts`,
//! `speed.ts`, `preset-store.ts`, `preset-menu.tsx`, `opencode#69456`).

pub mod actions;
pub mod details;
mod free;
pub mod keys;
pub mod list;
mod reorder;
mod slider;
pub mod state;
pub mod store;
pub mod tune;
pub mod view;

use std::collections::HashSet;

use opencode_kit::model::{Model, ModelPromotion};
use opencode_search::case_fold::lower_query;
use rune::Icon;

/// Presets a number key (`Mod+1..9` in the menu, `Alt+1..9` globally) can reach.
pub const PRESET_SLOTS: usize = 9;

/// Effort levels lowest first. A catalog's other variant names list after these, by name.
const EFFORT_ORDER: [&str; 10] = ["off", "none", "thinking", "minimal", "low", "medium", "high", "xhigh", "max", "persistent"];

/// Rune's Inline speed mark. Keep the same solid silhouette even when the toggle is off.
pub static BOLT: Icon = Icon {
    name: "preset-bolt-filled",
    view: 11.0,
    body: r#"<path d="M6.4 .4 1 6.6Q.7 7 1.3 7H4L3.2 10.6Q3.1 11 3.6 10.7L9.8 4.3Q10.1 3.9 9.5 3.9H6.2L6.9 .6Q7 .1 6.4 .4Z" fill="currentColor" stroke="none"/>"#,
};

/// Outline star icon from `packages/ui/src/icons/catalog.ts` (`opencode#69456`).
pub static STAR: Icon = Icon {
    name: "star",
    view: 16.0,
    body: r#"<path d="M8 1.75L9.9 5.64L14.18 6.26L11.09 9.27L11.82 13.52L8 11.51L4.18 13.52L4.91 9.27L1.82 6.26L6.1 5.64L8 1.75Z" stroke="currentColor" stroke-linejoin="round"/>"#,
};

/// Filled star icon from `packages/ui/src/icons/catalog.ts` (`opencode#69456`).
pub static STAR_FILLED: Icon = Icon {
    name: "star-filled",
    view: 16.0,
    body: r#"<path d="M8 1.75L9.9 5.64L14.18 6.26L11.09 9.27L11.82 13.52L8 11.51L4.18 13.52L4.91 9.27L1.82 6.26L6.1 5.64L8 1.75Z" fill="currentColor" stroke="currentColor" stroke-linejoin="round"/>"#,
};

/// Clock icon from `packages/ui/src/icons/catalog.ts` (`opencode#66393`).
pub static CLOCK: Icon = Icon {
    name: "clock",
    view: 16.0,
    body: r#"<path d="M14.5 8C14.5 11.5899 11.5899 14.5 8 14.5C4.41015 14.5 1.5 11.5899 1.5 8C1.5 4.41015 4.41015 1.5 8 1.5C11.5899 1.5 14.5 4.41015 14.5 8Z" stroke="currentColor"/><path d="M8 4.5V8L10.5 9.75" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// A model with the effort and speed to run it at: one row of the preset menu, switched to in one action.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Preset {
    pub provider_id: String,
    /// The model at its standard speed.
    pub model_id: String,
    /// Unset if there is no known starting level or an older preset left it implicit.
    pub variant: Option<String>,
    /// `None` is the model's standard speed.
    pub speed: Option<String>,
}

impl Preset {
    pub fn key(&self) -> String {
        format!("{}:{}", self.provider_id, self.model_id)
    }

    pub fn same_model(&self, other: &Self) -> bool {
        self.provider_id == other.provider_id && self.model_id == other.model_id
    }
}

/// A speed a model can run at, with its price as a multiple of the standard speed's when known.
#[derive(Clone, Debug, PartialEq)]
pub struct Speed {
    pub id: String,
    pub faster: bool,
    pub factor: Option<f64>,
    pub promotion: Option<ModelPromotion>,
}

/// What a model is on offer at: free, or a share of its price off, until a day when that ends.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub free: bool,
    pub off: f64,
    pub until: Option<String>,
}

/// Offer search filter kind (`offerQuery`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfferFilter {
    Free,
    /// A price cut that ends: not the models that are free for good (Rune's own).
    Discount,
    Any,
}

/// Who pays for a model (`Payer` in `presets.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Payer {
    Go,
    Console,
    Free,
    Plan,
    Key,
}

pub fn same_preset(a: Option<&Preset>, b: Option<&Preset>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a == b)
}

/// Every variant offered, once each, lowest first.
pub fn effort_scale<'a>(variants: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let names: HashSet<&str> = variants.into_iter().collect();
    let mut out: Vec<String> = EFFORT_ORDER
        .iter()
        .filter(|name| names.contains(**name))
        .map(|name| (*name).to_owned())
        .collect();
    let mut rest: Vec<&str> = names
        .into_iter()
        .filter(|name| !EFFORT_ORDER.contains(name))
        .collect();
    rest.sort_unstable();
    out.reserve(rest.len());
    out.extend(rest.into_iter().map(str::to_owned));
    out
}

/// Step between advertised levels, stopping at either end. A model with no known
/// starting level enters the scale from the end indicated by the first arrow.
pub fn step_effort(scale: &[String], current: Option<&str>, delta: i32) -> Option<String> {
    let last = scale.len().checked_sub(1)?;
    let next = match scale.iter().position(|v| Some(v.as_str()) == current) {
        Some(i) => i.saturating_add_signed(delta as isize).min(last),
        None if delta < 0 => last,
        None => 0,
    };
    Some(scale[next].clone())
}

/// A model's speeds in order: the slower ones, its standard speed (`None`), then the faster ones.
pub fn ordered_speeds(speeds: &[Speed]) -> Vec<Option<String>> {
    let mut out = Vec::with_capacity(speeds.len() + 1);
    for s in speeds {
        if !s.faster {
            out.push(Some(s.id.clone()));
        }
    }
    out.push(None);
    for s in speeds {
        if s.faster {
            out.push(Some(s.id.clone()));
        }
    }
    out
}


/// A model's offer: free for good (OpenCode's free models), or a promotion listed for it.
pub fn offer_of(free: bool, promotion: Option<&ModelPromotion>) -> Option<Offer> {
    if let Some(promo) = promotion
        && promo.factor < 1.0
    {
        return Some(Offer {
            free: promo.factor == 0.0,
            off: 1.0 - promo.factor,
            until: Some(promo.until.clone()),
        });
    }
    if free {
        return Some(Offer { free: true, off: 1.0, until: None });
    }
    None
}

fn join_words<'a>(words: impl Iterator<Item = &'a str>, cap: usize) -> String {
    let mut out = String::with_capacity(cap);
    for w in words {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

/// Splits a search query into an offer filter ("free" or any deal), if present, and remaining text.
pub fn offer_query(query: &str) -> (Option<OfferFilter>, String) {
    let lowered = lower_query(query.trim());
    let offer_of_word = |w: &str| match w {
        "free" => Some(OfferFilter::Free),
        "deal" | "deals" | "offer" | "offers" | "sale" | "promo" => Some(OfferFilter::Any),
        // "discount", "discounts", "discounted" list what is discounted, as "free" lists what is
        // free. Desktop takes the bare word alone, as any offer, so it listed the free models too
        // and the other words found nothing (Rune's own).
        _ if w.starts_with("discount") => Some(OfferFilter::Discount),
        _ => None,
    };
    let found = lowered.split_whitespace().find_map(|w| offer_of_word(w).map(|f| (w, f)));
    match found {
        Some((word, filter)) => (
            Some(filter),
            join_words(
                lowered.split_whitespace().filter(|&w| w != word),
                lowered.len().saturating_sub(word.len()),
            ),
        ),
        None => (None, join_words(lowered.split_whitespace(), lowered.len())),
    }
}

/// Splits a search query into preferred speed IDs, if a speed word is present, and remaining text.
pub fn speed_query(query: &str) -> (Option<&'static [&'static str]>, String) {
    const SPEED_WORDS: &[(&str, &[&str])] = &[
        ("fast", &["fast", "priority"]),
        ("priority", &["priority", "fast"]),
        ("ultrafast", &["ultrafast"]),
        ("ultra", &["ultrafast"]),
        ("flex", &["flex"]),
        ("standby", &["standby"]),
    ];
    let lowered = lower_query(query.trim());
    let normalized = collapse_ultra_fast(&lowered);
    let match_word = |item: &str| -> Option<&'static [&'static str]> {
        SPEED_WORDS
            .iter()
            .find(|(key, _)| *key == item || (item.len() >= 3 && key.starts_with(item)))
            .map(|(_, ids)| *ids)
    };
    if let Some((word, speeds)) = normalized.split_whitespace().find_map(|w| match_word(w).map(|ids| (w, ids))) {
        let text = join_words(
            normalized.split_whitespace().filter(|&w| w != word),
            normalized.len().saturating_sub(word.len()),
        );
        return (Some(speeds), text);
    }
    (None, normalized)
}

/// Collapses `"ultra fast"` / `"ultra-fast"` / `"ultra-f"` prefixes to `"ultrafast"`.
fn collapse_ultra_fast(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut iter = input.split_whitespace().peekable();
    while let Some(tok) = iter.next() {
        let piece = if tok == "ultra"
            && iter
                .peek()
                .is_some_and(|&next| matches!(next, "f" | "fa" | "fas" | "fast"))
        {
            iter.next();
            "ultrafast"
        } else if let Some(rest) = tok.strip_prefix("ultra-")
            && matches!(rest, "f" | "fa" | "fas" | "fast")
        {
            "ultrafast"
        } else {
            tok
        };
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(piece);
    }
    out
}

/// The speed a search for `speeds` turns on for a model, if the model has one of them.
pub fn speed_for(speeds: &[&str], offered: &[Speed]) -> Option<String> {
    speeds
        .iter()
        .find(|id| offered.iter().any(|speed| speed.id == **id))
        .map(|id| (*id).to_owned())
}

/// The speed one press of the speed toggle turns on: the cheapest faster one, else the only one.
pub fn toggle_speed(offered: &[Speed]) -> Option<String> {
    offered
        .iter()
        .filter(|s| s.faster)
        .min_by(|a, b| {
            let fa = a.factor.unwrap_or(2.0);
            let fb = b.factor.unwrap_or(2.0);
            fa.partial_cmp(&fb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .or_else(|| offered.first())
        .map(|s| s.id.clone())
}

/// How many bolts mark a speed: 2 for the fastest of several faster speeds, 1 for another faster one, 0 for slower.
pub fn bolts_of(speed: &str, offered: &[Speed]) -> u8 {
    let mut has_speed = false;
    let mut faster_count = 0usize;
    let mut cheapest: Option<&Speed> = None;
    for s in offered.iter().filter(|s| s.faster) {
        if s.id == speed {
            has_speed = true;
        }
        faster_count += 1;
        let replace = cheapest.is_none_or(|cur| {
            let cur_f = cur.factor.unwrap_or(2.0);
            let new_f = s.factor.unwrap_or(2.0);
            cur_f.partial_cmp(&new_f) == Some(std::cmp::Ordering::Greater)
        });
        if replace {
            cheapest = Some(s);
        }
    }
    if !has_speed {
        return 0;
    }
    if faster_count > 1 && cheapest.is_none_or(|s| s.id != speed) {
        2
    } else {
        1
    }
}

fn comparable_bytes(value: &str) -> impl Iterator<Item = u8> + '_ {
    let tail = value.rsplit('/').next().unwrap_or(value);
    tail.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase())
}

fn same_comparable(a: &str, b: &str) -> bool {
    comparable_bytes(a).eq(comparable_bytes(b))
}

/// The same model as each connected provider serves it, `model` included, in catalog order.
pub fn same_models<'a>(model: &'a Model, catalog: &[&'a Model]) -> Vec<&'a Model> {
    let has_name = comparable_bytes(&model.name).next().is_some();
    catalog
        .iter()
        .copied()
        .filter(|item| {
            item.key == model.key
                || same_comparable(item.id(), model.id())
                || (has_name && same_comparable(&item.name, &model.name))
        })
        .collect()
}

/// Who pays for a model (`payerOf` in `presets.ts`).
pub fn payer_of(provider_id: &str, integration_id: Option<&str>, free: bool) -> Payer {
    if provider_id == "opencode-go" {
        return Payer::Go;
    }
    if free {
        return Payer::Free;
    }
    if integration_id == Some("opencode") {
        return Payer::Console;
    }
    if provider_id == "claude-agent"
        || provider_id.starts_with("github-copilot")
        || provider_id.ends_with("-plan")
    {
        return Payer::Plan;
    }
    Payer::Key
}

/// Borrowed account grouping key (`accountOf` in `presets.ts`): `"go"`, `"console"`, `"free"`, or provider id.
pub(crate) fn account_of_str<'a>(
    provider_id: &'a str,
    integration_id: Option<&str>,
    free: bool,
) -> &'a str {
    match payer_of(provider_id, integration_id, free) {
        Payer::Go => "go",
        Payer::Console => "console",
        Payer::Free => "free",
        Payer::Plan | Payer::Key => provider_id,
    }
}

/// Account grouping key (`accountOf` in `presets.ts`): `"go"`, `"console"`, `"free"`, or provider id.
pub fn account_of(provider_id: &str, integration_id: Option<&str>, free: bool) -> String {
    account_of_str(provider_id, integration_id, free).to_owned()
}

/// Console workspace providers are named `"Workspace / Provider"`; return the trailing provider name.
pub fn provider_display_name<'a>(group: &'a str, integration_id: Option<&str>) -> &'a str {
    if integration_id == Some("opencode") {
        group.rsplit(" / ").next().unwrap_or(group)
    } else {
        group
    }
}

/// Display label for the account group heading (`accountName` in `preset-menu.tsx`).
pub fn account_name(provider_id: &str, group: &str, integration_id: Option<&str>, free: bool) -> String {
    match account_of_str(provider_id, integration_id, free) {
        "console" => opencode_i18n::t!("model.presets.account.console").to_owned(),
        "free" => opencode_i18n::t!("model.presets.account.free").to_owned(),
        _ => provider_display_name(group, integration_id).to_owned(),
    }
}

fn starts_with_ascii_ci(s: &str, prefix: &str) -> bool {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// The icon ID of whoever makes a model, by the start of its family or ID (`makerOf` in `presets.ts`).
pub fn maker_of(id: &str, family: Option<&str>) -> Option<&'static str> {
    let tail = id.rsplit('/').next().unwrap_or(id);
    for name in [family, Some(tail)].into_iter().flatten() {
        let has = |prefix: &str| starts_with_ascii_ci(name, prefix);
        if has("claude") {
            return Some("anthropic");
        }
        if has("gpt") || has("codex") || has("chatgpt") || matches_o_series(name) {
            return Some("openai");
        }
        if has("gemini") || has("gemma") {
            return Some("google");
        }
        if has("grok") {
            return Some("xai");
        }
        if has("deepseek") {
            return Some("deepseek");
        }
        if has("kimi") || has("moonshot") {
            return Some("moonshotai");
        }
        if has("glm") {
            return Some("zhipuai");
        }
        if has("qwen") || has("qwq") {
            return Some("alibaba");
        }
        if ["mistral", "codestral", "devstral", "magistral", "ministral", "pixtral"]
            .iter()
            .any(|p| has(p))
        {
            return Some("mistral");
        }
        if has("llama") || has("muse") {
            return Some("meta");
        }
        if has("mimo") {
            return Some("xiaomi");
        }
        if has("nemotron") {
            return Some("nvidia");
        }
        if has("longcat") {
            return Some("meituan");
        }
        if has("inkling") {
            return Some("thinkingmachines");
        }
        if has("beam") {
            return Some("reflection");
        }
        if versioned(name, "step") {
            return Some("stepfun");
        }
        if versioned(name, "hy") {
            return Some("tencent");
        }
        if has("minimax") {
            return Some("minimax");
        }
        if has("nova") {
            return Some("nova");
        }
        if has("command") {
            return Some("cohere");
        }
        if has("sonar") {
            return Some("perplexity");
        }
    }
    None
}

/// `name` is `prefix` followed by a version (a digit, or a separator then a digit), as
/// `step-3.5` or `hy3`, so short names don't catch words like `stepwise`.
fn versioned(name: &str, prefix: &str) -> bool {
    if !starts_with_ascii_ci(name, prefix) {
        return false;
    }
    let rest = &name.as_bytes()[prefix.len()..];
    let rest = match rest.first() {
        Some(b'-' | b'_' | b' ' | b'.') => &rest[1..],
        _ => rest,
    };
    rest.first().is_some_and(u8::is_ascii_digit)
}

fn matches_o_series(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2
        || !bytes[0].eq_ignore_ascii_case(&b'o')
        || !matches!(bytes[1], b'1' | b'3' | b'4')
    {
        return false;
    }
    bytes.get(2).is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

/// Localized display name for a speed (`useSpeedName` in `preset-menu.tsx`).
pub fn speed_name(speed: Option<&str>) -> String {
    match speed {
        None => opencode_i18n::t!("model.speed.standard").to_owned(),
        Some("fast") => opencode_i18n::t!("model.speed.fast").to_owned(),
        Some("priority") => opencode_i18n::t!("model.speed.priority").to_owned(),
        Some("ultrafast") => opencode_i18n::t!("model.speed.ultrafast").to_owned(),
        Some("flex") => opencode_i18n::t!("model.speed.flex").to_owned(),
        Some("standby") => opencode_i18n::t!("model.speed.standby").to_owned(),
        Some(other) => opencode_kit::model::capitalize(other),
    }
}

/// Short description shown in the speed submenu (`speedDescription` in `preset-menu.tsx`).
pub fn speed_description(speed: Option<&str>, offered: &[Speed]) -> &'static str {
    let Some(speed) = speed else {
        return opencode_i18n::t!("model.speed.normal");
    };
    match bolts_of(speed, offered) {
        0 => opencode_i18n::t!("model.speed.slower"),
        1 => opencode_i18n::t!("model.speed.faster"),
        _ => opencode_i18n::t!("model.speed.fastest"),
    }
}

/// Formats a speed's price multiplier (`formatFactor` in `preset-menu.tsx`).
pub fn format_factor(factor: f64) -> String {
    if (factor - 0.5).abs() < 1e-9 {
        return "½×".to_owned();
    }
    let rounded = (factor * 10.0).round() / 10.0;
    if (rounded - rounded.trunc()).abs() < 1e-9 {
        format!("{}×", rounded as i64)
    } else {
        format!("{rounded:.1}×")
    }
}

/// The short offer stays beside the provider in the model list.
pub(super) fn short_offer_label(offer: &Offer) -> String {
    if offer.free {
        opencode_i18n::t!("model.presets.offer.free").to_owned()
    } else {
        let percent = (offer.off * 100.0).round() as i64;
        opencode_i18n::t!("model.presets.offer.off", percent = percent)
    }
}

/// Keep the end date available on hover without repeating permanent offers.
pub(super) fn dated_offer_label(offer: &Offer) -> Option<String> {
    let date = format_until_date(offer.until.as_deref()?)?;
    Some(if offer.free {
        opencode_i18n::t!("model.presets.offer.freeUntil", date = date)
    } else {
        let percent = (offer.off * 100.0).round() as i64;
        opencode_i18n::t!("model.presets.offer.offUntil", percent = percent, date = date)
    })
}

/// The speed menu has room for the full price and date.
pub fn offer_label(offer: &Offer) -> String {
    dated_offer_label(offer).unwrap_or_else(|| short_offer_label(offer))
}

fn format_until_date(until: &str) -> Option<String> {
    let mut parts = until.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let moment = opencode_i18n::date::Moment { year, month, day, hour: 0, minute: 0, offset: 0 };
    Some(opencode_i18n::date::format(opencode_i18n::date::Style::MonthDay, moment))
}

/// Effort label in the segmented bar, shortening crowded names (`SHORT_EFFORTS`).
pub fn short_effort_label(level: &str, crowded: bool) -> String {
    match level {
        "minimal" if crowded => "Min".to_owned(),
        "medium" if crowded => "Med".to_owned(),
        "xhigh" if crowded => "Xhigh".to_owned(),
        other => opencode_kit::model::effort_label(other),
    }
}

