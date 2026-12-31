//! OpenCode Console's Go refusal metadata (`packages/schema/src/go-refusal.ts`), decoded leniently
//! from a provider error's response body (`StepError.body`).
//!
//! Any provider can send an error body, so only HTTPS actions pointing at `opencode.ai` (or a
//! subdomain of `opencode.ai`) without embedded credentials are accepted.

use std::fmt::Write as _;

use serde_json::Value;

/// The next step OpenCode Console offers on a Go refusal; clients label it by kind and open its URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoActionKind {
    Renew,
    Pay,
    UpdatePayment,
    Resume,
    ExtraUsage,
    Upgrade,
    AddBalance,
}

impl GoActionKind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "renew" => Some(Self::Renew),
            "pay" => Some(Self::Pay),
            "update_payment" => Some(Self::UpdatePayment),
            "resume" => Some(Self::Resume),
            "extra_usage" => Some(Self::ExtraUsage),
            "upgrade" => Some(Self::Upgrade),
            "add_balance" => Some(Self::AddBalance),
            _ => None,
        }
    }
}

/// A validated Console action offered in a Go refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoAction {
    pub kind: GoActionKind,
    pub url: String,
}

/// What an empty-balance refusal (402) needed balance for: Go's Use balance fallback, or OpenCode
/// API billing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoFundingSource {
    GoBalance,
    Balance,
}

impl GoFundingSource {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "go_balance" => Some(Self::GoBalance),
            "balance" => Some(Self::Balance),
            _ => None,
        }
    }
}

/// Why a Go subscription refused: `None` without one, otherwise the access phase that refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoReason {
    None,
    Upcoming,
    Lapsed,
    Paused,
    Ended,
}

impl GoReason {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "upcoming" => Some(Self::Upcoming),
            "lapsed" => Some(Self::Lapsed),
            "paused" => Some(Self::Paused),
            "ended" => Some(Self::Ended),
            _ => None,
        }
    }
}

/// A recognized Go usage-limit window (`5 hour`, `weekly`, `monthly`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoWindow {
    FiveHour,
    Weekly,
    Monthly,
}

impl GoWindow {
    pub fn from_limit_name(name: &str) -> Option<Self> {
        match name {
            "5 hour" => Some(Self::FiveHour),
            "weekly" => Some(Self::Weekly),
            "monthly" => Some(Self::Monthly),
            _ => None,
        }
    }
}

/// The plan a Go refusal's `product` names (`GoRefusal.planName`,
/// `packages/schema/src/go-refusal.ts`): `Go`, `Go Plus`, or `Go Teams`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GoProduct {
    #[default]
    Go,
    GoPlus,
    GoTeams,
}

impl GoProduct {
    /// Parses a refusal's `product` field (`"go-plus"`, `"go-teams"`, or default `Go`).
    pub fn from_product(product: Option<&str>) -> Self {
        match product {
            Some("go-teams") => Self::GoTeams,
            Some("go-plus") => Self::GoPlus,
            _ => Self::Go,
        }
    }

    /// Short plan name as notices and action buttons say it: `"Go"`, `"Go Plus"`, or `"Go Teams"`.
    pub fn plan_name(self) -> &'static str {
        match self {
            Self::Go => "Go",
            Self::GoPlus => "Go Plus",
            Self::GoTeams => "Go Teams",
        }
    }

    /// Full plan name prefixed with `OpenCode`: `"OpenCode Go"`, `"OpenCode Go Plus"`, or
    /// `"OpenCode Go Teams"`.
    pub fn opencode_name(self) -> &'static str {
        match self {
            Self::Go => "OpenCode Go",
            Self::GoPlus => "OpenCode Go Plus",
            Self::GoTeams => "OpenCode Go Teams",
        }
    }
}

/// Decoded `metadata` from OpenCode Console's Go refusal envelope.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoRefusal {
    pub workspace: Option<String>,
    pub reason: Option<GoReason>,
    pub resumes_at: Option<i64>,
    pub limit_name: Option<String>,
    pub product: Option<String>,
    pub source: Option<GoFundingSource>,
    pub action: Option<GoAction>,
    pub secondary: Option<GoAction>,
}

/// Decodes OpenCode Console's Go refusal `metadata` from a provider error response body, dropping
/// unknown or malformed individual fields while keeping the rest (`GoRefusal.decode`,
/// `packages/schema/src/go-refusal.ts:48-61`).
pub fn decode_go_refusal(body: Option<&str>) -> Option<GoRefusal> {
    let parsed = parse_metadata_envelope(body?, false)?;
    let meta = parsed.get("metadata")?.as_object()?;
    let str_field = |key: &str| meta.get(key).and_then(Value::as_str);
    let workspace = str_field("workspace").filter(|w| is_valid_workspace(w)).map(str::to_owned);
    let reason = str_field("reason").and_then(GoReason::parse);
    let resumes_at = str_field("resumesAt").and_then(parse_iso_ms);
    let limit_name = str_field("limitName").map(str::to_owned);
    let product = str_field("product").map(str::to_owned);
    let source = str_field("source").and_then(GoFundingSource::parse);
    let action = meta.get("action").and_then(console_action);
    let secondary = meta.get("secondary").and_then(console_action);
    Some(GoRefusal { workspace, reason, resumes_at, limit_name, product, source, action, secondary })
}

/// Returns whether raw refusal `metadata` carried an `action` or `secondary` field (even one
/// whose kind is unknown to this client), so owners are not shown an "owner or admin" notice when
/// Console actually offered a step.
pub fn has_raw_go_action(body: Option<&str>) -> bool {
    let Some(parsed) = body.and_then(|raw| parse_metadata_envelope(raw, true)) else {
        return false;
    };
    let Some(meta) = parsed.get("metadata").and_then(Value::as_object) else {
        return false;
    };
    meta.get("action").is_some_and(|v| !v.is_null())
        || meta.get("secondary").is_some_and(|v| !v.is_null())
}

/// Legacy Go usage-limit metadata (`decodeGoLimitBody` in
/// `packages/app/src/session/composer/go-limit-tray.tsx:16-23`), used as a fallback when no
/// structured refusal notice applies.
pub fn decode_go_limit_legacy(body: Option<&str>) -> Option<(Option<String>, Option<String>)> {
    let parsed = parse_metadata_envelope(body?, false)?;
    let meta = parsed.get("metadata")?.as_object()?;
    let workspace = match meta.get("workspace") {
        None => None,
        Some(v) => Some(v.as_str()?.to_owned()),
    };
    let limit_name = match meta.get("limitName") {
        None => None,
        Some(v) => Some(v.as_str()?.to_owned()),
    };
    Some((workspace, limit_name))
}

/// Legacy Use balance link (`go-limit-tray.tsx:60`): falls back to `https://opencode.ai/console`
/// when the refusal names no workspace.
pub fn legacy_go_link(workspace: Option<&str>) -> String {
    const UTM: &str = "?utm_source=opencode-desktop&utm_medium=app&utm_campaign=go-limit";
    match workspace.filter(|w| !w.is_empty()) {
        Some(w) => format!("https://opencode.ai/console/{}/go{UTM}", encode_uri_component(w)),
        None => format!("https://opencode.ai/console{UTM}"),
    }
}

/// Parses `raw` as JSON only when it can be a top-level object carrying `"metadata"` (and, when
/// `require_action` is true, `"action"` or `"secondary"`).
///
/// Any body containing `\` falls through to `serde_json`, covering both RFC 8259 `\uXXXX`-escaped
/// keys and escaped quotes inside `serde_json`'s `raw_value` sentinel object.
fn parse_metadata_envelope(raw: &str, require_action: bool) -> Option<Value> {
    let trimmed = raw.trim_ascii();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let has_keys = trimmed.contains("\"metadata\"")
        && (!require_action || trimmed.contains("\"action\"") || trimmed.contains("\"secondary\""));
    if !has_keys && !trimmed.contains('\\') {
        return None;
    }
    // Parse the original slice so ASCII form feed (`\x0c`) stays rejected per RFC 8259.
    serde_json::from_str(raw).ok()
}

/// Matches `/^(?:org|wrk)_[\w-]+$/` (`packages/schema/src/go-refusal.ts:56`).
fn is_valid_workspace(w: &str) -> bool {
    let Some(rest) = w.strip_prefix("org_").or_else(|| w.strip_prefix("wrk_")) else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Accepts only an HTTPS URL to `opencode.ai` or `*.opencode.ai` with no username/password
/// (`consoleAction`, `packages/schema/src/go-refusal.ts:64-70`).
fn console_action(v: &Value) -> Option<GoAction> {
    let obj = v.as_object()?;
    let kind = obj.get("kind").and_then(Value::as_str).and_then(GoActionKind::parse)?;
    let raw_url = obj.get("url").and_then(Value::as_str)?;
    let url = sanitize_console_https_url(raw_url)?;
    Some(GoAction { kind, url })
}

/// Intentionally stricter than WHATWG `URL.parse` (rejects schemeless `https:host`, `_` in
/// host labels, interior spaces, and port `0`): all differences err on the safe side while
/// matching Console's `https://opencode.ai/...` and `https://*.opencode.ai/...` links.
fn sanitize_console_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }
    let rest = trimmed.get(..8).filter(|s| s.eq_ignore_ascii_case("https://")).map(|_| &trimmed[8..])?;
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    let tail = &rest[auth_end..];
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return None;
    }
    let (host_raw, port_raw) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let port = match port_raw {
        None | Some("") => None,
        Some(p) => {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let num: u16 = p.parse().ok()?;
            if num == 0 {
                return None;
            }
            (num != 443).then_some(num)
        }
    };
    let host = host_raw.to_ascii_lowercase();
    if !is_opencode_host(&host) {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len() + 1);
    out.push_str("https://");
    out.push_str(&host);
    if let Some(p) = port {
        out.push(':');
        write!(out, "{p}").ok();
    }
    if tail.is_empty() || tail.starts_with('?') || tail.starts_with('#') {
        out.push('/');
    }
    out.push_str(tail);
    Some(out)
}

fn is_opencode_host(host: &str) -> bool {
    if host == "opencode.ai" {
        return true;
    }
    let Some(prefix) = host.strip_suffix(".opencode.ai") else {
        return false;
    };
    !prefix.is_empty()
        && prefix.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Percent-encodes a single URI path segment matching JavaScript's `encodeURIComponent`.
fn encode_uri_component(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let unreserved = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Parses an ISO-8601 date (`YYYY-MM-DD`) or timestamp
/// (`YYYY-MM-DDTHH:MM:SS(.fff)?(Z|±HH:MM|±HHMM)`) into epoch ms.
pub fn parse_iso_ms(t: &str) -> Option<i64> {
    if !t.is_ascii() {
        return None;
    }
    let n = |r: std::ops::Range<usize>| {
        let s = t.get(r)?;
        s.bytes().all(|c| c.is_ascii_digit()).then(|| s.parse::<i64>().ok()).flatten()
    };
    let b = t.as_bytes();
    if t.len() == 10 {
        if b[4] != b'-' || b[7] != b'-' {
            return None;
        }
        let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
        if !(1..=12).contains(&mo) || !(1..=days_in_month(y, mo)).contains(&d) {
            return None;
        }
        return days_from_civil(y, mo, d).checked_mul(86_400_000);
    }
    if t.len() < 19 {
        return None;
    }
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d, h, mi, sec) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=days_in_month(y, mo)).contains(&d) || !(0..=23).contains(&h) || !(0..=59).contains(&mi) || !(0..=59).contains(&sec) {
        return None;
    }
    let mut rest = &t[19..];
    let mut ms: i64 = 0;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits_len = frac.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return None;
        }
        let digits = &frac[..digits_len];
        let mut mul = 100i64;
        for ch in digits.bytes().take(3) {
            ms += i64::from(ch - b'0') * mul;
            mul /= 10;
        }
        rest = &frac[digits_len..];
    }
    let offset_secs = match rest {
        "Z" | "z" | "" => 0,
        o => {
            let sign = match o.as_bytes().first().copied() {
                Some(b'-') => -1,
                Some(b'+') => 1,
                _ => return None,
            };
            let hm = &o[1..];
            let (oh_s, om_s) = if let Some((h_part, m_part)) = hm.split_once(':') {
                if h_part.len() != 2 || m_part.len() != 2 {
                    return None;
                }
                (h_part, m_part)
            } else if hm.len() == 4 {
                (hm.get(..2)?, hm.get(2..4)?)
            } else if hm.len() == 2 {
                (hm, "00")
            } else {
                return None;
            };
            if !oh_s.bytes().all(|c| c.is_ascii_digit()) || !om_s.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let (oh, om) = (oh_s.parse::<i64>().ok()?, om_s.parse::<i64>().ok()?);
            if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
                return None;
            }
            sign * (oh * 3600 + om * 60)
        }
    };
    let secs = days_from_civil(y, mo, d).checked_mul(86_400)?
        .checked_add(h * 3600 + mi * 60 + sec - offset_secs)?;
    secs.checked_mul(1000)?.checked_add(ms)
}

fn days_in_month(y: i64, mo: i64) -> i64 {
    match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
