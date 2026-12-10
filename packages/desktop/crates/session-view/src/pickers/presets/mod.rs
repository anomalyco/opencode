//! Experimental model preset menu with speeds and offers (`packages/app/src/providers/models/presets.ts`,
//! `speed.ts`, `preset-store.ts`, `preset-menu.tsx`, `opencode#69456`).

pub mod actions;
pub mod keys;
pub mod list;
pub mod state;
pub mod store;
pub mod tune;
pub mod view;

use std::borrow::Cow;
use std::collections::HashSet;

use opencode_kit::model::{Model, ModelPromotion};
use rune::Icon;

/// Presets a number key (`Mod+1..9` in the menu, `Alt+1..9` globally) can reach.
pub const PRESET_SLOTS: usize = 9;

/// Effort levels lowest first. A catalog's other variant names list after these, by name.
const EFFORT_ORDER: [&str; 8] = ["none", "thinking", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Bolt icon from `packages/ui/src/icons/catalog.ts` (`opencode#69456`).
pub static BOLT: Icon = Icon {
    name: "bolt",
    view: 16.0,
    body: r#"<path d="M9 1.5L3.5 9H7.5L7 14.5L12.5 7H8.5L9 1.5Z" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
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
    /// `None` is the model's Default effort.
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

/// The variant one step up or down the scale from `current`, staying put at either end.
/// `None` (Default) sits below all named variants.
pub fn step_effort(scale: &[String], variants: &[String], current: Option<&str>, delta: i32) -> Option<String> {
    let mut options: Vec<Option<&str>> = Vec::with_capacity(scale.len() + 1);
    options.push(None);
    for name in scale {
        if variants.iter().any(|v| v == name) {
            options.push(Some(name.as_str()));
        }
    }
    let idx = options.iter().position(|opt| *opt == current).unwrap_or(0) as i32;
    let next = (idx + delta).clamp(0, (options.len().saturating_sub(1)) as i32) as usize;
    options[next].map(str::to_owned)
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

/// `s.to_lowercase()`, borrowed when `s` is already lowercase ASCII (the common per-keystroke
/// case); any uppercase or non-ASCII text takes the full Unicode `to_lowercase`.
fn lowercase_cow(s: &str) -> Cow<'_, str> {
    if s.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(s.to_lowercase())
    }
}

/// Splits a search query into an offer filter ("free" or any deal), if present, and remaining text.
pub fn offer_query(query: &str) -> (Option<OfferFilter>, String) {
    let lowered = lowercase_cow(query.trim());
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
    let lowered = lowercase_cow(query.trim());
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

/// Moves preset from `from` to `to`, keeping order of all other items intact.
pub fn move_preset(presets: &[Preset], from: usize, to: usize) -> Vec<Preset> {
    let mut out = presets.to_vec();
    if from == to || from >= out.len() || to >= out.len() {
        return out;
    }
    let item = out.remove(from);
    out.insert(to, item);
    out
}

fn comparable(value: &str) -> String {
    let tail = value.rsplit('/').next().unwrap_or(value);
    tail.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// The same model as each connected provider serves it, `model` included, in catalog order.
pub fn same_models<'a>(model: &'a Model, catalog: &[&'a Model]) -> Vec<&'a Model> {
    let id = comparable(model.id());
    let name = comparable(&model.name);
    catalog
        .iter()
        .copied()
        .filter(|item| {
            item.key == model.key
                || comparable(item.id()) == id
                || (!name.is_empty() && comparable(&item.name) == name)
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

/// Account grouping key (`accountOf` in `presets.ts`): `"go"`, `"console"`, `"free"`, or provider id.
pub fn account_of(provider_id: &str, integration_id: Option<&str>, free: bool) -> String {
    match payer_of(provider_id, integration_id, free) {
        Payer::Go => "go".to_owned(),
        Payer::Console => "console".to_owned(),
        Payer::Free => "free".to_owned(),
        Payer::Plan | Payer::Key => provider_id.to_owned(),
    }
}

/// Console workspace providers are named `"Workspace / Provider"`; return the trailing provider name.
pub fn provider_display_name(group: &str, integration_id: Option<&str>) -> String {
    if integration_id == Some("opencode") {
        group.rsplit(" / ").next().unwrap_or(group).to_owned()
    } else {
        group.to_owned()
    }
}

/// Display label for the account group heading (`accountName` in `preset-menu.tsx`).
pub fn account_name(provider_id: &str, group: &str, integration_id: Option<&str>, free: bool) -> String {
    match account_of(provider_id, integration_id, free).as_str() {
        "console" => opencode_i18n::t!("model.presets.account.console").to_owned(),
        "free" => opencode_i18n::t!("model.presets.account.free").to_owned(),
        _ => provider_display_name(group, integration_id),
    }
}

/// The icon ID of whoever makes a model, by the start of its family or ID (`makerOf` in `presets.ts`).
pub fn maker_of(id: &str, family: Option<&str>) -> Option<&'static str> {
    let tail = id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
    let fam = family.map(str::to_ascii_lowercase);
    let names = [fam.as_deref(), Some(tail.as_str())];
    for name in names.into_iter().flatten() {
        if name.starts_with("claude") {
            return Some("anthropic");
        }
        if name.starts_with("gpt")
            || name.starts_with("codex")
            || name.starts_with("chatgpt")
            || matches_o_series(name)
        {
            return Some("openai");
        }
        if name.starts_with("gemini") || name.starts_with("gemma") {
            return Some("google");
        }
        if name.starts_with("grok") {
            return Some("xai");
        }
        if name.starts_with("deepseek") {
            return Some("deepseek");
        }
        if name.starts_with("kimi") || name.starts_with("moonshot") {
            return Some("moonshotai");
        }
        if name.starts_with("glm") {
            return Some("zhipuai");
        }
        if name.starts_with("qwen") || name.starts_with("qwq") {
            return Some("alibaba");
        }
        if ["mistral", "codestral", "devstral", "magistral", "ministral", "pixtral"]
            .iter()
            .any(|p| name.starts_with(p))
        {
            return Some("mistral");
        }
        if name.starts_with("llama") {
            return Some("meta");
        }
        if name.starts_with("minimax") {
            return Some("minimax");
        }
        if name.starts_with("nova") {
            return Some("nova");
        }
        if name.starts_with("command") {
            return Some("cohere");
        }
        if name.starts_with("sonar") {
            return Some("perplexity");
        }
    }
    None
}

fn matches_o_series(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'o' || !matches!(bytes[1], b'1' | b'3' | b'4') {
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

/// Formats an offer pill label (`offerLabel` in `preset-menu.tsx`).
pub fn offer_label(offer: &Offer) -> String {
    let date = offer.until.as_deref().and_then(format_until_date);
    let percent = (offer.off * 100.0).round() as i64;
    if offer.free {
        match date {
            Some(date) => opencode_i18n::t!("model.presets.offer.freeUntil", date = date),
            None => opencode_i18n::t!("model.presets.offer.free").to_owned(),
        }
    } else {
        match date {
            Some(date) => opencode_i18n::t!("model.presets.offer.offUntil", percent = percent, date = date),
            None => opencode_i18n::t!("model.presets.offer.off", percent = percent),
        }
    }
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
pub fn short_effort_label(level: Option<&str>, crowded: bool) -> String {
    match level {
        None => opencode_i18n::t!("common.default").to_owned(),
        Some(name) if crowded => match name {
            "minimal" => "Min".to_owned(),
            "medium" => "Med".to_owned(),
            "xhigh" => "Xhigh".to_owned(),
            other => opencode_kit::model::effort_label(other),
        },
        Some(name) => opencode_kit::model::effort_label(name),
    }
}

