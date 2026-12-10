//! Global cross-server structural JSON interning and compact storage for picker catalogs.
//!
//! Identical `/api/{provider,config,model,agent}` payloads arriving for different directories,
//! different connected servers, or unchanged SSE refreshes share one process-wide `Arc` of
//! compact UTF-8 JSON bytes and one monotonic `content_id`. Dead `Weak` entries are swept on every
//! new insert so evicted or disconnected servers leak zero memory.
//!
//! Storing compact UTF-8 bytes (compressed via `opencode-kit`'s shared `ColdStr` zstd/deflate
//! contexts when `>= 2048 B`) instead of live `serde_json::Value` (`preserve_order` `IndexMap`)
//! trees avoids keeping tens of thousands of pointer-heavy DOM allocations resident after parsing.
//! `Providers`, `Models`, and `Agents` are additionally slimmed in fixed key order to the exact
//! field subset read by `crates/session-view/src/pickers/mod.rs` (`parse_providers_parts`,
//! `parse_model_list`, `accumulate_limits`, `accumulate_extras`, `parse_agents_parts`). `Config` keeps only `model`
//! (for `parse_config_value`) and `plugin_options`/`pluginOptions`/`plugin`/`plugins` (with
//! `preserve_order` key order intact for `app_meta::update_from_config`). `Integrations` is never projected onto `Pickers` (it is parsed
//! directly into `Catalogs`), so it stores only a `content_id` marker with zero retained bytes.

use std::borrow::Cow;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use opencode_kit::model::ReasoningText;
use rustc_hash::FxHashMap;
use serde_json::{Number, Value};

use crate::picker_reads::PickerList;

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
    /// Compact UTF-8 slim JSON payload; payloads `>= 2048 B` are `zstd -1` compressed on native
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
pub(crate) const INPUT_KINDS: [&str; 5] = ["text", "image", "pdf", "audio", "video"];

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

/// Shared slim-model cost tier entry written identically from `&Value` and zero-DOM streams.
#[derive(Default)]
pub(crate) struct RawCostEntry {
    pub(crate) has_tier: bool,
    pub(crate) input: Option<Number>,
    pub(crate) output: Option<Number>,
    pub(crate) cache_read: Option<Number>,
    pub(crate) cache_write: Option<Number>,
}

/// Shared slim-model cost shape (`[...]` or `{...}`).
pub(crate) enum RawCost {
    Array(Vec<RawCostEntry>),
    Object(RawCostEntry),
}

/// Shared slim-model speed metadata (`experimental.speed` or top-level `speed`).
pub(crate) struct RawSpeed<'a> {
    pub(crate) base: Cow<'a, str>,
    pub(crate) id: Cow<'a, str>,
    pub(crate) faster: bool,
}

/// Shared slim-model promotion metadata (`experimental.promotion` or top-level `promotion`).
pub(crate) struct RawPromotion<'a> {
    pub(crate) factor: Number,
    pub(crate) until: Cow<'a, str>,
}

/// Shared slim-model record written identically from `&Value` and zero-DOM streams.
pub(crate) struct RawModel<'a> {
    pub(crate) enabled: bool,
    pub(crate) deprecated: bool,
    pub(crate) id: Option<Cow<'a, str>>,
    pub(crate) provider_id: Option<Cow<'a, str>>,
    pub(crate) provider: Option<Cow<'a, str>>,
    pub(crate) name: Option<Cow<'a, str>>,
    pub(crate) family: Option<Cow<'a, str>>,
    pub(crate) context: Option<u64>,
    pub(crate) released: Option<Number>,
    pub(crate) cost: Option<RawCost>,
    pub(crate) tools: bool,
    pub(crate) input_mask: u8,
    pub(crate) variants: Vec<Cow<'a, str>>,
    pub(crate) speed: Option<RawSpeed<'a>>,
    pub(crate) promotion: Option<RawPromotion<'a>>,
}

impl Default for RawModel<'_> {
    fn default() -> Self {
        Self {
            enabled: true, deprecated: false, id: None, provider_id: None, provider: None,
            name: None, family: None, context: None, released: None, cost: None,
            tools: false, input_mask: 0, variants: Vec::new(), speed: None, promotion: None,
        }
    }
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
        PickerList::Models => write_slim_models(raw, &mut out),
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

pub(crate) fn write_slim_provider_item(arr: &mut ArrWriter<'_>, id: &str, name: Option<&str>, integration: Option<&str>) -> JsonResult {
    arr.item(|buf| {
        write_obj(buf, |m| {
            m.str("id", id)?;
            m.opt_str("name", name.filter(|s| !s.is_empty()))?;
            m.opt_str("integrationID", integration.filter(|s| !s.is_empty()))
        })
    })
}

/// Keeps only `id`, `name`, and `integrationID` in fixed key order
/// (mirrors `parse_providers_parts` in `crates/session-view/src/pickers/mod.rs`; `catalog::parse_providers`
/// always reads the raw unslimmed `&Value` before storage).
fn write_slim_providers(raw: &Value, out: &mut Vec<u8>) -> JsonResult {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for p in items {
        let Some(id) = p["id"].as_str() else { continue };
        write_slim_provider_item(&mut arr, id, non_empty(&p["name"]), non_empty(&p["integrationID"]))?;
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
/// (mirrors `parse_agents_parts` in `crates/session-view/src/pickers/mod.rs`).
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

fn cost_entry_from_value(c: &Value) -> RawCostEntry {
    let Some(obj) = c.as_object() else { return RawCostEntry::default() };
    let num = |v: Option<&Value>| v.and_then(Value::as_number).cloned();
    let cache = obj.get("cache").and_then(Value::as_object);
    RawCostEntry {
        // Consumers only test key presence (`c.get("tier").is_none()`), never the tier value.
        has_tier: obj.contains_key("tier"),
        input: num(obj.get("input")),
        output: num(obj.get("output")),
        cache_read: cache.and_then(|c| num(c.get("read"))),
        cache_write: cache.and_then(|c| num(c.get("write"))),
    }
}

fn cost_from_value(v: &Value) -> Option<RawCost> {
    match v {
        Value::Array(items) => Some(RawCost::Array(items.iter().map(cost_entry_from_value).collect())),
        Value::Object(_) => Some(RawCost::Object(cost_entry_from_value(v))),
        _ => None,
    }
}

fn input_mask_from_value(caps: &Value) -> u8 {
    let input = &caps["input"];
    let has = |kind: &str| {
        input.as_array().map_or_else(
            || input[kind].as_bool().unwrap_or(false),
            |list| list.iter().any(|v| v == kind),
        )
    };
    INPUT_KINDS
        .iter()
        .enumerate()
        .filter(|&(_, &kind)| has(kind))
        .fold(0u8, |acc, (bit, _)| acc | (1 << bit))
}

fn write_raw_provider(m: &mut ObjWriter<'_>, raw: &RawModel<'_>) -> JsonResult {
    if let Some(pid) = raw.provider_id.as_deref() {
        m.str("providerID", pid)?;
    } else if let Some(p) = raw.provider.as_deref() {
        m.str("provider", p)?;
    }
    Ok(())
}

fn write_raw_cost_entry(c: &RawCostEntry, out: &mut Vec<u8>) -> JsonResult {
    write_obj(out, |m| {
        if c.has_tier {
            m.bool("tier", true);
        }
        m.opt_number("input", c.input.as_ref())?;
        m.opt_number("output", c.output.as_ref())?;
        if c.cache_read.is_none() && c.cache_write.is_none() {
            return Ok(());
        }
        m.obj("cache", |cm| {
            cm.opt_number("read", c.cache_read.as_ref())?;
            cm.opt_number("write", c.cache_write.as_ref())
        })
    })
}

fn write_raw_limit_cost(m: &mut ObjWriter<'_>, context: Option<u64>, cost: Option<&RawCost>) -> JsonResult {
    if let Some(ctx) = context {
        m.obj("limit", |lm| lm.u64("context", ctx))?;
    }
    let Some(cost) = cost else { return Ok(()) };
    m.field("cost", |cbuf| match cost {
        RawCost::Array(items) => write_arr(cbuf, |arr| {
            items.iter().try_for_each(|item| arr.item(|buf| write_raw_cost_entry(item, buf)))
        }),
        RawCost::Object(entry) => write_raw_cost_entry(entry, cbuf),
    })
}

fn write_raw_experimental(m: &mut ObjWriter<'_>, speed: Option<&RawSpeed<'_>>, promo: Option<&RawPromotion<'_>>) -> JsonResult {
    if speed.is_none() && promo.is_none() {
        return Ok(());
    }
    m.obj("experimental", |em| {
        if let Some(sp) = speed {
            em.obj("speed", |sm| {
                sm.str("base", sp.base.as_ref())?;
                sm.str("id", sp.id.as_ref())?;
                if sp.faster { sm.bool("faster", true); }
                Ok(())
            })?;
        }
        if let Some(pr) = promo {
            em.obj("promotion", |pm| {
                pm.number("factor", &pr.factor)?;
                pm.str("until", pr.until.as_ref())
            })?;
        }
        Ok(())
    })
}

/// Writes one slimmed model entry in fixed key order, shared by `&Value` and zero-DOM encoders.
pub(crate) fn write_slim_model_item(arr: &mut ArrWriter<'_>, raw: &RawModel<'_>) -> JsonResult {
    let family = raw.family.as_deref().filter(|s| !s.is_empty());
    if !raw.enabled || raw.deprecated {
        let Some(id) = raw.id.as_deref() else { return Ok(()) };
        if raw.context.is_none() && raw.cost.is_none() && family.is_none() && raw.speed.is_none() && raw.promotion.is_none() {
            return Ok(());
        }
        return arr.item(|buf| {
            write_obj(buf, |m| {
                m.str("id", id)?;
                write_raw_provider(m, raw)?;
                m.opt_str("family", family)?;
                if !raw.enabled { m.bool("enabled", false); }
                if raw.deprecated { m.str("status", "deprecated")?; }
                write_raw_limit_cost(m, raw.context, raw.cost.as_ref())?;
                write_raw_experimental(m, raw.speed.as_ref(), raw.promotion.as_ref())
            })
        });
    }
    arr.item(|buf| {
        write_obj(buf, |m| {
            m.opt_str("id", raw.id.as_deref())?;
            write_raw_provider(m, raw)?;
            m.opt_str("name", raw.name.as_deref().filter(|s| !s.is_empty()))?;
            m.opt_str("family", family)?;
            if let Some(rel) = raw.released.as_ref().filter(|n| n.as_f64().is_some_and(|r| r != 0.0)) {
                m.obj("time", |tm| tm.number("released", rel))?;
            }
            write_raw_limit_cost(m, raw.context, raw.cost.as_ref())?;
            if raw.tools || raw.input_mask != 0 {
                m.obj("capabilities", |cm| {
                    if raw.tools { cm.bool("tools", true); }
                    if raw.input_mask == 0 { return Ok(()); }
                    cm.field("input", |ibuf| {
                        write_arr(ibuf, |ia| {
                            INPUT_KINDS
                                .iter()
                                .enumerate()
                                .filter(|&(bit, _)| (raw.input_mask & (1 << bit)) != 0)
                                .try_for_each(|(_, &kind)| ia.str(kind))
                        })
                    })
                })?;
            }
            if !raw.variants.is_empty() {
                m.field("variants", |vbuf| write_arr(vbuf, |va| raw.variants.iter().try_for_each(|s| va.str(s))))?;
            }
            write_raw_experimental(m, raw.speed.as_ref(), raw.promotion.as_ref())
        })
    })
}

fn speed_from_value(v: &Value) -> Option<RawSpeed<'_>> {
    let sp = if v["experimental"]["speed"].is_object() { &v["experimental"]["speed"] } else { &v["speed"] };
    let base = non_empty(&sp["base"])?;
    let id = non_empty(&sp["id"])?;
    Some(RawSpeed { base: Cow::Borrowed(base), id: Cow::Borrowed(id), faster: sp["faster"].as_bool().unwrap_or(false) })
}

fn promotion_from_value(v: &Value) -> Option<RawPromotion<'_>> {
    let pr = if v["experimental"]["promotion"].is_object() { &v["experimental"]["promotion"] } else { &v["promotion"] };
    let factor = pr["factor"].as_number().filter(|n| n.as_f64().is_some())?.clone();
    let until = non_empty(&pr["until"])?;
    Some(RawPromotion { factor, until: Cow::Borrowed(until) })
}

/// Keeps only the fields read by `parse_model_list`, `accumulate_limits`, `accumulate_extras`,
/// `shown_models`, `is_free`, and `inputs` in `crates/session-view/src/pickers/` (fixed key
/// order). Drops per-variant option blobs, headers, API metadata, descriptions, and unused limits.
fn write_slim_models(raw: &Value, out: &mut Vec<u8>) -> JsonResult {
    let items = raw.as_array().map_or(&[][..], Vec::as_slice);
    let mut arr = ArrWriter::start(out);
    for v in items {
        let caps = &v["capabilities"];
        let variants = v["variants"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["id"].as_str().or_else(|| x.as_str()).map(Cow::Borrowed))
            .collect();
        let raw_model = RawModel {
            enabled: v["enabled"].as_bool().unwrap_or(true),
            deprecated: v["status"].as_str() == Some("deprecated"),
            id: v["id"].as_str().map(Cow::Borrowed),
            provider_id: v["providerID"].as_str().map(Cow::Borrowed),
            provider: v["provider"].as_str().map(Cow::Borrowed),
            name: v["name"].as_str().map(Cow::Borrowed),
            family: v["family"].as_str().map(Cow::Borrowed),
            context: v["limit"]["context"].as_u64(),
            released: v["time"]["released"].as_number().cloned(),
            cost: cost_from_value(&v["cost"]),
            tools: caps["tools"].as_bool().unwrap_or(false),
            input_mask: input_mask_from_value(caps),
            variants,
            speed: speed_from_value(v),
            promotion: promotion_from_value(v),
        };
        write_slim_model_item(&mut arr, &raw_model)?;
    }
    arr.finish();
    Ok(())
}

impl crate::PickerReads {
    /// Approximate resident heap bytes held across all live process-wide interned picker JSON
    /// payloads (`0` if uninitialized or contended); reflects compressed size for payloads
    /// `>= 2048 B`.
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
