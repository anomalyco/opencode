//! Provider failure classification — port of `packages/ai/src/provider-error.ts` and
//! `packages/ai/src/utils/provider-codes.ts`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::{Regex, RegexSet};
use serde_json::Value;

use crate::error::{AiErrorReason, HttpContext, HttpRateLimitDetails, ProviderProblem};

fn compile_set(patterns: &[&str]) -> Option<RegexSet> {
    RegexSet::new(patterns).ok()
}

fn compile_regex(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

static CONTEXT_OVERFLOW_PATTERNS: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
    compile_set(&[
        r"(?i)prompt is too long",
        r"(?i)input is too long for (?:the )?(?:requested|selected) model",
        r"(?i)too large for the model'?s configured input limit",
        // Tencent TokenHub codes 400001/400003, which OpenCode Go passes through.
        r"(?i-u)(?:input tokens(?:\s*\([\d,]+\))?|which) exceeds? the model'?s? context limit",
        r"(?i-u)\bmodel context limit(?:\s+[\d,]+\s+tokens?)?\s+exceeded\b",
        r"(?i)exceeded this model context window limit",
        r"(?i)exceeds the context window",
        r"(?i)exceeds (?:the )?(?:model'?s )?maximum context length(?: of [\d,]+ tokens?|\s*\([\d,]+\))",
        r"(?i)input token count.*exceeds the maximum",
        r"(?i)number of input tokens exceeds maximum length",
        r"(?i)tokens in request more than max tokens allowed",
        r"(?i)maximum prompt length is \d+",
        r"(?i)reduce the length of the messages",
        r"(?i)requested input length \d+ exceeds maximum input length",
        r"(?i)maximum context length is \d+ tokens",
        r"(?i)exceeds (?:the )?maximum allowed input length of [\d,]+ tokens?",
        r"(?i)input(?: \(\d+ tokens\))? is longer than the model'?s context length",
        r"(?i)exceeds the limit of \d+",
        r"(?i)exceeds the available context size",
        r"(?i)greater than the context length",
        r"(?i)`inputs` tokens \+ `max_new_tokens` must be <= \d+",
        r"(?i)context window exceeds limit",
        r"(?i)context window exceeded",
        r"(?i)exceeded model token limit",
        r"(?i)context[_ ]length[_ ]exceeded",
        r"(?i)context length is only \d+ tokens",
        r"(?i)input length.*exceeds.*context length",
        r"(?i)prompt (?:too long|exceeds max length|超长)",
        r"(?i)too large for model with \d+ maximum context length",
        r"(?i)prompt has [\d,]+ tokens?, but the configured context size is [\d,]+ tokens?",
        r"(?i)model_context_window_exceeded",
        r"(?i)range of input length should be",
        r"(?i)too many tokens",
        r"(?i)token limit exceeded",
    ])
});

static OVERFLOW_NO_BODY: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)^4(?:00|13)\s*(status code)?\s*\(no body\)"));

static OVERFLOW_EXCLUSIONS: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
    compile_set(&[
        r"(?i)^(?:throttling error|service unavailable):",
        r"(?i)rate limit",
        r"(?i)too many requests",
        r"(?i)\brequest size exceeds the limit of\b",
        r"(?i)\brequest bodies must be at most\b",
        r"(?i)max[_ ]tokens must be less than",
        r"(?i)too many tokens(?: per day)?, please wait",
    ])
});

static PAYLOAD_TOO_LARGE_PATTERNS: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
    compile_set(&[
        r"(?i)request entity too large",
        r"(?i)payload too large",
        r"(?i)request too large",
        r"(?i)\bdecoded body exceeds \d+ bytes\b",
        r"(?i)\brequest bodies must be at most \d+(?:\.\d+)?\s*(?:b|bytes|kb|kib|mb|mib|gb|gib)\b",
        r"(?i)\bmessage size \(\d+ bytes\) exceeds [\d.]+\s*mb limit\b",
        r"(?i)\brequest body(?: is)? too large\b",
        r"(?i)\brequest size exceeds the limit of\b",
        r"(?i)\bexceeds the body size limit\b",
        r"(?i)\brequest exceeds the maximum (?:size|number of bytes)\b",
        r"(?i)\buse a smaller request size\b",
        // Bedrock's OpenAI Responses endpoint rejects a body over its byte cap with HTTP 400
        // `validation_error` and exactly this message. Anchored so other "too long" errors don't match.
        r"(?imR-u)^input is too long\.?$",
    ])
});

#[derive(Clone, Copy)]
enum MediaFollowExclusion {
    None,
    NonCountUnits,
    NonCountOrSizeUnits,
}

// Rust's `regex` crate does not support lookahead, so media-unit exclusions are checked explicitly
// right after the captured media noun (matching `mediaLimitPatterns` in `provider-error.ts`).
static MEDIA_LIMIT_PATTERNS: LazyLock<Vec<(Regex, MediaFollowExclusion)>> = LazyLock::new(|| {
    let specs: &[(&str, MediaFollowExclusion)] = &[
        (
            r"(?i)\btoo many (images?|pdfs?|videos?|audios?|media files?)\b",
            MediaFollowExclusion::NonCountUnits,
        ),
        (r"(?i)\btoo much media\b", MediaFollowExclusion::None),
        (
            r"(?i)\b(?:image|pdf|video|audio) count exceeds (?:the )?(?:max(?:imum)?|limit)\b",
            MediaFollowExclusion::None,
        ),
        (
            r"(?i)\brequest contains \d+ (?:images?|pdfs?|videos?|audios?),?\s*exceeding (?:the )?(?:max(?:imum)?|limit)\b",
            MediaFollowExclusion::None,
        ),
        (
            r"(?i)\b(?:total )?number of (?:the )?(?:input )?(images?|pdfs?|videos?|audios?)\b.{0,20}\bexceeds?\b.{0,25}\b(?:max(?:imum)?|limit)\b",
            MediaFollowExclusion::NonCountUnits,
        ),
        (
            r"(?i)\bexceed(?:s|ed|ing) (?:the )?max(?:imum)? (?:allowed )?(?:number|count) of (images?|pdfs?|videos?|audios?)\b",
            MediaFollowExclusion::NonCountUnits,
        ),
        (
            r"(?i)\bat most \d+ (?:new )?((?:image|pdf|video|audio)(?:s|\(s\))?)\b",
            MediaFollowExclusion::NonCountOrSizeUnits,
        ),
        (
            r"(?i)\b(?:images?|pdfs?|videos?|audios?) exceed(?:s|ed)? the api limit\b",
            MediaFollowExclusion::None,
        ),
        (
            r"(?i)\ba request may include (?:one|\d+) (?:images?|pdfs?|videos?|audios?)\b",
            MediaFollowExclusion::None,
        ),
    ];
    specs
        .iter()
        .filter_map(|(pattern, exclusion)| Regex::new(pattern).ok().map(|re| (re, *exclusion)))
        .collect()
});

// Some servers report their cap on image tokens per request as HTTP 500, e.g. "Too many vision
// [IMG] tokens (>8192)". The wording is specific enough to trust with a 5xx status.
static VISION_TOKEN_LIMIT: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)\btoo many vision (?:\[img\] )?tokens\b"));

static MEDIA_NON_COUNT_FOLLOW: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)^\s*(?:pages?|tokens?|pixels?|px|bytes?)\b"));

static MEDIA_NON_COUNT_OR_SIZE_FOLLOW: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(r"(?i)^\s*(?:pixels?|px|mb|mib|kb|kib|gb|gib|bytes?|pages?|tokens?)\b")
});

static GATEWAY_CODE_LABEL: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"^[^:\n]+: \[([A-Za-z0-9_.-]+)\]"));
static AUTH_TEXT: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)incorrect api key provided"));
static RATE_LIMIT_TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(r"(?i)rate increased too quickly|rate[-_\s]?limit|too[_\s]?many[_\s]?requests")
});
static QUOTA_TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(
        r"(?i)insufficient[-_\s]?(?:quota|balance)|quota[-_\s]?exceeded|budget exceeded|usage limit|limit exhausted|package has expired|plan does not yet include",
    )
});
static TOKEN_QUOTA_PREFIX: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)token_$"));
static RATE_LIMIT_PREFIX: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)rate[-_\s]?$"));
static GOOGLE_ZERO_LIMIT: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)\blimit:\s*0(?:[^0-9.]|$)"));
static CONTENT_POLICY_TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(
        r"(?i)violating our usage policy|blocked by content filtering policy|content[-_\s]?policy|rejected (?:as a result of our|by the) safety system|detected potentially unsafe or sensitive content|rejected in accordance with our terms of use|contains sensitive content",
    )
});
static THINKING_SIGNATURE_TEXT: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)invalid \W?signature\W? in \W?thinking\W? block"));
static SERVER_ERROR_TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(
        r"(?i)\b(?:try again|(?:please |you can )?retry (?:the |this |your )?request|try (?:the |this |your )?request again|(?:currently |temporarily )?at capacity|overloaded|temporarily unavailable|service[-_\s]?unavailable|(?:server|internal)[-_\s]?error|server (?:is )?busy|provider returned (?:an )?error|resource[-_\s]?exhausted|upstream (?:connect|connection|request)|request buffer limit while retrying upstream)\b",
    )
});

const MEDIA_LIMIT_CODES: &[&str] = &[
    "too_many_images",
    "too_many_videos",
    "too_many_pdfs",
    "too_many_audios",
];
const QUOTA_CODES: &[&str] = &[
    "insufficient_quota",
    "usage_not_included",
    "billing_error",
    "contract_spend_limit_reached",
    "enforced_spend_limit_reached",
    "gousagelimiterror",
    "budgetlimiterror",
    "freeusagelimiterror",
    "freelimitgoactiveerror",
    "creditlimitexceeded",
];
const AUTH_CODES: &[&str] = &[
    "authentication_error",
    "permission_error",
    "permission_denied",
    "api_key_invalid",
];
const SERVER_CODES: &[&str] = &[
    "api_error",
    "internal_error",
    "internalserverexception",
    "modelstreamerrorexception",
    "overloaded_error",
    "server_error",
    "server_is_overloaded",
    "slow_down",
    "serviceunavailableexception",
];
const INVALID_REQUEST_CODES: &[&str] = &[
    "model_not_found",
    "invalid_prompt",
    "invalid_request",
    "invalid_request_error",
    "validationexception",
];
const CONTENT_POLICY_CODES: &[&str] = &[
    "content_filter",
    "content_moderation",
    "responsibleaipolicyviolation",
    "content_policy_violation",
    "image_content_policy_violation",
    "cyber_policy",
    "refusal",
    "datainspectionfailed",
    "moderation_blocked",
    "imagine:content-moderated",
    "safety",
    "prohibited_content",
    "blocklist",
    "image_safety",
    "content_blocked",
    "sensitive_words_detected",
];

/// Extract the AWS Smithy shape name from `x-amzn-errortype`, `__type`, or `code`.
pub fn aws_error_type(value: Option<&str>) -> Option<String> {
    let raw = value?;
    let before_colon = raw.split(':').next().unwrap_or(raw);
    let shape = before_colon.rsplit('#').next().unwrap_or(before_colon);
    Some(shape.to_owned())
}

/// Google/Vertex streaming endpoints (e.g. `:streamRawPredict`) wrap `{ "error": {...} }`
/// in a one-element JSON array.
fn unwrap_error_array(value: &Value) -> Option<&serde_json::Map<String, Value>> {
    let [only] = value.as_array()?.as_slice() else {
        return None;
    };
    only.as_object()?.get("error")?.as_object()
}

fn push_error_object_codes(err: &serde_json::Map<String, Value>, out: &mut Vec<String>) {
    let push_str = |v: Option<&Value>, out: &mut Vec<String>| {
        if let Some(s) = v.and_then(Value::as_str) {
            out.push(s.to_owned());
        }
    };
    push_str(err.get("code"), out);
    push_str(err.get("type"), out);
    push_str(err.get("status"), out);
    push_str(err.get("error_type"), out);
    match err.get("details") {
        Some(Value::Array(details)) => {
            for detail in details {
                push_str(detail.as_object().and_then(|d| d.get("reason")), out);
            }
        }
        Some(Value::Object(details)) => {
            push_str(details.get("error_code"), out);
        }
        _ => {}
    }
    if let Some(inner) = err.get("innererror").and_then(Value::as_object) {
        push_str(inner.get("code"), out);
    }
    if let Some(metadata) = err.get("metadata").and_then(Value::as_object) {
        push_str(metadata.get("error_type"), out);
    }
}

/// Error codes carried by a provider JSON payload, preserving original case.
pub fn provider_codes_from_value(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(err) = unwrap_error_array(value) {
        push_error_object_codes(err, &mut out);
        return out;
    }
    let Some(obj) = value.as_object() else {
        return out;
    };
    let push_str = |v: Option<&Value>, out: &mut Vec<String>| {
        if let Some(s) = v.and_then(Value::as_str) {
            out.push(s.to_owned());
        }
    };
    push_str(obj.get("code"), &mut out);
    if let Some(s) = obj.get("__type").and_then(Value::as_str)
        && let Some(shape) = aws_error_type(Some(s))
    {
        out.push(shape);
    }
    if let Some(s) = obj.get("code").and_then(Value::as_str)
        && let Some(shape) = aws_error_type(Some(s))
    {
        out.push(shape);
    }
    push_str(obj.get("error_type"), &mut out);

    if let Some(err) = obj.get("error").and_then(Value::as_object) {
        push_error_object_codes(err, &mut out);
    }
    if let Some(resp) = obj.get("response").and_then(Value::as_object) {
        if let Some(rerr) = resp.get("error").and_then(Value::as_object) {
            push_str(rerr.get("code"), &mut out);
        }
        push_str(resp.get("error_type"), &mut out);
    }
    if let Some(exc) = obj.get("exception").and_then(Value::as_object) {
        push_str(exc.get("type"), &mut out);
    }
    out
}

pub fn provider_codes_from_str(text: &str) -> Vec<String> {
    serde_json::from_str::<Value>(text)
        .map(|v| provider_codes_from_value(&v))
        .unwrap_or_default()
}

/// Primary code reported by a failed response body or `x-amzn-errortype` header.
pub fn reported_code(body: Option<&str>, http: Option<&HttpContext>) -> Option<String> {
    if let Some(raw) = body
        && let Some(first) = provider_codes_from_str(raw).into_iter().next()
    {
        return Some(first);
    }
    http.and_then(|h| aws_error_type(h.headers.get("x-amzn-errortype").map(String::as_str)))
}

/// Extract a human-readable provider error message from common JSON error layouts.
pub fn provider_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let non_empty = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| s.chars().any(|c| !c.is_whitespace()))
            .map(str::to_owned)
    };
    if let Some(err) = unwrap_error_array(&value) {
        return non_empty(err.get("message"));
    }
    let obj = value.as_object()?;
    if let Some(msg) = non_empty(
        obj.get("error")
            .and_then(Value::as_object)
            .and_then(|e| e.get("message")),
    ) {
        return Some(msg);
    }
    if let Some(msg) = non_empty(obj.get("error")) {
        return Some(msg);
    }
    if let Some(msg) = non_empty(obj.get("message")) {
        return Some(msg);
    }
    if let Some(msg) = non_empty(obj.get("Message")) {
        return Some(msg);
    }
    if let Some(msg) = non_empty(obj.get("detail")) {
        return Some(msg);
    }
    if let Some(errors) = obj.get("errors").and_then(Value::as_array)
        && let Some(first) = errors.first().and_then(Value::as_object)
        && let Some(msg) = non_empty(first.get("message"))
    {
        return Some(msg);
    }
    None
}

pub fn is_context_overflow_message(message: &str) -> bool {
    if OVERFLOW_EXCLUSIONS
        .as_ref()
        .is_some_and(|set| set.is_match(message))
    {
        return false;
    }
    CONTEXT_OVERFLOW_PATTERNS
        .as_ref()
        .is_some_and(|set| set.is_match(message))
        || OVERFLOW_NO_BODY
            .as_ref()
            .is_some_and(|re| re.is_match(message))
}

fn is_payload_too_large(message: &str) -> bool {
    PAYLOAD_TOO_LARGE_PATTERNS
        .as_ref()
        .is_some_and(|set| set.is_match(message))
}

fn is_media_limit(message: &str) -> bool {
    MEDIA_LIMIT_PATTERNS
        .iter()
        .any(|(re, exclusion)| match exclusion {
            MediaFollowExclusion::None => re.is_match(message),
            MediaFollowExclusion::NonCountUnits => re.captures_iter(message).any(|caps| {
                let end = caps.get(1).or_else(|| caps.get(0)).map_or(0, |m| m.end());
                !MEDIA_NON_COUNT_FOLLOW
                    .as_ref()
                    .is_some_and(|follow| follow.is_match(&message[end..]))
            }),
            MediaFollowExclusion::NonCountOrSizeUnits => re.captures_iter(message).any(|caps| {
                let end = caps.get(1).or_else(|| caps.get(0)).map_or(0, |m| m.end());
                !MEDIA_NON_COUNT_OR_SIZE_FOLLOW
                    .as_ref()
                    .is_some_and(|follow| follow.is_match(&message[end..]))
            }),
        })
}

fn is_quota_text(text: &str) -> bool {
    let Some(re) = QUOTA_TEXT.as_ref() else {
        return false;
    };
    re.find_iter(text).any(|m| {
        let prefix = &text[..m.start()];
        match m.as_str().as_bytes().first().map(u8::to_ascii_lowercase) {
            Some(b'q') => !TOKEN_QUOTA_PREFIX
                .as_ref()
                .is_some_and(|p| p.is_match(prefix)),
            Some(b'l') => !RATE_LIMIT_PREFIX
                .as_ref()
                .is_some_and(|p| p.is_match(prefix)),
            _ => true,
        }
    })
}

// Google words per-minute and per-second throttles as "Quota exceeded" with the wait in
// `google.rpc.RetryInfo` instead of a `Retry-After` header.
fn parse_google_error_details(body: &str) -> (bool, Option<u64>) {
    if !body.contains("google.rpc.") {
        return (false, None);
    }
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return (false, None);
    };
    let Some(details) = unwrap_error_array(&value)
        .or_else(|| value.as_object()?.get("error")?.as_object())
        .and_then(|err| err.get("details")?.as_array())
    else {
        return (false, None);
    };
    let is_type = |d: &serde_json::Map<String, Value>, suffix: &str| {
        d.get("@type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.ends_with(suffix))
    };
    let violations: Vec<_> = details
        .iter()
        .filter_map(Value::as_object)
        .filter(|d| is_type(d, "google.rpc.QuotaFailure"))
        .filter_map(|d| d.get("violations")?.as_array())
        .flatten()
        .filter_map(Value::as_object)
        .collect();
    let short_quota = !violations.is_empty()
        && !GOOGLE_ZERO_LIMIT
            .as_ref()
            .is_some_and(|re| re.is_match(body))
        && violations.iter().all(|v| {
            let is_zero = match v.get("quotaValue") {
                Some(Value::String(s)) => s == "0",
                Some(Value::Number(n)) => n.as_f64() == Some(0.0),
                _ => false,
            };
            !is_zero
                && v.get("quotaId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.contains("PerMinute") || id.contains("PerSecond"))
        });
    let retry_after_ms = details
        .iter()
        .filter_map(Value::as_object)
        .find(|d| is_type(d, "google.rpc.RetryInfo"))
        .and_then(|d| d.get("retryDelay")?.as_str())
        .and_then(parse_google_duration_ms);
    (short_quota, retry_after_ms)
}

fn parse_google_duration_ms(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let (num, scale) = if let Some(num) = trimmed.strip_suffix("ms") {
        (num, 1.0)
    } else {
        (trimmed.strip_suffix('s')?, 1000.0)
    };
    if num.is_empty()
        || num.starts_with('.')
        || num.ends_with('.')
        || !num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let millis = num.parse::<f64>().ok()? * scale;
    millis.is_finite().then_some(millis.max(0.0).ceil() as u64)
}

/// Parse `retry-after-ms` or `retry-after` (numeric seconds or HTTP-date) headers into milliseconds.
pub fn parse_retry_after_ms(headers: &BTreeMap<String, String>) -> Option<u64> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);
    parse_retry_after_ms_at(headers, now_ms)
}

fn parse_retry_after_ms_at(headers: &BTreeMap<String, String>, now_epoch_ms: u64) -> Option<u64> {
    if let Some(raw) = headers.get("retry-after-ms")
        && let Ok(ms) = raw.trim().parse::<f64>()
        && ms.is_finite()
        && ms >= 0.0
    {
        return Some(ms.ceil() as u64);
    }
    if let Some(raw) = headers.get("retry-after") {
        let trimmed = raw.trim();
        if let Ok(secs) = trimmed.parse::<f64>()
            && secs.is_finite()
        {
            return (secs >= 0.0).then_some((secs * 1000.0).ceil() as u64);
        }
        if let Some(target_ms) = parse_http_date_ms(trimmed) {
            return Some(target_ms.saturating_sub(now_epoch_ms));
        }
    }
    None
}

/// Parse an RFC 9110 HTTP-date (IMF-fixdate, obsolete RFC 850, or ANSI C `asctime()`) into
/// Unix epoch milliseconds.
fn parse_http_date_ms(raw: &str) -> Option<u64> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    let (day, month, year, hms) = match parts.as_slice() {
        // IMF-fixdate: "Wed, 21 Oct 2026 07:28:00 GMT"
        [day_name, d, mon, y, hms, tz] if day_name.ends_with(',') && *tz == "GMT" => (
            d.parse::<u32>().ok()?,
            parse_month(mon)?,
            y.parse::<i64>().ok()?,
            *hms,
        ),
        // RFC 850: "Sunday, 06-Nov-94 08:49:37 GMT"
        [day_name, dmy, hms, tz] if day_name.ends_with(',') && *tz == "GMT" => {
            let mut segs = dmy.split('-');
            let d = segs.next()?.parse::<u32>().ok()?;
            let mon = parse_month(segs.next()?)?;
            let y2 = segs.next()?.parse::<i64>().ok()?;
            if segs.next().is_some() || !(0..=99).contains(&y2) {
                return None;
            }
            let year = if y2 >= 70 { 1900 + y2 } else { 2000 + y2 };
            (d, mon, year, *hms)
        }
        // ANSI C asctime(): "Sun Nov  6 08:49:37 1994"
        [_day_name, mon, d, hms, y] => (
            d.parse::<u32>().ok()?,
            parse_month(mon)?,
            y.parse::<i64>().ok()?,
            *hms,
        ),
        _ => return None,
    };

    if year < 1970 || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let mut time_segs = hms.split(':');
    let hour: u64 = time_segs.next()?.parse().ok()?;
    let minute: u64 = time_segs.next()?.parse().ok()?;
    let second: u64 = time_segs.next()?.parse().ok()?;
    if time_segs.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    if days < 0 {
        return None;
    }
    let secs = (days as u64)
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second)?;
    secs.checked_mul(1_000)
}

fn parse_month(name: &str) -> Option<u32> {
    match name {
        "Jan" => Some(1),
        "Feb" => Some(2),
        "Mar" => Some(3),
        "Apr" => Some(4),
        "May" => Some(5),
        "Jun" => Some(6),
        "Jul" => Some(7),
        "Aug" => Some(8),
        "Sep" => Some(9),
        "Oct" => Some(10),
        "Nov" => Some(11),
        "Dec" => Some(12),
        _ => None,
    }
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m_adj = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Extract OpenAI (`x-ratelimit-*`) and Anthropic (`anthropic-ratelimit-*`) headers.
pub fn parse_rate_limit_details(
    headers: &BTreeMap<String, String>,
) -> Option<HttpRateLimitDetails> {
    let mut limit = BTreeMap::new();
    let mut remaining = BTreeMap::new();
    let mut reset = BTreeMap::new();

    for (name, value) in headers {
        if let Some(key) = name.strip_prefix("x-ratelimit-limit-")
            && !key.is_empty()
        {
            limit.insert(key.to_owned(), value.clone());
        } else if let Some(key) = name.strip_prefix("x-ratelimit-remaining-")
            && !key.is_empty()
        {
            remaining.insert(key.to_owned(), value.clone());
        } else if let Some(key) = name.strip_prefix("x-ratelimit-reset-")
            && !key.is_empty()
        {
            reset.insert(key.to_owned(), value.clone());
        } else if let Some(rest) = name.strip_prefix("anthropic-ratelimit-") {
            if let Some(key) = rest.strip_suffix("-limit")
                && !key.is_empty()
            {
                limit.insert(key.to_owned(), value.clone());
            } else if let Some(key) = rest.strip_suffix("-remaining")
                && !key.is_empty()
            {
                remaining.insert(key.to_owned(), value.clone());
            } else if let Some(key) = rest.strip_suffix("-reset")
                && !key.is_empty()
            {
                reset.insert(key.to_owned(), value.clone());
            }
        }
    }

    if limit.is_empty() && remaining.is_empty() && reset.is_empty() {
        return None;
    }
    Some(HttpRateLimitDetails {
        limit: (!limit.is_empty()).then_some(limit),
        remaining: (!remaining.is_empty()).then_some(remaining),
        reset: (!reset.is_empty()).then_some(reset),
    })
}

/// Inputs to [`classify_provider_failure`].
#[derive(Debug, Clone)]
pub struct ProviderFailureInput {
    pub message: String,
    pub status: Option<u16>,
    pub raw_body: Option<String>,
    pub data: Option<Value>,
    pub http: Option<HttpContext>,
    pub retry_after_ms: Option<u64>,
    pub rate_limit: Option<HttpRateLimitDetails>,
}

/// Classify a provider HTTP or mid-stream failure into a structured [`AiError`].
pub fn classify_provider_failure(input: ProviderFailureInput) -> crate::error::AiError {
    let body = input.raw_body.as_deref().unwrap_or("");
    let body_codes = provider_codes_from_str(body);
    let aws_header_shape = input
        .http
        .as_ref()
        .and_then(|h| aws_error_type(h.headers.get("x-amzn-errortype").map(String::as_str)));
    let code = body_codes
        .first()
        .cloned()
        .or_else(|| aws_header_shape.clone());

    let mut codes: Vec<String> = Vec::new();
    if let Some(data) = input.data.as_ref() {
        codes.extend(provider_codes_from_value(data));
    }
    codes.extend(body_codes);
    codes.extend(provider_codes_from_str(&input.message));
    if let Some(caps) = GATEWAY_CODE_LABEL
        .as_ref()
        .and_then(|re| re.captures(&input.message))
        && let Some(label) = caps.get(1)
    {
        codes.push(label.as_str().to_owned());
    }
    if let Some(shape) = aws_header_shape {
        codes.push(shape);
    }
    let codes: Vec<String> = codes.into_iter().map(|c| c.to_ascii_lowercase()).collect();
    let has_code = |needle: &str| codes.iter().any(|c| c == needle);
    let any_in = |set: &[&str]| codes.iter().any(|c| set.contains(&c.as_str()));

    let text = match (input.message.is_empty(), body.is_empty()) {
        (false, false) => format!("{}\n{body}", input.message),
        (false, true) => input.message.clone(),
        (true, false) => body.to_owned(),
        (true, true) => String::new(),
    };
    let client_scoped = input.status.is_none_or(|s| (400..500).contains(&s));
    let (google_short_quota, google_retry_after_ms) = parse_google_error_details(body);
    let retry_after = input
        .retry_after_ms
        .or(google_retry_after_ms)
        .map(std::time::Duration::from_millis);

    let media_status = matches!(input.status, None | Some(400) | Some(413) | Some(422));
    let server_status = input.status.is_some_and(|s| s >= 500);
    let reason = if !has_code("throttlingexception")
        && ((media_status && (any_in(MEDIA_LIMIT_CODES) || is_media_limit(&text)))
            || ((media_status || server_status)
                && VISION_TOKEN_LIMIT
                    .as_ref()
                    .is_some_and(|re| re.is_match(&text))))
    {
        AiErrorReason::MediaLimit
    } else if input.status != Some(429)
        && !has_code("throttlingexception")
        && (has_code("request_too_large")
            || has_code("user_request_timeout")
            || is_payload_too_large(&text))
    {
        AiErrorReason::PayloadTooLarge
    } else if client_scoped
        && (has_code("context_length_exceeded")
            || has_code("model_context_window_exceeded")
            || (input.status != Some(429)
                && !has_code("throttlingexception")
                && is_context_overflow_message(&text)))
    {
        AiErrorReason::ContextOverflow
    } else if input.status == Some(413) {
        AiErrorReason::PayloadTooLarge
    } else if client_scoped
        && input.status != Some(429)
        && THINKING_SIGNATURE_TEXT
            .as_ref()
            .is_some_and(|re| re.is_match(&input.message))
    {
        AiErrorReason::InvalidReasoning
    } else if any_in(CONTENT_POLICY_CODES)
        || (client_scoped
            && CONTENT_POLICY_TEXT
                .as_ref()
                .is_some_and(|re| re.is_match(&input.message)))
    {
        AiErrorReason::ContentFilter
    } else if input.status == Some(402)
        || any_in(QUOTA_CODES)
        || (input.status == Some(429) && is_quota_text(&text) && !google_short_quota)
    {
        AiErrorReason::QuotaExceeded { retry_after }
    } else if matches!(input.status, Some(401) | Some(403))
        || any_in(AUTH_CODES)
        || (input.status == Some(400) && AUTH_TEXT.as_ref().is_some_and(|re| re.is_match(&text)))
    {
        AiErrorReason::Authentication
    } else if input.status == Some(429)
        || codes.iter().any(|c| {
            c.contains("rate_limit") || c == "too_many_requests" || c == "throttlingexception"
        })
        || RATE_LIMIT_TEXT
            .as_ref()
            .is_some_and(|re| re.is_match(&text))
    {
        AiErrorReason::RateLimit {
            retry_after,
            rate_limit: input.rate_limit,
        }
    } else if matches!(input.status, Some(408) | Some(409))
        || input.status.is_some_and(|s| s >= 500)
        || (input.status.is_none_or(|s| s < 400)
            && ((!any_in(INVALID_REQUEST_CODES)
                && SERVER_ERROR_TEXT
                    .as_ref()
                    .is_some_and(|re| re.is_match(&text)))
                || codes.iter().any(|c| {
                    SERVER_CODES.contains(&c.as_str())
                        || c.contains("exhausted")
                        || c.contains("unavailable")
                })))
    {
        AiErrorReason::Provider {
            problem: ProviderProblem::Internal,
            retry_after,
        }
    } else if any_in(INVALID_REQUEST_CODES) || input.status.is_some_and(|s| (400..500).contains(&s))
    {
        AiErrorReason::InvalidRequest { parameter: None }
    } else {
        AiErrorReason::Provider {
            problem: ProviderProblem::Unknown,
            retry_after: None,
        }
    };

    crate::error::AiError::new(reason, input.message)
        .with_body(input.raw_body)
        .with_http(input.http)
        .with_code(code)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AiError;

    fn classify(status: Option<u16>, body: &str, headers: BTreeMap<String, String>) -> AiError {
        let message = provider_error_message(body).unwrap_or_else(|| body.to_owned());
        let retry_after_ms = parse_retry_after_ms(&headers);
        let rate_limit = parse_rate_limit_details(&headers);
        let http = status.map(|s| HttpContext {
            url: "https://api.example/v1".into(),
            status: s,
            headers,
        });
        classify_provider_failure(ProviderFailureInput {
            message,
            status,
            raw_body: Some(body.to_owned()),
            data: None,
            http,
            retry_after_ms,
            rate_limit,
        })
    }

    #[test]
    fn classifies_rate_limit_with_retry_after_and_headers() {
        let mut headers = BTreeMap::new();
        headers.insert("retry-after".into(), "2.5".into());
        headers.insert("x-ratelimit-remaining-requests".into(), "0".into());
        let err = classify(
            Some(429),
            r#"{"error":{"message":"Slow down","code":"rate_limit_exceeded"}}"#,
            headers,
        );
        assert!(matches!(err.reason(), AiErrorReason::RateLimit { .. }));
        assert!(err.is_retryable());
        assert_eq!(
            err.retry_after(),
            Some(std::time::Duration::from_millis(2500))
        );
        assert_eq!(err.code(), Some("rate_limit_exceeded"));
    }

    #[test]
    fn classifies_context_overflow_and_not_retryable() {
        let err = classify(
            Some(400),
            r#"{"error":{"message":"This model's maximum context length is 128000 tokens.","code":"context_length_exceeded"}}"#,
            BTreeMap::new(),
        );
        assert!(err.is_context_overflow());
        assert!(!err.is_retryable());
    }

    #[test]
    fn classifies_bedrock_responses_body_cap_as_payload_too_large() {
        let err = classify(
            Some(400),
            r#"{"error":{"code":"validation_error","message":"Input is too long."}}"#,
            BTreeMap::new(),
        );
        assert!(matches!(err.reason(), AiErrorReason::PayloadTooLarge));
        let overflow = classify(
            Some(400),
            r#"{"error":{"code":"validation_error","message":"Input is too long for the requested model."}}"#,
            BTreeMap::new(),
        );
        assert!(overflow.is_context_overflow());
        let other = classify(
            Some(400),
            r#"{"error":{"code":"validation_error","message":"Input is too long for field 'name'."}}"#,
            BTreeMap::new(),
        );
        assert!(!matches!(other.reason(), AiErrorReason::PayloadTooLarge));
        assert!(!other.is_context_overflow());
    }

    #[test]
    fn classifies_quota_and_honors_x_should_retry() {
        let mut headers = BTreeMap::new();
        headers.insert("x-should-retry".into(), "false".into());
        let err = classify(
            Some(503),
            r#"{"error":{"message":"Overloaded","type":"overloaded_error"}}"#,
            headers,
        );
        assert!(matches!(
            err.reason(),
            AiErrorReason::Provider {
                problem: ProviderProblem::Internal,
                ..
            }
        ));
        assert!(!err.is_retryable());

        let quota = classify(
            Some(429),
            r#"{"error":{"message":"You exceeded your current quota","code":"insufficient_quota"}}"#,
            BTreeMap::new(),
        );
        assert!(matches!(
            quota.reason(),
            AiErrorReason::QuotaExceeded { .. }
        ));
        assert!(!quota.is_retryable());
    }

    #[test]
    fn classifies_aws_errortype_and_thinking_signature() {
        let mut headers = BTreeMap::new();
        headers.insert(
            "x-amzn-errortype".into(),
            "com.amazon#ThrottlingException:http://internal".into(),
        );
        let err = classify(
            Some(429),
            r#"{"Message":"Too many tokens, please wait"}"#,
            headers,
        );
        assert!(matches!(err.reason(), AiErrorReason::RateLimit { .. }));
        assert_eq!(err.code(), Some("ThrottlingException"));

        let sig = classify(
            Some(400),
            r#"{"error":{"message":"messages.1.content.0: Invalid `signature` in `thinking` block"}}"#,
            BTreeMap::new(),
        );
        assert!(matches!(sig.reason(), AiErrorReason::InvalidReasoning));
    }

    #[test]
    fn all_static_patterns_compile() {
        assert!(CONTEXT_OVERFLOW_PATTERNS.is_some());
        assert!(OVERFLOW_NO_BODY.is_some());
        assert!(OVERFLOW_EXCLUSIONS.is_some());
        assert!(PAYLOAD_TOO_LARGE_PATTERNS.is_some());
        assert_eq!(MEDIA_LIMIT_PATTERNS.len(), 9);
        assert!(VISION_TOKEN_LIMIT.is_some());
        assert!(MEDIA_NON_COUNT_FOLLOW.is_some());
        assert!(MEDIA_NON_COUNT_OR_SIZE_FOLLOW.is_some());
        assert!(GATEWAY_CODE_LABEL.is_some());
        assert!(AUTH_TEXT.is_some());
        assert!(RATE_LIMIT_TEXT.is_some());
        assert!(QUOTA_TEXT.is_some());
        assert!(TOKEN_QUOTA_PREFIX.is_some());
        assert!(RATE_LIMIT_PREFIX.is_some());
        assert!(GOOGLE_ZERO_LIMIT.is_some());
        assert!(CONTENT_POLICY_TEXT.is_some());
        assert!(THINKING_SIGNATURE_TEXT.is_some());
        assert!(SERVER_ERROR_TEXT.is_some());
    }

    #[test]
    fn quota_text_exclusions_apply_per_match() {
        assert!(!is_quota_text("token_quota_exceeded"));
        assert!(!is_quota_text("rate limit exhausted"));
        assert!(!is_quota_text("rate_limit exhausted"));
        assert!(is_quota_text("token_quota_exceeded; insufficient balance"));
        assert!(is_quota_text("rate_limit exhausted; insufficient_quota"));
        assert!(is_quota_text("token_quota_exceeded; quota exceeded"));
        assert!(is_quota_text("rate limit exhausted; limit exhausted"));
    }

    #[test]
    fn tokenhub_overflow_uses_ascii_boundaries_and_digits() {
        assert!(is_context_overflow_message(
            "错误model context limit exceeded"
        ));
        assert!(!is_context_overflow_message(
            "Input tokens (１２) exceed the model context limit"
        ));
        assert!(!is_context_overflow_message(
            "model context limit １２ tokens exceeded"
        ));
    }

    #[test]
    fn excludes_non_count_units_after_media_noun() {
        let token_err = classify(
            Some(400),
            r#"{"error":{"message":"The total number of input image tokens exceeds the limit"}}"#,
            BTreeMap::new(),
        );
        assert!(matches!(
            token_err.reason(),
            AiErrorReason::InvalidRequest { .. }
        ));

        let count_err = classify(
            Some(400),
            r#"{"error":{"message":"The total number of input images exceeds the limit"}}"#,
            BTreeMap::new(),
        );
        assert!(matches!(count_err.reason(), AiErrorReason::MediaLimit));

        let size_err = classify(
            Some(400),
            r#"{"error":{"message":"Request allows at most 20 image mb"}}"#,
            BTreeMap::new(),
        );
        assert!(matches!(
            size_err.reason(),
            AiErrorReason::InvalidRequest { .. }
        ));
    }

    #[test]
    fn classifies_vision_token_limits_reported_as_server_errors() {
        let body = r#"{"error":{"message":"Too many vision [IMG] tokens (>8192)","type":"server_error","code":"internal_error"}}"#;
        for status in [None, Some(400), Some(500)] {
            let err = classify(status, body, BTreeMap::new());
            assert!(matches!(err.reason(), AiErrorReason::MediaLimit));
        }

        let throttled = classify(Some(429), body, BTreeMap::new());
        assert!(matches!(
            throttled.reason(),
            AiErrorReason::RateLimit { .. }
        ));

        let server_err = classify(
            Some(500),
            r#"{"error":{"message":"Too many images in request: 35 > 30","type":"server_error"}}"#,
            BTreeMap::new(),
        );
        assert!(matches!(
            server_err.reason(),
            AiErrorReason::Provider { .. }
        ));
    }

    #[test]
    fn parses_http_date_retry_after_headers() {
        assert_eq!(
            parse_http_date_ms("Wed, 21 Oct 2026 07:28:00 GMT"),
            Some(1_792_567_680_000)
        );
        assert_eq!(
            parse_http_date_ms("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some(784_111_777_000)
        );
        assert_eq!(
            parse_http_date_ms("Sun Nov  6 08:49:37 1994"),
            Some(784_111_777_000)
        );

        let mut headers = BTreeMap::new();
        headers.insert("retry-after".into(), "Wed, 21 Oct 2026 07:28:00 GMT".into());
        assert_eq!(
            parse_retry_after_ms_at(&headers, 1_792_567_675_500),
            Some(4_500)
        );
        assert_eq!(
            parse_retry_after_ms_at(&headers, 1_792_567_685_000),
            Some(0)
        );
    }

    #[test]
    fn ignores_negative_and_non_finite_retry_after_headers() {
        let headers = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        assert_eq!(
            parse_retry_after_ms_at(
                &headers(&[("retry-after-ms", "-1"), ("retry-after", "60")]),
                0
            ),
            Some(60_000)
        );
        assert_eq!(
            parse_retry_after_ms_at(&headers(&[("retry-after-ms", "-1")]), 0),
            None
        );
        assert_eq!(
            parse_retry_after_ms_at(
                &headers(&[("retry-after-ms", "NaN"), ("retry-after", "60")]),
                0
            ),
            Some(60_000)
        );
        assert_eq!(
            parse_retry_after_ms_at(
                &headers(&[("retry-after-ms", "0"), ("retry-after", "60")]),
                0
            ),
            Some(0)
        );
        assert_eq!(
            parse_retry_after_ms_at(&headers(&[("retry-after", "-5")]), 0),
            None
        );
    }

    #[test]
    fn unwraps_array_wrapped_google_error_bodies() {
        let quota_msg = "Quota exceeded for aiplatform.googleapis.com/global_online_prediction_requests_per_base_model";
        let quota_body = format!(
            r#"[{{"error":{{"code":429,"message":"{quota_msg}","status":"RESOURCE_EXHAUSTED"}}}}]"#
        );
        assert_eq!(
            provider_error_message(&quota_body).as_deref(),
            Some(quota_msg)
        );
        let quota_err = classify(Some(429), &quota_body, BTreeMap::new());
        assert!(matches!(
            quota_err.reason(),
            AiErrorReason::QuotaExceeded { .. }
        ));
        assert_eq!(quota_err.message(), quota_msg);
        assert_eq!(quota_err.code(), Some("RESOURCE_EXHAUSTED"));

        let auth_body = r#"[{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"API_KEY_INVALID"}]}}]"#;
        let auth_err = classify(Some(400), auth_body, BTreeMap::new());
        assert!(matches!(auth_err.reason(), AiErrorReason::Authentication));
        assert_eq!(auth_err.message(), "API key not valid.");
        assert_eq!(auth_err.code(), Some("INVALID_ARGUMENT"));

        for ignored in [
            "[]",
            r#"[{"message":"outer"}]"#,
            r#"[{"error":"plain"}]"#,
            r#"[{"error":{"message":"a"}},{"error":{"message":"b"}}]"#,
        ] {
            assert_eq!(provider_error_message(ignored), None);
            assert!(provider_codes_from_str(ignored).is_empty());
        }
    }

    #[test]
    fn error_classification_conformance_vectors() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Expected {
            reason: String,
            problem: Option<String>,
            retryable: bool,
            retry_after_ms: Option<u64>,
            code: Option<String>,
        }

        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Vector {
            name: String,
            status: Option<u16>,
            #[serde(default)]
            headers: BTreeMap<String, String>,
            #[serde(default)]
            body: String,
            message: Option<String>,
            now_epoch_ms: Option<u64>,
            expected: Expected,
            #[serde(default)]
            rust_pending: bool,
        }

        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ai/test/fixtures/conformance/error-classification.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let vectors: Vec<Vector> = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()));
        assert!(!vectors.is_empty(), "expected conformance vectors");

        for case in vectors {
            let headers: BTreeMap<String, String> = case
                .headers
                .into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v))
                .collect();
            let message = case
                .message
                .or_else(|| provider_error_message(&case.body))
                .unwrap_or_else(|| match case.status {
                    Some(status) => format!("Provider request failed with HTTP {status}"),
                    None => case.body.clone(),
                });
            let retry_after_ms = match case.now_epoch_ms {
                Some(now) => parse_retry_after_ms_at(&headers, now),
                None => parse_retry_after_ms(&headers),
            };
            let rate_limit = parse_rate_limit_details(&headers);
            let http = case.status.map(|status| HttpContext {
                url: "https://api.example/v1".into(),
                status,
                headers,
            });
            let err = classify_provider_failure(ProviderFailureInput {
                message,
                status: case.status,
                raw_body: Some(case.body),
                data: None,
                http,
                retry_after_ms,
                rate_limit,
            });

            let (actual_reason, actual_problem) = match err.reason() {
                AiErrorReason::RateLimit { .. } => ("RateLimit", None),
                AiErrorReason::QuotaExceeded { .. } => ("QuotaExceeded", None),
                AiErrorReason::ContextOverflow => ("ContextOverflow", None),
                AiErrorReason::PayloadTooLarge => ("PayloadTooLarge", None),
                AiErrorReason::MediaLimit => ("MediaLimit", None),
                AiErrorReason::InvalidReasoning => ("InvalidReasoning", None),
                AiErrorReason::InvalidRequest { .. } => ("InvalidRequest", None),
                AiErrorReason::Authentication => ("Authentication", None),
                AiErrorReason::ContentFilter => ("ContentFilter", None),
                AiErrorReason::Provider { problem, .. } => (
                    "Provider",
                    Some(match problem {
                        ProviderProblem::Internal => "internal",
                        ProviderProblem::IncompleteStream => "incomplete-stream",
                        ProviderProblem::Unknown => "unknown",
                    }),
                ),
                other => panic!("unexpected reason for {:?}: {other:?}", case.name),
            };
            let actual_retry_after = err.retry_after().map(|d| d.as_millis() as u64);

            let mut diffs = Vec::new();
            if actual_reason != case.expected.reason {
                diffs.push(format!(
                    "reason: got {actual_reason:?}, expected {:?}",
                    case.expected.reason
                ));
            }
            if let Some(expected_problem) = case.expected.problem.as_deref()
                && actual_problem != Some(expected_problem)
            {
                diffs.push(format!(
                    "problem: got {actual_problem:?}, expected {:?}",
                    Some(expected_problem)
                ));
            }
            if err.is_retryable() != case.expected.retryable {
                diffs.push(format!(
                    "retryable: got {}, expected {}",
                    err.is_retryable(),
                    case.expected.retryable
                ));
            }
            if actual_retry_after != case.expected.retry_after_ms {
                diffs.push(format!(
                    "retryAfterMs: got {actual_retry_after:?}, expected {:?}",
                    case.expected.retry_after_ms
                ));
            }
            if let Some(expected_code) = case.expected.code.as_deref()
                && err.code() != Some(expected_code)
            {
                diffs.push(format!(
                    "code: got {:?}, expected {:?}",
                    err.code(),
                    Some(expected_code)
                ));
            }

            if case.rust_pending {
                assert!(
                    !diffs.is_empty(),
                    "conformance case {:?} is marked rustPending but now matches — remove rustPending from error-classification.json",
                    case.name
                );
            } else {
                assert!(
                    diffs.is_empty(),
                    "conformance case {:?} failed:\n  {}",
                    case.name,
                    diffs.join("\n  ")
                );
            }
        }
    }
}
