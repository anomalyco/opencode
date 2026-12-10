//! Global cross-server structural JSON interning and compact storage for picker catalogs.
//!
//! Identical `/api/{provider,config,model,agent}` payloads arriving for different directories,
//! different connected servers, or unchanged SSE refreshes share one process-wide `Arc` of
//! compact UTF-8 JSON bytes and one monotonic `content_id`. Dead `Weak` entries are swept on every
//! new insert so evicted or disconnected servers leak zero memory.
//!
//! Storing compact UTF-8 bytes instead of live `serde_json::Value` (`preserve_order` `IndexMap`)
//! trees avoids keeping tens of thousands of pointer-heavy DOM allocations resident after parsing.
//! `Providers`, `Models`, and `Agents` are additionally slimmed in fixed key order to the exact
//! field subset read by `crates/session-view/src/pickers/mod.rs` (`parse_providers_parts`,
//! `parse_model_list`, `accumulate_limits`, `parse_agents_parts`). `Config` keeps only `model`
//! (for `parse_config_value`) and `plugin_options`/`pluginOptions`/`plugin`/`plugins` (with
//! `preserve_order` key order intact for `app_meta::update_from_config`). `Integrations` is never projected onto `Pickers` (it is parsed
//! directly into `Catalogs`), so it stores only a `content_id` marker with zero retained bytes.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::picker_reads::PickerList;

/// Process-wide monotonic non-zero content identity allocator so two distinct payloads (across
/// locations, servers, or `PickerReads` resets) never collide on `content_id`.
static NEXT_CONTENT_ID: AtomicU64 = AtomicU64::new(1);

fn next_content_id() -> u64 {
    NEXT_CONTENT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug)]
struct InternedBytes {
    kind: u8,
    bytes: Box<[u8]>,
    content_id: u64,
}

static GLOBAL_INTERN: OnceLock<Mutex<FxHashMap<u64, Vec<Weak<InternedBytes>>>>> = OnceLock::new();

fn global_intern() -> &'static Mutex<FxHashMap<u64, Vec<Weak<InternedBytes>>>> {
    GLOBAL_INTERN.get_or_init(|| Mutex::new(FxHashMap::default()))
}

fn kind_tag(list: PickerList) -> u8 {
    match list {
        PickerList::Providers => 0,
        PickerList::Config => 1,
        PickerList::Models => 2,
        PickerList::Agents => 3,
        PickerList::Integrations => 4,
    }
}

#[derive(Clone, Debug)]
enum StoredPayload {
    /// Compact UTF-8 JSON bytes shared globally across all servers and locations.
    Compact(Arc<InternedBytes>),
    /// Empty marker for `PickerList::Integrations`, which is never projected onto `Pickers` after
    /// `sync_catalogs_slots` parses it directly into `Catalogs`.
    Unprojected,
}

/// Content-addressed picker catalog entry stored in a location slot without pinning a raw
/// `serde_json::Value` DOM tree.
#[derive(Clone, Debug)]
pub(crate) struct StoredList {
    payload: StoredPayload,
    pub(crate) content_id: u64,
}

impl StoredList {
    /// Interns `raw` globally for `list`, returning an existing shared entry (same `Arc` and
    /// `content_id`) when any connected server or location already holds the identical payload.
    pub(crate) fn intern(list: PickerList, raw: &Value) -> Self {
        if list == PickerList::Integrations {
            return Self { payload: StoredPayload::Unprojected, content_id: next_content_id() };
        }
        let tag = kind_tag(list);
        let bytes = encode_payload(list, raw);
        let hash = hash_bytes(tag, &bytes);
        let shared = intern_bytes(tag, hash, bytes);
        let content_id = shared.content_id;
        Self { payload: StoredPayload::Compact(shared), content_id }
    }

    /// Reconstructs the JSON array value from compact UTF-8 bytes when switching to a previously
    /// stored location whose raw `Value` has already been dropped and cache lookup missed.
    pub(crate) fn materialize(&self) -> Value {
        match &self.payload {
            StoredPayload::Compact(entry) => {
                serde_json::from_slice(&entry.bytes).unwrap_or_else(|_| Value::Array(Vec::new()))
            }
            StoredPayload::Unprojected => Value::Array(Vec::new()),
        }
    }
}

fn hash_bytes(tag: u8, bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    tag.hash(&mut h);
    bytes.hash(&mut h);
    h.finish()
}

fn intern_bytes(kind: u8, hash: u64, bytes: Vec<u8>) -> Arc<InternedBytes> {
    let mut table = global_intern().lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(bucket) = table.get_mut(&hash) {
        let mut found = None;
        bucket.retain(|w| match w.upgrade() {
            Some(entry) => {
                if found.is_none() && entry.kind == kind && entry.bytes.as_ref() == bytes.as_slice() {
                    found = Some(entry);
                }
                true
            }
            None => false,
        });
        if let Some(hit) = found {
            drop(table);
            drop(bytes);
            return hit;
        }
    }
    let entry = Arc::new(InternedBytes {
        kind,
        bytes: bytes.into_boxed_slice(),
        content_id: next_content_id(),
    });
    table.retain(|_, bucket| {
        bucket.retain(|w| w.strong_count() > 0);
        !bucket.is_empty()
    });
    table.entry(hash).or_default().push(Arc::downgrade(&entry));
    entry
}

struct ObjWriter<'a> {
    out: &'a mut Vec<u8>,
    first: bool,
}

impl<'a> ObjWriter<'a> {
    fn start(out: &'a mut Vec<u8>) -> Self {
        out.push(b'{');
        Self { out, first: true }
    }

    fn key(&mut self, key: &str) {
        if !self.first {
            self.out.push(b',');
        }
        self.first = false;
        self.out.push(b'"');
        self.out.extend_from_slice(key.as_bytes());
        self.out.extend_from_slice(b"\":");
    }

    fn str(&mut self, key: &str, val: &str) -> serde_json::Result<()> {
        self.key(key);
        serde_json::to_writer(&mut *self.out, val)
    }

    fn bool(&mut self, key: &str, val: bool) {
        self.key(key);
        self.out.extend_from_slice(if val { b"true" } else { b"false" });
    }

    fn u64(&mut self, key: &str, val: u64) -> serde_json::Result<()> {
        self.key(key);
        serde_json::to_writer(&mut *self.out, &val)
    }

    fn value(&mut self, key: &str, val: &Value) -> serde_json::Result<()> {
        self.key(key);
        serde_json::to_writer(&mut *self.out, val)
    }

    fn field(&mut self, key: &str, f: impl FnOnce(&mut Vec<u8>) -> serde_json::Result<()>) -> serde_json::Result<()> {
        self.key(key);
        f(self.out)
    }

    fn finish(self) {
        self.out.push(b'}');
    }
}

struct ArrWriter<'a> {
    out: &'a mut Vec<u8>,
    first: bool,
}

impl<'a> ArrWriter<'a> {
    fn start(out: &'a mut Vec<u8>) -> Self {
        out.push(b'[');
        Self { out, first: true }
    }

    fn item(&mut self, f: impl FnOnce(&mut Vec<u8>) -> serde_json::Result<()>) -> serde_json::Result<()> {
        if !self.first {
            self.out.push(b',');
        }
        self.first = false;
        f(self.out)
    }

    fn str(&mut self, val: &str) -> serde_json::Result<()> {
        self.item(|out| serde_json::to_writer(out, val))
    }

    fn finish(self) {
        self.out.push(b']');
    }
}

fn encode_payload(list: PickerList, raw: &Value) -> Vec<u8> {
    if list == PickerList::Integrations {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(256);
    let res = match list {
        PickerList::Providers => write_slim_providers(raw, &mut out),
        PickerList::Models => write_slim_models(raw, &mut out),
        PickerList::Agents => write_slim_agents(raw, &mut out),
        // Keep only `model` + plugin option keys (preserving `preserve_order` inside plugin options).
        PickerList::Config => write_slim_config(raw, &mut out),
        PickerList::Integrations => Ok(()),
    };
    if res.is_err() { b"[]".to_vec() } else { out }
}

/// Keeps only the fields read by `parse_config_value` (`type == "document"` -> `info.model`) and
/// `app_meta::update_from_config` (`plugin_options`, `pluginOptions`, `plugin`, `plugins`),
/// preserving key insertion order inside plugin option values (`serde_json` `preserve_order`).
fn write_slim_config(raw: &Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    const PLUGIN_KEYS: [&str; 4] = ["plugin_options", "pluginOptions", "plugin", "plugins"];
    let Some(items) = raw.as_array() else {
        return serde_json::to_writer(out, raw);
    };
    let mut arr = ArrWriter::start(out);
    for entry in items {
        let is_doc = entry["type"].as_str() == Some("document");
        let src = if is_doc { &entry["info"] } else { entry };
        let Some(obj) = src.as_object() else { continue };
        let model = is_doc.then(|| obj.get("model").filter(|v| !v.is_null())).flatten();
        let has_plugin = PLUGIN_KEYS.iter().any(|&k| obj.get(k).is_some_and(|v| !v.is_null()));
        if model.is_none() && !has_plugin {
            continue;
        }
        let write_kept = |buf: &mut Vec<u8>| -> serde_json::Result<()> {
            let mut kept = ObjWriter::start(buf);
            if let Some(model) = model {
                kept.value("model", model)?;
            }
            for key in PLUGIN_KEYS {
                if let Some(val) = obj.get(key)
                    && !val.is_null()
                {
                    kept.value(key, val)?;
                }
            }
            kept.finish();
            Ok(())
        };
        if is_doc {
            arr.item(|buf| {
                let mut doc = ObjWriter::start(buf);
                doc.str("type", "document")?;
                doc.field("info", write_kept)?;
                doc.finish();
                Ok(())
            })?;
        } else {
            arr.item(write_kept)?;
        }
    }
    arr.finish();
    Ok(())
}

/// Keeps only `id`, `name`, and `integrationID` in fixed key order
/// (mirrors `parse_providers_parts` in `crates/session-view/src/pickers/mod.rs`; `catalog::parse_providers`
/// always reads the raw unslimmed `&Value` before storage).
fn write_slim_providers(raw: &Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for p in items {
        let Some(id) = p["id"].as_str() else { continue };
        arr.item(|buf| {
            let mut m = ObjWriter::start(buf);
            m.str("id", id)?;
            if let Some(name) = p["name"].as_str().filter(|s| !s.is_empty()) {
                m.str("name", name)?;
            }
            if let Some(integ) = p["integrationID"].as_str().filter(|s| !s.is_empty()) {
                m.str("integrationID", integ)?;
            }
            m.finish();
            Ok(())
        })?;
    }
    arr.finish();
    Ok(())
}

/// Drops subagents, hidden agents, system prompts, and tool schemas; keeps only `id` (or fallback
/// `name`), `native`, and `model.{id,providerID,variant}` in fixed key order
/// (mirrors `parse_agents_parts` in `crates/session-view/src/pickers/mod.rs`).
fn write_slim_agents(raw: &Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for a in items {
        if a["mode"].as_str() == Some("subagent") || a["hidden"].as_bool().unwrap_or(false) {
            continue;
        }
        let id = a["id"].as_str();
        let name = id.is_none().then(|| a["name"].as_str()).flatten();
        let native = a["native"].as_bool();
        let model = &a["model"];
        let model_id = model["id"].as_str().filter(|s| !s.is_empty());
        if id.is_none() && name.is_none() && native != Some(false) {
            continue;
        }
        arr.item(|buf| {
            let mut m = ObjWriter::start(buf);
            if let Some(id) = id {
                m.str("id", id)?;
            } else if let Some(name) = name {
                m.str("name", name)?;
            }
            if let Some(native) = native {
                m.bool("native", native);
            }
            if (id.is_some() || name.is_some())
                && let Some(mid) = model_id
            {
                m.field("model", |mbuf| {
                    let mut mm = ObjWriter::start(mbuf);
                    mm.str("id", mid)?;
                    if let Some(pid) = model["providerID"].as_str().filter(|s| !s.is_empty()) {
                        mm.str("providerID", pid)?;
                    }
                    if let Some(var) = model["variant"].as_str().filter(|s| !s.is_empty()) {
                        mm.str("variant", var)?;
                    }
                    mm.finish();
                    Ok(())
                })?;
            }
            m.finish();
            Ok(())
        })?;
    }
    arr.finish();
    Ok(())
}

/// Keeps only the fields read by `parse_model_list`, `accumulate_limits`, `shown_models`,
/// `is_free`, and `inputs` in `crates/session-view/src/pickers/mod.rs` (fixed key order).
/// Drops per-variant option blobs, headers, API metadata, descriptions, and unused limits.
fn write_slim_models(raw: &Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for v in items {
        let enabled = v["enabled"].as_bool().unwrap_or(true);
        let deprecated = v["status"].as_str() == Some("deprecated");
        let context = v["limit"]["context"].as_u64();
        let cost = &v["cost"];
        let has_cost = matches!(cost, Value::Array(_) | Value::Object(_));
        if !enabled || deprecated {
            let Some(id) = v["id"].as_str() else { continue };
            if context.is_none() && !has_cost {
                continue;
            }
            arr.item(|buf| {
                let mut m = ObjWriter::start(buf);
                m.str("id", id)?;
                write_provider(&mut m, v)?;
                if !enabled {
                    m.bool("enabled", false);
                }
                if deprecated {
                    m.str("status", "deprecated")?;
                }
                if let Some(ctx) = context {
                    m.field("limit", |lbuf| {
                        let mut lm = ObjWriter::start(lbuf);
                        lm.u64("context", ctx)?;
                        lm.finish();
                        Ok(())
                    })?;
                }
                if has_cost {
                    m.field("cost", |cbuf| write_slim_cost(cost, cbuf))?;
                }
                m.finish();
                Ok(())
            })?;
            continue;
        }
        arr.item(|buf| {
            let mut m = ObjWriter::start(buf);
            if let Some(id) = v["id"].as_str() {
                m.str("id", id)?;
            }
            write_provider(&mut m, v)?;
            if let Some(name) = v["name"].as_str().filter(|s| !s.is_empty()) {
                m.str("name", name)?;
            }
            if let Some(family) = v["family"].as_str().filter(|s| !s.is_empty()) {
                m.str("family", family)?;
            }
            let released = &v["time"]["released"];
            if released.as_f64().is_some_and(|r| r != 0.0) {
                m.field("time", |tbuf| {
                    let mut tm = ObjWriter::start(tbuf);
                    tm.value("released", released)?;
                    tm.finish();
                    Ok(())
                })?;
            }
            if let Some(ctx) = context {
                m.field("limit", |lbuf| {
                    let mut lm = ObjWriter::start(lbuf);
                    lm.u64("context", ctx)?;
                    lm.finish();
                    Ok(())
                })?;
            }
            if has_cost {
                m.field("cost", |cbuf| write_slim_cost(cost, cbuf))?;
            }
            write_slim_capabilities(&mut m, &v["capabilities"])?;
            if let Some(vars) = v["variants"].as_array() {
                let mut ids = vars
                    .iter()
                    .filter_map(|x| x["id"].as_str().or_else(|| x.as_str()))
                    .peekable();
                if ids.peek().is_some() {
                    m.field("variants", |vbuf| {
                        let mut va = ArrWriter::start(vbuf);
                        for s in ids {
                            va.str(s)?;
                        }
                        va.finish();
                        Ok(())
                    })?;
                }
            }
            m.finish();
            Ok(())
        })?;
    }
    arr.finish();
    Ok(())
}

fn write_provider(m: &mut ObjWriter<'_>, v: &Value) -> serde_json::Result<()> {
    if let Some(pid) = v["providerID"].as_str() {
        m.str("providerID", pid)?;
    } else if let Some(p) = v["provider"].as_str() {
        m.str("provider", p)?;
    }
    Ok(())
}

fn write_slim_cost(cost: &Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    match cost {
        Value::Array(items) => {
            let mut arr = ArrWriter::start(out);
            for item in items {
                arr.item(|buf| write_slim_cost_entry(item, buf))?;
            }
            arr.finish();
            Ok(())
        }
        Value::Object(_) => write_slim_cost_entry(cost, out),
        _ => Ok(()),
    }
}

fn write_slim_cost_entry(c: &Value, out: &mut Vec<u8>) -> serde_json::Result<()> {
    let mut m = ObjWriter::start(out);
    if let Some(obj) = c.as_object() {
        // Consumers only test key presence (`c.get("tier").is_none()`), never the tier value.
        if obj.contains_key("tier") {
            m.bool("tier", true);
        }
        if let Some(v) = obj.get("input").filter(|v| v.is_number()) {
            m.value("input", v)?;
        }
        if let Some(v) = obj.get("output").filter(|v| v.is_number()) {
            m.value("output", v)?;
        }
        if let Some(cache) = obj.get("cache").and_then(Value::as_object) {
            let read = cache.get("read").filter(|v| v.is_number());
            let write = cache.get("write").filter(|v| v.is_number());
            if read.is_some() || write.is_some() {
                m.field("cache", |cbuf| {
                    let mut cm = ObjWriter::start(cbuf);
                    if let Some(r) = read {
                        cm.value("read", r)?;
                    }
                    if let Some(w) = write {
                        cm.value("write", w)?;
                    }
                    cm.finish();
                    Ok(())
                })?;
            }
        }
    }
    m.finish();
    Ok(())
}

fn write_slim_capabilities(m: &mut ObjWriter<'_>, caps: &Value) -> serde_json::Result<()> {
    const INPUT_KINDS: [&str; 5] = ["text", "image", "pdf", "audio", "video"];
    let tools = caps["tools"].as_bool().unwrap_or(false);
    let input = &caps["input"];
    let has = |kind: &str| {
        input.as_array().map_or_else(
            || input[kind].as_bool().unwrap_or(false),
            |list| list.iter().any(|v| v == kind),
        )
    };
    let mut mask = 0u8;
    for (bit, &kind) in INPUT_KINDS.iter().enumerate() {
        if has(kind) {
            mask |= 1 << bit;
        }
    }
    if !tools && mask == 0 {
        return Ok(());
    }
    m.field("capabilities", |buf| {
        let mut cm = ObjWriter::start(buf);
        if tools {
            cm.bool("tools", true);
        }
        if mask != 0 {
            cm.field("input", |ibuf| {
                let mut ia = ArrWriter::start(ibuf);
                for (bit, &kind) in INPUT_KINDS.iter().enumerate() {
                    if (mask & (1 << bit)) != 0 {
                        ia.str(kind)?;
                    }
                }
                ia.finish();
                Ok(())
            })?;
        }
        cm.finish();
        Ok(())
    })
}

impl crate::PickerReads {
    /// Approximate heap bytes held across all live process-wide interned picker JSON payloads
    /// (`0` if uninitialized or contended).
    pub fn global_interned_bytes() -> usize {
        let Some(lock) = GLOBAL_INTERN.get() else {
            return 0;
        };
        let Ok(table) = lock.try_lock() else {
            return 0;
        };
        table.values().fold(0usize, |acc, bucket| {
            bucket.iter().fold(acc, |a, w| match w.upgrade() {
                Some(entry) => a
                    .saturating_add(std::mem::size_of::<InternedBytes>())
                    .saturating_add(entry.bytes.len()),
                None => a,
            })
        })
    }
}
