//! Index the execute calls whose code can be viewed in a session.

use std::cell::RefCell;

use opencode_kit::model::ToolStatus;

use crate::TimelineHost;
use crate::tools::details::assistant_parts;

/// Sessions whose viewable `execute` call-id index stays warm (matches `projection::KEPT` on
/// native desktop).
#[cfg(not(target_arch = "wasm32"))]
const VIEWABLE_KEPT: usize = 32;
#[cfg(target_arch = "wasm32")]
const VIEWABLE_KEPT: usize = 4;
/// Total retained heap byte ceiling for `VIEWABLE` (`2 MiB`), including the backing `entries`
/// vector, session string capacities, full hash-table bucket/control allocations, and boxed
/// call-id strings. Single entries above this cap are kept only transiently for the active pass.
const VIEWABLE_MAX_BYTES: usize = 2 << 20;

/// `(source, session)`, transcript version, viewable `execute` call ids (frozen `Box<str>` ids
/// in an `FxHashSet`; call ids come from the app's own server), and per-entry heap byte count.
struct ViewableEntry {
    source: u64,
    session: String,
    version: u64,
    ids: rustc_hash::FxHashSet<Box<str>>,
    bytes: usize,
}

struct ViewableCache {
    entries: Vec<ViewableEntry>,
    total_bytes: usize,
}

impl ViewableCache {
    const fn new() -> Self {
        Self { entries: Vec::new(), total_bytes: 0 }
    }

    /// Exact retained heap bytes reported by [`viewable_cache_bytes`] and enforced against
    /// [`VIEWABLE_MAX_BYTES`]: backing `entries` vector allocation plus all per-entry heap bytes.
    fn retained_bytes(&self) -> usize {
        self.entries
            .capacity()
            .saturating_mul(std::mem::size_of::<ViewableEntry>())
            .saturating_add(self.total_bytes)
    }

    fn projected_bytes_after_push(&self, next_entry_bytes: usize) -> usize {
        let next_cap = if self.entries.len() < self.entries.capacity() {
            self.entries.capacity()
        } else {
            self.entries.capacity().saturating_mul(2).max(4)
        };
        next_cap
            .saturating_mul(std::mem::size_of::<ViewableEntry>())
            .saturating_add(self.total_bytes)
            .saturating_add(next_entry_bytes)
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_bytes = 0;
    }

    fn remove_at(&mut self, pos: usize) {
        let removed = self.entries.remove(pos);
        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
    }

    fn retain_matching(&mut self, mut keep: impl FnMut(&mut ViewableEntry) -> bool) {
        let mut total = 0usize;
        self.entries.retain_mut(|entry| {
            if keep(entry) {
                total = total.saturating_add(entry.bytes);
                true
            } else {
                false
            }
        });
        self.total_bytes = total;
    }

    fn trim_to_budget(&mut self, max_entries: usize, max_bytes: usize) {
        while (self.entries.len() > max_entries || self.retained_bytes() > max_bytes)
            && !self.entries.is_empty()
        {
            self.remove_at(0);
            if self.entries.is_empty() {
                self.entries.shrink_to_fit();
            }
        }
        if self.entries.is_empty() {
            self.entries.shrink_to_fit();
        }
    }
}

/// Non-persistent single-pass cache for an oversized (`> 2 MiB`) transcript so per-tool loops
/// stay O(N) during a render pass and retain 0 B in persistent TLS once the pass exits.
struct TransientViewable {
    source: u64,
    session: String,
    version: u64,
    ids: rustc_hash::FxHashSet<Box<str>>,
}

/// Scoped guard enabling single-pass reuse of oversized uncached `VIEWABLE` sets; dropping the
/// outermost guard releases the transient set immediately.
#[must_use]
pub(crate) struct ViewablePass;

impl Drop for ViewablePass {
    fn drop(&mut self) {
        TRANSIENT.with_borrow_mut(|(depth, slot)| {
            *depth = depth.saturating_sub(1);
            if *depth == 0 {
                *slot = None;
            }
        });
    }
}

pub(crate) fn enter_viewable_pass() -> ViewablePass {
    TRANSIENT.with_borrow_mut(|(depth, _)| *depth += 1);
    ViewablePass
}

fn entry_bytes(session_cap: usize, ids: &rustc_hash::FxHashSet<Box<str>>) -> usize {
    // `hashbrown` allocates power-of-two buckets (max load factor 7/8): account for full backing
    // table buckets plus control bytes and boxed call-id strings.
    let buckets = if ids.capacity() == 0 {
        0
    } else {
        ids.capacity()
            .saturating_mul(8)
            .div_ceil(7)
            .max(4)
            .checked_next_power_of_two()
            .unwrap_or(usize::MAX)
    };
    let set_bytes = buckets
        .saturating_mul(std::mem::size_of::<Box<str>>() + 1)
        .saturating_add(ids.iter().fold(0usize, |a, s| a.saturating_add(s.len())));
    session_cap.saturating_add(set_bytes)
}

thread_local! {
    static VIEWABLE: RefCell<ViewableCache> = const { RefCell::new(ViewableCache::new()) };
    static VIEWABLE_REST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TRANSIENT: RefCell<(usize, Option<TransientViewable>)> = const { RefCell::new((0, None)) };
}

fn is_viewable_execute(part: &opencode_kit::model::Part) -> Option<&str> {
    match part {
        opencode_kit::model::Part::Tool(t)
            if t.name == "execute" && t.status != ToolStatus::Pending && t.payload.summary().input.has_code =>
        {
            Some(&t.id)
        }
        _ => None,
    }
}

pub(in crate::tools) fn viewable_rest_trim(keep_sessions: Option<&[&str]>) {
    VIEWABLE.with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return };
        match keep_sessions {
            Some([]) => {
                c.clear();
                return;
            }
            Some(ids) => {
                c.retain_matching(|entry| {
                    let keep = ids.contains(&entry.session.as_str());
                    if keep && entry.ids.capacity() > entry.ids.len().max(16).saturating_mul(2) {
                        entry.ids.shrink_to(entry.ids.len());
                        entry.bytes = entry_bytes(entry.session.capacity(), &entry.ids);
                    }
                    keep
                });
                c.entries.shrink_to_fit();
                c.trim_to_budget(VIEWABLE_KEPT, VIEWABLE_MAX_BYTES);
            }
            None => {
                c.trim_to_budget(VIEWABLE_KEPT, VIEWABLE_MAX_BYTES);
            }
        }
        c.entries.shrink_to_fit();
    });
}

pub(in crate::tools) fn forget_viewable_sessions(ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    VIEWABLE.with(|cell| {
        let Ok(mut c) = cell.try_borrow_mut() else { return };
        let before = c.entries.len();
        c.retain_matching(|entry| !ids.iter().any(|id| id == &entry.session));
        if c.entries.len() < before {
            c.entries.shrink_to_fit();
        }
    });
}

pub(in crate::tools) fn viewable_cache_bytes() -> usize {
    VIEWABLE.with(|cell| cell.try_borrow().map_or(0, |c| c.retained_bytes()))
}

#[inline(never)]
fn ensure_viewable_rest_hook() {
    VIEWABLE_REST.with(|d| {
        if !d.get() {
            d.set(true);
            rune::register_thread_rest_hook(|| viewable_rest_trim(None));
        }
    });
}

#[inline(never)]
fn has_viewable_execute(t: &opencode_kit::model::Transcript, id: &str) -> bool {
    assistant_parts(t).any(|p| is_viewable_execute(p) == Some(id))
}

#[inline(never)]
fn collect_viewable_execute(t: &opencode_kit::model::Transcript) -> rustc_hash::FxHashSet<Box<str>> {
    assistant_parts(t).filter_map(is_viewable_execute).map(Box::<str>::from).collect()
}

/// Whether parent `execute` call `id` has finished streaming non-empty code (`canViewExecuteCode`,
/// `packages/session-ui/src/timeline-next/tools/script.tsx:52-56`, `opencode#67515`).
/// Indexed once per `(source_id, session, transcript_version)` so groups with dozens of flattened
/// Code Mode calls pay `O(1)` per lookup instead of `O(calls × messages)`.
#[inline]
pub(in crate::tools) fn can_view_code<S: TimelineHost>(s: &S, session: &str, id: &str) -> bool {
    ensure_viewable_rest_hook();
    let source = s.transcript_source_id();
    let Some(ver) = s.transcript_version(session).filter(|_| source != 0) else {
        return s.with_transcript(session, |t| has_viewable_execute(t, id)).unwrap_or(false);
    };
    can_view_code_cached(source, ver, session, id, &mut || s.with_transcript(session, collect_viewable_execute))
}

#[inline(never)]
fn can_view_code_cached(
    source: u64,
    ver: u64,
    session: &str,
    id: &str,
    load: &mut dyn FnMut() -> Option<rustc_hash::FxHashSet<Box<str>>>,
) -> bool {
    const KEPT: usize = VIEWABLE_KEPT;
    if let Some(hit) = TRANSIENT.with_borrow(|(depth, slot)| {
        if *depth == 0 {
            return None;
        }
        slot.as_ref()
            .filter(|t| t.source == source && t.version == ver && t.session == session)
            .map(|t| t.ids.contains(id))
    }) {
        return hit;
    }
    if let Some(hit) = VIEWABLE.with_borrow_mut(|cache| {
        let pos = cache.entries.iter().position(|e| e.source == source && e.session == session)?;
        if cache.entries[pos].version == ver {
            let hit = cache.entries[pos].ids.contains(id);
            // Most recent last: one in-place rotation instead of a `remove` + `push` pair.
            cache.entries[pos..].rotate_left(1);
            return Some(hit);
        }
        cache.remove_at(pos);
        None
    }) {
        return hit;
    }
    let Some(ids) = load() else {
        return false;
    };
    let hit = ids.contains(id);
    let session_owned = session.to_owned();
    let bytes = entry_bytes(session_owned.capacity(), &ids);
    let mut pending = Some((session_owned, ids));
    if std::mem::size_of::<ViewableEntry>().saturating_add(bytes) <= VIEWABLE_MAX_BYTES {
        VIEWABLE.with_borrow_mut(|cache| {
            cache.retain_matching(|e| !(e.source == source && e.session == session));
            while (cache.entries.len() >= KEPT || cache.projected_bytes_after_push(bytes) > VIEWABLE_MAX_BYTES)
                && !cache.entries.is_empty()
            {
                cache.remove_at(0);
                if cache.entries.is_empty() {
                    cache.entries.shrink_to_fit();
                }
            }
            if cache.entries.is_empty() && cache.projected_bytes_after_push(bytes) > VIEWABLE_MAX_BYTES {
                cache.entries.reserve_exact(1);
            }
            if cache.entries.len() < KEPT
                && cache.projected_bytes_after_push(bytes) <= VIEWABLE_MAX_BYTES
                && let Some((session_owned, ids)) = pending.take()
            {
                cache.total_bytes = cache.total_bytes.saturating_add(bytes);
                cache.entries.push(ViewableEntry {
                    source,
                    session: session_owned,
                    version: ver,
                    ids,
                    bytes,
                });
            } else if cache.entries.is_empty() {
                cache.entries.shrink_to_fit();
            }
        });
    }
    if let Some((session_owned, ids)) = pending {
        TRANSIENT.with_borrow_mut(|(depth, slot)| {
            if *depth > 0 {
                *slot = Some(TransientViewable {
                    source,
                    session: session_owned,
                    version: ver,
                    ids,
                });
            }
        });
    }
    hit
}
