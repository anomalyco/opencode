//! Global cross-server structural JSON interning and compact storage for picker catalogs.
//!
//! Identical `/api/{provider,config,model,agent}` payloads arriving for different directories,
//! different connected servers, or unchanged SSE refreshes share one process-wide `Arc` of
//! compact UTF-8 JSON bytes and one monotonic `content_id`. Dead `Weak` entries are swept on every
//! new insert so evicted or disconnected servers leak zero memory.
//!
//! Storing compact UTF-8 bytes (compressed via `opencode-kit`'s shared `ColdStr` zstd/deflate
//! contexts when `>= 512 B`) instead of live `serde_json::Value` (`preserve_order` `IndexMap`)
//! trees avoids keeping tens of thousands of pointer-heavy DOM allocations resident after parsing.
//! `Providers`, `Models`, and `Agents` are additionally slimmed in fixed key order to the exact
//! field subset read by `crates/session-view/src/pickers/parse_stream.rs`
//! (`parse_providers_value`, `parse_models_value`, `parse_agents_value`). `Config` keeps only `model`
//! (for `parse_config_value`) and `plugin_options`/`pluginOptions`/`plugin`/`plugins` (with
//! `preserve_order` key order intact for `app_meta::update_from_config`). `Integrations` is never projected onto `Pickers` (it is parsed
//! directly into `Catalogs`), so it stores only a `content_id` marker with zero retained bytes.

mod model;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use opencode_kit::model::ReasoningText;
use rustc_hash::FxHashMap;
use serde_json::{Number, Value};

use crate::picker_reads::PickerList;

pub(crate) use model::{
    RawCost, RawCostEntry, RawModel, RawPromotion, RawSpeed, RawVariant, write_slim_model_item,
};

type JsonResult = serde_json::Result<()>;

/// Process-wide monotonic non-zero content identity allocator so two distinct payloads (across
/// locations, servers, or `PickerReads` resets) never collide on `content_id`.
static NEXT_CONTENT_ID: AtomicU64 = AtomicU64::new(1);

fn next_content_id() -> u64 {
    NEXT_CONTENT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug)]
struct InternedBytes {
    kind: u8,
    /// Compact UTF-8 slim JSON payload; payloads `>= 512 B` are `zstd -1` compressed on native
    /// (`flate2` fast deflate on `wasm32`) using `opencode-kit`'s shared `ColdStr` TLS contexts
    /// (released on worker idle by `release_tls_zstd_contexts`).
    payload: ReasoningText,
    content_id: u64,
}

impl InternedBytes {
    fn resident_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(self.payload.retained_bytes())
    }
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
    /// being parsed directly into `Catalogs`.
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
    /// Empty content-addressed marker for `PickerList::Integrations`, which is never projected
    /// onto `Pickers` and retains zero JSON bytes.
    pub(crate) fn unprojected() -> Self {
        Self { payload: StoredPayload::Unprojected, content_id: next_content_id() }
    }

    /// Interns `raw` globally for `list`, returning an existing shared entry (same `Arc` and
    /// `content_id`) when any connected server or location already holds the identical payload.
    pub(crate) fn intern(list: PickerList, raw: &Value) -> Self {
        if list == PickerList::Integrations {
            return Self::unprojected();
        }
        Self::intern_preencoded(list, encode_payload(list, raw))
    }

    /// Interns already-slimmed UTF-8 JSON `bytes` globally for `list` (used by off-UI streaming
    /// reads so no raw `serde_json::Value` DOM is built or re-serialized on the UI thread).
    pub(crate) fn intern_preencoded(list: PickerList, bytes: Vec<u8>) -> Self {
        if list == PickerList::Integrations {
            return Self::unprojected();
        }
        let shared = intern_bytes(kind_tag(list), bytes);
        let content_id = shared.content_id;
        Self { payload: StoredPayload::Compact(shared), content_id }
    }

    /// Reconstructs the slim JSON array value (inflating lazily when compressed) on a cold cache
    /// miss in `Pickers`.
    pub(crate) fn materialize(&self) -> Value {
        match &self.payload {
            StoredPayload::Compact(entry) => {
                let text = entry.payload.as_cow();
                serde_json::from_str(&text).unwrap_or_else(|_| Value::Array(Vec::new()))
            }
            StoredPayload::Unprojected => Value::Array(Vec::new()),
        }
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, &b| (h ^ u64::from(b)).wrapping_mul(FNV_PRIME))
}

fn hash_bytes(tag: u8, bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    tag.hash(&mut h);
    bytes.hash(&mut h);
    h.finish()
}

fn candidates_for(
    table: &mut FxHashMap<u64, Vec<Weak<InternedBytes>>>,
    hash: u64,
    kind: u8,
    raw_len: usize,
    content_hash: u64,
) -> Vec<Arc<InternedBytes>> {
    let Some(bucket) = table.get_mut(&hash) else { return Vec::new() };
    let mut out = Vec::new();
    bucket.retain(|w| match w.upgrade() {
        Some(entry) => {
            if entry.kind == kind
                && entry.payload.len() == raw_len
                && entry.payload.content_hash() == content_hash
            {
                out.push(entry);
            }
            true
        }
        None => false,
    });
    out
}

fn insert_interned(
    table: &mut FxHashMap<u64, Vec<Weak<InternedBytes>>>,
    hash: u64,
    kind: u8,
    payload: ReasoningText,
) -> Arc<InternedBytes> {
    let entry = Arc::new(InternedBytes { kind, payload, content_id: next_content_id() });
    table.retain(|_, bucket| {
        bucket.retain(|w| w.strong_count() > 0);
        !bucket.is_empty()
    });
    table.entry(hash).or_default().push(Arc::downgrade(&entry));
    entry
}

fn intern_bytes(kind: u8, bytes: Vec<u8>) -> Arc<InternedBytes> {
    let text = String::from_utf8(bytes).unwrap_or_else(|_| "[]".to_owned());
    let hash = hash_bytes(kind, text.as_bytes());
    let fnv = fnv1a64(text.as_bytes());
    // Fast path: match `(hash, kind, raw_len, content_hash)` under lock, verify bytes outside lock.
    let candidates = {
        let mut table = global_intern().lock().unwrap_or_else(PoisonError::into_inner);
        candidates_for(&mut table, hash, kind, text.len(), fnv)
    };
    if let Some(hit) = candidates.into_iter().find(|e| e.payload.as_cow().as_ref() == text.as_str()) {
        return hit;
    }
    // Compress outside the global mutex so concurrent worker reads never serialize on zstd.
    let payload = ReasoningText::settled(&text);
    // Re-check for concurrent inserts without ever decompressing while holding `GLOBAL_INTERN`.
    let raced = {
        let mut table = global_intern().lock().unwrap_or_else(PoisonError::into_inner);
        let cands = candidates_for(&mut table, hash, kind, payload.len(), fnv);
        if cands.is_empty() {
            return insert_interned(&mut table, hash, kind, payload);
        }
        cands
    };
    if let Some(hit) = raced.into_iter().find(|e| e.payload.as_cow().as_ref() == text.as_str()) {
        return hit;
    }
    let mut table = global_intern().lock().unwrap_or_else(PoisonError::into_inner);
    insert_interned(&mut table, hash, kind, payload)
}

pub(crate) const PLUGIN_KEYS: [&str; 4] = ["plugin_options", "pluginOptions", "plugin", "plugins"];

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

    fn number(&mut self, key: &str, val: &Number) -> serde_json::Result<()> {
        self.key(key);
        serde_json::to_writer(&mut *self.out, val)
    }

    fn value(&mut self, key: &str, val: &Value) -> serde_json::Result<()> {
        self.key(key);
        serde_json::to_writer(&mut *self.out, val)
    }

    fn opt_str(&mut self, key: &str, val: Option<&str>) -> JsonResult {
        val.map_or(Ok(()), |v| self.str(key, v))
    }

    fn opt_number(&mut self, key: &str, val: Option<&Number>) -> JsonResult {
        val.map_or(Ok(()), |v| self.number(key, v))
    }

    fn opt_value(&mut self, key: &str, val: Option<&Value>) -> JsonResult {
        val.map_or(Ok(()), |v| self.value(key, v))
    }

    /// Writes `key` followed by a nested object filled by `f`.
    fn obj(&mut self, key: &str, f: impl FnOnce(&mut ObjWriter<'_>) -> JsonResult) -> JsonResult {
        self.field(key, |buf| write_obj(buf, f))
    }

    fn field(&mut self, key: &str, f: impl FnOnce(&mut Vec<u8>) -> serde_json::Result<()>) -> serde_json::Result<()> {
        self.key(key);
        f(self.out)
    }

    fn finish(self) {
        self.out.push(b'}');
    }
}

pub(crate) struct ArrWriter<'a> {
    out: &'a mut Vec<u8>,
    first: bool,
}

impl<'a> ArrWriter<'a> {
    pub(crate) fn start(out: &'a mut Vec<u8>) -> Self {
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

    pub(crate) fn finish(self) {
        self.out.push(b']');
    }
}

/// Writes one JSON object filled by `f` into `out`.
fn write_obj(out: &mut Vec<u8>, f: impl FnOnce(&mut ObjWriter<'_>) -> JsonResult) -> JsonResult {
    let mut m = ObjWriter::start(out);
    f(&mut m)?;
    m.finish();
    Ok(())
}

/// Writes one JSON array filled by `f` into `out`.
fn write_arr(out: &mut Vec<u8>, f: impl FnOnce(&mut ArrWriter<'_>) -> JsonResult) -> JsonResult {
    let mut a = ArrWriter::start(out);
    f(&mut a)?;
    a.finish();
    Ok(())
}

/// Shared slim-agent record written identically from `&Value` and zero-DOM streams.
pub(crate) struct RawAgent<'a> {
    pub(crate) id: Option<&'a str>,
    pub(crate) name: Option<&'a str>,
    pub(crate) native: Option<bool>,
    pub(crate) model_id: Option<&'a str>,
    pub(crate) model_provider: Option<&'a str>,
    pub(crate) model_variant: Option<&'a str>,
}

/// Shared slim-config entry fields (`model` + `PLUGIN_KEYS` with `preserve_order` intact).
#[derive(Default)]
pub(crate) struct RawConfigObj {
    pub(crate) model: Option<Value>,
    pub(crate) plugins: [Option<Value>; 4],
}

/// Non-empty string value of `v`, if any.
fn non_empty(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn encode_payload(list: PickerList, raw: &Value) -> Vec<u8> {
    if list == PickerList::Integrations {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(256);
    let res = match list {
        PickerList::Providers => write_slim_providers(raw, &mut out),
        PickerList::Models => model::write_slim_models(raw, &mut out),
        PickerList::Agents => write_slim_agents(raw, &mut out),
        // Keep only `model` + plugin option keys (preserving `preserve_order` inside plugin options).
        PickerList::Config => write_slim_config(raw, &mut out),
        PickerList::Integrations => Ok(()),
    };
    if res.is_err() { b"[]".to_vec() } else { out }
}

pub(crate) fn write_slim_config_item(arr: &mut ArrWriter<'_>, is_doc: bool, kept: &RawConfigObj) -> JsonResult {
    if kept.model.is_none() && kept.plugins.iter().all(Option::is_none) {
        return Ok(());
    }
    let write_kept = |buf: &mut Vec<u8>| {
        write_obj(buf, |o| {
            o.opt_value("model", kept.model.as_ref())?;
            PLUGIN_KEYS.iter().zip(&kept.plugins).try_for_each(|(k, v)| o.opt_value(k, v.as_ref()))
        })
    };
    if is_doc {
        arr.item(|buf| {
            write_obj(buf, |doc| {
                doc.str("type", "document")?;
                doc.field("info", write_kept)
            })
        })
    } else {
        arr.item(write_kept)
    }
}

/// Keeps only the fields read by `parse_config_value` (`type == "document"` -> `info.model`) and
/// `app_meta::update_from_config` (`plugin_options`, `pluginOptions`, `plugin`, `plugins`),
/// preserving key insertion order inside plugin option values (`serde_json` `preserve_order`).
fn write_slim_config(raw: &Value, out: &mut Vec<u8>) -> JsonResult {
    let Some(items) = raw.as_array() else {
        return serde_json::to_writer(out, raw);
    };
    let mut arr = ArrWriter::start(out);
    for entry in items {
        let is_doc = entry["type"].as_str() == Some("document");
        let src = if is_doc { &entry["info"] } else { entry };
        let Some(obj) = src.as_object() else { continue };
        let kept = RawConfigObj {
            model: is_doc.then(|| obj.get("model").filter(|v| !v.is_null()).cloned()).flatten(),
            plugins: PLUGIN_KEYS.map(|k| obj.get(k).filter(|v| !v.is_null()).cloned()),
        };
        write_slim_config_item(&mut arr, is_doc, &kept)?;
    }
    arr.finish();
    Ok(())
}

pub(crate) fn write_slim_provider_item(
    arr: &mut ArrWriter<'_>,
    id: &str,
    name: Option<&str>,
    integration: Option<&str>,
    package: Option<&str>,
) -> JsonResult {
    arr.item(|buf| {
        write_obj(buf, |m| {
            m.str("id", id)?;
            m.opt_str("name", name.filter(|s| !s.is_empty()))?;
            m.opt_str("integrationID", integration.filter(|s| !s.is_empty()))?;
            // Preserve explicit `package: ""` (ACP route) vs non-empty (native route) vs omitted.
            m.opt_str("package", package)
        })
    })
}

/// Keeps only `id`, `name`, `integrationID`, and `package` in fixed key order
/// (mirrors `parse_providers_value` in `crates/session-view/src/pickers/parse_stream.rs`; `catalog::parse_providers`
/// always reads the raw unslimmed `&Value` before storage).
fn write_slim_providers(raw: &Value, out: &mut Vec<u8>) -> JsonResult {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for p in items {
        let Some(id) = p["id"].as_str() else { continue };
        write_slim_provider_item(
            &mut arr,
            id,
            non_empty(&p["name"]),
            non_empty(&p["integrationID"]),
            p["package"].as_str(),
        )?;
    }
    arr.finish();
    Ok(())
}

pub(crate) fn write_slim_agent_item(arr: &mut ArrWriter<'_>, a: &RawAgent<'_>) -> JsonResult {
    let name = a.id.is_none().then_some(a.name).flatten();
    if a.id.is_none() && name.is_none() && a.native != Some(false) {
        return Ok(());
    }
    let mid = a.model_id.filter(|s| !s.is_empty());
    arr.item(|buf| {
        write_obj(buf, |m| {
            if let Some(id) = a.id { m.str("id", id)?; } else { m.opt_str("name", name)?; }
            if let Some(native) = a.native { m.bool("native", native); }
            if (a.id.is_some() || name.is_some()) && let Some(mid) = mid {
                m.obj("model", |mm| {
                    mm.str("id", mid)?;
                    mm.opt_str("providerID", a.model_provider.filter(|s| !s.is_empty()))?;
                    mm.opt_str("variant", a.model_variant.filter(|s| !s.is_empty()))
                })?;
            }
            Ok(())
        })
    })
}

/// Drops subagents, hidden agents, system prompts, and tool schemas; keeps only `id` (or fallback
/// `name`), `native`, and `model.{id,providerID,variant}` in fixed key order
/// (mirrors `parse_agents_value` in `crates/session-view/src/pickers/parse_stream.rs`).
fn write_slim_agents(raw: &Value, out: &mut Vec<u8>) -> JsonResult {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for a in items {
        if a["mode"].as_str() == Some("subagent") || a["hidden"].as_bool().unwrap_or(false) {
            continue;
        }
        let model = &a["model"];
        let agent = RawAgent {
            id: a["id"].as_str(),
            name: a["name"].as_str(),
            native: a["native"].as_bool(),
            model_id: model["id"].as_str(),
            model_provider: model["providerID"].as_str(),
            model_variant: model["variant"].as_str(),
        };
        write_slim_agent_item(&mut arr, &agent)?;
    }
    arr.finish();
    Ok(())
}

impl crate::PickerReads {
    /// Approximate resident heap bytes held across all live process-wide interned picker JSON
    /// payloads (`0` if uninitialized or contended); reflects compressed size for payloads
    /// `>= 512 B`.
    pub fn global_interned_bytes() -> usize {
        let Some(lock) = GLOBAL_INTERN.get() else {
            return 0;
        };
        let Ok(table) = lock.try_lock() else {
            return 0;
        };
        table.values().fold(0usize, |acc, bucket| {
            bucket.iter().fold(acc, |a, w| match w.upgrade() {
                Some(entry) => a.saturating_add(entry.resident_bytes()),
                None => a,
            })
        })
    }
}
