//! Exact Rust port of `packages/http-recorder/src/redaction/{redactor,secrets}.ts`.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Map, Value};

use crate::model::{RequestSnapshot, ResponseSnapshot};

pub const REDACTED: &str = "[REDACTED]";

pub const DEFAULT_REDACT_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "proxy-authorization",
    "set-cookie",
    "x-api-key",
    "x-amz-security-token",
    "x-goog-api-key",
];

pub const DEFAULT_REDACT_QUERY: &[&str] = &[
    "access_token",
    "api-key",
    "api_key",
    "apikey",
    "code",
    "key",
    "signature",
    "sig",
    "token",
    "x-amz-credential",
    "x-amz-security-token",
    "x-amz-signature",
];

pub const DEFAULT_REQUEST_HEADERS: &[&str] = &["content-type", "accept", "openai-beta"];
pub const DEFAULT_RESPONSE_HEADERS: &[&str] = &["content-type"];

pub const DEFAULT_REDACT_JSON_FIELDS: &[&str] = &[
    "access_token",
    "api_key",
    "apikey",
    "client_secret",
    "password",
    "refresh_token",
    "secret",
    "token",
];

static SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{16,}\b",
        r"\bsk-[A-Za-z0-9][A-Za-z0-9_-]{20,}\b",
        r"\bsk-ant-[A-Za-z0-9_-]{20,}\b",
        r"\bAIza[0-9A-Za-z_-]{20,}\b",
        r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
        r"\bgh[pousr]_[A-Za-z0-9_]{20,}\b",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("valid secret regex"))
    .collect()
});

pub type StringTransform = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Additive redaction and header-allowlist policy mirroring `HttpRecorder.RedactOptions`.
#[derive(Clone, Default)]
pub struct RedactOptions {
    pub headers: Vec<String>,
    pub allow_request_headers: Vec<String>,
    pub allow_response_headers: Vec<String>,
    pub query_parameters: Vec<String>,
    pub json_fields: Vec<String>,
    pub url: Option<StringTransform>,
    pub body: Option<StringTransform>,
}

#[derive(Clone)]
pub struct Redactor {
    request_allow: HashSet<String>,
    response_allow: HashSet<String>,
    redact_headers: HashSet<String>,
    redact_query: HashSet<String>,
    redact_json_fields: HashSet<String>,
    url_transform: Option<StringTransform>,
    body_transform: Option<StringTransform>,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::new(RedactOptions::default())
    }
}

impl Redactor {
    pub fn new(options: RedactOptions) -> Self {
        let mut request_allow: HashSet<String> = DEFAULT_REQUEST_HEADERS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        request_allow.extend(
            options
                .allow_request_headers
                .iter()
                .map(|s| s.to_ascii_lowercase()),
        );
        request_allow.extend(options.headers.iter().map(|s| s.to_ascii_lowercase()));

        let mut response_allow: HashSet<String> = DEFAULT_RESPONSE_HEADERS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        response_allow.extend(
            options
                .allow_response_headers
                .iter()
                .map(|s| s.to_ascii_lowercase()),
        );
        response_allow.extend(options.headers.iter().map(|s| s.to_ascii_lowercase()));

        let mut redact_headers: HashSet<String> = DEFAULT_REDACT_HEADERS
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        redact_headers.extend(options.headers.iter().map(|s| s.to_ascii_lowercase()));

        let mut redact_query: HashSet<String> = DEFAULT_REDACT_QUERY
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        redact_query.extend(
            options
                .query_parameters
                .iter()
                .map(|s| s.to_ascii_lowercase()),
        );

        let mut redact_json_fields: HashSet<String> = DEFAULT_REDACT_JSON_FIELDS
            .iter()
            .map(|s| normalize_field(s))
            .collect();
        redact_json_fields.extend(options.json_fields.iter().map(|s| normalize_field(s)));

        Self {
            request_allow,
            response_allow,
            redact_headers,
            redact_query,
            redact_json_fields,
            url_transform: options.url,
            body_transform: options.body,
        }
    }

    pub fn redact_url(&self, raw: &str) -> String {
        let Ok(mut parsed) = url::Url::parse(raw) else {
            return self
                .url_transform
                .as_ref()
                .map_or_else(|| raw.to_owned(), |f| f(raw));
        };
        if !parsed.username().is_empty() {
            let _ = parsed.set_username(REDACTED);
        }
        if parsed.password().is_some() {
            let _ = parsed.set_password(Some(REDACTED));
        }
        if parsed.query().is_some() {
            let pairs: Vec<(String, String)> = parsed
                .query_pairs()
                .map(|(k, v)| {
                    if self.redact_query.contains(&k.to_ascii_lowercase()) {
                        (k.into_owned(), REDACTED.to_owned())
                    } else {
                        (k.into_owned(), v.into_owned())
                    }
                })
                .collect();
            let mut qp = parsed.query_pairs_mut();
            qp.clear();
            for (k, v) in pairs {
                qp.append_pair(&k, &v);
            }
        }
        let s = parsed.to_string();
        match &self.url_transform {
            Some(f) => f(&s),
            None => s,
        }
    }

    pub fn redact_request_headers(
        &self,
        headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        redact_headers_with(headers, &self.request_allow, &self.redact_headers)
    }

    pub fn redact_response_headers(
        &self,
        headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        redact_headers_with(headers, &self.response_allow, &self.redact_headers)
    }

    pub fn redact_body(&self, body: &str) -> String {
        let redacted = match serde_json::from_str::<Value>(body) {
            Ok(parsed) => {
                let (next, changed) = redact_json_value(parsed, &self.redact_json_fields);
                if changed {
                    serde_json::to_string(&next).unwrap_or_else(|_| body.to_owned())
                } else {
                    body.to_owned()
                }
            }
            Err(_) => body.to_owned(),
        };
        match &self.body_transform {
            Some(f) => f(&redacted),
            None => redacted,
        }
    }

    pub fn redact_request(&self, snapshot: &RequestSnapshot) -> RequestSnapshot {
        RequestSnapshot {
            method: snapshot.method.clone(),
            url: self.redact_url(&snapshot.url),
            headers: self.redact_request_headers(&snapshot.headers),
            body: self.redact_body(&snapshot.body),
        }
    }

    pub fn redact_response(&self, snapshot: &ResponseSnapshot) -> ResponseSnapshot {
        ResponseSnapshot {
            status: snapshot.status,
            headers: self.redact_response_headers(&snapshot.headers),
            body: self.redact_body(&snapshot.body),
            body_encoding: snapshot.body_encoding,
        }
    }
}

fn redact_headers_with(
    headers: &BTreeMap<String, String>,
    allow: &HashSet<String>,
    redact: &HashSet<String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if !allow.contains(&lower) {
            continue;
        }
        let val = if redact.contains(&lower) {
            REDACTED.to_owned()
        } else {
            value.clone()
        };
        out.insert(lower, val);
    }
    out
}

fn normalize_field(field: &str) -> String {
    field
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn redact_json_value(value: Value, fields: &HashSet<String>) -> (Value, bool) {
    match value {
        Value::Array(items) => {
            let mut changed = false;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let (next, c) = redact_json_value(item, fields);
                changed |= c;
                out.push(next);
            }
            (Value::Array(out), changed)
        }
        Value::Object(map) => {
            let mut changed = false;
            let mut out = Map::with_capacity(map.len());
            for (k, child) in map {
                if fields.contains(&normalize_field(&k)) {
                    if child.as_str() != Some(REDACTED) {
                        changed = true;
                    }
                    out.insert(k, Value::String(REDACTED.to_owned()));
                } else {
                    let (next, c) = redact_json_value(child, fields);
                    changed |= c;
                    out.insert(k, next);
                }
            }
            (Value::Object(out), changed)
        }
        other => (other, false),
    }
}

/// Detect potential secrets in diff strings so mismatch diagnostics never print live credentials.
pub fn contains_secret(text: &str) -> bool {
    SECRET_PATTERNS.iter().any(|p| p.is_match(text))
}
