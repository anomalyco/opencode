//! Per-tab bounded console and network diagnostics with extension exclusion and sensitive-header
//! redaction (`packages/gui-plugins/src/browser/{diagnostics,diagnostics-machine}.ts`).

use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::hash::Hash;

use browser_policy::extension_origin;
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
const MAX_MIME_LEN: usize = 256;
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
    fn approx_bytes(&self) -> usize {
        size_of::<Self>() + self.id.len() + self.text.len() + self.source.as_ref().map_or(0, |(u, _, _)| u.len())
    }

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
        match HTTP_METHODS.iter().find(|(_, s)| *s == raw) {
            Some((m, _)) => (*m, None),
            None => (Self::Other, Some(truncate_chars(raw, MAX_METHOD_LEN).into_boxed_str())),
        }
    }

    pub fn as_str(self) -> Option<&'static str> {
        HTTP_METHODS.iter().find(|(m, _)| *m == self).map(|(_, s)| *s)
    }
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
    fn from_raw(raw: &str) -> Self {
        RESOURCE_TYPES.iter().find(|(_, s)| raw.eq_ignore_ascii_case(s)).map_or(Self::Other, |(t, _)| *t)
    }

    pub fn as_str(self) -> &'static str {
        RESOURCE_TYPES.iter().find(|(t, _)| *t == self).map_or("other", |(_, s)| *s)
    }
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
            size_of::<HopCold>()
                + c.session_id.as_deref().map_or(0, str::len)
                + c.post_data.as_deref().map_or(0, str::len)
                + c.custom_method.as_deref().map_or(0, str::len)
        });
        let phase_bytes = match &self.phase { HopPhase::Failed(f) => size_of::<FailedHop>() + f.failure.len(), _ => 0 };
        // Includes matching `by_native` index entry (`"{session}:{native_id}" -> id`) overhead.
        let index_entry = sid_len + 1 + self.native_id.len() + self.id.len() + size_of::<(String, String)>() + 16;
        size_of::<Self>()
            + self.id.len() + self.native_id.len() + index_entry
            + self.url.len() + self.mime_type.len()
            + headers_approx_bytes(&self.request_headers) + headers_approx_bytes(&self.response_headers)
            + cold_bytes + phase_bytes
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
        starts_with_ascii_icase(app, "json")
            || starts_with_ascii_icase(app, "javascript")
            || starts_with_ascii_icase(app, "xml")
            || starts_with_ascii_icase(app, "x-www-form-urlencoded")
            || contains_ascii_icase(app, "+json")
            || contains_ascii_icase(app, "+xml")
    }

    /// A hop with no response, or a WebSocket, has no body to read (`diagnostics-machine.ts:308-309`).
    fn response_captured(&self) -> bool { self.status_code.is_some() && self.resource_type != ResourceType::WebSocket }

    /// Whether `Network.getResponseBody` may be asked for this hop's body.
    pub fn response_body_fetchable(&self) -> bool {
        !matches!(self.phase, HopPhase::Pending { .. }) && self.response_captured() && self.is_text_response()
    }
}

struct StashedChain {
    events: Vec<(String, Value)>,
    bytes: usize,
}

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

const MAX_STASHED_CHAINS: usize = 128;
const MAX_WIRE_QUEUE: usize = 16;

impl TabDiagnostics {
    pub fn new(scope: u64) -> Self {
        Self { scope, ..Self::default() }
    }

    /// Approximate heap bytes retained by console messages, network requests, and stashed events.
    pub fn estimated_bytes(&self) -> usize {
        self.message_bytes.saturating_add(self.request_bytes).saturating_add(self.stashed_bytes)
    }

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

    pub fn clear(&mut self) {
        self.release();
        (self.dropped_messages, self.dropped_requests) = (0, 0);
    }

    fn next_id(&mut self) -> String {
        self.seq = self.seq.saturating_add(1);
        format!("diag_{}:{}", self.scope, self.seq)
    }

    /// Ingests one CDP event (`Runtime.*`, `Log.entryAdded`, `Network.*`), dropping any entry
    /// attributed to a browser extension and redacting `cookie`/`set-cookie`/`authorization`/
    /// `proxy-authorization` headers.
    pub fn ingest_cdp_event(&mut self, method: &str, params: &Value, session_id: Option<&str>) {
        match method {
            "Runtime.consoleAPICalled" => {
                if stack_is_extension(params.get("stackTrace")) { return; }
                let level = match params.get("type").and_then(Value::as_str).unwrap_or("log") {
                    "error" | "assert" => "error", "warning" => "warning", "debug" => "debug", _ => "info",
                };
                let text = params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .map_or_else(String::new, format_console_args);
                let ts = params.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0);
                self.push_console(level, &text, ts, first_frame_source(params.get("stackTrace")));
            }
            "Log.entryAdded" => {
                let Some(entry) = params.get("entry").filter(|e| !entry_is_extension(e)) else { return };
                let level = match entry.get("level").and_then(Value::as_str).unwrap_or("info") {
                    "verbose" => "debug", "warning" => "warning", "error" => "error", _ => "info",
                };
                let text = entry.get("text").and_then(Value::as_str).unwrap_or("");
                let ts = entry.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0);
                self.push_console(level, text, ts, frame_source(entry, false));
            }
            "Runtime.exceptionThrown" => {
                let Some(details) = params.get("exceptionDetails").filter(|d| !entry_is_extension(d)) else { return };
                let text = details.get("exception").and_then(|e| e.get("description")).and_then(Value::as_str)
                    .or_else(|| details.get("text").and_then(Value::as_str)).unwrap_or("Uncaught exception");
                let ts = params.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0);
                self.push_console("error", text, ts, frame_source(details, true));
            }
            "Network.requestWillBeSent" => {
                let Some(req_id) = params.get("requestId").and_then(Value::as_str) else { return };
                let Some(req) = params.get("request") else { return };
                let url = req.get("url").and_then(Value::as_str).unwrap_or("");
                let doc_url = params.get("documentURL").and_then(Value::as_str).unwrap_or("");
                let init_url = params.get("initiator").and_then(|i| i.get("url")).and_then(Value::as_str);
                let ext = extension_origin(url)
                    || extension_origin(doc_url)
                    || init_url.is_some_and(extension_origin)
                    || stack_is_extension(params.get("initiator").and_then(|i| i.get("stack")));
                // A redirect reuses the request ID: its earlier hop ends there with the redirect's
                // response (official `transitionChain` `redirected`, reported as completed).
                if let Some(redirect) = params.get("redirectResponse") {
                    self.mutate_native(params, session_id, |prev| {
                        if let HopPhase::Pending { started } = prev.phase {
                            let ts = params.get("timestamp").and_then(Value::as_f64).unwrap_or(started);
                            apply_response_meta(prev, redirect);
                            prev.phase = HopPhase::Completed { duration_ms: elapsed_ms(started, ts) };
                        }
                    });
                }
                let (headers, trunc) = redact_headers(req.get("headers"));
                let post_raw = req.get("postData").and_then(Value::as_str);
                let post_trunc = post_raw.is_some_and(|s| s.len() > 20_000);
                let post_data = post_raw.map(|s| truncate_chars(s, 20_000).into_boxed_str());
                let (method, custom_method) = HttpMethod::from_raw(req.get("method").and_then(Value::as_str).unwrap_or("GET"));
                let cold_sid = session_id.map(Box::<str>::from);
                let cold = (cold_sid.is_some() || post_data.is_some() || custom_method.is_some())
                    .then(|| Box::new(HopCold { session_id: cold_sid, post_data, custom_method }));
                let id = self.next_id();
                let key = native_key(session_id, req_id);
                self.by_native.insert(key.clone(), id.clone());
                let hop = NetworkHop {
                    id: id.into_boxed_str(),
                    native_id: Box::from(req_id),
                    url: truncate_chars(url, 16_384).into_boxed_str(),
                    mime_type: Box::default(),
                    request_headers: headers,
                    response_headers: Box::default(),
                    phase: HopPhase::Pending { started: params.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0) },
                    timestamp_ms: params.get("wallTime").and_then(Value::as_f64).unwrap_or(0.0) * 1000.0,
                    cold,
                    status_code: None,
                    method,
                    resource_type: ResourceType::from_raw(params.get("type").and_then(Value::as_str).unwrap_or("other")),
                    flags: (u8::from(ext) * FLAG_EXTENSION)
                        | (u8::from(trunc) * FLAG_HEADERS_TRUNCATED)
                        | (u8::from(req.get("hasPostData").and_then(Value::as_bool).unwrap_or(false)) * FLAG_HAS_POST_DATA)
                        | (u8::from(post_trunc) * FLAG_POST_DATA_TRUNCATED),
                };
                self.request_bytes = self.request_bytes.saturating_add(hop.estimated_bytes());
                self.requests.push_back(hop);
                self.evict_requests();
                if let Some(early) = self.stashed.remove(&key) {
                    self.stashed_bytes = self.stashed_bytes.saturating_sub(early.bytes);
                    self.stash_order.retain(|k| *k != key);
                    if self.stashed.is_empty() && self.stashed.capacity() > 16 {
                        self.stashed.shrink_to_fit();
                        self.stash_order.shrink_to_fit();
                    }
                    for (method, params) in early.events {
                        self.ingest_cdp_event(&method, &params, session_id);
                    }
                }
            }
            "Network.requestWillBeSentExtraInfo" => {
                if !self.mutate_native(params, session_id, |hop| {
                    merge_redacted_headers(&mut hop.request_headers, &mut hop.flags, params.get("headers"));
                }) {
                    self.stash(method, params, session_id);
                }
            }
            "Network.responseReceived" => {
                if let Some(resp) = params.get("response") {
                    self.mutate_native(params, session_id, |hop| apply_response_meta(hop, resp));
                }
            }
            "Network.responseReceivedExtraInfo" => {
                if !self.mutate_native(params, session_id, |hop| {
                    merge_redacted_headers(&mut hop.response_headers, &mut hop.flags, params.get("headers"));
                    if let Some(code) = parse_status_code(params.get("statusCode")) {
                        hop.status_code = Some(code);
                    }
                }) {
                    self.stash(method, params, session_id);
                }
            }
            "Network.loadingFinished" => {
                let ts = params.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0);
                self.mutate_native(params, session_id, |hop| {
                    if let HopPhase::Pending { started } = hop.phase {
                        hop.phase = HopPhase::Completed { duration_ms: elapsed_ms(started, ts) };
                    }
                });
            }
            "Network.loadingFailed" => {
                let ts = params.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0);
                let err = params.get("errorText").and_then(Value::as_str).unwrap_or("Request failed");
                self.mutate_native(params, session_id, |hop| {
                    if let HopPhase::Pending { started } = hop.phase {
                        let failure = truncate_chars(err, 2_048).into_boxed_str();
                        hop.phase = HopPhase::Failed(Box::new(FailedHop { duration_ms: elapsed_ms(started, ts), failure }));
                    }
                });
            }
            _ => {}
        }
    }

    /// Holds an `ExtraInfo` that came before its request, bounded by chain count, queue length,
    /// and total approximate byte budget (`MAX_STASHED_BYTES`).
    fn stash(&mut self, method: &str, params: &Value, session_id: Option<&str>) {
        let Some(req_id) = params.get("requestId").and_then(Value::as_str) else { return };
        let ev_bytes = size_of::<(String, Value)>() + method.len() + approx_json_bytes(params, MAX_STASHED_BYTES);
        if ev_bytes > MAX_STASHED_BYTES { return; }
        let key = native_key(session_id, req_id);
        if let Some(chain) = self.stashed.get_mut(&key) {
            if chain.events.len() >= MAX_WIRE_QUEUE || chain.bytes.saturating_add(ev_bytes) > MAX_STASHED_BYTES {
                return;
            }
            chain.events.push((method.to_owned(), params.clone()));
            chain.bytes = chain.bytes.saturating_add(ev_bytes);
            self.stashed_bytes = self.stashed_bytes.saturating_add(ev_bytes);
        } else {
            let chain_bytes = ev_bytes.saturating_add(key.len().saturating_mul(2) + size_of::<String>() * 2 + 48);
            if chain_bytes > MAX_STASHED_BYTES { return; }
            let chain = StashedChain { events: vec![(method.to_owned(), params.clone())], bytes: chain_bytes };
            self.stashed.insert(key.clone(), chain);
            self.stash_order.push_back(key);
            self.stashed_bytes = self.stashed_bytes.saturating_add(chain_bytes);
        }
        let stashed = &mut self.stashed;
        evict_ring(&mut self.stash_order, &mut self.stashed_bytes, 0, MAX_STASHED_CHAINS, MAX_STASHED_BYTES, |oldest| {
            stashed.remove(&oldest).map_or(0, |r| r.bytes)
        });
        shrink_map(&mut self.stashed);
    }

    fn mutate_native(&mut self, params: &Value, session_id: Option<&str>, f: impl FnOnce(&mut NetworkHop)) -> bool {
        let Some(hop) = self.find_native_mut(params, session_id) else { return false };
        let before = hop.estimated_bytes();
        f(hop);
        let after = hop.estimated_bytes();
        self.request_bytes = self.request_bytes.saturating_sub(before).saturating_add(after);
        self.evict_requests();
        true
    }

    fn evict_requests(&mut self) {
        let by_native = &mut self.by_native;
        self.dropped_requests += evict_ring(&mut self.requests, &mut self.request_bytes, 1, MAX_RETAINED_REQUESTS, MAX_REQUEST_BYTES, |old| {
            let k = native_key(old.session_id(), &old.native_id);
            if by_native.get(&k).map(String::as_str) == Some(old.id.as_ref()) {
                by_native.remove(&k);
            }
            old.estimated_bytes()
        });
        shrink_map(&mut self.by_native);
    }

    fn find_native_mut(&mut self, params: &Value, session_id: Option<&str>) -> Option<&mut NetworkHop> {
        let req_id = params.get("requestId").and_then(Value::as_str)?;
        let key = native_key(session_id, req_id);
        let pub_id = self.by_native.get(&key)?.as_str();
        self.requests.iter_mut().rev().find(|h| h.id.as_ref() == pub_id)
    }

    fn push_console(&mut self, level: &'static str, raw_text: &str, timestamp_ms: f64, source: Option<(String, u64, u64)>) {
        let text = truncate_chars(raw_text, 2_000);
        let text_truncated = text.len() < raw_text.len();
        let entry = ConsoleEntry {
            id: self.next_id(),
            timestamp_ms,
            level,
            text,
            text_truncated,
            source,
        };
        self.message_bytes = self.message_bytes.saturating_add(entry.approx_bytes());
        self.messages.push_back(entry);
        self.dropped_messages += evict_ring(&mut self.messages, &mut self.message_bytes, 1, MAX_RETAINED_MESSAGES, MAX_MESSAGE_BYTES, |old| old.approx_bytes());
    }

    pub fn query_console(&self, min_level: Option<&str>, limit: Option<usize>) -> Value {
        let min_rank = level_rank(min_level.unwrap_or("info"));
        let matching: Vec<&ConsoleEntry> = self.messages.iter().filter(|e| level_rank(e.level) >= min_rank).collect();
        paged_json("messages", &matching, limit, self.dropped_messages, ConsoleEntry::to_json)
    }

    pub fn query_network_list(&self, url_contains: Option<&str>, resource_type: Option<&str>, limit: Option<usize>) -> Value {
        let matching: Vec<&NetworkHop> = self
            .requests
            .iter()
            .filter(|h| !h.is_extension() && url_contains.is_none_or(|sub| h.url.contains(sub)) && resource_type.is_none_or(|rt| h.resource_type.as_str() == rt))
            .collect();
        paged_json("requests", &matching, limit, self.dropped_requests, NetworkHop::summary_json)
    }

    pub fn network_hop(&self, id: &str) -> Option<&NetworkHop> {
        self.requests.iter().find(|h| !h.is_extension() && h.id.as_ref() == id)
    }

    pub fn format_network_get(
        hop: &NetworkHop,
        include_body: bool,
        include_response_body: bool,
        max_body_chars: usize,
        fetched_response: Option<Result<String, &'static str>>,
    ) -> Value {
        let headers_json = |h: &HeaderSlice| -> Vec<Value> {
            h.iter().map(|(k, v)| json!({ "name": &**k, "value": &**v })).collect()
        };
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

#[inline]
fn parse_status_code(v: Option<&Value>) -> Option<u16> {
    v.and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok())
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
        let (val_bound, val_truncated) = if REDACTED_HEADERS.contains(&name.as_str()) {
            let bound = truncate_chars("<redacted>", value_cap);
            let tr = bound.len() < "<redacted>".len();
            (bound, tr)
        } else if let Value::String(s) = v {
            let bound = truncate_chars(s, value_cap);
            let tr = bound.len() < s.len();
            (bound, tr)
        } else {
            let raw_s = v.to_string();
            let raw_len = raw_s.len();
            let bound = if raw_len <= value_cap { raw_s } else { truncate_chars(&raw_s, value_cap) };
            let tr = bound.len() < raw_len;
            (bound, tr)
        };
        truncated |= val_truncated || name.len() < k.len();
        total += name.len() + val_bound.len();
        out.push((name.into_boxed_str(), val_bound.into_boxed_str()));
    }
    // Stable sort + keep-last matches BTreeMap::insert overwrite order on case-folded duplicates.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    if out.len() >= 2 {
        let mut w = 0usize;
        for r in 1..out.len() {
            if out[w].0 == out[r].0 { out.swap(w, r); }
            else { w += 1; if w != r { out.swap(w, r); } }
        }
        out.truncate(w + 1);
    }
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
                Ordering::Equal => { let _ = b.next(); a.next() }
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

fn stack_is_extension(stack: Option<&Value>) -> bool {
    let mut cur = stack;
    while let Some(s) = cur {
        if s.get("callFrames").and_then(Value::as_array).is_some_and(|frames| {
            frames.iter().any(|f| f.get("url").and_then(Value::as_str).is_some_and(extension_origin))
        }) { return true; }
        cur = s.get("parent");
    }
    false
}

#[inline]
fn elapsed_ms(started: f64, ts: f64) -> f64 { ((ts - started) * 1000.0).max(0.0) }

#[inline]
fn starts_with_ascii_icase(s: &str, prefix: &str) -> bool {
    s.as_bytes().get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

#[inline]
fn contains_ascii_icase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() { return true; }
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

fn format_console_args(args: &[Value]) -> String {
    let mut out = String::new();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 { out.push(' '); }
        append_console_arg(&mut out, arg);
    }
    out
}

fn append_console_arg(out: &mut String, a: &Value) {
    if a.get("type").and_then(Value::as_str) == Some("string") {
        out.push_str(a.get("value").and_then(Value::as_str).unwrap_or(""));
    } else if let Some(v) = a.get("value") {
        let _ = write!(out, "{v}");
    } else {
        out.push_str(a.get("description").or_else(|| a.get("unserializableValue")).or_else(|| a.get("type")).and_then(Value::as_str).unwrap_or(""));
    }
}

fn entry_is_extension(v: &Value) -> bool {
    v.get("url").and_then(Value::as_str).is_some_and(extension_origin) || stack_is_extension(v.get("stackTrace"))
}

fn native_key(session_id: Option<&str>, req_id: &str) -> String { format!("{}:{req_id}", session_id.unwrap_or("")) }

fn frame_source(v: &Value, read_col: bool) -> Option<(String, u64, u64)> {
    let url = v.get("url").and_then(Value::as_str).filter(|u| !u.is_empty())?;
    let line = v.get("lineNumber").and_then(Value::as_u64).unwrap_or(0) + 1;
    let col = if read_col { v.get("columnNumber").and_then(Value::as_u64).unwrap_or(0) + 1 } else { 1 };
    Some((truncate_chars(url, MAX_TEXT), line, col))
}

fn first_frame_source(stack: Option<&Value>) -> Option<(String, u64, u64)> {
    frame_source(stack?.get("callFrames")?.as_array()?.first()?, true)
}

fn evict_ring<T>(ring: &mut VecDeque<T>, bytes: &mut usize, min_keep: usize, max_len: usize, max_bytes: usize, mut on_evict: impl FnMut(T) -> usize) -> u64 {
    let mut dropped = 0u64;
    while ring.len() > max_len || (*bytes > max_bytes && ring.len() > min_keep) {
        let Some(old) = ring.pop_front() else { *bytes = 0; break; };
        *bytes = bytes.saturating_sub(on_evict(old));
        dropped += 1;
    }
    shrink_deque(ring);
    dropped
}

fn level_rank(level: &str) -> u8 { match level { "debug" => 0, "info" => 1, "warning" => 2, "error" => 3, _ => 1 } }

struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

fn json_encoded_len(v: &Value) -> usize {
    let mut counter = ByteCounter(0);
    let _ = serde_json::to_writer(&mut counter, v);
    counter.0
}

fn paged_json<T>(key: &str, matching: &[&T], limit: Option<usize>, dropped: u64, to_json: impl Fn(&T) -> Value) -> Value {
    let (items, truncated) = bounded_tail(matching, limit.unwrap_or(100), to_json);
    json!({ key: items, "truncated": truncated, "dropped": dropped })
}

fn bounded_tail<T>(items: &[&T], limit: usize, to_json: impl Fn(&T) -> Value) -> (Vec<Value>, bool) {
    let start = items.len().saturating_sub(limit);
    let (mut selected, mut size) = (Vec::with_capacity(items.len() - start), 0usize);
    for item in items[start..].iter().rev() {
        let val = to_json(item);
        let len = json_encoded_len(&val);
        if size + len > MAX_TEXT { break; }
        size += len;
        selected.push(val);
    }
    selected.reverse();
    let truncated = selected.len() < items.len();
    (selected, truncated)
}

fn shrink_deque<T>(d: &mut VecDeque<T>) {
    if d.capacity() > 64 && d.len().saturating_mul(4) < d.capacity() { d.shrink_to(d.len().saturating_mul(2)); }
}

fn shrink_map<K: Eq + Hash, V>(m: &mut HashMap<K, V>) {
    if m.capacity() > 64 && m.len().saturating_mul(4) < m.capacity() { m.shrink_to(m.len().saturating_mul(2)); }
}

fn headers_approx_bytes(headers: &HeaderSlice) -> usize {
    if headers.is_empty() { return 0; }
    headers.len() * size_of::<(Box<str>, Box<str>)>()
        + headers.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
}

fn approx_json_bytes(root: &Value, cap: usize) -> usize {
    let (mut total, mut stack) = (0usize, vec![root]);
    while let Some(v) = stack.pop() {
        total = total.saturating_add(size_of::<Value>());
        if total > cap { return total; }
        match v {
            Value::String(s) => total = total.saturating_add(s.len()),
            Value::Array(arr) => {
                if total.saturating_add(arr.len().saturating_mul(size_of::<Value>())) > cap {
                    return cap.saturating_add(1);
                }
                stack.extend(arr);
            }
            Value::Object(map) => for (k, val) in map {
                total = total.saturating_add(k.len() + size_of::<String>() + 24);
                if total > cap { return total; }
                stack.push(val);
            },
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
        if total > cap { return total; }
    }
    total
}

fn merge_redacted_headers(dst: &mut HeaderSlice, flags: &mut u8, raw: Option<&Value>) {
    let (extra, trunc) = redact_headers(raw);
    if merge_headers(dst, extra) || trunc { *flags |= FLAG_HEADERS_TRUNCATED; }
}

fn apply_response_meta(hop: &mut NetworkHop, resp: &Value) {
    merge_redacted_headers(&mut hop.response_headers, &mut hop.flags, resp.get("headers"));
    if hop.status_code.is_none() { hop.status_code = parse_status_code(resp.get("status")); }
    hop.mime_type = truncate_chars(resp.get("mimeType").and_then(Value::as_str).unwrap_or(""), MAX_MIME_LEN).into_boxed_str();
}
