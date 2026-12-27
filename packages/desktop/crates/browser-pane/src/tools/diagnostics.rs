//! Per-tab bounded console and network diagnostics with extension exclusion and sensitive-header
//! redaction (`packages/gui-plugins/src/browser/{diagnostics,diagnostics-machine}.ts`).

mod ingest;

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};

use serde_json::{Value, json};

use super::truncate_chars;

pub const MAX_RETAINED_MESSAGES: usize = 500;
pub const MAX_RETAINED_REQUESTS: usize = 500;
/// Hard per-tab approximate heap budget across retained console messages, network requests, and
/// out-of-order stashed `ExtraInfo` events (3 MiB total per live attached tab).
pub const MAX_DIAGNOSTICS_BYTES: usize = 3 * 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 768 * 1024;
const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_STASHED_BYTES: usize = 256 * 1024;
const _: () = assert!(MAX_MESSAGE_BYTES + MAX_REQUEST_BYTES + MAX_STASHED_BYTES == MAX_DIAGNOSTICS_BYTES);
const MAX_TEXT: usize = 100_000;
const MAX_METHOD_LEN: usize = 64;
const MAX_HEADER_COUNT: usize = 100;
const MAX_HEADER_VALUE: usize = 2_000;
const MAX_HEADERS_TOTAL: usize = 16_000;

const REDACTED_HEADERS: &[&str] = &["cookie", "set-cookie", "authorization", "proxy-authorization"];

#[derive(Clone, Debug)]
pub struct ConsoleEntry {
    pub id: String,
    pub timestamp_ms: f64,
    pub level: &'static str,
    pub text: String,
    pub text_truncated: bool,
    pub source: Option<(String, u64, u64)>,
}

impl ConsoleEntry {
    fn approx_bytes(&self) -> usize { size_of::<Self>() + self.id.len() + self.text.len() + self.source.as_ref().map_or(0, |(u, _, _)| u.len()) }

    pub fn to_json(&self) -> Value {
        let mut obj = json!({ "id": self.id, "timestampMs": self.timestamp_ms, "level": self.level, "text": self.text, "textTruncated": self.text_truncated });
        if let Some((url, line, col)) = &self.source { obj["source"] = json!({ "url": url, "line": line, "column": col }); }
        obj
    }
}

/// Compact sorted header slice (entries sorted ascending by lowercase key with unique keys; 0 B heap when empty, single flat allocation when populated).
pub type HeaderSlice = Box<[(Box<str>, Box<str>)]>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HttpMethod { Get, Post, Put, Delete, Patch, Head, Options, Other }

const HTTP_METHODS: &[(HttpMethod, &str)] = &[
    (HttpMethod::Get, "GET"), (HttpMethod::Post, "POST"), (HttpMethod::Put, "PUT"),
    (HttpMethod::Delete, "DELETE"), (HttpMethod::Patch, "PATCH"), (HttpMethod::Head, "HEAD"),
    (HttpMethod::Options, "OPTIONS"),
];

impl HttpMethod {
    fn from_raw(raw: &str) -> (Self, Option<Box<str>>) {
        HTTP_METHODS.iter().find(|(_, s)| *s == raw).map_or_else(|| (Self::Other, Some(truncate_chars(raw, MAX_METHOD_LEN).into_boxed_str())), |(m, _)| (*m, None))
    }

    pub fn as_str(self) -> Option<&'static str> { HTTP_METHODS.iter().find(|(m, _)| *m == self).map(|(_, s)| *s) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ResourceType { Document, Stylesheet, Image, Media, Font, Script, Xhr, Fetch, EventSource, WebSocket, Manifest, Other }

const RESOURCE_TYPES: &[(ResourceType, &str)] = &[
    (ResourceType::Document, "document"), (ResourceType::Stylesheet, "stylesheet"),
    (ResourceType::Image, "image"), (ResourceType::Media, "media"), (ResourceType::Font, "font"),
    (ResourceType::Script, "script"), (ResourceType::Xhr, "xhr"), (ResourceType::Fetch, "fetch"),
    (ResourceType::EventSource, "eventsource"), (ResourceType::WebSocket, "websocket"),
    (ResourceType::Manifest, "manifest"),
];

impl ResourceType {
    fn from_raw(raw: &str) -> Self { RESOURCE_TYPES.iter().find(|(_, s)| raw.eq_ignore_ascii_case(s)).map_or(Self::Other, |(t, _)| *t) }

    pub fn as_str(self) -> &'static str { RESOURCE_TYPES.iter().find(|(t, _)| *t == self).map_or("other", |(_, s)| *s) }
}

#[derive(Clone, Debug)]
pub struct FailedHop { pub duration_ms: f64, pub failure: Box<str> }

#[derive(Clone, Debug)]
pub enum HopPhase { Pending { started: f64 }, Completed { duration_ms: f64 }, Failed(Box<FailedHop>) }

#[derive(Clone, Debug, Default)]
struct HopCold { session_id: Option<Box<str>>, post_data: Option<Box<str>>, custom_method: Option<Box<str>> }

const FLAG_EXTENSION: u8 = 1 << 0; const FLAG_HEADERS_TRUNCATED: u8 = 1 << 1;
const FLAG_HAS_POST_DATA: u8 = 1 << 2; const FLAG_POST_DATA_TRUNCATED: u8 = 1 << 3;

#[derive(Clone, Debug)]
pub struct NetworkHop {
    pub id: Box<str>,
    pub native_id: Box<str>,
    pub url: Box<str>,
    pub mime_type: Box<str>,
    pub request_headers: HeaderSlice,
    pub response_headers: HeaderSlice,
    pub phase: HopPhase,
    pub timestamp_ms: f64,
    cold: Option<Box<HopCold>>,
    pub status_code: Option<u16>,
    pub method: HttpMethod,
    pub resource_type: ResourceType,
    flags: u8,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<NetworkHop>() == 136);

impl NetworkHop {
    pub fn is_extension(&self) -> bool { self.flags & FLAG_EXTENSION != 0 }
    pub fn headers_truncated(&self) -> bool { self.flags & FLAG_HEADERS_TRUNCATED != 0 }
    pub fn has_post_data(&self) -> bool { self.flags & FLAG_HAS_POST_DATA != 0 }
    pub fn post_data_truncated(&self) -> bool { self.flags & FLAG_POST_DATA_TRUNCATED != 0 }
    pub fn session_id(&self) -> Option<&str> { self.cold.as_ref().and_then(|c| c.session_id.as_deref()) }
    pub fn post_data(&self) -> Option<&str> { self.cold.as_ref().and_then(|c| c.post_data.as_deref()) }
    pub fn method_str(&self) -> &str {
        self.method.as_str().unwrap_or_else(|| self.cold.as_ref().and_then(|c| c.custom_method.as_deref()).unwrap_or(""))
    }

    pub fn estimated_bytes(&self) -> usize {
        let sid_len = self.session_id().map_or(0, str::len);
        let cold_bytes = self.cold.as_ref().map_or(0, |c| {
            size_of::<HopCold>() + [&c.session_id, &c.post_data, &c.custom_method].iter().map(|s| s.as_deref().map_or(0, str::len)).sum::<usize>()
        });
        let phase_bytes = match &self.phase { HopPhase::Failed(f) => size_of::<FailedHop>() + f.failure.len(), _ => 0 };
        // Includes matching `by_native` index entry (`"{session}:{native_id}" -> id`) overhead.
        let index_entry = sid_len + 1 + self.native_id.len() + self.id.len() + size_of::<(String, String)>() + 16;
        size_of::<Self>() + self.id.len() + self.native_id.len() + index_entry + self.url.len() + self.mime_type.len()
            + headers_approx_bytes(&self.request_headers) + headers_approx_bytes(&self.response_headers) + cold_bytes + phase_bytes
    }

    pub fn summary_json(&self) -> Value {
        let mut obj = json!({
            "id": &*self.id, "url": &*self.url, "method": self.method_str(),
            "resourceType": self.resource_type.as_str(), "timestampMs": self.timestamp_ms,
        });
        if let Some(code) = self.status_code { obj["statusCode"] = json!(code); }
        match &self.phase {
            HopPhase::Pending { .. } => { obj["state"] = json!("pending"); }
            HopPhase::Completed { duration_ms } => { obj["state"] = json!("completed"); obj["durationMs"] = json!(duration_ms); }
            HopPhase::Failed(f) => { obj["state"] = json!("failed"); obj["durationMs"] = json!(f.duration_ms); obj["failure"] = json!(&*f.failure); }
        }
        obj
    }

    /// Official `diagnostics-machine.ts:312`:
    /// `^(text\/|application\/(json|.*\+json|javascript|xml|.*\+xml|x-www-form-urlencoded))`, case-insensitive.
    pub fn is_text_response(&self) -> bool {
        let m = self.mime_type.as_ref();
        if starts_with_ascii_icase(m, "text/") { return true; }
        if !starts_with_ascii_icase(m, "application/") { return false; }
        let app = &m["application/".len()..];
        ["json", "javascript", "xml", "x-www-form-urlencoded"].iter().any(|p| starts_with_ascii_icase(app, p))
            || ["+json", "+xml"].iter().any(|n| contains_ascii_icase(app, n))
    }

    /// A hop with no response, or a WebSocket, has no body to read (`diagnostics-machine.ts:308-309`).
    fn response_captured(&self) -> bool { self.status_code.is_some() && self.resource_type != ResourceType::WebSocket }

    /// Whether `Network.getResponseBody` may be asked for this hop's body.
    pub fn response_body_fetchable(&self) -> bool {
        !matches!(self.phase, HopPhase::Pending { .. }) && self.response_captured() && self.is_text_response()
    }
}

struct StashedChain { events: Vec<(String, Value)>, bytes: usize }

/// Bounded console and network diagnostics store for one browser tab.
#[derive(Default)]
pub struct TabDiagnostics {
    scope: u64,
    seq: u64,
    messages: VecDeque<ConsoleEntry>,
    message_bytes: usize,
    dropped_messages: u64,
    requests: VecDeque<NetworkHop>,
    request_bytes: usize,
    by_native: HashMap<String, String>,
    dropped_requests: u64,
    /// `ExtraInfo` events that came before their `requestWillBeSent`, by `session:requestId`,
    /// replayed when it comes (official `MAX_STASHED_CHAINS` keys, `MAX_WIRE_QUEUE` each).
    stashed: HashMap<String, StashedChain>,
    stash_order: VecDeque<String>,
    stashed_bytes: usize,
}

impl TabDiagnostics {
    pub fn new(scope: u64) -> Self { Self { scope, ..Self::default() } }

    /// Approximate heap bytes retained by console messages, network requests, and stashed events.
    pub fn estimated_bytes(&self) -> usize { self.message_bytes.saturating_add(self.request_bytes).saturating_add(self.stashed_bytes) }

    /// Releases all retained heap buffers while preserving `scope` and monotonic `seq` and folding
    /// evicted entry counts into `dropped_*` (used on Tier 3 hibernation so post-wake IDs never
    /// alias pre-hibernation IDs).
    pub fn release(&mut self) {
        self.dropped_messages = self.dropped_messages.saturating_add(self.messages.len() as u64);
        self.dropped_requests = self.dropped_requests.saturating_add(self.requests.len() as u64);
        (self.messages, self.requests, self.by_native) = Default::default();
        (self.stashed, self.stash_order) = Default::default();
        (self.message_bytes, self.request_bytes, self.stashed_bytes) = (0, 0, 0);
    }

    /// Trims retained diagnostics down to at most `max_bytes` approximate heap bytes by evicting
    /// oldest entries in `stashed` -> `requests` -> `messages` order while preserving `scope` and
    /// monotonic `seq` and folding evicted counts into `dropped_*`. Returns approximate bytes
    /// freed.
    pub fn trim_to_bytes(&mut self, max_bytes: usize) -> usize {
        let before = self.estimated_bytes();
        if max_bytes == 0 {
            self.release();
            return before;
        }
        if before <= max_bytes {
            return 0;
        }
        while self.estimated_bytes() > max_bytes {
            let Some(oldest) = self.stash_order.pop_front() else {
                self.stashed.clear();
                self.stashed_bytes = 0;
                break;
            };
            if let Some(removed) = self.stashed.remove(&oldest) {
                self.stashed_bytes = self.stashed_bytes.saturating_sub(removed.bytes);
            }
        }
        while self.estimated_bytes() > max_bytes {
            let Some(old) = self.requests.pop_front() else {
                self.by_native.clear();
                self.request_bytes = 0;
                break;
            };
            let key = format!("{}:{}", old.session_id().unwrap_or(""), old.native_id);
            if self.by_native.get(&key).map(String::as_str) == Some(old.id.as_ref()) {
                self.by_native.remove(&key);
            }
            self.request_bytes = self.request_bytes.saturating_sub(old.estimated_bytes());
            self.dropped_requests = self.dropped_requests.saturating_add(1);
        }
        while self.estimated_bytes() > max_bytes {
            let Some(old) = self.messages.pop_front() else {
                self.message_bytes = 0;
                break;
            };
            self.message_bytes = self.message_bytes.saturating_sub(old.approx_bytes());
            self.dropped_messages = self.dropped_messages.saturating_add(1);
        }
        if self.stashed.is_empty() {
            (self.stashed, self.stash_order, self.stashed_bytes) = Default::default();
        } else {
            trim_map(&mut self.stashed);
            trim_deque(&mut self.stash_order);
        }
        if self.requests.is_empty() {
            (self.requests, self.by_native, self.request_bytes) = Default::default();
        } else {
            trim_deque(&mut self.requests);
            trim_map(&mut self.by_native);
        }
        if self.messages.is_empty() {
            self.messages = Default::default();
            self.message_bytes = 0;
        } else {
            trim_deque(&mut self.messages);
        }
        before.saturating_sub(self.estimated_bytes())
    }

    pub fn clear(&mut self) {
        self.release();
        (self.dropped_messages, self.dropped_requests) = (0, 0);
    }

    pub fn query_console(&self, min_level: Option<&str>, limit: Option<usize>) -> Value {
        let min_rank = level_rank(min_level.unwrap_or("info"));
        let matching: Vec<&ConsoleEntry> = self.messages.iter().filter(|e| level_rank(e.level) >= min_rank).collect();
        paged_json("messages", &matching, limit, self.dropped_messages, ConsoleEntry::to_json)
    }

    pub fn query_network_list(&self, url_contains: Option<&str>, resource_type: Option<&str>, limit: Option<usize>) -> Value {
        let matching: Vec<&NetworkHop> = self.requests.iter()
            .filter(|h| !h.is_extension() && url_contains.is_none_or(|sub| h.url.contains(sub)) && resource_type.is_none_or(|rt| h.resource_type.as_str() == rt))
            .collect();
        paged_json("requests", &matching, limit, self.dropped_requests, NetworkHop::summary_json)
    }

    pub fn network_hop(&self, id: &str) -> Option<&NetworkHop> {
        self.requests.iter().find(|h| !h.is_extension() && h.id.as_ref() == id)
    }

    pub fn format_network_get(
        hop: &NetworkHop, include_body: bool, include_response_body: bool, max_body_chars: usize, fetched_response: Option<Result<String, &'static str>>,
    ) -> Value {
        let headers_json = |h: &HeaderSlice| -> Vec<Value> { h.iter().map(|(k, v)| json!({ "name": &**k, "value": &**v })).collect() };
        let unavail = |reason: &str| json!({ "state": "unavailable", "reason": reason });
        let text_body = |data: &str, pre_trunc: bool| {
            let text = truncate_chars(data, max_body_chars);
            let truncated = pre_trunc || text.len() < data.len();
            json!({ "state": "text", "text": text, "truncated": truncated })
        };
        let req_body = if !include_body {
            json!({ "state": "notRequested" })
        } else if let Some(data) = hop.post_data() {
            text_body(data, hop.post_data_truncated())
        } else if hop.has_post_data() {
            unavail("notCaptured")
        } else {
            json!({ "state": "empty" })
        };
        // `include_response_body` is already `includeResponseBody ?? includeBody` (`diagnostics.ts:287`).
        let resp_body = if !include_response_body {
            json!({ "state": "notRequested" })
        } else if matches!(hop.phase, HopPhase::Pending { .. }) {
            json!({ "state": "pending" })
        } else if !hop.response_captured() {
            unavail("notCaptured")
        } else if !hop.is_text_response() {
            unavail("binary")
        } else {
            match fetched_response {
                Some(Ok(text)) if text.is_empty() => json!({ "state": "empty" }),
                Some(Ok(text)) => text_body(&text, false),
                Some(Err(reason)) => unavail(reason),
                None => unavail("backendUnavailable"),
            }
        };
        json!({
            "request": hop.summary_json(),
            "requestHeaders": headers_json(&hop.request_headers),
            "responseHeaders": headers_json(&hop.response_headers),
            "headersTruncated": hop.headers_truncated(),
            "requestBody": req_body,
            "responseBody": resp_body,
        })
    }
}

/// Redacts sensitive headers (`cookie`, `set-cookie`, `authorization`, `proxy-authorization`) to
/// `"<redacted>"`, lowercasing names and enforcing size bounds (`diagnostics-machine.ts:496-522`).
pub fn redact_headers(raw: Option<&Value>) -> (HeaderSlice, bool) {
    let Some(obj) = raw.and_then(Value::as_object).filter(|o| !o.is_empty()) else {
        return (Box::default(), false);
    };
    let mut out = Vec::with_capacity(obj.len().min(MAX_HEADER_COUNT));
    let mut total = 0usize;
    let mut truncated = obj.len() > MAX_HEADER_COUNT;
    for (k, v) in obj.iter().take(MAX_HEADER_COUNT) {
        let mut name = truncate_chars(k, 2_048);
        name.make_ascii_lowercase();
        let remaining = MAX_HEADERS_TOTAL.saturating_sub(total + name.len());
        if remaining == 0 { truncated = true; break; }
        let value_cap = MAX_HEADER_VALUE.min(remaining);
        // `(bounded value, source length)`: a bound shorter than its source was truncated.
        let (val_bound, src_len) = if REDACTED_HEADERS.contains(&name.as_str()) {
            (truncate_chars("<redacted>", value_cap), "<redacted>".len())
        } else if let Value::String(s) = v {
            (truncate_chars(s, value_cap), s.len())
        } else {
            let raw_s = v.to_string();
            let raw_len = raw_s.len();
            (if raw_len <= value_cap { raw_s } else { truncate_chars(&raw_s, value_cap) }, raw_len)
        };
        truncated |= val_bound.len() < src_len || name.len() < k.len();
        total += name.len() + val_bound.len();
        out.push((name.into_boxed_str(), val_bound.into_boxed_str()));
    }
    // Reverse + stable sort + keep-first keeps the last of case-folded duplicates, matching
    // BTreeMap::insert overwrite order.
    out.reverse();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    (out.into_boxed_slice(), truncated)
}

/// Merges sorted `extra` (already redacted) under the sorted headers a hop holds (which win) and
/// bounds the result as one set (`diagnostics-machine.ts:148,165,182` `trimHeaders({ ...extra, ...latest })`).
fn merge_headers(dst: &mut HeaderSlice, extra: HeaderSlice) -> bool {
    if dst.is_empty() && extra.is_empty() { return false; }
    let mut a = std::mem::take(dst).into_vec().into_iter().peekable();
    let mut b = extra.into_vec().into_iter().peekable();
    let mut merged = Vec::with_capacity((a.len() + b.len()).min(MAX_HEADER_COUNT));
    let (mut total, mut truncated) = (0usize, false);
    loop {
        let next = match (a.peek(), b.peek()) {
            (Some(x), Some(y)) => match x.0.cmp(&y.0) {
                Ordering::Less => a.next(),
                Ordering::Greater => b.next(),
                Ordering::Equal => { b.next(); a.next() }
            },
            (Some(_), None) => a.next(),
            (None, Some(_)) => b.next(),
            (None, None) => break,
        };
        let Some((name, mut value)) = next else { break };
        let remaining = MAX_HEADERS_TOTAL.saturating_sub(total + name.len());
        if merged.len() >= MAX_HEADER_COUNT || remaining == 0 { truncated = true; continue; }
        if value.len() > remaining && value.chars().count() > remaining {
            value = truncate_chars(&value, remaining).into_boxed_str();
            truncated = true;
        }
        total += name.len() + value.len();
        merged.push((name, value));
    }
    *dst = merged.into_boxed_slice();
    truncated
}

#[inline]
fn starts_with_ascii_icase(s: &str, prefix: &str) -> bool { s.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes())) }

#[inline]
fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    needle.is_empty() || haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn level_rank(level: &str) -> u8 { match level { "debug" => 0, "info" => 1, "warning" => 2, "error" => 3, _ => 1 } }

struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> { self.0 += buf.len(); Ok(buf.len()) }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

fn json_encoded_len(v: &Value) -> usize {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, v).ok();
    counter.0
}

/// The newest `limit` (default 100) items as JSON, oldest first, bounded to `MAX_TEXT` encoded bytes.
fn paged_json<T>(key: &str, matching: &[&T], limit: Option<usize>, dropped: u64, to_json: impl Fn(&T) -> Value) -> Value {
    let start = matching.len().saturating_sub(limit.unwrap_or(100));
    let (mut items, mut size) = (Vec::with_capacity(matching.len() - start), 0usize);
    for item in matching[start..].iter().rev() {
        let val = to_json(item);
        let len = json_encoded_len(&val);
        if size + len > MAX_TEXT { break; }
        size += len;
        items.push(val);
    }
    items.reverse();
    let truncated = items.len() < matching.len();
    json!({ key: items, "truncated": truncated, "dropped": dropped })
}

fn headers_approx_bytes(headers: &HeaderSlice) -> usize {
    headers.len() * size_of::<(Box<str>, Box<str>)>() + headers.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
}

fn merge_redacted_headers(dst: &mut HeaderSlice, flags: &mut u8, raw: Option<&Value>) {
    let (extra, trunc) = redact_headers(raw);
    if merge_headers(dst, extra) || trunc { *flags |= FLAG_HEADERS_TRUNCATED; }
}

fn trim_deque<T>(d: &mut VecDeque<T>) {
    if d.is_empty() {
        d.shrink_to_fit();
    } else if d.capacity() > 64 && d.len().saturating_mul(4) < d.capacity() {
        d.shrink_to(d.len().saturating_mul(2));
    }
}

fn trim_map<V>(m: &mut HashMap<String, V>) {
    if m.capacity() > 64 && m.len().saturating_mul(4) < m.capacity() {
        m.shrink_to(m.len().saturating_mul(2));
    }
}
