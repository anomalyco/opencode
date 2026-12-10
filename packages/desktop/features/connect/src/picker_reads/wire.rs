//! Wire transport, zero-DOM streaming JSON extraction, off-UI interning, and retry classification
//! for [`super::PickerReads`] and [`crate::catalog`].

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use opencode_kit::client::Server;
use opencode_kit::integration::{Integration, location_query};
use rune::machine::Attempt;
use rune::time::Instant;
use rustc_hash::FxHashMap;
use serde_json::{Number, Value};

use super::PickerList;
use crate::ConnectReply;
use crate::catalog::ProviderInfo;
use crate::list_intern::{
    ArrWriter, INPUT_KINDS, PLUGIN_KEYS, RawAgent, RawConfigObj, RawCost, RawCostEntry, RawModel,
    RawPromotion, RawSpeed, StoredList, write_slim_agent_item, write_slim_config_item,
    write_slim_model_item,
};

/// Backoff matching `retryCatalog` (`packages/app/src/providers/catalog/retry.ts:3-5,54`, `opencode#68102`):
/// 500 ms -> 1 s -> 2 s -> 4 s -> 5 s (capped at 5 s while connected).
const FIRST_RETRY_MS: u64 = 500;
const MAX_RETRY_MS: u64 = 5_000;
const PICKER_READ_TIMEOUT: Duration = Duration::from_secs(15);
const INTEGRATIONS_SYNC_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_JSON_DEPTH: usize = 128;
const STAGED_REPLY_TTL: Duration = Duration::from_secs(600);
const MAX_STAGED_REPLIES: usize = 256;

/// Retry schedule for one picker catalog read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerRead {
    Fresh,
    Retry(u8),
}

impl PickerRead {
    pub(super) fn delay(self) -> Duration {
        match self {
            Self::Fresh => Duration::ZERO,
            Self::Retry(n) => Duration::from_millis(FIRST_RETRY_MS.saturating_mul(1u64 << n.min(4)).min(MAX_RETRY_MS)),
        }
    }

    pub(super) fn failed(self) -> Self {
        match self {
            Self::Fresh => Self::Retry(0),
            Self::Retry(n) => Self::Retry(n.saturating_add(1).min(4)),
        }
    }
}

/// Off-UI parsed catalog slice ready for O(1) installation into [`crate::Catalogs`].
pub(crate) enum PreparsedCatalog {
    None,
    Providers(Vec<ProviderInfo>),
    Integrations(Vec<Arc<Integration>>),
}

/// Off-UI slimmed, interned, and (for `Providers`/`Integrations`) parsed picker read payload.
pub(crate) struct PreparsedPickerPayload {
    pub stored: StoredList,
    pub canon: Option<String>,
    pub catalog: PreparsedCatalog,
    /// Optional raw `Value` retained only for legacy callers handing a live `Value` to `apply`.
    pub fresh: Option<Value>,
}

/// Result of resolving a `Value` slot that may carry a staged off-UI ticket or raw JSON.
pub(crate) enum ResolvedStaged {
    Staged(PreparsedPickerPayload),
    /// Value was a staged ticket whose entry was expired/evicted; callers must never parse it as
    /// raw JSON (which would wipe cached catalogs with an empty list).
    LostTicket,
    Raw,
}

struct StagedReply {
    list: PickerList,
    inserted_at: Instant,
    payload: PreparsedPickerPayload,
}

static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);
static PENDING_REPLIES: OnceLock<Mutex<FxHashMap<u64, StagedReply>>> = OnceLock::new();

fn pending_replies() -> &'static Mutex<FxHashMap<u64, StagedReply>> {
    PENDING_REPLIES.get_or_init(|| Mutex::new(FxHashMap::default()))
}

fn sweep_staged(map: &mut FxHashMap<u64, StagedReply>, now: Instant) {
    map.retain(|_, entry| now.saturating_duration_since(entry.inserted_at) < STAGED_REPLY_TTL);
    while map.len() >= MAX_STAGED_REPLIES {
        let Some(&oldest) = map.keys().min() else { break };
        map.remove(&oldest);
    }
}

/// Moves `payload` into the bounded off-UI -> UI staging map and returns a zero-allocation
/// `Value::Number` ticket tagged with `list`.
pub(crate) fn stash_preparsed(list: PickerList, payload: PreparsedPickerPayload) -> Value {
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    let now = Instant::now();
    let mut map = pending_replies().lock().unwrap_or_else(PoisonError::into_inner);
    sweep_staged(&mut map, now);
    map.insert(ticket, StagedReply { list, inserted_at: now, payload });
    Value::Number(ticket.into())
}

/// Claims a staged [`PreparsedPickerPayload`] matching `list`, distinguishing a lost ticket from
/// a raw JSON payload so callers never fall through to `parse_providers`/`seed` on a lost ticket.
pub(crate) fn take_preparsed(list: PickerList, value: &Value) -> ResolvedStaged {
    if !value.is_number() { return ResolvedStaged::Raw; }
    let Some(ticket) = value.as_u64() else { return ResolvedStaged::LostTicket };
    let now = Instant::now();
    let mut map = pending_replies().lock().unwrap_or_else(PoisonError::into_inner);
    let matched = map.get(&ticket).is_some_and(|e| e.list == list);
    let removed = if matched { map.remove(&ticket).map(|s| s.payload) } else { None };
    if map.is_empty() {
        if map.capacity() > 0 { map.shrink_to_fit(); }
    } else {
        sweep_staged(&mut map, now);
    }
    removed.map_or(ResolvedStaged::LostTicket, ResolvedStaged::Staged)
}

pub(super) fn extract_list(reply: Option<&Value>) -> Option<&Value> {
    reply.map(|v| v.get("data").unwrap_or(v)).filter(|v| v.is_array())
}

/// Takes ownership of the array payload (unwrapping `data`) and canonical dir without cloning.
pub(super) fn extract_list_owned(reply: Option<Value>) -> Option<(Value, Option<String>)> {
    let v = reply?;
    let canon = canonical_dir(Some(&v)).map(str::to_owned);
    let list = match v { Value::Object(mut map) => map.remove("data")?, other => other };
    list.is_array().then_some((list, canon))
}

pub(crate) fn canonical_dir(reply: Option<&Value>) -> Option<&str> {
    reply.and_then(|v| v.get("location")?.get("directory")?.as_str()).filter(|d| !d.is_empty())
}

/// Resolves a [`PickerReadReply`] value: pops an off-UI preparsed payload in O(1) when staged,
/// treats a lost ticket as a retryable miss, or falls back to legacy raw `Value` extraction.
pub(super) fn resolve_reply(list: PickerList, value: Option<Value>) -> Option<PreparsedPickerPayload> {
    let v = value?;
    match take_preparsed(list, &v) {
        ResolvedStaged::Staged(preparsed) => return Some(preparsed),
        ResolvedStaged::LostTicket => return None,
        ResolvedStaged::Raw => {}
    }
    let (list_val, canon) = extract_list_owned(Some(v))?;
    let stored = StoredList::intern(list, &list_val);
    let catalog = match list {
        PickerList::Providers => PreparsedCatalog::Providers(crate::catalog::parse_providers(&list_val)),
        PickerList::Integrations => PreparsedCatalog::Integrations(crate::catalog::intern_integrations(
            opencode_kit::integration::parse_integrations(&list_val),
        )),
        PickerList::Config | PickerList::Models | PickerList::Agents => PreparsedCatalog::None,
    };
    Some(PreparsedPickerPayload { stored, canon, catalog, fresh: Some(list_val) })
}

/// Classifies whether a failed catalog read should be retried
/// (`isRetryableCatalogError`, `packages/app/src/providers/catalog/retry.ts:11-31`, `opencode#68102`):
/// retries timeouts, transport failures, 429, and 5xx faults; stops on 4xx or malformed responses.
fn is_retryable_catalog_error(err: &opencode_kit::wire_error::WireError) -> bool {
    use opencode_kit::wire_error::WireKind;
    match &err.kind {
        WireKind::Unreachable(_) | WireKind::TimedOut | WireKind::Dropped(_) | WireKind::Tls(_) | WireKind::Other(_) => true,
        WireKind::Status { status, .. } => *status >= 500 || *status == 429,
        WireKind::Redirected { .. } | WireKind::NotOpenCode { .. } | WireKind::Shape(_) | WireKind::TooLarge { .. } | WireKind::PartialOutput { .. } => false,
    }
}

pub(crate) fn execute(server: &Server, generation: Attempt, list: PickerList, dir: Option<String>, read: PickerRead) -> ConnectReply {
    let path = list.path(dir.as_deref());
    let (value, client_error) = match server.get_json_within_with(&path, PICKER_READ_TIMEOUT, |bytes| decode_picker_bytes(list, bytes)) {
        Ok(Some(preparsed)) => (Some(stash_preparsed(list, preparsed)), false),
        Ok(None) => (None, false),
        Err(e) => (None, !is_retryable_catalog_error(&e)),
    };
    ConnectReply::PickerRead { generation, list, dir, read, value, client_error }
}

/// Streams a single catalog sync read off the UI thread and stages the pre-interned payload as a
/// `Value::Number` ticket (or `Value::Null` on a valid non-array 2xx reply).
pub(crate) fn fetch_staged(server: &Server, list: PickerList, dir: Option<&str>) -> Option<Value> {
    let path = list.path(dir);
    match server.get_json_within_with(&path, PICKER_READ_TIMEOUT, |bytes| decode_picker_bytes(list, bytes)) {
        Ok(Some(preparsed)) => Some(stash_preparsed(list, preparsed)),
        Ok(None) => Some(Value::Null),
        Err(_) => None,
    }
}

/// Streams `/api/integration` directly into `Vec<Integration>` without building a root `Value` DOM.
pub(crate) fn fetch_integrations(server: &Server, dir: Option<&str>) -> Option<Vec<Integration>> {
    let path = format!("/api/integration{}", location_query(dir));
    server.get_json_within_with(&path, INTEGRATIONS_SYNC_TIMEOUT, decode_integrations_only).ok()
}

pub(crate) struct PickerReadReply {
    pub generation: Attempt,
    pub list: PickerList,
    pub dir: Option<String>,
    pub read: PickerRead,
    pub value: Option<Value>,
    pub client_error: bool,
}

fn decode_picker_bytes(list: PickerList, bytes: &[u8]) -> Result<Option<PreparsedPickerPayload>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let mut sc = JsonScanner::new(text);
    let compact = |slim, canon, catalog| PreparsedPickerPayload {
        stored: StoredList::intern_preencoded(list, slim), canon, catalog, fresh: None,
    };
    match list {
        PickerList::Providers => Ok(sc.read_envelope(crate::catalog::read_providers_array)?
            .map(|((slim, p), canon)| compact(slim, canon, PreparsedCatalog::Providers(p)))),
        PickerList::Models => Ok(sc.read_envelope(|s, d| s.read_models_array(d))?
            .map(|(slim, canon)| compact(slim, canon, PreparsedCatalog::None))),
        PickerList::Agents => Ok(sc.read_envelope(|s, d| s.read_agents_array(d))?
            .map(|(slim, canon)| compact(slim, canon, PreparsedCatalog::None))),
        PickerList::Config => Ok(sc.read_envelope(|s, d| s.read_config_array(d))?
            .map(|(slim, canon)| compact(slim, canon, PreparsedCatalog::None))),
        PickerList::Integrations => Ok(sc.read_envelope(crate::catalog::read_integrations_array)?.map(|(items, canon)| {
            PreparsedPickerPayload {
                stored: StoredList::unprojected(), canon,
                catalog: PreparsedCatalog::Integrations(crate::catalog::intern_integrations(items)),
                fresh: None,
            }
        })),
    }
}

fn decode_integrations_only(bytes: &[u8]) -> Result<Vec<Integration>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let mut sc = JsonScanner::new(text);
    Ok(sc.read_envelope(crate::catalog::read_integrations_array)?.map_or_else(Vec::new, |(list, _)| list))
}

fn json_err(e: serde_json::Error) -> String { e.to_string() }

/// Zero-DOM streaming RFC 8259 JSON scanner shared by picker slim encoders and `/api/integration`.
pub(crate) struct JsonScanner<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> JsonScanner<'a> {
    fn new(src: &'a str) -> Self { Self { src, pos: 0 } }
    #[inline] fn bytes(&self) -> &'a [u8] { self.src.as_bytes() }
    #[inline] pub(crate) fn peek(&self) -> Option<u8> { self.bytes().get(self.pos).copied() }

    fn skip_ws(&mut self) {
        while self.bytes().get(self.pos).is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(byte) { self.pos += 1; Ok(()) } else { Err(format!("expected `{}` at byte {}", byte as char, self.pos)) }
    }

    fn enter_container(&mut self, open: u8, close: u8) -> Result<bool, String> {
        self.expect(open)?;
        self.skip_ws();
        if self.peek() == Some(close) { self.pos += 1; Ok(false) } else { Ok(true) }
    }

    fn next_delim(&mut self, close: u8) -> Result<bool, String> {
        self.skip_ws();
        match self.peek() {
            Some(b',') => { self.pos += 1; Ok(true) }
            Some(c) if c == close => { self.pos += 1; Ok(false) }
            _ => Err(format!("expected `,` or `{}` at byte {}", close as char, self.pos)),
        }
    }

    fn scan_string_end(&mut self) -> Result<(usize, usize, bool), String> {
        self.expect(b'"')?;
        let (start, bytes, mut escaped) = (self.pos, self.bytes(), false);
        while self.pos < bytes.len() {
            match bytes[self.pos] {
                b'"' => { let end = self.pos; self.pos += 1; return Ok((start, end, escaped)); }
                b'\\' => {
                    escaped = true;
                    let Some(&esc) = bytes.get(self.pos + 1) else { return Err("unterminated string escape".into()) };
                    self.pos += 2;
                    match esc {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                        b'u' => {
                            let Some(hex) = self.pos.checked_add(4).and_then(|e| bytes.get(self.pos..e)) else {
                                return Err("truncated \\u escape".into());
                            };
                            if !hex.iter().all(u8::is_ascii_hexdigit) { return Err("invalid \\u escape".into()); }
                            self.pos += 4;
                        }
                        _ => return Err("invalid string escape".into()),
                    }
                }
                0x00..=0x1f => return Err(format!("control character at byte {}", self.pos)),
                _ => self.pos += 1,
            }
        }
        Err("unterminated string".into())
    }

    fn read_string(&mut self) -> Result<Cow<'a, str>, String> {
        let (start, end, escaped) = self.scan_string_end()?;
        if !escaped { return Ok(Cow::Borrowed(&self.src[start..end])); }
        opencode_kit::json::from_str::<String>(&self.src[start - 1..self.pos]).map(Cow::Owned).map_err(json_err)
    }

    fn consume_digits(&mut self) -> bool {
        let start = self.pos;
        while self.bytes().get(self.pos).is_some_and(u8::is_ascii_digit) { self.pos += 1; }
        self.pos > start
    }

    fn scan_number(&mut self) -> Result<&'a str, String> {
        self.skip_ws();
        let start = self.pos;
        if self.peek() == Some(b'-') { self.pos += 1; }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => { self.consume_digits(); }
            _ => return Err(format!("invalid number at byte {start}")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.consume_digits() { return Err("invalid fraction".into()); }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) { self.pos += 1; }
            if !self.consume_digits() { return Err("invalid exponent".into()); }
        }
        Ok(&self.src[start..self.pos])
    }

    fn match_literal(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.pos.checked_add(lit.len()).and_then(|e| self.bytes().get(self.pos..e)) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("unexpected token at byte {}", self.pos))
        }
    }

    pub(crate) fn skip_value(&mut self, depth: usize) -> Result<(), String> {
        if depth >= MAX_JSON_DEPTH { return Err("nesting limit exceeded".into()); }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.scan_string_end().map(|_| ()),
            Some(b'-' | b'0'..=b'9') => self.scan_number().map(|_| ()),
            Some(b't') => self.match_literal(b"true"),
            Some(b'f') => self.match_literal(b"false"),
            Some(b'n') => self.match_literal(b"null"),
            Some(b'[') => {
                if self.enter_container(b'[', b']')? {
                    loop { self.skip_value(depth + 1)?; if !self.next_delim(b']')? { break; } }
                }
                Ok(())
            }
            Some(b'{') => {
                if self.enter_container(b'{', b'}')? {
                    loop {
                        self.scan_string_end()?;
                        self.expect(b':')?;
                        self.skip_value(depth + 1)?;
                        if !self.next_delim(b'}')? { break; }
                    }
                }
                Ok(())
            }
            _ => Err(format!("unexpected byte at {}", self.pos)),
        }
    }

    pub(crate) fn read_opt_string(&mut self, depth: usize) -> Result<Option<Cow<'a, str>>, String> {
        self.skip_ws();
        if self.peek() == Some(b'"') { self.read_string().map(Some) } else { self.skip_value(depth)?; Ok(None) }
    }

    pub(crate) fn read_opt_owned(&mut self, depth: usize) -> Result<Option<String>, String> {
        Ok(self.read_opt_string(depth)?.map(Cow::into_owned))
    }

    pub(crate) fn read_opt_bool(&mut self, depth: usize) -> Result<Option<bool>, String> {
        self.skip_ws();
        match self.peek() {
            Some(b't') => { self.match_literal(b"true")?; Ok(Some(true)) }
            Some(b'f') => { self.match_literal(b"false")?; Ok(Some(false)) }
            _ => { self.skip_value(depth)?; Ok(None) }
        }
    }

    pub(crate) fn read_opt_u64(&mut self, depth: usize) -> Result<Option<u64>, String> {
        self.skip_ws();
        if matches!(self.peek(), Some(b'-' | b'0'..=b'9')) {
            let raw = self.scan_number()?;
            let plain = !raw.bytes().any(|b| matches!(b, b'-' | b'.' | b'e' | b'E'));
            Ok(plain.then(|| raw.parse::<u64>().ok()).flatten())
        } else {
            self.skip_value(depth)?;
            Ok(None)
        }
    }

    fn read_opt_number(&mut self, depth: usize) -> Result<Option<Number>, String> {
        self.skip_ws();
        if matches!(self.peek(), Some(b'-' | b'0'..=b'9')) {
            serde_json::from_str::<Number>(self.scan_number()?).map(Some).map_err(json_err)
        } else {
            self.skip_value(depth)?;
            Ok(None)
        }
    }

    pub(crate) fn read_raw_value(&mut self, depth: usize) -> Result<Value, String> {
        self.skip_ws();
        let start = self.pos;
        self.skip_value(depth)?;
        opencode_kit::json::from_str::<Value>(&self.src[start..self.pos]).map_err(json_err)
    }

    pub(crate) fn read_opt_non_null_value(&mut self, depth: usize) -> Result<Option<Value>, String> {
        self.skip_ws();
        if self.peek() == Some(b'n') {
            self.match_literal(b"null")?;
            return Ok(None);
        }
        self.read_raw_value(depth).map(Some)
    }

    pub(crate) fn read_object(&mut self, depth: usize, mut on_field: impl FnMut(&mut Self, &str, usize) -> Result<(), String>) -> Result<(), String> {
        if depth >= MAX_JSON_DEPTH { return Err("nesting limit exceeded".into()); }
        if !self.enter_container(b'{', b'}')? { return Ok(()); }
        let inner = depth + 1;
        loop {
            let key = self.read_string()?;
            self.expect(b':')?;
            on_field(self, key.as_ref(), inner)?;
            if !self.next_delim(b'}')? { return Ok(()); }
        }
    }

    pub(crate) fn read_array(&mut self, depth: usize, mut on_item: impl FnMut(&mut Self, usize) -> Result<(), String>) -> Result<(), String> {
        if depth >= MAX_JSON_DEPTH { return Err("nesting limit exceeded".into()); }
        if !self.enter_container(b'[', b']')? { return Ok(()); }
        let inner = depth + 1;
        loop {
            self.skip_ws();
            on_item(self, inner)?;
            if !self.next_delim(b']')? { return Ok(()); }
        }
    }

    pub(crate) fn read_opt_object(&mut self, depth: usize, on_field: impl FnMut(&mut Self, &str, usize) -> Result<(), String>) -> Result<bool, String> {
        self.skip_ws();
        if self.peek() == Some(b'{') { self.read_object(depth, on_field)?; Ok(true) } else { self.skip_value(depth)?; Ok(false) }
    }

    pub(crate) fn read_opt_array(&mut self, depth: usize, on_item: impl FnMut(&mut Self, usize) -> Result<(), String>) -> Result<bool, String> {
        self.skip_ws();
        if self.peek() == Some(b'[') { self.read_array(depth, on_item)?; Ok(true) } else { self.skip_value(depth)?; Ok(false) }
    }

    fn read_envelope<T>(&mut self, mut parse_arr: impl FnMut(&mut Self, usize) -> Result<T, String>) -> Result<Option<(T, Option<String>)>, String> {
        self.skip_ws();
        let out = match self.peek() {
            None => return Err("unexpected end of input".into()),
            Some(b'[') => Some((parse_arr(self, 0)?, None)),
            Some(b'{') => {
                let (mut data, mut canon) = (None, None);
                self.read_object(0, |sc, key, d| {
                    match key {
                        "location" => {
                            canon = None;
                            sc.read_opt_object(d, |sc, lk, ld| {
                                if lk == "directory" { canon = sc.read_opt_owned(ld)?.filter(|s| !s.is_empty()); } else { sc.skip_value(ld)?; }
                                Ok(())
                            })?;
                        }
                        "data" => {
                            sc.skip_ws();
                            data = if sc.peek() == Some(b'[') { Some(parse_arr(sc, d)?) } else { sc.skip_value(d)?; None };
                        }
                        _ => sc.skip_value(d)?,
                    }
                    Ok(())
                })?;
                data.map(|list| (list, canon))
            }
            _ => { self.skip_value(0)?; None }
        };
        self.skip_ws();
        if self.pos != self.src.len() { return Err(format!("trailing characters at byte {}", self.pos)); }
        Ok(out)
    }


    // ── /api/agent ───────────────────────────────────────────────────────────────────────────────

    fn read_agents_array(&mut self, depth: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(256);
        let mut arr = ArrWriter::start(&mut out);
        self.read_array(depth, |sc, d| {
            let (mut mode, mut hidden, mut id, mut name, mut native) = (None, None, None, None, None);
            let (mut mid, mut mprov, mut mvar) = (None, None, None);
            sc.read_opt_object(d, |sc, k, fd| {
                match k {
                    "mode" => mode = sc.read_opt_string(fd)?,
                    "hidden" => hidden = sc.read_opt_bool(fd)?,
                    "id" => id = sc.read_opt_string(fd)?,
                    "name" => name = sc.read_opt_string(fd)?,
                    "native" => native = sc.read_opt_bool(fd)?,
                    "model" => {
                        (mid, mprov, mvar) = (None, None, None);
                        sc.read_opt_object(fd, |sc, mk, md| {
                            match mk {
                                "id" => mid = sc.read_opt_string(md)?,
                                "providerID" => mprov = sc.read_opt_string(md)?,
                                "variant" => mvar = sc.read_opt_string(md)?,
                                _ => sc.skip_value(md)?,
                            }
                            Ok(())
                        })?;
                    }
                    _ => sc.skip_value(fd)?,
                }
                Ok(())
            })?;
            if mode.as_deref() == Some("subagent") || hidden.unwrap_or(false) { return Ok(()); }
            let agent = RawAgent {
                id: id.as_deref(), name: name.as_deref(), native,
                model_id: mid.as_deref(), model_provider: mprov.as_deref(), model_variant: mvar.as_deref(),
            };
            write_slim_agent_item(&mut arr, &agent).map_err(json_err)
        })?;
        arr.finish();
        Ok(out)
    }

    // ── /api/model ───────────────────────────────────────────────────────────────────────────────

    fn read_cost_entry(&mut self, depth: usize) -> Result<RawCostEntry, String> {
        let mut entry = RawCostEntry::default();
        self.read_object(depth, |sc, k, d| {
            match k {
                "tier" => { entry.has_tier = true; sc.skip_value(d)?; }
                "input" => entry.input = sc.read_opt_number(d)?,
                "output" => entry.output = sc.read_opt_number(d)?,
                "cache" => {
                    (entry.cache_read, entry.cache_write) = (None, None);
                    sc.read_opt_object(d, |sc, ck, cd| {
                        match ck {
                            "read" => entry.cache_read = sc.read_opt_number(cd)?,
                            "write" => entry.cache_write = sc.read_opt_number(cd)?,
                            _ => sc.skip_value(cd)?,
                        }
                        Ok(())
                    })?;
                }
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })?;
        Ok(entry)
    }

    fn read_opt_cost(&mut self, depth: usize) -> Result<Option<RawCost>, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'[') => {
                let mut entries = Vec::new();
                self.read_array(depth, |sc, d| {
                    if sc.peek() == Some(b'{') { entries.push(sc.read_cost_entry(d)?); } else { sc.skip_value(d)?; entries.push(RawCostEntry::default()); }
                    Ok(())
                })?;
                Ok(Some(RawCost::Array(entries)))
            }
            Some(b'{') => self.read_cost_entry(depth).map(|e| Some(RawCost::Object(e))),
            _ => { self.skip_value(depth)?; Ok(None) }
        }
    }

    fn read_capabilities(&mut self, depth: usize) -> Result<(bool, u8), String> {
        let (mut tools, mut mask) = (false, 0u8);
        self.read_opt_object(depth, |sc, k, d| {
            match k {
                "tools" => tools = sc.read_opt_bool(d)?.unwrap_or(false),
                "input" => {
                    sc.skip_ws();
                    mask = 0;
                    match sc.peek() {
                        Some(b'[') => sc.read_array(d, |sc, id| {
                            if let Some(s) = sc.read_opt_string(id)? && let Some(bit) = INPUT_KINDS.iter().position(|&kind| kind == s.as_ref()) {
                                mask |= 1 << bit;
                            }
                            Ok(())
                        })?,
                        Some(b'{') => sc.read_object(d, |sc, ik, id| {
                            if let Some(bit) = INPUT_KINDS.iter().position(|&kind| kind == ik) {
                                if sc.read_opt_bool(id)?.unwrap_or(false) { mask |= 1 << bit; } else { mask &= !(1 << bit); }
                            } else {
                                sc.skip_value(id)?;
                            }
                            Ok(())
                        })?,
                        _ => sc.skip_value(d)?,
                    }
                }
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })?;
        Ok((tools, mask))
    }

    fn read_opt_speed(&mut self, depth: usize) -> Result<Option<Option<RawSpeed<'a>>>, String> {
        let (mut base, mut id, mut faster) = (None, None, false);
        if !self.read_opt_object(depth, |sc, k, d| {
            match k {
                "base" => base = sc.read_opt_string(d)?,
                "id" => id = sc.read_opt_string(d)?,
                "faster" => faster = sc.read_opt_bool(d)?.unwrap_or(false),
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })? {
            return Ok(None);
        }
        let sp = base.filter(|s| !s.is_empty()).zip(id.filter(|s| !s.is_empty()))
            .map(|(base, id)| RawSpeed { base, id, faster });
        Ok(Some(sp))
    }

    fn read_opt_promotion(&mut self, depth: usize) -> Result<Option<Option<RawPromotion<'a>>>, String> {
        let (mut factor, mut until) = (None, None);
        if !self.read_opt_object(depth, |sc, k, d| {
            match k {
                "factor" => factor = sc.read_opt_number(d)?,
                "until" => until = sc.read_opt_string(d)?,
                _ => sc.skip_value(d)?,
            }
            Ok(())
        })? {
            return Ok(None);
        }
        let pr = factor.filter(|n| n.as_f64().is_some()).zip(until.filter(|s| !s.is_empty()))
            .map(|(factor, until)| RawPromotion { factor, until });
        Ok(Some(pr))
    }

    fn read_models_array(&mut self, depth: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(1024);
        let mut arr = ArrWriter::start(&mut out);
        self.read_array(depth, |sc, d| {
            let mut m = RawModel::default();
            let (mut exp_speed, mut top_speed, mut exp_promo, mut top_promo) = (None, None, None, None);
            sc.read_opt_object(d, |sc, k, fd| {
                match k {
                    "enabled" => m.enabled = sc.read_opt_bool(fd)?.unwrap_or(true),
                    "status" => m.deprecated = sc.read_opt_string(fd)?.as_deref() == Some("deprecated"),
                    "id" => m.id = sc.read_opt_string(fd)?,
                    "providerID" => m.provider_id = sc.read_opt_string(fd)?,
                    "provider" => m.provider = sc.read_opt_string(fd)?,
                    "name" => m.name = sc.read_opt_string(fd)?,
                    "family" => m.family = sc.read_opt_string(fd)?,
                    "limit" => {
                        m.context = None;
                        sc.read_opt_object(fd, |sc, lk, ld| {
                            if lk == "context" { m.context = sc.read_opt_u64(ld)?; } else { sc.skip_value(ld)?; }
                            Ok(())
                        })?;
                    }
                    "time" => {
                        m.released = None;
                        sc.read_opt_object(fd, |sc, tk, td| {
                            if tk == "released" { m.released = sc.read_opt_number(td)?; } else { sc.skip_value(td)?; }
                            Ok(())
                        })?;
                    }
                    "cost" => m.cost = sc.read_opt_cost(fd)?,
                    "capabilities" => { (m.tools, m.input_mask) = sc.read_capabilities(fd)?; }
                    "variants" => {
                        m.variants.clear();
                        sc.read_opt_array(fd, |sc, vd| {
                            match sc.peek() {
                                Some(b'"') => m.variants.push(sc.read_string()?),
                                Some(b'{') => {
                                    let mut vid = None;
                                    sc.read_object(vd, |sc, vk, vfd| {
                                        if vk == "id" { vid = sc.read_opt_string(vfd)?; } else { sc.skip_value(vfd)?; }
                                        Ok(())
                                    })?;
                                    if let Some(id_s) = vid { m.variants.push(id_s); }
                                }
                                _ => sc.skip_value(vd)?,
                            }
                            Ok(())
                        })?;
                    }
                    "experimental" => {
                        (exp_speed, exp_promo) = (None, None);
                        sc.read_opt_object(fd, |sc, ek, ed| {
                            match ek {
                                "speed" => exp_speed = sc.read_opt_speed(ed)?,
                                "promotion" => exp_promo = sc.read_opt_promotion(ed)?,
                                _ => sc.skip_value(ed)?,
                            }
                            Ok(())
                        })?;
                    }
                    "speed" => top_speed = sc.read_opt_speed(fd)?.flatten(),
                    "promotion" => top_promo = sc.read_opt_promotion(fd)?.flatten(),
                    _ => sc.skip_value(fd)?,
                }
                Ok(())
            })?;
            m.speed = exp_speed.unwrap_or(top_speed);
            m.promotion = exp_promo.unwrap_or(top_promo);
            write_slim_model_item(&mut arr, &m).map_err(json_err)
        })?;
        arr.finish();
        Ok(out)
    }

    // ── /api/config ──────────────────────────────────────────────────────────────────────────────

    fn read_config_obj(&mut self, depth: usize) -> Result<RawConfigObj, String> {
        let mut obj = RawConfigObj::default();
        self.read_object(depth, |sc, k, d| {
            if k == "model" {
                obj.model = sc.read_opt_non_null_value(d)?;
            } else if let Some(idx) = PLUGIN_KEYS.iter().position(|&pk| pk == k) {
                obj.plugins[idx] = sc.read_opt_non_null_value(d)?;
            } else {
                sc.skip_value(d)?;
            }
            Ok(())
        })?;
        Ok(obj)
    }

    fn read_config_array(&mut self, depth: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(256);
        let mut arr = ArrWriter::start(&mut out);
        self.read_array(depth, |sc, d| {
            let mut kind: Option<Cow<'a, str>> = None;
            let mut info: Option<RawConfigObj> = None;
            let mut top_plugins: [Option<Value>; 4] = Default::default();
            if !sc.read_opt_object(d, |sc, k, fd| {
                if k == "type" {
                    kind = sc.read_opt_string(fd)?;
                } else if k == "info" {
                    sc.skip_ws();
                    info = if sc.peek() == Some(b'{') { Some(sc.read_config_obj(fd)?) } else { sc.skip_value(fd)?; None };
                } else if let Some(idx) = PLUGIN_KEYS.iter().position(|&pk| pk == k) {
                    top_plugins[idx] = sc.read_opt_non_null_value(fd)?;
                } else {
                    sc.skip_value(fd)?;
                }
                Ok(())
            })? {
                return Ok(());
            }
            let is_doc = kind.as_deref() == Some("document");
            let kept = if is_doc {
                let Some(info) = info else { return Ok(()) };
                info
            } else {
                RawConfigObj { model: None, plugins: top_plugins }
            };
            write_slim_config_item(&mut arr, is_doc, &kept).map_err(json_err)
        })?;
        arr.finish();
        Ok(out)
    }
}
