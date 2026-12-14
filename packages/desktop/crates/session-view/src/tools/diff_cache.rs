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
use rune_kit::syntax::{LEXER_DIGEST, web_ready_generation};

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

/// Cache slot pairing a [`PreparedDiff`] with non-owning [`Weak<FileDiff>`] handles for O(1)
/// pointer-identity hits.
///
/// Holding a `Weak<FileDiff>` pins the `RcInner<FileDiff>` control-block address until dropped
/// (and prevents in-place `Rc::get_mut`/`make_mut`), so checking `w.strong_count() > 0` before
/// comparing `w.as_ptr()` against `Rc::as_ptr(fd)` makes ABA address aliasing impossible.
struct CacheEntry {
    owners: [Weak<FileDiff>; 2],
    prepared: Arc<PreparedDiff>,
}

impl CacheEntry {
    fn new(fd: &Rc<FileDiff>, prepared: Arc<PreparedDiff>) -> Self {
        Self {
            owners: [Rc::downgrade(fd), Weak::new()],
            prepared,
        }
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
    // Unlink any entry that exceeds `max_bytes` on its own first so an oversized entry never
    // evicts smaller healthy entries before being evicted itself.
    cache.retain(|entry| entry.prepared.retained_bytes() <= max_bytes);
    for entry in cache.iter_mut() {
        entry.prune_dead_owners();
    }
    let mut total = cache.iter().fold(0usize, |acc, entry| {
        acc.saturating_add(entry.prepared.retained_bytes())
    });
    while cache.len() > cap || total > max_bytes {
        let Some(evicted) = cache.pop_front() else {
            break;
        };
        total = total.saturating_sub(evicted.prepared.retained_bytes());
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
                    acc.saturating_add(entry.prepared.retained_bytes())
                }))
        })
    })
}
