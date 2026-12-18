//! Bounded, width-independent preparation cache for inline tool diffs (`tools::diff`).
//!
//! Caches row indices (`Item`), lazily tokenized per-hunk syntax highlight slices (computed by
//! joining each hunk's old and new sides once so multi-line comments and strings keep colour
//! across context and removal lines), and a content-derived `virtual_rows_version` in a shared
//! `Arc<PreparedDiff>`.
//!
//! Lookups check a primary `Weak<FileDiff>` pointer-identity tier first (`O(1)` per cached card
//! with zero hunk walking or hashing), falling back to immutable diff content identity (dual
//! independent 64-bit hashes plus structural and per-side byte lengths), resolved syntax language,
//! and built-in highlighter / lexer digest (`rune_kit::syntax::LEXER_DIGEST`) — never by file path
//! or row count alone — while palette colours, font metrics, wrap width, selection, and virtual
//! rows remain resolved fresh per view.

mod chunks;
mod key;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use rune_kit::diff::{FileDiff, Hunk};
use rune_kit::syntax::{LEXER_DIGEST, SyntaxTheme, web_ready_generation};

use super::diff::DiffEntry;
pub(super) use chunks::DiffLineHighlights;
use chunks::{PreparedChunk, PreparedHunk};
use key::{BUILTIN_HIGHLIGHTER_ID, DiffKey};
pub(super) use key::{GapSpan, Item, file_gaps, static_virtual_row_key};

/// Active cache limits: up to 32 diff cards or 4 MiB of prepared items and token slices.
const DIFF_PREP_CAP: usize = 32;
const DIFF_PREP_MAX_BYTES: usize = 4 << 20;

/// Periodic maintenance trim limits; full rest clears completely.
const DIFF_PREP_MAINT_CAP: usize = 4;
const DIFF_PREP_MAINT_BYTES: usize = 256 << 10;

/// Per-entry caps for cached virtualized band plans and interned `gap_prefix` strings so sibling
/// cards or split panes sharing a [`PreparedDiff`] stay hot without unbounded growth.
const DIFF_PLAN_CAP: usize = 2;
const DIFF_GAP_PREFIX_CAP: usize = 4;

/// Monotonic unique identifier assigned to each [`PreparedDiff`] so virtualized row `rune::memo`
/// versions invalidate cleanly if a diff is evicted and rebuilt.
static NEXT_PREPARED_ID: AtomicU64 = AtomicU64::new(1);

/// Width- and palette-independent prepared state for a single [`FileDiff`].
pub(super) struct PreparedDiff {
    id: u64,
    cached: bool,
    key: DiffKey,
    rows_version: u64,
    items: Box<[Item]>,
    hunks: Box<[OnceLock<PreparedHunk>]>,
    hunk_line_bases: Box<[usize]>,
    gaps: Box<[GapSpan]>,
    gap_hunks: Box<[OnceLock<PreparedHunk>]>,
    gap_line_bases: Box<[usize]>,
    base_bytes: usize,
    hunk_bytes: AtomicUsize,
}

impl PreparedDiff {
    fn new(key: DiffKey, fd: &FileDiff, gaps: Vec<GapSpan>) -> Self {
        let id = NEXT_PREPARED_ID.fetch_add(1, Ordering::Relaxed);
        let mut vh = DefaultHasher::new();
        key.hash(&mut vh);
        let rows_version = vh.finish();

        let mut hunk_line_bases = Vec::with_capacity(fd.hunks.len());
        let mut line_base = 0usize;
        let mut items = Vec::with_capacity(key.row_count);
        if gaps.is_empty() {
            for (hi, h) in fd.hunks.iter().enumerate() {
                hunk_line_bases.push(line_base);
                line_base = line_base.saturating_add(h.lines.len());
                if hi > 0 {
                    items.push(Item::Separator(hi));
                }
                items.extend((0..h.lines.len()).map(|li| Item::Line(hi, li)));
            }
        } else {
            for (hi, h) in fd.hunks.iter().enumerate() {
                hunk_line_bases.push(line_base);
                line_base = line_base.saturating_add(h.lines.len());
                if gaps.get(hi).is_some_and(|g| g.len > 0) {
                    items.push(Item::Gap(hi));
                }
                items.extend((0..h.lines.len()).map(|li| Item::Line(hi, li)));
            }
            let tail_idx = fd.hunks.len();
            if gaps.get(tail_idx).is_some_and(|g| g.len > 0) {
                items.push(Item::Gap(tail_idx));
            }
        }
        let mut gap_line_bases = Vec::with_capacity(gaps.len());
        let mut gap_base = 0usize;
        for g in &gaps {
            gap_line_bases.push(gap_base);
            gap_base = gap_base.saturating_add(g.len as usize);
        }
        let items = items.into_boxed_slice();
        let hunks: Box<[OnceLock<PreparedHunk>]> =
            (0..fd.hunks.len()).map(|_| OnceLock::new()).collect();
        let hunk_line_bases = hunk_line_bases.into_boxed_slice();
        let gaps = gaps.into_boxed_slice();
        let gap_hunks: Box<[OnceLock<PreparedHunk>]> =
            (0..gaps.len()).map(|_| OnceLock::new()).collect();
        let gap_line_bases = gap_line_bases.into_boxed_slice();

        let base_bytes = std::mem::size_of::<Self>()
            .saturating_add(items.len().saturating_mul(std::mem::size_of::<Item>()))
            .saturating_add(
                hunks
                    .len()
                    .saturating_mul(std::mem::size_of::<OnceLock<PreparedHunk>>()),
            )
            .saturating_add(
                hunk_line_bases
                    .len()
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
            .saturating_add(gaps.len().saturating_mul(std::mem::size_of::<GapSpan>()))
            .saturating_add(
                gap_hunks
                    .len()
                    .saturating_mul(std::mem::size_of::<OnceLock<PreparedHunk>>()),
            )
            .saturating_add(
                gap_line_bases
                    .len()
                    .saturating_mul(std::mem::size_of::<usize>()),
            );
        let cached = base_bytes <= DIFF_PREP_MAX_BYTES;

        Self {
            id,
            cached,
            key,
            rows_version,
            items,
            hunks,
            hunk_line_bases,
            gaps,
            gap_hunks,
            gap_line_bases,
            base_bytes,
            hunk_bytes: AtomicUsize::new(0),
        }
    }

    #[inline]
    pub(super) fn hunk_line_base(&self, hi: usize) -> usize {
        self.hunk_line_bases.get(hi).copied().unwrap_or(usize::MAX)
    }

    #[inline]
    pub(super) fn gap_line_base(&self, gi: usize) -> usize {
        self.gap_line_bases.get(gi).copied().unwrap_or(usize::MAX)
    }

    pub(super) fn id(&self) -> u64 {
        self.id
    }

    /// Whether this preparation fits within `DIFF_PREP_MAX_BYTES` and is retained across commits.
    /// Oversized uncached diffs skip per-row `rune::memo` so fresh `id`s never churn `MemoCache`.
    pub(super) fn was_cached(&self) -> bool {
        self.cached
    }

    pub(super) fn items(&self) -> &[Item] {
        &self.items
    }

    pub(super) fn rows_version(&self) -> u64 {
        self.rows_version
    }

    pub(super) fn gaps(&self) -> &[GapSpan] {
        &self.gaps
    }

    /// Whether this preparation's resolved language can emit any syntax highlights via
    /// [`Self::hunk_line_highlights`] or [`Self::gap_line_highlights`].
    #[inline]
    pub(super) fn has_syntax(&self) -> bool {
        self.key.lang.is_some_and(rune_kit::syntax::known)
    }

    fn record_hunk_bytes(&self, bytes: usize) {
        if bytes > 0 {
            self.hunk_bytes.fetch_add(bytes, Ordering::Relaxed);
            enforce_budget();
        }
    }

    pub(super) fn hunk_line_highlights(
        &self,
        hi: usize,
        h: &Hunk,
        li: usize,
    ) -> DiffLineHighlights<'_> {
        let Some(hunk_slot) = self.hunks.get(hi) else {
            return DiffLineHighlights::EMPTY;
        };
        let prepared_hunk = if let Some(existing) = hunk_slot.get() {
            existing
        } else {
            let mut shell = 0usize;
            let built = hunk_slot.get_or_init(|| {
                let ph = PreparedHunk::for_hunk(h, self.key.lang);
                shell = ph.shell_bytes();
                ph
            });
            self.record_hunk_bytes(shell);
            built
        };
        let Some((ci, range, local_li)) = prepared_hunk.chunk_for_line(li) else {
            return DiffLineHighlights::EMPTY;
        };
        let Some(chunk_slot) = prepared_hunk.chunks.get(ci) else {
            return DiffLineHighlights::EMPTY;
        };
        if let Some(chunk) = chunk_slot.get() {
            return chunk.line_highlights(local_li);
        }
        let mut built_bytes = 0usize;
        let chunk = chunk_slot.get_or_init(|| {
            let built = PreparedChunk::build_hunk_slice(h, range, self.key.lang);
            built_bytes = built.heap_bytes();
            built
        });
        self.record_hunk_bytes(built_bytes);
        chunk.line_highlights(local_li)
    }

    pub(super) fn gap_line_highlights(
        &self,
        gi: usize,
        fd: &FileDiff,
        off: usize,
    ) -> DiffLineHighlights<'_> {
        let Some(&gap) = self.gaps.get(gi) else {
            return DiffLineHighlights::EMPTY;
        };
        let Some(hunk_slot) = self.gap_hunks.get(gi) else {
            return DiffLineHighlights::EMPTY;
        };
        let prepared_hunk = if let Some(existing) = hunk_slot.get() {
            existing
        } else {
            let mut shell = 0usize;
            let built = hunk_slot.get_or_init(|| {
                let ph = PreparedHunk::for_gap(fd, gap, self.key.lang);
                shell = ph.shell_bytes();
                ph
            });
            self.record_hunk_bytes(shell);
            built
        };
        let Some((ci, range, local_off)) = prepared_hunk.chunk_for_line(off) else {
            return DiffLineHighlights::EMPTY;
        };
        let Some(chunk_slot) = prepared_hunk.chunks.get(ci) else {
            return DiffLineHighlights::EMPTY;
        };
        if let Some(chunk) = chunk_slot.get() {
            return chunk.line_highlights(local_off);
        }
        let mut built_bytes = 0usize;
        let chunk = chunk_slot.get_or_init(|| {
            let built = PreparedChunk::build_gap_slice(fd, gap, range, self.key.lang);
            built_bytes = built.heap_bytes();
            built
        });
        self.record_hunk_bytes(built_bytes);
        chunk.line_highlights(local_off)
    }

    fn retained_bytes(&self) -> usize {
        self.base_bytes
            .saturating_add(self.hunk_bytes.load(Ordering::Relaxed))
    }
}

/// Weight-independent inputs to `tools::diff::band::plan_entries` for a fixed [`PreparedDiff`].
///
/// `PreparedDiff::id` already binds hunk/gap line text, `items`, `gaps`, `lang`,
/// `highlighter_id`, `lexer_digest`, and `web_syntax_gen`. `max_cols` already folds in
/// `rune::text::font_epoch()`, glyph metrics, gutter width, and the 16-pt floored card width.
/// `expand_stamp` is only a fast-path pre-filter (`FxHasher` is 32-bit on `wasm32`); each cached
/// plan stores exact sorted expanded-gap indices and checks set equality on lookup.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct PlanKey {
    pub(super) expand_stamp: u64,
    pub(super) item_count: usize,
    pub(super) max_cols: usize,
}

/// Borrowed weight-sensitive portion of a virtualized diff plan lookup.
///
/// Set to [`Self::Weighted`] only when `max_cols > 0`, `theme.has_weights()`, and
/// `prepared.has_syntax()`; otherwise planning never inspects highlights and plans are shared
/// across palette and `web_ready_generation` changes without allocating or comparing a theme.
#[derive(Clone, Copy)]
pub(super) enum PlanWeights<'a> {
    Unweighted,
    Weighted {
        web_syntax_gen: u64,
        theme: &'a SyntaxTheme,
    },
}

impl PlanWeights<'_> {
    fn heap_bytes(self) -> usize {
        match self {
            Self::Unweighted => 0,
            Self::Weighted { .. } => std::mem::size_of::<SyntaxTheme>(),
        }
    }
}

enum CachedWeights {
    Unweighted,
    Weighted {
        web_syntax_gen: u64,
        theme: Box<SyntaxTheme>,
    },
}

impl CachedWeights {
    fn from_borrowed(weights: PlanWeights<'_>) -> Self {
        match weights {
            PlanWeights::Unweighted => Self::Unweighted,
            PlanWeights::Weighted {
                web_syntax_gen,
                theme,
            } => Self::Weighted {
                web_syntax_gen,
                theme: Box::new(*theme),
            },
        }
    }

    fn matches(&self, weights: PlanWeights<'_>) -> bool {
        match (self, weights) {
            (Self::Unweighted, PlanWeights::Unweighted) => true,
            (
                Self::Weighted {
                    web_syntax_gen: a,
                    theme: ta,
                },
                PlanWeights::Weighted {
                    web_syntax_gen: b,
                    theme: tb,
                },
            ) => *a == b && ta.as_ref() == tb,
            _ => false,
        }
    }

    fn heap_bytes(&self) -> usize {
        match self {
            Self::Unweighted => 0,
            Self::Weighted { .. } => std::mem::size_of::<SyntaxTheme>(),
        }
    }
}

struct CachedPlan {
    key: PlanKey,
    weights: CachedWeights,
    expanded: Box<[usize]>,
    entries: Rc<[DiffEntry]>,
}

impl CachedPlan {
    fn heap_bytes(&self) -> usize {
        let (ent, exp) = (self.entries.len(), self.expanded.len());
        ent.saturating_mul(std::mem::size_of::<DiffEntry>())
            .saturating_add(exp.saturating_mul(std::mem::size_of::<usize>()))
            .saturating_add(self.weights.heap_bytes())
    }
}

#[derive(Default)]
struct CachedPlans {
    entries: Vec<CachedPlan>,
    gap_prefixes: Vec<Rc<str>>,
}

impl CachedPlans {
    fn retained_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            .saturating_add(
                self.entries
                    .capacity()
                    .saturating_mul(std::mem::size_of::<CachedPlan>()),
            )
            .saturating_add(
                self.gap_prefixes
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<str>>()),
            );
        for plan in &self.entries {
            total = total.saturating_add(plan.heap_bytes());
        }
        for prefix in &self.gap_prefixes {
            total = total.saturating_add(prefix.len());
        }
        total
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.gap_prefixes.is_empty()
    }
}

#[inline]
fn promote_slice_mru<T>(items: &mut [T], pos: usize) {
    if pos + 1 < items.len() {
        items[pos..].rotate_left(1);
    }
}

/// Cache slot pairing a [`PreparedDiff`] with non-owning [`Weak<FileDiff>`] handles for O(1)
/// pointer-identity hits.
///
/// Holding a `Weak<FileDiff>` pins the `RcInner<FileDiff>` control-block address until dropped
/// (and prevents in-place `Rc::get_mut`/`make_mut`), so checking `w.strong_count() > 0` before
/// comparing `w.as_ptr()` against `Rc::as_ptr(fd)` makes ABA address aliasing impossible.
struct CacheEntry {
    owners: [Weak<FileDiff>; 2],
    prepared: Arc<PreparedDiff>,
    plans: Option<Box<CachedPlans>>,
}

impl CacheEntry {
    fn new(fd: &Rc<FileDiff>, prepared: Arc<PreparedDiff>) -> Self {
        Self {
            owners: [Rc::downgrade(fd), Weak::new()],
            prepared,
            plans: None,
        }
    }

    fn retained_bytes(&self) -> usize {
        let plan_bytes = self.plans.as_deref().map_or(0, CachedPlans::retained_bytes);
        self.prepared.retained_bytes().saturating_add(plan_bytes)
    }

    #[inline]
    fn matches_owner(&self, fd: &Rc<FileDiff>, lang: Option<&'static str>) -> bool {
        let key = &self.prepared.key;
        if key.lang != lang
            || key.highlighter_id != BUILTIN_HIGHLIGHTER_ID
            || key.lexer_digest != LEXER_DIGEST
            || key.web_syntax_gen != web_ready_generation()
        {
            return false;
        }
        let ptr = Rc::as_ptr(fd);
        self.owners
            .iter()
            .any(|w| w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), ptr))
    }

    fn record_owner(&mut self, fd: &Rc<FileDiff>) {
        let ptr = Rc::as_ptr(fd);
        if self
            .owners
            .iter()
            .any(|w| w.strong_count() > 0 && std::ptr::eq(w.as_ptr(), ptr))
        {
            return;
        }
        let weak = Rc::downgrade(fd);
        if let Some(slot) = self.owners.iter_mut().find(|w| w.strong_count() == 0) {
            *slot = weak;
        } else {
            self.owners[1] = std::mem::replace(&mut self.owners[0], weak);
        }
    }

    fn prune_dead_owners(&mut self) {
        for w in &mut self.owners {
            if w.strong_count() == 0 {
                *w = Weak::new();
            }
        }
    }
}

thread_local! {
    static DIFF_PREP_CACHE: RefCell<VecDeque<CacheEntry>> =
        const { RefCell::new(VecDeque::new()) };
    static DIFF_PREP_REST: Cell<bool> = const { Cell::new(false) };
}

fn rest_diff_cache() {
    rest_trim(true);
}

fn promote_hit(cache: &mut VecDeque<CacheEntry>, pos: usize) -> Arc<PreparedDiff> {
    let last = cache.len().saturating_sub(1);
    if pos != last
        && let Some(entry) = cache.remove(pos)
    {
        let out = Arc::clone(&entry.prepared);
        cache.push_back(entry);
        return out;
    }
    Arc::clone(&cache[pos].prepared)
}

fn trim_to_budget(cache: &mut VecDeque<CacheEntry>, cap: usize, max_bytes: usize) {
    // Drop derived band plans first (per oversized entry, then oldest-first when the cache total
    // exceeds `max_bytes`) so a plan never evicts a [`PreparedDiff`] and its cached chunks.
    for entry in cache.iter_mut() {
        if entry.retained_bytes() > max_bytes {
            entry.plans = None;
        }
        entry.prune_dead_owners();
    }
    // Unlink any entry that exceeds `max_bytes` on its own before evicting smaller ones.
    cache.retain(|entry| entry.retained_bytes() <= max_bytes);
    let mut total = cache.iter().fold(0usize, |acc, entry| {
        acc.saturating_add(entry.retained_bytes())
    });
    for entry in cache.iter_mut() {
        if total <= max_bytes {
            break;
        }
        if let Some(plans) = entry.plans.take() {
            total = total.saturating_sub(plans.retained_bytes());
        }
    }
    while cache.len() > cap || total > max_bytes {
        let Some(evicted) = cache.pop_front() else {
            break;
        };
        total = total.saturating_sub(evicted.retained_bytes());
    }
}

fn enforce_budget() {
    DIFF_PREP_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            return;
        };
        trim_to_budget(&mut cache, DIFF_PREP_CAP, DIFF_PREP_MAX_BYTES);
    });
}

/// Returns the cached or newly initialized width-independent [`PreparedDiff`] for `fd` and `lang`.
///
/// Checks a primary `Weak<FileDiff>` pointer-identity tier first (`O(1)` per cached entry with
/// zero hunk walking or hashing), falling back to the dual-hash content key for distinct
/// `Rc<FileDiff>` instances with identical content.
pub(super) fn prepare(fd: &Rc<FileDiff>, lang: Option<&'static str>) -> Arc<PreparedDiff> {
    DIFF_PREP_REST.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_diff_cache);
        }
    });
    // Tier 1: O(1) pointer-identity lookup against live `Weak<FileDiff>` owners (MRU first).
    let hit = DIFF_PREP_CACHE.with_borrow_mut(|cache| {
        let pos = cache
            .iter()
            .rposition(|entry| entry.matches_owner(fd, lang))?;
        Some(promote_hit(cache, pos))
    });
    if let Some(prepared) = hit {
        return prepared;
    }
    // Tier 2: Content-addressed dual-hash fallback for distinct `Rc<FileDiff>` instances.
    let gaps = file_gaps(fd);
    let key = DiffKey::compute(fd, &gaps, lang);
    DIFF_PREP_CACHE.with_borrow_mut(|cache| {
        if let Some(pos) = cache.iter().rposition(|entry| entry.prepared.key == key) {
            cache[pos].record_owner(fd);
            return promote_hit(cache, pos);
        }
        let prepared = Arc::new(PreparedDiff::new(key, fd, gaps));
        if !prepared.was_cached() {
            return prepared;
        }
        cache.push_back(CacheEntry::new(fd, Arc::clone(&prepared)));
        trim_to_budget(cache, DIFF_PREP_CAP, DIFF_PREP_MAX_BYTES);
        prepared
    })
}

/// Looks up a cached virtualized diff plan and/or interned `gap_prefix` for `prepared_id`.
///
/// Called before `plan_entries` outside any `DIFF_PREP_CACHE` borrow so lazy highlight lexing
/// on a miss can invoke [`enforce_budget`] without `RefCell` contention.
pub(super) fn lookup_plan(
    prepared_id: u64,
    key: &PlanKey,
    weights: PlanWeights<'_>,
    open_count: usize,
    is_open: &dyn Fn(usize) -> bool,
    gap_prefix: &str,
) -> (Option<Rc<[DiffEntry]>>, Option<Rc<str>>) {
    DIFF_PREP_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            return (None, None);
        };
        let Some(entry) = cache
            .iter_mut()
            .rev()
            .find(|e| e.prepared.id == prepared_id)
        else {
            return (None, None);
        };
        let Some(plans) = entry.plans.as_deref_mut() else {
            return (None, None);
        };
        let entries = plans
            .entries
            .iter()
            .rposition(|p| {
                p.key == *key
                    && p.expanded.len() == open_count
                    && p.weights.matches(weights)
                    && p.expanded.iter().all(|&gi| is_open(gi))
            })
            .and_then(|pos| {
                promote_slice_mru(&mut plans.entries, pos);
                plans.entries.last().map(|p| Rc::clone(&p.entries))
            });
        let prefix = plans
            .gap_prefixes
            .iter()
            .rposition(|p| p.as_ref() == gap_prefix)
            .and_then(|pos| {
                promote_slice_mru(&mut plans.gap_prefixes, pos);
                plans.gap_prefixes.last().map(Rc::clone)
            });
        (entries, prefix)
    })
}

/// Stores a newly computed virtualized diff plan and/or interned `gap_prefix` on the cached
/// entry for `prepared_id`, keeping every cached entry within `DIFF_PREP_MAX_BYTES` and
/// enforcing the shared `DIFF_PREP_CACHE` budget.
///
/// If `prepared_id` is absent (for example an oversized uncached diff or one evicted while
/// `plan_entries` lazily lexed chunks), or if retaining a plan would push the entry itself past
/// `DIFF_PREP_MAX_BYTES`, the plan is left uncached so it never evicts [`PreparedDiff`].
pub(super) fn store_plan(
    prepared_id: u64,
    new_plan: Option<(PlanKey, PlanWeights<'_>, Box<[usize]>, Rc<[DiffEntry]>)>,
    new_prefix: Option<Rc<str>>,
) {
    if new_plan.is_none() && new_prefix.is_none() {
        return;
    }
    DIFF_PREP_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            return;
        };
        let Some(entry) = cache
            .iter_mut()
            .rev()
            .find(|e| e.prepared.id == prepared_id)
        else {
            return;
        };
        let base = entry.prepared.retained_bytes();
        if base.saturating_add(std::mem::size_of::<CachedPlans>()) > DIFF_PREP_MAX_BYTES {
            return;
        }
        let plans = entry.plans.get_or_insert_default();
        if let Some(prefix) = new_prefix {
            if let Some(pos) = plans
                .gap_prefixes
                .iter()
                .rposition(|p| p.as_ref() == prefix.as_ref())
            {
                promote_slice_mru(&mut plans.gap_prefixes, pos);
            } else if base
                .saturating_add(plans.retained_bytes())
                .saturating_add(prefix.len())
                <= DIFF_PREP_MAX_BYTES
            {
                while plans.gap_prefixes.len() >= DIFF_GAP_PREFIX_CAP {
                    plans.gap_prefixes.remove(0);
                }
                if plans.gap_prefixes.len() == plans.gap_prefixes.capacity() {
                    plans.gap_prefixes.reserve_exact(1);
                }
                plans.gap_prefixes.push(prefix);
                if base.saturating_add(plans.retained_bytes()) > DIFF_PREP_MAX_BYTES {
                    plans.gap_prefixes.pop();
                    if plans.gap_prefixes.is_empty() {
                        plans.gap_prefixes.shrink_to_fit();
                    }
                }
            }
        }
        if let Some((key, weights, expanded, entries)) = new_plan {
            let plan_bytes = entries
                .len()
                .saturating_mul(std::mem::size_of::<DiffEntry>())
                .saturating_add(expanded.len().saturating_mul(std::mem::size_of::<usize>()))
                .saturating_add(weights.heap_bytes());
            let entries_heap = plans
                .entries
                .iter()
                .fold(0usize, |acc, p| acc.saturating_add(p.heap_bytes()));
            let fits_alone = base
                .saturating_add(plans.retained_bytes().saturating_sub(entries_heap))
                .saturating_add(plan_bytes)
                <= DIFF_PREP_MAX_BYTES;
            if fits_alone {
                plans.entries.retain(|p| {
                    p.key != key || p.expanded != expanded || !p.weights.matches(weights)
                });
                while plans.entries.len() >= DIFF_PLAN_CAP
                    || (!plans.entries.is_empty()
                        && base
                            .saturating_add(plans.retained_bytes())
                            .saturating_add(plan_bytes)
                            > DIFF_PREP_MAX_BYTES)
                {
                    plans.entries.remove(0);
                }
                if plans.entries.len() == plans.entries.capacity() {
                    plans.entries.reserve_exact(1);
                }
                plans.entries.push(CachedPlan {
                    key,
                    weights: CachedWeights::from_borrowed(weights),
                    expanded,
                    entries,
                });
                if base.saturating_add(plans.retained_bytes()) > DIFF_PREP_MAX_BYTES {
                    plans.entries.pop();
                    if plans.entries.is_empty() {
                        plans.entries.shrink_to_fit();
                    }
                }
            }
        }
        if base.saturating_add(plans.retained_bytes()) > DIFF_PREP_MAX_BYTES || plans.is_empty() {
            entry.plans = None;
        }
        trim_to_budget(&mut cache, DIFF_PREP_CAP, DIFF_PREP_MAX_BYTES);
    });
}

/// Evicts cached diff preparations: clears completely on full rest, or trims to maintenance
/// entry and byte caps during periodic sweeps.
pub(super) fn rest_trim(full_rest: bool) {
    DIFF_PREP_CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else {
            return;
        };
        if full_rest {
            cache.clear();
            cache.shrink_to_fit();
            return;
        }
        trim_to_budget(&mut cache, DIFF_PREP_MAINT_CAP, DIFF_PREP_MAINT_BYTES);
        if cache.is_empty() {
            cache.shrink_to_fit();
        } else if cache.capacity() > cache.len().max(2).saturating_mul(2) {
            let len = cache.len();
            cache.shrink_to(len);
        }
    });
}

/// Approximate UI-thread heap bytes retained in `DIFF_PREP_CACHE`.
pub(super) fn cache_bytes() -> usize {
    DIFF_PREP_CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |v| {
            v.capacity()
                .saturating_mul(std::mem::size_of::<CacheEntry>())
                .saturating_add(v.iter().fold(0usize, |acc, entry| {
                    acc.saturating_add(entry.retained_bytes())
                }))
        })
    })
}
