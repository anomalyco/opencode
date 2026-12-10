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
use std::sync::Arc;

use super::ModelRef;

mod metadata;
mod packed;
mod strings;
mod table;

pub use metadata::SessionMetadata;
pub use packed::{OptTimestamp, PackedTokens};
pub use strings::{InternedDir, InternedToolName, OptInternedStr, OptParentId, OptSharedStr, SharedStr};

use table::WeakInterner;

const MODEL_INTERN_CAP: usize = 256;
const AGENT_INTERN_CAP: usize = 128;
const PROJECT_INTERN_CAP: usize = 256;
const DIR_INTERN_CAP: usize = 256;
const TOOL_NAME_INTERN_CAP: usize = 256;
const PARENT_INTERN_CAP: usize = 256;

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
    metadata::prune();
    MODEL_INTERNER.prune();
    AGENT_INTERNER.prune();
    PROJECT_INTERNER.prune();
    DIR_INTERNER.prune();
    TOOL_NAME_INTERNER.prune();
    PARENT_INTERNER.prune();
}

/// Approximate heap bytes reserved by the model interner weak-slot tables.
pub fn interner_table_bytes() -> usize {
    metadata::table_bytes()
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

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<InternedStr>() == 8);
    assert!(size_of::<Option<InternedStr>>() == 8);
};
