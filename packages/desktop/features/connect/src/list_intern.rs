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
use serde_json::{Map, Value};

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

fn encode_payload(list: PickerList, raw: &Value) -> Vec<u8> {
    match list {
        PickerList::Providers => {
            serde_json::to_vec(&slim_providers(raw)).unwrap_or_else(|_| b"[]".to_vec())
        }
        PickerList::Models => {
            serde_json::to_vec(&slim_models(raw)).unwrap_or_else(|_| b"[]".to_vec())
        }
        PickerList::Agents => {
            serde_json::to_vec(&slim_agents(raw)).unwrap_or_else(|_| b"[]".to_vec())
        }
        // Keep only `model` + plugin option keys (preserving `preserve_order` inside plugin options).
        PickerList::Config => {
            serde_json::to_vec(&slim_config(raw)).unwrap_or_else(|_| b"[]".to_vec())
        }
        PickerList::Integrations => Vec::new(),
    }
}

/// Keeps only the fields read by `parse_config_value` (`type == "document"` -> `info.model`) and
/// `app_meta::update_from_config` (`plugin_options`, `pluginOptions`, `plugin`, `plugins`),
/// preserving key insertion order inside plugin option values (`serde_json` `preserve_order`).
fn slim_config(raw: &Value) -> Value {
    let Some(items) = raw.as_array() else {
        return raw.clone();
    };
    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        let is_doc = entry["type"].as_str() == Some("document");
        let src = if is_doc { &entry["info"] } else { entry };
        let Some(obj) = src.as_object() else { continue };
        let mut kept = Map::new();
        if is_doc
            && let Some(model) = obj.get("model")
            && !model.is_null()
        {
            kept.insert("model".to_owned(), model.clone());
        }
        for key in ["plugin_options", "pluginOptions", "plugin", "plugins"] {
            if let Some(val) = obj.get(key)
                && !val.is_null()
            {
                kept.insert(key.to_owned(), val.clone());
            }
        }
        if kept.is_empty() {
            continue;
        }
        if is_doc {
            let mut doc = Map::with_capacity(2);
            doc.insert("type".to_owned(), Value::String("document".to_owned()));
            doc.insert("info".to_owned(), Value::Object(kept));
            out.push(Value::Object(doc));
        } else {
            out.push(Value::Object(kept));
        }
    }
    Value::Array(out)
}

/// Keeps only `id`, `name`, and `integrationID` in fixed key order
/// (mirrors `parse_providers_parts` in `crates/session-view/src/pickers/mod.rs`; `catalog::parse_providers`
/// always reads the raw unslimmed `&Value` before storage).
fn slim_providers(raw: &Value) -> Value {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut out = Vec::with_capacity(items.len());
    for p in items {
        let Some(id) = p["id"].as_str() else { continue };
        let mut m = Map::with_capacity(3);
        m.insert("id".to_owned(), Value::String(id.to_owned()));
        if let Some(name) = p["name"].as_str().filter(|s| !s.is_empty()) {
            m.insert("name".to_owned(), Value::String(name.to_owned()));
        }
        if let Some(integ) = p["integrationID"].as_str().filter(|s| !s.is_empty()) {
            m.insert("integrationID".to_owned(), Value::String(integ.to_owned()));
        }
        out.push(Value::Object(m));
    }
    Value::Array(out)
}

/// Drops subagents, hidden agents, system prompts, and tool schemas; keeps only `id` (or fallback
/// `name`), `native`, and `model.{id,providerID,variant}` in fixed key order
/// (mirrors `parse_agents_parts` in `crates/session-view/src/pickers/mod.rs`).
fn slim_agents(raw: &Value) -> Value {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut out = Vec::with_capacity(items.len());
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
        let mut m = Map::with_capacity(3);
        if let Some(id) = id {
            m.insert("id".to_owned(), Value::String(id.to_owned()));
        } else if let Some(name) = name {
            m.insert("name".to_owned(), Value::String(name.to_owned()));
        }
        if let Some(native) = native {
            m.insert("native".to_owned(), Value::Bool(native));
        }
        if (id.is_some() || name.is_some())
            && let Some(mid) = model_id
        {
            let mut mm = Map::with_capacity(3);
            mm.insert("id".to_owned(), Value::String(mid.to_owned()));
            if let Some(pid) = model["providerID"].as_str().filter(|s| !s.is_empty()) {
                mm.insert("providerID".to_owned(), Value::String(pid.to_owned()));
            }
            if let Some(var) = model["variant"].as_str().filter(|s| !s.is_empty()) {
                mm.insert("variant".to_owned(), Value::String(var.to_owned()));
            }
            m.insert("model".to_owned(), Value::Object(mm));
        }
        out.push(Value::Object(m));
    }
    Value::Array(out)
}

/// Keeps only the fields read by `parse_model_list`, `accumulate_limits`, `shown_models`,
/// `is_free`, and `inputs` in `crates/session-view/src/pickers/mod.rs` (fixed key order).
/// Drops per-variant option blobs, headers, API metadata, descriptions, and unused limits.
fn slim_models(raw: &Value) -> Value {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut out = Vec::with_capacity(items.len());
    for v in items {
        let enabled = v["enabled"].as_bool().unwrap_or(true);
        let deprecated = v["status"].as_str() == Some("deprecated");
        let context = v["limit"]["context"].as_u64();
        let cost = slim_cost(&v["cost"]);
        if !enabled || deprecated {
            let Some(id) = v["id"].as_str() else { continue };
            if context.is_none() && cost.is_none() {
                continue;
            }
            let mut m = Map::with_capacity(6);
            m.insert("id".to_owned(), Value::String(id.to_owned()));
            insert_provider(&mut m, v);
            if !enabled {
                m.insert("enabled".to_owned(), Value::Bool(false));
            }
            if deprecated {
                m.insert("status".to_owned(), Value::String("deprecated".to_owned()));
            }
            if let Some(ctx) = context {
                let mut lm = Map::with_capacity(1);
                lm.insert("context".to_owned(), Value::from(ctx));
                m.insert("limit".to_owned(), Value::Object(lm));
            }
            if let Some(c) = cost {
                m.insert("cost".to_owned(), c);
            }
            out.push(Value::Object(m));
            continue;
        }
        let mut m = Map::with_capacity(10);
        if let Some(id) = v["id"].as_str() {
            m.insert("id".to_owned(), Value::String(id.to_owned()));
        }
        insert_provider(&mut m, v);
        if let Some(name) = v["name"].as_str().filter(|s| !s.is_empty()) {
            m.insert("name".to_owned(), Value::String(name.to_owned()));
        }
        if let Some(family) = v["family"].as_str().filter(|s| !s.is_empty()) {
            m.insert("family".to_owned(), Value::String(family.to_owned()));
        }
        let released = &v["time"]["released"];
        if released.as_f64().is_some_and(|r| r != 0.0) {
            let mut tm = Map::with_capacity(1);
            tm.insert("released".to_owned(), released.clone());
            m.insert("time".to_owned(), Value::Object(tm));
        }
        if let Some(ctx) = context {
            let mut lm = Map::with_capacity(1);
            lm.insert("context".to_owned(), Value::from(ctx));
            m.insert("limit".to_owned(), Value::Object(lm));
        }
        if let Some(c) = cost {
            m.insert("cost".to_owned(), c);
        }
        if let Some(caps) = slim_capabilities(&v["capabilities"]) {
            m.insert("capabilities".to_owned(), caps);
        }
        if let Some(vars) = v["variants"].as_array() {
            let ids: Vec<Value> = vars
                .iter()
                .filter_map(|x| x["id"].as_str().or_else(|| x.as_str()))
                .map(|s| Value::String(s.to_owned()))
                .collect();
            if !ids.is_empty() {
                m.insert("variants".to_owned(), Value::Array(ids));
            }
        }
        out.push(Value::Object(m));
    }
    Value::Array(out)
}

fn insert_provider(m: &mut Map<String, Value>, v: &Value) {
    if let Some(pid) = v["providerID"].as_str() {
        m.insert("providerID".to_owned(), Value::String(pid.to_owned()));
    } else if let Some(p) = v["provider"].as_str() {
        m.insert("provider".to_owned(), Value::String(p.to_owned()));
    }
}

fn slim_cost(cost: &Value) -> Option<Value> {
    match cost {
        Value::Array(items) => Some(Value::Array(items.iter().map(slim_cost_entry).collect())),
        Value::Object(_) => Some(slim_cost_entry(cost)),
        _ => None,
    }
}

fn slim_cost_entry(c: &Value) -> Value {
    let mut m = Map::with_capacity(4);
    if let Some(obj) = c.as_object() {
        // Consumers only test key presence (`c.get("tier").is_none()`), never the tier value.
        if obj.contains_key("tier") {
            m.insert("tier".to_owned(), Value::Bool(true));
        }
        if let Some(v) = obj.get("input").filter(|v| v.is_number()) {
            m.insert("input".to_owned(), v.clone());
        }
        if let Some(v) = obj.get("output").filter(|v| v.is_number()) {
            m.insert("output".to_owned(), v.clone());
        }
        if let Some(cache) = obj.get("cache").and_then(Value::as_object) {
            let read = cache.get("read").filter(|v| v.is_number());
            let write = cache.get("write").filter(|v| v.is_number());
            if read.is_some() || write.is_some() {
                let mut cm = Map::with_capacity(2);
                if let Some(r) = read {
                    cm.insert("read".to_owned(), r.clone());
                }
                if let Some(w) = write {
                    cm.insert("write".to_owned(), w.clone());
                }
                m.insert("cache".to_owned(), Value::Object(cm));
            }
        }
    }
    Value::Object(m)
}

fn slim_capabilities(caps: &Value) -> Option<Value> {
    let tools = caps["tools"].as_bool().unwrap_or(false);
    let input = &caps["input"];
    let has = |kind: &str| {
        input.as_array().map_or_else(
            || input[kind].as_bool().unwrap_or(false),
            |list| list.iter().any(|v| v == kind),
        )
    };
    let inputs: Vec<Value> = ["text", "image", "pdf", "audio", "video"]
        .into_iter()
        .filter(|k| has(k))
        .map(|k| Value::String(k.to_owned()))
        .collect();
    if !tools && inputs.is_empty() {
        return None;
    }
    let mut m = Map::with_capacity(2);
    if tools {
        m.insert("tools".to_owned(), Value::Bool(true));
    }
    if !inputs.is_empty() {
        m.insert("input".to_owned(), Value::Array(inputs));
    }
    Some(Value::Object(m))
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
