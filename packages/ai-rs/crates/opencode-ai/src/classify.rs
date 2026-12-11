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

fn compile_all(patterns: &[&str]) -> Vec<Regex> {
    patterns.iter().filter_map(|p| Regex::new(p).ok()).collect()
}

static CONTEXT_OVERFLOW_PATTERNS: LazyLock<Option<RegexSet>> = LazyLock::new(|| {
    compile_set(&[
        r"(?i)prompt is too long",
        r"(?i)input is too long for (?:the )?(?:requested|selected) model",
        r"(?i)too large for the model'?s configured input limit",
        r"(?i)input tokens exceeds? the model'?s? context limit",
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
    ])
});

// Rust's `regex` crate does not support lookahead, so media-unit exclusions are checked explicitly.
static MEDIA_LIMIT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    compile_all(&[
        r"(?i)\btoo many (?:images?|pdfs?|videos?|audios?|media files?)\b",
        r"(?i)\btoo much media\b",
        r"(?i)\b(?:image|pdf|video|audio) count exceeds (?:the )?(?:max(?:imum)?|limit)\b",
        r"(?i)\brequest contains \d+ (?:images?|pdfs?|videos?|audios?),?\s*exceeding (?:the )?(?:max(?:imum)?|limit)\b",
        r"(?i)\b(?:total )?number of (?:the )?(?:input )?(?:images?|pdfs?|videos?|audios?).{0,20}\bexceeds?\b.{0,25}\b(?:max(?:imum)?|limit)\b",
        r"(?i)\bexceed(?:s|ed|ing) (?:the )?max(?:imum)? (?:allowed )?(?:number|count) of (?:images?|pdfs?|videos?|audios?)\b",
        r"(?i)\bat most \d+ (?:new )?(?:image|pdf|video|audio)(?:s|\(s\))?\b",
        r"(?i)\b(?:images?|pdfs?|videos?|audios?) exceed(?:s|ed)? the api limit\b",
        r"(?i)\ba request may include (?:one|\d+) (?:images?|pdfs?|videos?|audios?)\b",
    ])
});

static MEDIA_NON_COUNT_FOLLOW: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(r"(?i)^\s*(?:pages?|tokens?|pixels?|px|mb|mib|kb|kib|gb|gib|bytes?)\b")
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
static TOKEN_QUOTA_EXCEEDED: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)token_quota[-_\s]?exceeded"));
static RATE_LIMIT_EXHAUSTED: LazyLock<Option<Regex>> =
    LazyLock::new(|| compile_regex(r"(?i)rate[-_\s]?limit exhausted"));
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

/// Error codes carried by a provider JSON payload, preserving original case.
pub fn provider_codes_from_value(value: &Value) -> Vec<String> {
    let Some(obj) = value.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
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
        push_str(err.get("code"), &mut out);
        push_str(err.get("type"), &mut out);
        push_str(err.get("status"), &mut out);
        push_str(err.get("error_type"), &mut out);
        if let Some(details) = err.get("details").and_then(Value::as_array) {
            for detail in details {
                push_str(detail.as_object().and_then(|d| d.get("reason")), &mut out);
            }
        }
        if let Some(inner) = err.get("innererror").and_then(Value::as_object) {
            push_str(inner.get("code"), &mut out);
        }
        if let Some(metadata) = err.get("metadata").and_then(Value::as_object) {
            push_str(metadata.get("error_type"), &mut out);
        }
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
    let obj = value.as_object()?;
    let non_empty = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .filter(|s| s.chars().any(|c| !c.is_whitespace()))
            .map(str::to_owned)
    };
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
    MEDIA_LIMIT_PATTERNS.iter().any(|p| {
        p.find_iter(message).any(|m| {
            let tail = &message[m.end()..];
            !MEDIA_NON_COUNT_FOLLOW
                .as_ref()
                .is_some_and(|re| re.is_match(tail))
        })
    })
}

fn is_quota_text(text: &str) -> bool {
    if !QUOTA_TEXT.as_ref().is_some_and(|re| re.is_match(text)) {
        return false;
    }
    if TOKEN_QUOTA_EXCEEDED
        .as_ref()
        .is_some_and(|re| re.is_match(text))
        || RATE_LIMIT_EXHAUSTED
            .as_ref()
            .is_some_and(|re| re.is_match(text))
    {
        return false;
    }
    true
}

/// Parse `retry-after-ms` or `retry-after` (numeric seconds) headers into milliseconds.
pub fn parse_retry_after_ms(headers: &BTreeMap<String, String>) -> Option<u64> {
    if let Some(raw) = headers.get("retry-after-ms")
        && let Ok(ms) = raw.trim().parse::<f64>()
        && ms.is_finite()
    {
        return Some(ms.max(0.0).ceil() as u64);
    }
    if let Some(raw) = headers.get("retry-after")
        && let Ok(secs) = raw.trim().parse::<f64>()
        && secs.is_finite()
    {
        return Some((secs * 1000.0).max(0.0).ceil() as u64);
    }
    None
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

/// Classify a provider HTTP or mid-stream failure into a structured [`AiErrorReason`].
pub fn classify_provider_failure(input: ProviderFailureInput) -> AiErrorReason {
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

    let media_status = matches!(input.status, None | Some(400) | Some(413) | Some(422));
    if media_status
        && !has_code("throttlingexception")
        && (any_in(MEDIA_LIMIT_CODES) || is_media_limit(&text))
    {
        return AiErrorReason::MediaLimit {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
        };
    }

    if input.status != Some(429)
        && !has_code("throttlingexception")
        && (has_code("request_too_large")
            || has_code("user_request_timeout")
            || is_payload_too_large(&text))
    {
        return AiErrorReason::PayloadTooLarge {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
        };
    }

    if client_scoped
        && (has_code("context_length_exceeded")
            || has_code("model_context_window_exceeded")
            || (input.status != Some(429)
                && !has_code("throttlingexception")
                && is_context_overflow_message(&text)))
    {
        return AiErrorReason::ContextOverflow {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
        };
    }

    if input.status == Some(413) {
        return AiErrorReason::PayloadTooLarge {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
        };
    }

    if client_scoped
        && input.status != Some(429)
        && THINKING_SIGNATURE_TEXT
            .as_ref()
            .is_some_and(|re| re.is_match(&input.message))
    {
        return AiErrorReason::InvalidReasoning {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
        };
    }

    if any_in(CONTENT_POLICY_CODES)
        || (client_scoped
            && CONTENT_POLICY_TEXT
                .as_ref()
                .is_some_and(|re| re.is_match(&input.message)))
    {
        return AiErrorReason::ContentFilter {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
        };
    }

    if input.status == Some(402)
        || any_in(QUOTA_CODES)
        || (input.status == Some(429) && is_quota_text(&text))
    {
        return AiErrorReason::QuotaExceeded {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
            retry_after_ms: input.retry_after_ms,
        };
    }

    if matches!(input.status, Some(401) | Some(403))
        || any_in(AUTH_CODES)
        || (input.status == Some(400) && AUTH_TEXT.as_ref().is_some_and(|re| re.is_match(&text)))
    {
        return AiErrorReason::Authentication {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
        };
    }

    if input.status == Some(429)
        || codes.iter().any(|c| {
            c.contains("rate_limit") || c == "too_many_requests" || c == "throttlingexception"
        })
        || RATE_LIMIT_TEXT
            .as_ref()
            .is_some_and(|re| re.is_match(&text))
    {
        return AiErrorReason::RateLimit {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
            retry_after_ms: input.retry_after_ms,
            rate_limit: input.rate_limit,
        };
    }

    if matches!(input.status, Some(408) | Some(409))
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
        return AiErrorReason::Provider {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
            problem: ProviderProblem::Internal,
            retry_after_ms: input.retry_after_ms,
        };
    }

    if any_in(INVALID_REQUEST_CODES) || input.status.is_some_and(|s| (400..500).contains(&s)) {
        return AiErrorReason::InvalidRequest {
            message: input.message,
            body: input.raw_body,
            http: input.http,
            code,
            parameter: None,
        };
    }

    AiErrorReason::Provider {
        message: input.message,
        body: input.raw_body,
        http: input.http,
        code,
        problem: ProviderProblem::Unknown,
        retry_after_ms: None,
    }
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
        AiError::new(classify_provider_failure(ProviderFailureInput {
            message,
            status,
            raw_body: Some(body.to_owned()),
            data: None,
            http,
            retry_after_ms,
            rate_limit,
        }))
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
        assert_eq!(err.retry_after_ms(), Some(2500));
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
        assert!(matches!(
            sig.reason(),
            AiErrorReason::InvalidReasoning { .. }
        ));
    }

    #[test]
    fn all_static_patterns_compile() {
        assert!(CONTEXT_OVERFLOW_PATTERNS.is_some());
        assert!(OVERFLOW_NO_BODY.is_some());
        assert!(OVERFLOW_EXCLUSIONS.is_some());
        assert!(PAYLOAD_TOO_LARGE_PATTERNS.is_some());
        assert_eq!(MEDIA_LIMIT_PATTERNS.len(), 9);
        assert!(MEDIA_NON_COUNT_FOLLOW.is_some());
        assert!(GATEWAY_CODE_LABEL.is_some());
        assert!(AUTH_TEXT.is_some());
        assert!(RATE_LIMIT_TEXT.is_some());
        assert!(QUOTA_TEXT.is_some());
        assert!(TOKEN_QUOTA_EXCEEDED.is_some());
        assert!(RATE_LIMIT_EXHAUSTED.is_some());
        assert!(CONTENT_POLICY_TEXT.is_some());
        assert!(THINKING_SIGNATURE_TEXT.is_some());
        assert!(SERVER_ERROR_TEXT.is_some());
    }
}
