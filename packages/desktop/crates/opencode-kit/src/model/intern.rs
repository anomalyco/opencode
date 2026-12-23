//! O(1) weak-reference interners and compact value wrappers for hot model structs.
//!
//! Interns repeated [`ModelRef`], agent, project, directory, tool-name, and parent-ID strings
//! across sessions and assistant steps, and provides 6 B [`OptTimestamp`] (48-bit epoch ms)
//! and 24 B inline [`PackedTokens`].

use std::cmp::Ordering;
use std::collections::HashSet;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use super::ModelRef;

mod packed;
mod strings;
mod table;
pub use packed::{OptTimestamp, PackedTokens};
pub use strings::{InternedDir, InternedToolName, OptInternedStr, OptParentId, OptSharedStr, SharedStr};

use table::WeakInterner;

static MODEL_INTERNER: WeakInterner<ModelRef> = WeakInterner::new();
static AGENT_INTERNER: WeakInterner<Box<str>> = WeakInterner::new();
static PROJECT_INTERNER: WeakInterner<Box<str>> = WeakInterner::new();
static DIR_INTERNER: WeakInterner<Box<str>> = WeakInterner::new();
static TOOL_NAME_INTERNER: WeakInterner<Box<str>> = WeakInterner::new();
static PARENT_INTERNER: WeakInterner<Box<str>> = WeakInterner::new();

/// Per-process seeded SipHash-1-3 state shared across the weak interners.
/// Computed once outside each interner's mutex; [`WeakInterner`] keys its map with an identity
/// `u64` hasher so wire strings are SipHashed once instead of twice while retaining HashDoS
/// protection.
static HASH_STATE: OnceLock<RandomState> = OnceLock::new();

fn hash_str(s: &str) -> u64 {
    HASH_STATE.get_or_init(RandomState::new).hash_one(s)
}

fn hash_model_parts(id: &str, provider: &str, variant: &str) -> u64 {
    HASH_STATE
        .get_or_init(RandomState::new)
        .hash_one((id, provider, variant))
}

fn hash_model(m: &ModelRef) -> u64 {
    hash_model_parts(&m.id, &m.provider, &m.variant)
}

/// Returns a shared [`Arc<ModelRef>`], deduplicating identical `(provider, id, variant)` triples
/// through an O(1) weak table.
pub fn intern_model(model: ModelRef) -> Arc<ModelRef> {
    let hash = hash_model(&model);
    MODEL_INTERNER.get_or_insert(hash, model, |existing, m| existing == m, |m| m)
}

/// Interns `model` when non-empty, returning `None` for `ModelRef::default()`.
pub fn intern_model_opt(model: ModelRef) -> Option<Arc<ModelRef>> {
    (!model.is_empty()).then(|| intern_model(model))
}

/// Interns a borrowed `(id, provider, variant)` triple when non-empty, avoiding temporary
/// `String` allocations on cache hits during streaming session-list decoding.
pub(crate) fn intern_model_parts_opt(
    id: &str,
    provider: &str,
    variant: &str,
) -> Option<Arc<ModelRef>> {
    if id.is_empty() && provider.is_empty() && variant.is_empty() {
        return None;
    }
    let hash = hash_model_parts(id, provider, variant);
    Some(MODEL_INTERNER.get_or_insert(
        hash,
        (id, provider, variant),
        |existing, &(id, provider, variant)| {
            existing.id == id && existing.provider == provider && existing.variant == variant
        },
        |(id, provider, variant)| ModelRef {
            id: id.to_owned(),
            provider: provider.to_owned(),
            variant: variant.to_owned(),
        },
    ))
}

/// Returns a thin (`8 B`) shared agent string interned through an O(1) weak table.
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

/// Interns an optional project ID through `PROJECT_INTERNER`, storing `""` as `None`.
pub fn intern_project(project: &str) -> OptInternedStr {
    if project.is_empty() {
        return OptInternedStr::EMPTY;
    }
    let hash = hash_str(project);
    let arc = PROJECT_INTERNER.get_or_insert(hash, project, |existing, p| &**existing == *p, Box::from);
    OptInternedStr::from_interned(InternedStr(arc))
}

/// Interns an optional session directory through `DIR_INTERNER`, storing `""` as `None`.
pub fn intern_directory(dir: &str) -> InternedDir {
    if dir.is_empty() {
        return InternedDir::EMPTY;
    }
    let hash = hash_str(dir);
    let arc = DIR_INTERNER.get_or_insert(hash, dir, |existing, d| &**existing == *d, Box::from);
    InternedDir::from_interned(InternedStr(arc))
}

/// Interns a tool call name through `TOOL_NAME_INTERNER`, storing `""` as `None`.
pub fn intern_tool_name(name: &str) -> InternedToolName {
    if name.is_empty() {
        return InternedToolName::EMPTY;
    }
    let hash = hash_str(name);
    let arc = TOOL_NAME_INTERNER.get_or_insert(hash, name, |existing, t| &**existing == *t, Box::from);
    InternedToolName::from_interned(InternedStr(arc))
}

/// Interns an optional parent session ID through `PARENT_INTERNER`, storing `""` as `None`.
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
    MODEL_INTERNER.prune();
    AGENT_INTERNER.prune();
    PROJECT_INTERNER.prune();
    DIR_INTERNER.prune();
    TOOL_NAME_INTERNER.prune();
    PARENT_INTERNER.prune();
}

/// Approximate heap bytes reserved by the model interner weak-slot tables.
pub fn interner_table_bytes() -> usize {
    MODEL_INTERNER
        .table_bytes()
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
            strings::ARC_INNER_HEADER_BYTES
                .saturating_add(size_of::<Box<str>>())
                .saturating_add(self.0.len())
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

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<InternedStr>() == 8);
    assert!(size_of::<Option<InternedStr>>() == 8);
};
