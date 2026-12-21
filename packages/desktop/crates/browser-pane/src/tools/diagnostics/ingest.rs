//! Applies console and network events to the bounded per-tab diagnostics store.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::hash::Hash;

use browser_policy::extension_origin;
use serde_json::Value;

use super::{
    ConsoleEntry, FLAG_EXTENSION, FLAG_HAS_POST_DATA, FLAG_HEADERS_TRUNCATED,
    FLAG_POST_DATA_TRUNCATED, FailedHop, HopCold, HopPhase, HttpMethod, MAX_MESSAGE_BYTES,
    MAX_REQUEST_BYTES, MAX_RETAINED_MESSAGES, MAX_RETAINED_REQUESTS, MAX_STASHED_BYTES, MAX_TEXT,
    NetworkHop, ResourceType, StashedChain, TabDiagnostics, merge_redacted_headers, redact_headers,
    truncate_chars,
};

const MAX_MIME_LEN: usize = 256;
const MAX_STASHED_CHAINS: usize = 128;
const MAX_WIRE_QUEUE: usize = 16;

impl TabDiagnostics {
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
                let level = match str_at(params, "type").unwrap_or("log") {
                    "error" | "assert" => "error", "warning" => "warning", "debug" => "debug", _ => "info",
                };
                let text = params.get("args").and_then(Value::as_array).map(Vec::as_slice).map_or_else(String::new, format_console_args);
                self.push_console(level, &text, f64_at(params, "timestamp").unwrap_or(0.0), first_frame_source(params.get("stackTrace")));
            }
            "Log.entryAdded" => {
                let Some(entry) = params.get("entry").filter(|e| !entry_is_extension(e)) else { return };
                let level = match str_at(entry, "level").unwrap_or("info") {
                    "verbose" => "debug", "warning" => "warning", "error" => "error", _ => "info",
                };
                self.push_console(level, str_at(entry, "text").unwrap_or(""), f64_at(entry, "timestamp").unwrap_or(0.0), frame_source(entry, false));
            }
            "Runtime.exceptionThrown" => {
                let Some(details) = params.get("exceptionDetails").filter(|d| !entry_is_extension(d)) else { return };
                let text = details.get("exception").and_then(|e| str_at(e, "description")).or_else(|| str_at(details, "text")).unwrap_or("Uncaught exception");
                self.push_console("error", text, f64_at(params, "timestamp").unwrap_or(0.0), frame_source(details, true));
            }
            "Network.requestWillBeSent" => {
                let (Some(req_id), Some(req)) = (str_at(params, "requestId"), params.get("request")) else { return };
                let url = str_at(req, "url").unwrap_or("");
                let initiator = params.get("initiator");
                let ext = extension_origin(url)
                    || extension_origin(str_at(params, "documentURL").unwrap_or(""))
                    || initiator.and_then(|i| str_at(i, "url")).is_some_and(extension_origin)
                    || stack_is_extension(initiator.and_then(|i| i.get("stack")));
                // A redirect reuses the request ID: its earlier hop ends there with the redirect's
                // response (official `transitionChain` `redirected`, reported as completed).
                if let Some(redirect) = params.get("redirectResponse") {
                    self.mutate_native(params, session_id, |prev| {
                        if let HopPhase::Pending { started } = prev.phase {
                            apply_response_meta(prev, redirect);
                            prev.phase = HopPhase::Completed { duration_ms: elapsed_ms(started, f64_at(params, "timestamp").unwrap_or(started)) };
                        }
                    });
                }
                let (headers, trunc) = redact_headers(req.get("headers"));
                let post_raw = str_at(req, "postData");
                let post_trunc = post_raw.is_some_and(|s| s.len() > 20_000);
                let post_data = post_raw.map(|s| truncate_chars(s, 20_000).into_boxed_str());
                let has_post = req.get("hasPostData").and_then(Value::as_bool).unwrap_or(false);
                let (method, custom_method) = HttpMethod::from_raw(str_at(req, "method").unwrap_or("GET"));
                let cold = (session_id.is_some() || post_data.is_some() || custom_method.is_some())
                    .then(|| Box::new(HopCold { session_id: session_id.map(Box::from), post_data, custom_method }));
                let id = self.next_id();
                let key = native_key(session_id, req_id);
                self.by_native.insert(key.clone(), id.clone());
                let hop = NetworkHop {
                    id: id.into_boxed_str(), native_id: Box::from(req_id), url: truncate_chars(url, 16_384).into_boxed_str(),
                    mime_type: Box::default(), request_headers: headers, response_headers: Box::default(),
                    phase: HopPhase::Pending { started: f64_at(params, "timestamp").unwrap_or(0.0) },
                    timestamp_ms: f64_at(params, "wallTime").unwrap_or(0.0) * 1000.0,
                    cold, status_code: None, method,
                    resource_type: ResourceType::from_raw(str_at(params, "type").unwrap_or("other")),
                    flags: (u8::from(ext) * FLAG_EXTENSION) | (u8::from(trunc) * FLAG_HEADERS_TRUNCATED)
                        | (u8::from(has_post) * FLAG_HAS_POST_DATA) | (u8::from(post_trunc) * FLAG_POST_DATA_TRUNCATED),
                };
                self.request_bytes = self.request_bytes.saturating_add(hop.estimated_bytes());
                self.requests.push_back(hop);
                self.evict_requests();
                if let Some(early) = self.stashed.remove(&key) {
                    self.stashed_bytes = self.stashed_bytes.saturating_sub(early.bytes);
                    self.stash_order.retain(|k| *k != key);
                    if self.stashed.is_empty() && self.stashed.capacity() > 16 { self.stashed.shrink_to_fit(); self.stash_order.shrink_to_fit(); }
                    for (method, params) in early.events { self.ingest_cdp_event(&method, &params, session_id); }
                }
            }
            "Network.requestWillBeSentExtraInfo" => {
                if !self.mutate_native(params, session_id, |hop| merge_redacted_headers(&mut hop.request_headers, &mut hop.flags, params.get("headers"))) {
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
                    hop.status_code = parse_status_code(params.get("statusCode")).or(hop.status_code);
                }) {
                    self.stash(method, params, session_id);
                }
            }
            "Network.loadingFinished" => self.finish_native(params, session_id, |duration_ms| HopPhase::Completed { duration_ms }),
            "Network.loadingFailed" => {
                let err = str_at(params, "errorText").unwrap_or("Request failed");
                self.finish_native(params, session_id, |duration_ms| {
                    HopPhase::Failed(Box::new(FailedHop { duration_ms, failure: truncate_chars(err, 2_048).into_boxed_str() }))
                });
            }
            _ => {}
        }
    }

    /// Holds an `ExtraInfo` that came before its request, bounded by chain count, queue length,
    /// and total approximate byte budget (`MAX_STASHED_BYTES`).
    fn stash(&mut self, method: &str, params: &Value, session_id: Option<&str>) {
        let Some(req_id) = str_at(params, "requestId") else { return };
        let ev_bytes = size_of::<(String, Value)>() + method.len() + approx_json_bytes(params, MAX_STASHED_BYTES);
        if ev_bytes > MAX_STASHED_BYTES { return; }
        let key = native_key(session_id, req_id);
        if let Some(chain) = self.stashed.get_mut(&key) {
            if chain.events.len() >= MAX_WIRE_QUEUE || chain.bytes.saturating_add(ev_bytes) > MAX_STASHED_BYTES { return; }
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

    /// Ends the pending hop for `params.requestId` with the phase `finish` builds from its duration.
    fn finish_native(&mut self, params: &Value, session_id: Option<&str>, finish: impl FnOnce(f64) -> HopPhase) {
        let ts = f64_at(params, "timestamp").unwrap_or(0.0);
        self.mutate_native(params, session_id, |hop| {
            if let HopPhase::Pending { started } = hop.phase { hop.phase = finish(elapsed_ms(started, ts)); }
        });
    }

    fn evict_requests(&mut self) {
        let by_native = &mut self.by_native;
        self.dropped_requests += evict_ring(&mut self.requests, &mut self.request_bytes, 1, MAX_RETAINED_REQUESTS, MAX_REQUEST_BYTES, |old| {
            let k = native_key(old.session_id(), &old.native_id);
            if by_native.get(&k).map(String::as_str) == Some(old.id.as_ref()) { by_native.remove(&k); }
            old.estimated_bytes()
        });
        shrink_map(&mut self.by_native);
    }

    fn find_native_mut(&mut self, params: &Value, session_id: Option<&str>) -> Option<&mut NetworkHop> {
        let pub_id = self.by_native.get(&native_key(session_id, str_at(params, "requestId")?))?.as_str();
        self.requests.iter_mut().rev().find(|h| h.id.as_ref() == pub_id)
    }

    fn push_console(&mut self, level: &'static str, raw_text: &str, timestamp_ms: f64, source: Option<(String, u64, u64)>) {
        let text = truncate_chars(raw_text, 2_000);
        let text_truncated = text.len() < raw_text.len();
        let entry = ConsoleEntry { id: self.next_id(), timestamp_ms, level, text, text_truncated, source };
        self.message_bytes = self.message_bytes.saturating_add(entry.approx_bytes());
        self.messages.push_back(entry);
        self.dropped_messages += evict_ring(&mut self.messages, &mut self.message_bytes, 1, MAX_RETAINED_MESSAGES, MAX_MESSAGE_BYTES, |old| old.approx_bytes());
    }
}

#[inline]
fn parse_status_code(v: Option<&Value>) -> Option<u16> { v.and_then(Value::as_u64).and_then(|n| u16::try_from(n).ok()) }

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> { v.get(key).and_then(Value::as_str) }

fn f64_at(v: &Value, key: &str) -> Option<f64> { v.get(key).and_then(Value::as_f64) }

fn stack_is_extension(stack: Option<&Value>) -> bool {
    let mut cur = stack;
    while let Some(s) = cur {
        let frames = s.get("callFrames").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
        if frames.iter().any(|f| str_at(f, "url").is_some_and(extension_origin)) { return true; }
        cur = s.get("parent");
    }
    false
}

#[inline]
fn elapsed_ms(started: f64, ts: f64) -> f64 { ((ts - started) * 1000.0).max(0.0) }

fn format_console_args(args: &[Value]) -> String {
    let mut out = String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 { out.push(' '); }
        if str_at(a, "type") == Some("string") {
            out.push_str(str_at(a, "value").unwrap_or(""));
        } else if let Some(v) = a.get("value") {
            write!(out, "{v}").ok();
        } else {
            out.push_str(a.get("description").or_else(|| a.get("unserializableValue")).or_else(|| a.get("type")).and_then(Value::as_str).unwrap_or(""));
        }
    }
    out
}

fn entry_is_extension(v: &Value) -> bool {
    str_at(v, "url").is_some_and(extension_origin) || stack_is_extension(v.get("stackTrace"))
}

fn native_key(session_id: Option<&str>, req_id: &str) -> String { format!("{}:{req_id}", session_id.unwrap_or("")) }

fn frame_source(v: &Value, read_col: bool) -> Option<(String, u64, u64)> {
    let url = str_at(v, "url").filter(|u| !u.is_empty())?;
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

/// Whether a collection holding `len` of `cap` slots should give back excess capacity.
fn shrink_due(len: usize, cap: usize) -> bool { cap > 64 && len.saturating_mul(4) < cap }

fn shrink_deque<T>(d: &mut VecDeque<T>) { if shrink_due(d.len(), d.capacity()) { d.shrink_to(d.len().saturating_mul(2)); } }

fn shrink_map<K: Eq + Hash, V>(m: &mut HashMap<K, V>) { if shrink_due(m.len(), m.capacity()) { m.shrink_to(m.len().saturating_mul(2)); } }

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

fn apply_response_meta(hop: &mut NetworkHop, resp: &Value) {
    merge_redacted_headers(&mut hop.response_headers, &mut hop.flags, resp.get("headers"));
    if hop.status_code.is_none() { hop.status_code = parse_status_code(resp.get("status")); }
    hop.mime_type = truncate_chars(str_at(resp, "mimeType").unwrap_or(""), MAX_MIME_LEN).into_boxed_str();
}
