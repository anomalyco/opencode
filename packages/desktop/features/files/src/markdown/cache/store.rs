use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{EagerSlot, FoundCache, HeightTable, PreparedDoc, SavedScroll, VirtualSlot};
use crate::frontmatter::{self, Property};
use crate::markdown::index::{DocPlan, HeadingEntry, PrebuiltPlan, RawDocPlan, build_plan, pane_tag};

/// Maximum number of Markdown document plans (eager + virtual) retained during active browsing.
/// Unmounted entries evict first (oldest-first); inserts protect the newly inserted document and
/// only evict other mounted tabs if total cache bytes still exceed [`ACTIVE_MAX_BYTES`].
const ACTIVE_MAX_DOCS: usize = 16;
/// Internal active eviction budget for `MD_VIRTUAL_CACHE` (`2 MiB`, including `FenceSyntaxCache`
/// `SyntaxSession` memory). Unmounted entries evict first; lazy growth trims unmounted entries,
/// while inserts protect the newly inserted doc and may evict other mounted tabs if still over cap.
const ACTIVE_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum parked reading anchors retained across `rest_trim` and budget eviction so hidden
/// Markdown tabs keep their scroll position without holding onto full parsed plans.
const MAX_SAVED_SCROLLS: usize = 64;

static NEXT_SLOT_ID: AtomicU64 = AtomicU64::new(1);

/// Saturating sum of byte counts.
fn sat_sum(bytes: impl Iterator<Item = usize>) -> usize {
    bytes.fold(0, usize::saturating_add)
}

fn found_cache_bytes(cache: &FoundCache) -> usize {
    let Ok(opt) = cache.try_borrow() else {
        return 0;
    };
    opt.as_ref().map_or(0, |(_, set)| {
        let table = set.capacity().saturating_mul(size_of::<String>() + 1);
        table.saturating_add(sat_sum(set.iter().map(String::capacity)))
    })
}

fn properties_bytes(props: Option<&Rc<[Property]>>) -> usize {
    props.map_or(0, |list| {
        let heap = sat_sum(list.iter().map(|p| p.key.capacity() + p.value.capacity()));
        list.len()
            .saturating_mul(size_of::<Property>())
            .saturating_add(heap)
    })
}

fn headings_bytes(headings: &[HeadingEntry]) -> usize {
    let slugs = sat_sum(headings.iter().map(|h| h.slug.len()));
    headings
        .len()
        .saturating_mul(size_of::<HeadingEntry>())
        .saturating_add(slugs)
}

/// One cached plan; `slot` is the shared handle template cloned out on every cache hit.
struct CachedDoc {
    keys_rev: u64,
    doc_rev: u64,
    raw_len: usize,
    slot: PreparedDoc,
    last_used: u64,
    bytes: usize,
}

impl CachedDoc {
    fn new(
        sid: &str,
        path: &str,
        keys_rev: u64,
        doc_rev: u64,
        raw_len: usize,
        properties: Option<Rc<[Property]>>,
        plan: DocPlan,
    ) -> Self {
        let raw_id = NEXT_SLOT_ID.fetch_add(1, Ordering::Relaxed);
        let slot_id = NonZeroU64::new(raw_id).unwrap_or(NonZeroU64::MIN);
        let slot = match plan {
            DocPlan::Eager { headings, images, math } => PreparedDoc::Eager(EagerSlot {
                slot_id,
                memo_key: Rc::<str>::from(["md-body-", sid, "-", path].concat()),
                properties,
                headings,
                images,
                math,
            }),
            DocPlan::Virtual(doc) => PreparedDoc::Virtual(VirtualSlot {
                slot_id,
                properties,
                heights: Rc::new(RefCell::new(HeightTable::new(doc.rows.len()))),
                recall: Rc::default(),
                found: Rc::default(),
                tables: Rc::default(),
                fences: Rc::default(),
                doc,
            }),
        };
        let mut out = Self {
            keys_rev,
            doc_rev,
            raw_len,
            slot,
            last_used: 0,
            bytes: 0,
        };
        out.refresh_bytes();
        out
    }

    fn slot_id(&self) -> NonZeroU64 {
        match &self.slot {
            PreparedDoc::Eager(slot) => slot.slot_id,
            PreparedDoc::Virtual(slot) => slot.slot_id,
        }
    }

    fn is_mounted(&self) -> bool {
        matches!(&self.slot, PreparedDoc::Virtual(slot) if slot.recall.is_mounted())
    }

    fn parked_scroll(&self) -> Option<SavedScroll> {
        match &self.slot {
            PreparedDoc::Virtual(slot) => slot.recall.parked_scroll(),
            PreparedDoc::Eager(_) => None,
        }
    }

    fn seed_parked(&self, saved: SavedScroll) {
        if let PreparedDoc::Virtual(slot) = &self.slot {
            slot.recall.seed_parked(saved);
        }
    }

    fn refresh_bytes(&mut self) -> usize {
        self.bytes = self.budget_bytes();
        self.bytes
    }

    fn doc_bytes(&self, include_syntax_sessions: bool) -> usize {
        match &self.slot {
            PreparedDoc::Eager(slot) => properties_bytes(slot.properties.as_ref())
                .saturating_add(headings_bytes(&slot.headings))
                .saturating_add(slot.memo_key.len()),
            PreparedDoc::Virtual(slot) => {
                let h_bytes = slot.heights.try_borrow().map_or(0, |h| h.estimated_bytes());
                let t_bytes = slot.tables.try_borrow().map_or(0, |t| t.estimated_bytes());
                let f_bytes = slot.fences.try_borrow().map_or(0, |f| {
                    if include_syntax_sessions {
                        f.budget_bytes()
                    } else {
                        f.export_bytes()
                    }
                });
                let kind_b = slot
                    .doc
                    .estimated_bytes()
                    .saturating_add(h_bytes)
                    .saturating_add(t_bytes)
                    .saturating_add(f_bytes)
                    .saturating_add(slot.recall.estimated_bytes())
                    .saturating_add(found_cache_bytes(&slot.found));
                properties_bytes(slot.properties.as_ref()).saturating_add(kind_b)
            }
        }
    }

    /// Disjoint bytes reported under `app.files.markdown` (excludes `SyntaxSession::memory_bytes()`
    /// already attributed by Rune under `rune.kit.syntax`).
    fn content_bytes(&self) -> usize {
        self.doc_bytes(false)
    }

    /// Full bytes (including `FenceSyntaxCache` `SyntaxSession` memory) used for internal
    /// `MD_VIRTUAL_CACHE` eviction against [`ACTIVE_MAX_BYTES`].
    fn budget_bytes(&self) -> usize {
        self.doc_bytes(true)
    }
}

fn shrink_map_slack<V>(map: &mut HashMap<String, V>) {
    let target = map.len().max(4);
    if map.is_empty() {
        map.shrink_to_fit();
    } else if map.capacity() > target.saturating_mul(2) {
        map.shrink_to(target);
    }
}

#[derive(Default)]
struct MdVirtualCache {
    /// Two-level `sid -> path -> CachedDoc` map so borrowed probes allocate zero `String`s.
    /// Invariant: every retained outer entry owns a non-empty inner map.
    map: HashMap<String, HashMap<String, CachedDoc>>,
    /// Bounded two-level `sid -> path -> (SavedScroll, tick)` table preserving parked reading
    /// places when `rest_trim`, budget eviction, or slot eviction drops an unmounted `CachedDoc`.
    saved_scrolls: HashMap<String, HashMap<String, (SavedScroll, u64)>>,
    tick: u64,
    total_bytes: usize,
}

impl MdVirtualCache {
    fn touch_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn len(&self) -> usize {
        self.map.values().map(HashMap::len).sum()
    }

    fn get(&self, sid: &str, path: &str) -> Option<&CachedDoc> {
        self.map.get(sid)?.get(path)
    }

    fn get_mut(&mut self, sid: &str, path: &str) -> Option<&mut CachedDoc> {
        self.map.get_mut(sid)?.get_mut(path)
    }

    fn values(&self) -> impl Iterator<Item = &CachedDoc> {
        self.map.values().flat_map(HashMap::values)
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut CachedDoc> {
        self.map.values_mut().flat_map(HashMap::values_mut)
    }

    fn iter(&self) -> impl Iterator<Item = (&str, &str, &CachedDoc)> {
        self.map.iter().flat_map(|(sid, docs)| {
            docs.iter()
                .map(move |(path, doc)| (sid.as_str(), path.as_str(), doc))
        })
    }

    fn insert(&mut self, sid: &str, path: &str, entry: CachedDoc) {
        if let Some(docs) = self.map.get_mut(sid) {
            if let Some(slot) = docs.get_mut(path) {
                *slot = entry;
            } else {
                docs.insert(path.to_owned(), entry);
            }
            return;
        }
        let mut docs = HashMap::new();
        docs.insert(path.to_owned(), entry);
        self.map.insert(sid.to_owned(), docs);
    }

    fn remove(&mut self, sid: &str, path: &str) -> Option<CachedDoc> {
        let docs = self.map.get_mut(sid)?;
        let removed = docs.remove(path)?;
        if docs.is_empty() {
            self.map.remove(sid);
        }
        Some(removed)
    }

    fn saved_scroll_len(&self) -> usize {
        self.saved_scrolls.values().map(HashMap::len).sum()
    }

    fn record_saved_scroll(&mut self, sid: &str, path: &str, saved: SavedScroll) {
        let tick = self.touch_tick();
        if let Some(docs) = self.saved_scrolls.get_mut(sid)
            && let Some(slot) = docs.get_mut(path)
        {
            *slot = (saved, tick);
            return;
        }
        while self.saved_scroll_len() >= MAX_SAVED_SCROLLS {
            let victim = self
                .saved_scrolls
                .iter()
                .flat_map(|(s, docs)| docs.iter().map(move |(p, &(_, t))| (s, p, t)))
                .min_by_key(|&(_, _, t)| t)
                .map(|(s, p, _)| (s.clone(), p.clone()));
            let Some((vs, vp)) = victim else {
                break;
            };
            self.take_saved_scroll(&vs, &vp);
        }
        if let Some(docs) = self.saved_scrolls.get_mut(sid) {
            docs.insert(path.to_owned(), (saved, tick));
        } else {
            let mut docs = HashMap::new();
            docs.insert(path.to_owned(), (saved, tick));
            self.saved_scrolls.insert(sid.to_owned(), docs);
        }
    }

    fn take_saved_scroll(&mut self, sid: &str, path: &str) -> Option<SavedScroll> {
        let docs = self.saved_scrolls.get_mut(sid)?;
        let (saved, _) = docs.remove(path)?;
        if docs.is_empty() {
            self.saved_scrolls.remove(sid);
        }
        Some(saved)
    }

    fn stash_scroll(&mut self, sid: &str, path: &str, entry: &CachedDoc) {
        if let Some(saved) = entry.parked_scroll() {
            self.record_saved_scroll(sid, path, saved);
        }
    }

    fn recompute_total(&mut self) {
        self.total_bytes = sat_sum(self.values_mut().map(CachedDoc::refresh_bytes));
    }

    fn shrink_slack(&mut self) {
        for docs in self.map.values_mut() {
            shrink_map_slack(docs);
        }
        shrink_map_slack(&mut self.map);
    }

    /// Re-tallies byte totals and releases table slack after entries were removed.
    fn settle_after_removal(&mut self) {
        self.recompute_total();
        self.shrink_slack();
    }

    fn enforce_active_budget(&mut self, pin: Option<(&str, &str)>) {
        self.recompute_total();
        while self.len() > ACTIVE_MAX_DOCS || self.total_bytes > ACTIVE_MAX_BYTES {
            let victim = self
                .iter()
                .filter(|&(s, p, _)| Some((s, p)) != pin)
                .min_by_key(|(_, _, entry)| (entry.is_mounted(), entry.last_used))
                .map(|(s, p, _)| (s.to_owned(), p.to_owned()));
            let Some((sid, path)) = victim else {
                break;
            };
            if let Some(removed) = self.remove(&sid, &path) {
                self.stash_scroll(&sid, &path, &removed);
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.shrink_slack();
    }

    /// Evicts oldest unmounted entries while total cache size exceeds active budgets without
    /// evicting any currently mounted virtual Markdown tab.
    fn trim_unmounted_over_budget(&mut self) {
        self.recompute_total();
        while self.len() > ACTIVE_MAX_DOCS || self.total_bytes > ACTIVE_MAX_BYTES {
            let victim = self
                .iter()
                .filter(|(_, _, entry)| !entry.is_mounted())
                .min_by_key(|(_, _, entry)| entry.last_used)
                .map(|(s, p, _)| (s.to_owned(), p.to_owned()));
            let Some((sid, path)) = victim else {
                break;
            };
            if let Some(removed) = self.remove(&sid, &path) {
                self.stash_scroll(&sid, &path, &removed);
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.shrink_slack();
    }

    fn has_trimmable(&self) -> bool {
        (self.map.is_empty() && self.map.capacity() > 0)
            || self.values().any(|entry| match &entry.slot {
                PreparedDoc::Eager(_) => true,
                PreparedDoc::Virtual(slot) => {
                    !slot.recall.is_mounted()
                        || slot.recall.has_off_viewport_rows()
                        || slot.tables.try_borrow().is_ok_and(|t| !t.is_empty())
                        || slot.fences.try_borrow().is_ok_and(|f| !f.is_empty())
                }
            })
    }

    fn rest_trim(&mut self) {
        let mut to_stash = Vec::new();
        self.map.retain(|sid, docs| {
            docs.retain(|path, entry| match &entry.slot {
                PreparedDoc::Eager(_) => false,
                PreparedDoc::Virtual(slot) => {
                    let mounted = slot.recall.is_mounted();
                    if mounted {
                        slot.recall.trim_on_rest();
                        if let Ok(mut tables) = slot.tables.try_borrow_mut() {
                            tables.clear();
                        }
                        if let Ok(mut fences) = slot.fences.try_borrow_mut() {
                            fences.clear();
                        }
                    } else if let Some(saved) = slot.recall.parked_scroll() {
                        to_stash.push((sid.clone(), path.clone(), saved));
                    }
                    mounted
                }
            });
            !docs.is_empty()
        });
        for (sid, path, saved) in to_stash {
            self.record_saved_scroll(&sid, &path, saved);
        }
        self.recompute_total();
        for docs in self.map.values_mut() {
            docs.shrink_to_fit();
        }
        self.map.shrink_to_fit();
    }

    fn estimated_bytes(&self) -> usize {
        let outer_bucket = size_of::<(String, HashMap<String, CachedDoc>)>() + 1;
        let inner_bucket = size_of::<(String, CachedDoc)>() + 1;
        let table = self.map.capacity().saturating_mul(outer_bucket);
        self.map.iter().fold(table, |acc, (sid, docs)| {
            let inner = docs.capacity().saturating_mul(inner_bucket);
            docs.iter().fold(
                acc.saturating_add(sid.capacity()).saturating_add(inner),
                |acc, (path, entry)| {
                    acc.saturating_add(path.capacity())
                        .saturating_add(entry.content_bytes())
                },
            )
        })
    }
}

thread_local! {
    static MD_VIRTUAL_CACHE: RefCell<MdVirtualCache> = RefCell::new(MdVirtualCache::default());
    static REST_HOOK_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn ensure_rest_hook() {
    REST_HOOK_REGISTERED.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_trim_cache);
        }
    });
}

/// Runs `f` on this thread's cache unless it is already borrowed or being torn down.
fn with_cache_mut(f: impl FnOnce(&mut MdVirtualCache)) {
    MD_VIRTUAL_CACHE
        .try_with(|cell| {
            if let Ok(mut cache) = cell.try_borrow_mut() {
                f(&mut cache);
            }
        })
        .ok();
}

/// Returns the cached `has_math` flag for `(sid, path)` when `(keys_rev, doc_rev, raw_len)`
/// matches a retained plan, without allocating or mutating LRU recency.
pub(in crate::markdown) fn peek_math(
    sid: &str,
    path: &str,
    keys_rev: u64,
    doc_rev: u64,
    raw_len: usize,
) -> Option<bool> {
    MD_VIRTUAL_CACHE
        .try_with(|cell| {
            let cache = cell.try_borrow().ok()?;
            cache
                .get(sid, path)
                .filter(|e| e.keys_rev == keys_rev && e.doc_rev == doc_rev && e.raw_len == raw_len)
                .map(|e| e.slot.has_math())
        })
        .ok()
        .flatten()
}

/// Resolves or builds the [`PreparedDoc`] for `(sid, path)` at `(keys_rev, doc_rev, raw_text.len())`,
/// caching both `Virtual` and `Eager`/failed-verification plans so steady frames never re-run
/// `frontmatter::split`, `parse_cached`, or `try_build_virtual`.
pub(in crate::markdown) fn prepare_doc(
    sid: &str,
    path: &str,
    keys_rev: u64,
    doc_rev: u64,
    raw_text: &str,
) -> PreparedDoc {
    let hit = MD_VIRTUAL_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let tick = cache.touch_tick();
        if let Some(entry) = cache.get_mut(sid, path) {
            if entry.keys_rev == keys_rev
                && entry.doc_rev == doc_rev
                && entry.raw_len == raw_text.len()
            {
                entry.last_used = tick;
                return Some(entry.slot.clone());
            }
            if let Some(removed) = cache.remove(sid, path) {
                cache.stash_scroll(sid, path, &removed);
            }
            cache.settle_after_removal();
        }
        None
    });
    if let Some(prepared) = hit {
        return prepared;
    }

    let split = frontmatter::split(raw_text);
    let properties = split.properties.map(Rc::<[Property]>::from);
    let plan = build_plan(sid, path, keys_rev, doc_rev, split.rest, &split.body);
    ensure_rest_hook();
    MD_VIRTUAL_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let tick = cache.touch_tick();
        let mut entry = CachedDoc::new(
            sid,
            path,
            keys_rev,
            doc_rev,
            raw_text.len(),
            properties,
            plan,
        );
        if let Some(saved) = cache.take_saved_scroll(sid, path) {
            entry.seed_parked(saved);
        }
        entry.last_used = tick;
        let prepared = entry.slot.clone();
        cache.insert(sid, path, entry);
        cache.enforce_active_budget(Some((sid, path)));
        prepared
    })
}

/// Installs a background-precomputed Markdown plan into `MD_VIRTUAL_CACHE` when a file read lands
/// so Frame 1 `markdown::rendered` hits the cached plan without parsing synchronously on UI.
pub(crate) fn install_prebuilt_plan(
    sid: &str,
    path: &str,
    keys_rev: u64,
    doc_rev: u64,
    prebuilt: PrebuiltPlan,
) {
    let properties = prebuilt.properties.map(Rc::<[Property]>::from);
    let plan = match prebuilt.plan {
        RawDocPlan::Eager { headings, images, math } => DocPlan::Eager { headings: Rc::from(headings), images, math },
        RawDocPlan::Virtual(mut vdoc) => {
            vdoc.pane_tag = pane_tag(sid, path);
            vdoc.keys_rev = keys_rev;
            vdoc.doc_rev = doc_rev;
            DocPlan::Virtual(Rc::new(*vdoc))
        }
    };
    ensure_rest_hook();
    with_cache_mut(|cache| {
        let tick = cache.touch_tick();
        let mut entry = CachedDoc::new(
            sid,
            path,
            keys_rev,
            doc_rev,
            prebuilt.raw_len,
            properties,
            plan,
        );
        if let Some(prev) = cache.get(sid, path).and_then(CachedDoc::parked_scroll) {
            entry.seed_parked(prev);
        } else if let Some(saved) = cache.take_saved_scroll(sid, path) {
            entry.seed_parked(saved);
        }
        entry.last_used = tick;
        cache.insert(sid, path, entry);
        cache.enforce_active_budget(Some((sid, path)));
    });
}

/// True when any cached virtual Markdown document has a split-fence syntax session still catching
/// up after a deep jump.
pub(crate) fn has_pending_fence_syntax() -> bool {
    MD_VIRTUAL_CACHE
        .try_with(|cell| {
            cell.try_borrow().is_ok_and(|c| {
                c.values().any(|entry| match &entry.slot {
                    PreparedDoc::Virtual(slot) => {
                        slot.fences.try_borrow().is_ok_and(|f| f.has_pending())
                    }
                    PreparedDoc::Eager(_) => false,
                })
            })
        })
        .unwrap_or(false)
}

/// Trims oldest unmounted `MD_VIRTUAL_CACHE` entries after lazy `TablePlanCache` or
/// `FenceSyntaxCache` growth without evicting currently mounted virtual Markdown tabs.
pub(in crate::markdown) fn enforce_budget_after_growth() {
    with_cache_mut(MdVirtualCache::trim_unmounted_over_budget);
}

/// Advances any pending split-fence syntax sessions by one bounded slice.
/// Returns `(settled_any, still_pending_any)`.
pub(crate) fn step_pending_fence_syntax() -> (bool, bool) {
    MD_VIRTUAL_CACHE
        .try_with(|cell| {
            let Ok(mut cache) = cell.try_borrow_mut() else {
                return (false, false);
            };
            let mut settled_any = false;
            let mut still_pending_any = false;
            let mut ran_any = false;
            for entry in cache.values() {
                if let PreparedDoc::Virtual(slot) = &entry.slot
                    && let Ok(mut fences) = slot.fences.try_borrow_mut()
                    && fences.has_pending()
                {
                    ran_any = true;
                    let (settled, pending) = fences.step_pending();
                    settled_any |= settled;
                    still_pending_any |= pending;
                }
            }
            if ran_any {
                cache.trim_unmounted_over_budget();
            }
            (settled_any, still_pending_any)
        })
        .unwrap_or((false, false))
}

/// Evicts a specific cached slot by `slot_id` (invoked on `MdView::clear_find` and `Drop`).
pub(in crate::markdown) fn evict_slot_id(slot_id: NonZeroU64) {
    with_cache_mut(|cache| {
        let mut removed_any = false;
        let mut to_stash = Vec::new();
        cache.map.retain(|sid, docs| {
            docs.retain(|path, entry| {
                if entry.slot_id() != slot_id {
                    return true;
                }
                removed_any = true;
                if let Some(saved) = entry.parked_scroll() {
                    to_stash.push((sid.clone(), path.clone(), saved));
                }
                false
            });
            !docs.is_empty()
        });
        for (sid, path, saved) in to_stash {
            cache.record_saved_scroll(&sid, &path, saved);
        }
        if removed_any {
            cache.settle_after_removal();
        }
    });
}

/// Evicts any cached slot for `(sid, path)` (for example when closing a file tab or toggling Preview -> Source).
pub fn evict_doc(sid: &str, path: &str) {
    with_cache_mut(|cache| {
        cache.take_saved_scroll(sid, path);
        if cache.remove(sid, path).is_some() {
            cache.settle_after_removal();
        }
    });
}

/// Evicts all cached Markdown plans for `sid` (for example when closing a session tab).
pub fn evict_session(sid: &str) {
    with_cache_mut(|cache| {
        cache.saved_scrolls.remove(sid);
        if cache.map.remove(sid).is_some() {
            cache.settle_after_removal();
        }
    });
}

/// Whether `MD_VIRTUAL_CACHE` on this thread holds unmounted plans or off-viewport row marks.
pub fn has_trimmable_cache() -> bool {
    MD_VIRTUAL_CACHE
        .try_with(|cell| cell.try_borrow().is_ok_and(|c| c.has_trimmable()))
        .unwrap_or(false)
}

/// Runs `MD_VIRTUAL_CACHE::rest_trim` on this thread, dropping unmounted plans while keeping
/// any mounted virtual Markdown document warm.
pub fn rest_trim_cache() {
    with_cache_mut(MdVirtualCache::rest_trim);
}

/// Approximate heap bytes currently held in `MD_VIRTUAL_CACHE` on this thread.
pub(in crate::markdown) fn tls_estimated_bytes() -> usize {
    MD_VIRTUAL_CACHE
        .try_with(|cell| cell.try_borrow().map_or(0, |c| c.estimated_bytes()))
        .unwrap_or(0)
}
