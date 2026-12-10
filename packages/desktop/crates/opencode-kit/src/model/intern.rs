//! Bounded weak-reference interners and compact value wrappers for hot model structs.
//!
//! Keeps [`SessionMetadata`] at 8 B inline (deduplicated canonical UTF-8 JSON across parent
//! sessions and subagent children instead of `Box<serde_json::Value>` + `IndexMap`), interns
//! repeated [`ModelRef`] and agent strings across assistant steps, and provides 8 B
//! [`OptTimestamp`] (`i64::MIN` sentinel) and 24 B inline [`PackedTokens`].

use std::cmp::Ordering;
use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use serde_json::Value;

mod strings;

pub use strings::{InternedDir, InternedToolName, OptInternedStr, OptParentId, OptSharedStr, SharedStr};

use super::tool::ColdStr;
use super::{AssistantCold, ModelRef, Tokens};

const META_INTERN_CAP: usize = 256;
/// Minimum canonical JSON byte length before compressing [`InternedMeta`] via [`ColdStr`].
const META_COMPRESS_MIN_BYTES: usize = 512;
const MODEL_INTERN_CAP: usize = 256;
const AGENT_INTERN_CAP: usize = 128;
const PROJECT_INTERN_CAP: usize = 256;
const DIR_INTERN_CAP: usize = 256;
const TOOL_NAME_INTERN_CAP: usize = 256;
const PARENT_INTERN_CAP: usize = 256;
// Matches serde_json's default recursion limit.
const CANONICAL_MAX_DEPTH: usize = 128;

struct WeakSlot<T> {
    hash: u64,
    weak: Weak<T>,
}

struct InternTable<T> {
    slots: Vec<WeakSlot<T>>,
    next_evict: usize,
}

impl<T> InternTable<T> {
    const fn new() -> Self {
        Self { slots: Vec::new(), next_evict: 0 }
    }
}

struct WeakInterner<T, const CAP: usize> {
    table: Mutex<InternTable<T>>,
}

impl<T, const CAP: usize> WeakInterner<T, CAP> {
    const fn new() -> Self {
        Self { table: Mutex::new(InternTable::new()) }
    }

    fn get_or_insert<V>(
        &self,
        hash: u64,
        value: V,
        matches: impl Fn(&T, &V) -> bool,
        make: impl FnOnce(V) -> T,
    ) -> Arc<T> {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut first_dead: Option<usize> = None;
        for (i, slot) in table.slots.iter().enumerate() {
            if slot.hash == hash {
                if let Some(arc) = slot.weak.upgrade() {
                    if matches(&arc, &value) {
                        return arc;
                    }
                } else if first_dead.is_none() {
                    first_dead = Some(i);
                }
            } else if first_dead.is_none() && slot.weak.strong_count() == 0 {
                first_dead = Some(i);
            }
        }
        let arc = Arc::new(make(value));
        Self::store_slot(&mut table, first_dead, WeakSlot { hash, weak: Arc::downgrade(&arc) });
        arc
    }

    fn store_slot(table: &mut InternTable<T>, first_dead: Option<usize>, entry: WeakSlot<T>) {
        if let Some(i) = first_dead {
            table.slots[i] = entry;
        } else if table.slots.len() < CAP {
            table.slots.push(entry);
        } else {
            table.slots.retain(|s| s.weak.strong_count() > 0);
            if table.slots.len() < CAP {
                table.slots.push(entry);
            } else if CAP > 0 {
                let idx = table.next_evict % CAP;
                table.slots[idx] = entry;
                table.next_evict = (idx + 1) % CAP;
            }
        }
    }

    /// Collects live candidates sharing `hash` under the lock without running comparisons
    /// (zero heap allocation on the common 0- or 1-candidate case).
    fn candidates(&self, hash: u64) -> (Option<Arc<T>>, Vec<Arc<T>>) {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut first: Option<Arc<T>> = None;
        let mut extra: Vec<Arc<T>> = Vec::new();
        for slot in &table.slots {
            if slot.hash == hash
                && let Some(arc) = slot.weak.upgrade()
            {
                if first.is_none() {
                    first = Some(arc);
                } else {
                    extra.push(arc);
                }
            }
        }
        (first, extra)
    }

    /// Inserts a pre-built `Arc<T>`, returning an already-interned match when `matches` succeeds
    /// under the lock (caller guarantees `matches` never compresses or decompresses).
    fn insert_premade(
        &self,
        hash: u64,
        arc: Arc<T>,
        matches: impl Fn(&T, &T) -> bool,
    ) -> Arc<T> {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let mut first_dead: Option<usize> = None;
        for (i, slot) in table.slots.iter().enumerate() {
            if slot.hash == hash {
                if let Some(existing) = slot.weak.upgrade() {
                    if matches(&existing, &arc) {
                        return existing;
                    }
                } else if first_dead.is_none() {
                    first_dead = Some(i);
                }
            } else if first_dead.is_none() && slot.weak.strong_count() == 0 {
                first_dead = Some(i);
            }
        }
        Self::store_slot(&mut table, first_dead, WeakSlot { hash, weak: Arc::downgrade(&arc) });
        arc
    }

    fn prune(&self) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.slots.retain(|s| s.weak.strong_count() > 0);
        if table.slots.capacity() > table.slots.len().saturating_mul(2).saturating_add(16) {
            table.slots.shrink_to_fit();
        }
        table.next_evict = if table.slots.is_empty() { 0 } else { table.next_evict % table.slots.len() };
    }

    fn table_bytes(&self) -> usize {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        table.slots.capacity().saturating_mul(size_of::<WeakSlot<T>>())
    }
}

static META_INTERNER: WeakInterner<InternedMeta, META_INTERN_CAP> = WeakInterner::new();
static MODEL_INTERNER: WeakInterner<ModelRef, MODEL_INTERN_CAP> = WeakInterner::new();
static AGENT_INTERNER: WeakInterner<Box<str>, AGENT_INTERN_CAP> = WeakInterner::new();
static PROJECT_INTERNER: WeakInterner<Box<str>, PROJECT_INTERN_CAP> = WeakInterner::new();
static DIR_INTERNER: WeakInterner<String, DIR_INTERN_CAP> = WeakInterner::new();
static TOOL_NAME_INTERNER: WeakInterner<Box<str>, TOOL_NAME_INTERN_CAP> = WeakInterner::new();
static PARENT_INTERNER: WeakInterner<Box<str>, PARENT_INTERN_CAP> = WeakInterner::new();

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn hash_model(m: &ModelRef) -> u64 {
    let mut h = DefaultHasher::new();
    m.hash(&mut h);
    h.finish()
}

/// Returns a shared [`Arc<ModelRef>`], deduplicating identical `(provider, id, variant)` triples
/// through a bounded weak table (`<= 256` slots).
pub fn intern_model(model: ModelRef) -> Arc<ModelRef> {
    let hash = hash_model(&model);
    MODEL_INTERNER.get_or_insert(hash, model, |existing, m| existing == m, |m| m)
}

/// Interns `model` when non-empty, returning `None` for `ModelRef::default()`.
pub fn intern_model_opt(model: ModelRef) -> Option<Arc<ModelRef>> {
    (!model.is_empty()).then(|| intern_model(model))
}

/// Returns a thin (`8 B`) shared agent string interned through a bounded weak table (`<= 128` slots).
pub fn intern_agent(agent: &str) -> InternedStr {
    let hash = hash_str(agent);
    InternedStr(AGENT_INTERNER.get_or_insert(hash, agent, |existing, a| &**existing == *a, Box::from))
}

/// Interns an optional agent name through `AGENT_INTERNER`, storing `""` as `None` (zero heap).
pub fn intern_agent_opt(agent: &str) -> OptInternedStr {
    if agent.is_empty() {
        OptInternedStr::EMPTY
    } else {
        OptInternedStr::from_interned(intern_agent(agent))
    }
}

/// Interns an optional project ID through `PROJECT_INTERNER` (`<= 256` slots), storing `""` as `None`.
pub fn intern_project(project: &str) -> OptInternedStr {
    if project.is_empty() {
        return OptInternedStr::EMPTY;
    }
    let hash = hash_str(project);
    let arc = PROJECT_INTERNER.get_or_insert(hash, project, |existing, p| &**existing == *p, Box::from);
    OptInternedStr::from_interned(InternedStr(arc))
}

/// Interns an optional session directory through `DIR_INTERNER` (`<= 256` slots), storing `""` as `None`.
pub fn intern_directory(dir: &str) -> InternedDir {
    if dir.is_empty() {
        return InternedDir::EMPTY;
    }
    let hash = hash_str(dir);
    let arc = DIR_INTERNER.get_or_insert(
        hash,
        dir,
        |existing, d| existing.as_str() == *d,
        |d| {
            let mut owned = String::with_capacity(d.len());
            owned.push_str(d);
            owned
        },
    );
    InternedDir::from_arc(arc)
}

/// Interns a tool call name through `TOOL_NAME_INTERNER` (`<= 256` slots), storing `""` as `None`.
pub fn intern_tool_name(name: &str) -> InternedToolName {
    if name.is_empty() {
        return InternedToolName::EMPTY;
    }
    let hash = hash_str(name);
    let arc = TOOL_NAME_INTERNER.get_or_insert(hash, name, |existing, t| &**existing == *t, Box::from);
    InternedToolName::from_interned(InternedStr(arc))
}

/// Interns an optional parent session ID through `PARENT_INTERNER` (`<= 256` slots), storing `""` as `None`.
pub fn intern_parent(parent: &str) -> OptParentId {
    if parent.is_empty() {
        return OptParentId::NONE;
    }
    let hash = hash_str(parent);
    let arc = PARENT_INTERNER.get_or_insert(hash, parent, |existing, p| &**existing == *p, Box::from);
    OptParentId::from_interned(InternedStr(arc))
}

/// Interns an optional parent session ID through `PARENT_INTERNER`, mapping `None` and `Some("")` to `OptParentId::NONE`.
pub fn intern_parent_opt(parent: Option<&str>) -> OptParentId {
    parent.map_or(OptParentId::NONE, intern_parent)
}

/// Sweeps dead weak slots from all model interners and trims excess slot-table slack.
pub fn prune_interners() {
    META_INTERNER.prune();
    MODEL_INTERNER.prune();
    AGENT_INTERNER.prune();
    PROJECT_INTERNER.prune();
    DIR_INTERNER.prune();
    TOOL_NAME_INTERNER.prune();
    PARENT_INTERNER.prune();
}

/// Approximate heap bytes reserved by the model interner weak-slot tables.
pub fn interner_table_bytes() -> usize {
    META_INTERNER
        .table_bytes()
        .saturating_add(MODEL_INTERNER.table_bytes())
        .saturating_add(AGENT_INTERNER.table_bytes())
        .saturating_add(PROJECT_INTERNER.table_bytes())
        .saturating_add(DIR_INTERNER.table_bytes())
        .saturating_add(TOOL_NAME_INTERNER.table_bytes())
        .saturating_add(PARENT_INTERNER.table_bytes())
}

/// Thin (`8 B`) interned UTF-8 string backed by `Arc<Box<str>>`.
///
/// Half the inline width of `Option<Arc<str>>` (`8 B` vs `16 B` on 64-bit targets) via `Arc`'s
/// `NonNull` niche.
#[derive(Clone, Debug, Eq)]
pub struct InternedStr(Arc<Box<str>>);

impl InternedStr {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Heap bytes owned by this interned string, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        if seen.insert(Arc::as_ptr(&self.0) as usize) {
            size_of::<Box<str>>().saturating_add(self.0.len())
        } else {
            0
        }
    }
}

impl PartialEq for InternedStr {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

impl PartialOrd for InternedStr {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for InternedStr {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for InternedStr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl fmt::Display for InternedStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq<str> for InternedStr {
    fn eq(&self, other: &str) -> bool {
        &**self.0 == other
    }
}

impl PartialEq<&str> for InternedStr {
    fn eq(&self, other: &&str) -> bool {
        &**self.0 == *other
    }
}

impl Deref for InternedStr {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for InternedStr {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for InternedStr {
    fn from(s: &str) -> Self {
        intern_agent(s)
    }
}

impl From<String> for InternedStr {
    fn from(s: String) -> Self {
        intern_agent(&s)
    }
}

#[derive(Debug)]
struct InternedMeta {
    hash: u64,
    body: ColdStr,
}

/// Interned optional JSON metadata for [`super::SessionInfo`].
///
/// Normalizes `Value::Null` and empty objects (`{}`) to `None` and stores canonical compact UTF-8
/// JSON inside `Option<Arc<InternedMeta>>` (`8 B` thin pointer inline), compressing payloads
/// `>= 512 B` via [`ColdStr`] (`zstd -1` native / `flate2` `wasm32`), avoiding `serde_json`'s
/// `72 B` `Value` + `IndexMap` allocation and sharing identical metadata across parent sessions
/// and all copied subagent children.
#[derive(Clone, Debug, Default)]
pub struct SessionMetadata(Option<Arc<InternedMeta>>);

impl SessionMetadata {
    pub const EMPTY: Self = Self(None);

    /// Wraps `value`, storing `None` for `Value::Null` and empty objects (`{}`).
    pub fn from_value(value: Value) -> Self {
        Self::from_ref(&value)
    }

    /// Interns `value` as compact canonical JSON only when it is neither `Value::Null` nor `{}`.
    pub fn from_ref(value: &Value) -> Self {
        if Self::is_empty_value(value) {
            return Self(None);
        }
        let Some(json) = serialize_canonical(value) else {
            return Self(None);
        };
        Self::intern_canonical(&json)
    }

    /// Interns a lone-surrogate-sanitized raw JSON slice (from streaming wire decoding) without
    /// constructing an intermediate `Value` when it is `null` or `{}`, propagating parse errors
    /// (such as out-of-range numbers) to match `Value` decoding.
    pub(crate) fn try_from_raw_json(raw: &str) -> Result<Self, serde_json::Error> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "null" {
            return Ok(Self(None));
        }
        if let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
            && inner.trim().is_empty()
        {
            return Ok(Self(None));
        }
        let value = serde_json::from_str::<Value>(trimmed)?;
        Ok(Self::from_ref(&value))
    }

    fn intern_canonical(json: &str) -> Self {
        let hash = hash_str(json);
        // Check live candidates outside `META_INTERNER` so compressed entries never decompress
        // while holding the interner mutex.
        let (first, extra) = META_INTERNER.candidates(hash);
        let matches_json = |m: &InternedMeta| -> bool {
            m.hash == hash && m.body.raw_len() == json.len() && &*m.body.as_cow() == json
        };
        if let Some(arc) = first {
            if matches_json(&arc) {
                return Self(Some(arc));
            }
            for cand in extra {
                if matches_json(&cand) {
                    return Self(Some(cand));
                }
            }
        }
        // Compress outside the interner mutex before inserting.
        let body = ColdStr::from_str_min_len(json, META_COMPRESS_MIN_BYTES);
        let new_arc = Arc::new(InternedMeta { hash, body });
        let arc = META_INTERNER.insert_premade(hash, new_arc, |existing, candidate| {
            existing.hash == candidate.hash
                && existing.body.raw_len() == candidate.body.raw_len()
                && existing.body.eq_encoded(&candidate.body)
        });
        Self(Some(arc))
    }

    fn is_empty_value(value: &Value) -> bool {
        matches!(value, Value::Null) || value.as_object().is_some_and(serde_json::Map::is_empty)
    }

    /// Materializes an owned `Value` (`Value::Null` when absent).
    pub fn to_value(&self) -> Value {
        self.0
            .as_deref()
            .and_then(|m| serde_json::from_str(&m.body.as_cow()).ok())
            .unwrap_or(Value::Null)
    }

    /// True when no metadata is stored (`Null` or empty `{}`).
    pub const fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Heap bytes owned by this metadata entry, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        let Some(m) = &self.0 else {
            return 0;
        };
        if seen.insert(Arc::as_ptr(m).addr()) {
            size_of::<InternedMeta>().saturating_add(m.body.resident_bytes_dedup(seen))
        } else {
            0
        }
    }
}

impl PartialEq for SessionMetadata {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                Arc::ptr_eq(a, b)
                    || (a.hash == b.hash
                        && a.body.raw_len() == b.body.raw_len()
                        && a.body == b.body)
            }
            _ => false,
        }
    }
}

impl Eq for SessionMetadata {}

impl Hash for SessionMetadata {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.as_deref().map(|m| (m.body.raw_len(), m.hash)).hash(state);
    }
}

fn is_neg_zero(n: &serde_json::Number) -> bool {
    n.is_f64() && n.as_f64().is_some_and(|f| f == 0.0 && f.is_sign_negative())
}

fn is_canonical_order(v: &Value, depth: usize) -> bool {
    if depth >= CANONICAL_MAX_DEPTH {
        return true;
    }
    match v {
        Value::Array(items) => items.iter().all(|item| is_canonical_order(item, depth + 1)),
        Value::Object(map) => {
            let mut prev: Option<&str> = None;
            for (k, val) in map {
                if let Some(p) = prev
                    && p > k.as_str()
                {
                    return false;
                }
                if !is_canonical_order(val, depth + 1) {
                    return false;
                }
                prev = Some(k.as_str());
            }
            true
        }
        Value::Number(n) => !is_neg_zero(n),
        Value::Null | Value::Bool(_) | Value::String(_) => true,
    }
}

fn write_canonical(v: &Value, out: &mut Vec<u8>, depth: usize) -> serde_json::Result<()> {
    if depth >= CANONICAL_MAX_DEPTH {
        return serde_json::to_writer(out, v);
    }
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => {
            if is_neg_zero(n) {
                out.extend_from_slice(b"0.0");
            } else {
                serde_json::to_writer(&mut *out, n)?;
            }
        }
        Value::String(s) => serde_json::to_writer(&mut *out, s)?,
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(item, out, depth + 1)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            out.push(b'{');
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, val)| (k.as_str(), val)).collect();
            entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
            for (i, (k, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k)?;
                out.push(b':');
                write_canonical(val, out, depth + 1)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn serialize_canonical(v: &Value) -> Option<String> {
    if is_canonical_order(v, 0) {
        return serde_json::to_string(v).ok();
    }
    let mut out = Vec::with_capacity(128);
    write_canonical(v, &mut out, 0).ok()?;
    String::from_utf8(out).ok()
}

/// Compact optional epoch-millisecond timestamp (`8 B` via `i64::MIN` sentinel).
///
/// `NONE` (`i64::MIN`) orders strictly below every `Some(ms)`, matching `Option<i64>::cmp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct OptTimestamp(i64);

impl OptTimestamp {
    pub const NONE: Self = Self(i64::MIN);

    #[inline]
    pub const fn some(ms: i64) -> Self {
        Self(if ms == i64::MIN { i64::MIN + 1 } else { ms })
    }

    #[inline]
    pub const fn from_option(v: Option<i64>) -> Self {
        match v {
            Some(ms) => Self::some(ms),
            None => Self::NONE,
        }
    }

    #[inline]
    pub const fn get(self) -> Option<i64> {
        if self.0 == i64::MIN { None } else { Some(self.0) }
    }

    #[inline]
    pub const fn is_none(self) -> bool {
        self.0 == i64::MIN
    }

    #[inline]
    pub const fn is_some(self) -> bool {
        self.0 != i64::MIN
    }

    #[inline]
    pub const fn unwrap_or(self, default: i64) -> i64 {
        if self.0 == i64::MIN { default } else { self.0 }
    }

    #[inline]
    pub fn is_some_and(self, f: impl FnOnce(i64) -> bool) -> bool {
        self.get().is_some_and(f)
    }

    #[inline]
    pub fn is_none_or(self, f: impl FnOnce(i64) -> bool) -> bool {
        self.get().is_none_or(f)
    }

    #[inline]
    pub fn or(self, other: Option<i64>) -> Option<i64> {
        self.get().or(other)
    }

    #[inline]
    pub fn filter(self, f: impl FnOnce(&i64) -> bool) -> Option<i64> {
        self.get().filter(f)
    }
}

impl Default for OptTimestamp {
    #[inline]
    fn default() -> Self {
        Self::NONE
    }
}

impl From<Option<i64>> for OptTimestamp {
    #[inline]
    fn from(v: Option<i64>) -> Self {
        Self::from_option(v)
    }
}

impl From<OptTimestamp> for Option<i64> {
    #[inline]
    fn from(v: OptTimestamp) -> Self {
        v.get()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum TokensState {
    #[default]
    Empty = 0,
    Inline = 1,
    Overflow = 2,
}

/// Inline 32-bit step token counters (`24 B` vs `48 B` for `Option<Tokens>`).
///
/// Any counter exceeding `u32::MAX` spills losslessly to [`AssistantCold::tokens_overflow`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedTokens {
    input: u32,
    output: u32,
    cache_read: u32,
    cache_write: u32,
    reasoning: u32,
    state: TokensState,
}

impl PackedTokens {
    #[inline]
    pub const fn is_some(self) -> bool {
        !matches!(self.state, TokensState::Empty)
    }

    #[inline]
    pub(super) fn get(self, cold: Option<&AssistantCold>) -> Option<Tokens> {
        match self.state {
            TokensState::Empty => None,
            TokensState::Inline => Some(Tokens {
                input: u64::from(self.input),
                output: u64::from(self.output),
                cache_read: u64::from(self.cache_read),
                cache_write: u64::from(self.cache_write),
                reasoning: u64::from(self.reasoning),
            }),
            TokensState::Overflow => cold.and_then(|c| c.tokens_overflow),
        }
    }

    #[inline]
    pub(super) fn try_inline(t: Tokens) -> Option<Self> {
        Some(Self {
            input: u32::try_from(t.input).ok()?,
            output: u32::try_from(t.output).ok()?,
            cache_read: u32::try_from(t.cache_read).ok()?,
            cache_write: u32::try_from(t.cache_write).ok()?,
            reasoning: u32::try_from(t.reasoning).ok()?,
            state: TokensState::Inline,
        })
    }

    #[inline]
    pub(super) const fn overflow() -> Self {
        Self { input: 0, output: 0, cache_read: 0, cache_write: 0, reasoning: 0, state: TokensState::Overflow }
    }

    pub(super) fn pack_with_cold(tokens: Option<Tokens>, cold: &mut AssistantCold) -> Self {
        match tokens {
            None => {
                cold.tokens_overflow = None;
                Self::default()
            }
            Some(t) => match Self::try_inline(t) {
                Some(packed) => {
                    cold.tokens_overflow = None;
                    packed
                }
                None => {
                    cold.tokens_overflow = Some(t);
                    Self::overflow()
                }
            },
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<InternedMeta>() <= 32);
    assert!(size_of::<InternedStr>() == 8);
    assert!(size_of::<Option<InternedStr>>() == 8);
    assert!(size_of::<OptTimestamp>() == 8);
    assert!(size_of::<PackedTokens>() == 24);
};
