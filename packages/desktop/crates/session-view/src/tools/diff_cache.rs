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

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use rune_kit::diff::{FileDiff, Hunk, LineKind, Side};
use rune_kit::syntax::{Highlight, Highlighter, LEXER_DIGEST, web_ready_generation};
use rustc_hash::FxHasher;

/// Built-in highlighter identity (`Highlighter::builtin()`).
const BUILTIN_HIGHLIGHTER_ID: u64 = 0;

/// Active cache limits: up to 32 diff cards or 4 MiB of prepared items and token slices.
const DIFF_PREP_CAP: usize = 32;
const DIFF_PREP_MAX_BYTES: usize = 4 << 20;

/// Periodic maintenance trim limits; full rest clears completely.
const DIFF_PREP_MAINT_CAP: usize = 4;
const DIFF_PREP_MAINT_BYTES: usize = 256 << 10;

/// Monotonic unique identifier assigned to each [`PreparedDiff`] so virtualized row `rune::memo`
/// versions invalidate cleanly if a diff is evicted and rebuilt.
static NEXT_PREPARED_ID: AtomicU64 = AtomicU64::new(1);

/// One collapsible unchanged-line gap before a hunk (or after the last hunk) of a
/// source-backed [`FileDiff`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct GapSpan {
    pub(super) index: usize,
    pub(super) old_start: u32,
    pub(super) new_start: u32,
    pub(super) len: u32,
}

/// Computes the unchanged-line gaps before each hunk and after the last hunk for a source-backed
/// [`FileDiff`], matching `rune-kit`'s `gaps_with_len`. Returns an empty `Vec` for patch-only
/// or zero-hunk diffs.
pub(super) fn file_gaps(fd: &FileDiff) -> Vec<GapSpan> {
    if !fd.expandable() || fd.hunks.is_empty() {
        return Vec::new();
    }
    let Some(old_len) = fd.old_len() else {
        return Vec::new();
    };
    let max_end = u64::from(old_len) + 1;
    let clamp = |v: u64| v.min(u64::from(u32::MAX)) as u32;
    let mut out = Vec::with_capacity(fd.hunks.len() + 1);
    let (mut old, mut new) = (1u64, 1u64);
    for (gi, h) in fd.hunks.iter().enumerate() {
        let target = h.first_u64(Side::Old).min(max_end);
        let len = clamp(target.saturating_sub(old));
        out.push(GapSpan {
            index: gi,
            old_start: clamp(old),
            new_start: clamp(new),
            len,
        });
        old = h.end_u64(Side::Old);
        new = h.end_u64(Side::New);
    }
    let tail = clamp(max_end.saturating_sub(old));
    out.push(GapSpan {
        index: fd.hunks.len(),
        old_start: clamp(old),
        new_start: clamp(new),
        len: tail,
    });
    out
}

/// One row of a diff: a hunk's line, an expanded unchanged line from a folded gap, a clickable
/// gap expand/collapse row, or the quiet separator row between two patch-only hunks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Item {
    Line(usize, usize),
    Separator(usize),
    Gap(usize),
    GapCollapse(usize),
    GapLine(usize, usize),
}

/// Content-addressed key for width- and palette-independent diff preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct DiffKey {
    content_fx: u64,
    content_sip: u64,
    hunk_count: usize,
    row_count: usize,
    line_count: usize,
    text_bytes: usize,
    old_side_bytes: usize,
    new_side_bytes: usize,
    expandable: bool,
    old_len: Option<u32>,
    new_len: Option<u32>,
    lang: Option<&'static str>,
    highlighter_id: u64,
    lexer_digest: &'static str,
    web_syntax_gen: u64,
}

impl DiffKey {
    fn compute(fd: &FileDiff, gaps: &[GapSpan], lang: Option<&'static str>) -> Self {
        let mut fx = FxHasher::default();
        let mut sip = DefaultHasher::new();
        let hunk_count = fd.hunks.len();
        let expandable = fd.expandable();
        let old_len = fd.old_len();
        let new_len = fd.new_len();
        (hunk_count, expandable, old_len, new_len).hash(&mut fx);
        (hunk_count, expandable, old_len, new_len).hash(&mut sip);
        let mut line_count: usize = 0;
        let mut text_bytes: usize = 0;
        let mut old_side_bytes: usize = 0;
        let mut new_side_bytes: usize = 0;
        for h in &fd.hunks {
            let n = h.lines.len();
            line_count = line_count.saturating_add(n);
            n.hash(&mut fx);
            n.hash(&mut sip);
            for l in &h.lines {
                let tag: u8 = match l.kind {
                    LineKind::Context => 0,
                    LineKind::Added => 1,
                    LineKind::Removed => 2,
                };
                let len = l.text.len();
                text_bytes = text_bytes.saturating_add(len);
                let line_with_nl = len.saturating_add(1);
                match l.kind {
                    LineKind::Context => {
                        old_side_bytes = old_side_bytes.saturating_add(line_with_nl);
                        new_side_bytes = new_side_bytes.saturating_add(line_with_nl);
                    }
                    LineKind::Added => {
                        new_side_bytes = new_side_bytes.saturating_add(line_with_nl);
                    }
                    LineKind::Removed => {
                        old_side_bytes = old_side_bytes.saturating_add(line_with_nl);
                    }
                }
                tag.hash(&mut fx);
                tag.hash(&mut sip);
                len.hash(&mut fx);
                len.hash(&mut sip);
                fx.write(l.text.as_bytes());
                sip.write(l.text.as_bytes());
            }
        }
        let mut non_empty_gaps: usize = 0;
        for g in gaps {
            if g.len == 0 {
                continue;
            }
            non_empty_gaps = non_empty_gaps.saturating_add(1);
            g.hash(&mut fx);
            g.hash(&mut sip);
            for off in 0..g.len {
                let line = fd
                    .context_line(
                        g.old_start.saturating_add(off),
                        g.new_start.saturating_add(off),
                    )
                    .unwrap_or("");
                line.len().hash(&mut fx);
                line.len().hash(&mut sip);
                fx.write(line.as_bytes());
                sip.write(line.as_bytes());
            }
        }
        let row_count = if gaps.is_empty() {
            line_count.saturating_add(hunk_count.saturating_sub(1))
        } else {
            line_count.saturating_add(non_empty_gaps)
        };
        Self {
            content_fx: fx.finish(),
            content_sip: sip.finish(),
            hunk_count,
            row_count,
            line_count,
            text_bytes,
            old_side_bytes,
            new_side_bytes,
            expandable,
            old_len,
            new_len,
            lang,
            highlighter_id: BUILTIN_HIGHLIGHTER_ID,
            lexer_digest: LEXER_DIGEST,
            web_syntax_gen: web_ready_generation(),
        }
    }
}

/// Flat per-line syntax highlight slices for one hunk, stored in original line UTF-8 byte offsets
/// (before tab expansion) and resolved to theme colours fresh per view.
pub(super) struct PreparedHunk {
    line_highlights: Box<[Highlight]>,
    line_token_ranges: Box<[Range<usize>]>,
}

impl PreparedHunk {
    fn build(h: &Hunk, lang: Option<&'static str>) -> Self {
        let n = h.lines.len();
        if n == 0 || lang.is_none_or(|l| !rune_kit::syntax::known(l)) {
            return Self {
                line_highlights: Box::default(),
                line_token_ranges: Box::default(),
            };
        }
        let mut old_cap: usize = 0;
        let mut new_cap: usize = 0;
        let mut has_removed = false;
        let mut has_new_side = false;
        for l in &h.lines {
            let line_bytes = l.text.len().saturating_add(1);
            match l.kind {
                LineKind::Context => {
                    old_cap = old_cap.saturating_add(line_bytes);
                    new_cap = new_cap.saturating_add(line_bytes);
                    has_new_side = true;
                }
                LineKind::Added => {
                    new_cap = new_cap.saturating_add(line_bytes);
                    has_new_side = true;
                }
                LineKind::Removed => {
                    old_cap = old_cap.saturating_add(line_bytes);
                    has_removed = true;
                }
            }
        }
        let mut old = if has_removed { String::with_capacity(old_cap) } else { String::new() };
        let mut new = if has_new_side { String::with_capacity(new_cap) } else { String::new() };
        let mut starts = Vec::with_capacity(n);
        for l in &h.lines {
            match l.kind {
                LineKind::Removed => {
                    starts.push(old.len());
                    old.push_str(&l.text);
                    old.push('\n');
                }
                LineKind::Added => {
                    starts.push(new.len());
                    new.push_str(&l.text);
                    new.push('\n');
                }
                LineKind::Context => {
                    starts.push(new.len());
                    new.push_str(&l.text);
                    new.push('\n');
                    if has_removed {
                        old.push_str(&l.text);
                        old.push('\n');
                    }
                }
            }
        }
        let hl = Highlighter::builtin();
        let old_tokens: Rc<[Highlight]> = if has_removed && !old.is_empty() {
            hl.highlight(lang, &old)
        } else {
            Rc::from([])
        };
        let new_tokens: Rc<[Highlight]> = if has_new_side && !new.is_empty() {
            hl.highlight(lang, &new)
        } else {
            Rc::from([])
        };
        drop(old);
        drop(new);
        if old_tokens.is_empty() && new_tokens.is_empty() {
            return Self {
                line_highlights: Box::default(),
                line_token_ranges: Box::default(),
            };
        }
        slice_tokens_by_line(h, &starts, &old_tokens, &new_tokens)
    }

    fn build_gap(fd: &FileDiff, gap: GapSpan, lang: Option<&'static str>) -> Self {
        let n = gap.len as usize;
        if n == 0 || lang.is_none_or(|l| !rune_kit::syntax::known(l)) {
            return Self {
                line_highlights: Box::default(),
                line_token_ranges: Box::default(),
            };
        }
        let mut cap: usize = 0;
        for off in 0..gap.len {
            let line = fd
                .context_line(
                    gap.old_start.saturating_add(off),
                    gap.new_start.saturating_add(off),
                )
                .unwrap_or("");
            cap = cap.saturating_add(line.len().saturating_add(1));
        }
        let mut text = String::with_capacity(cap);
        let mut starts = Vec::with_capacity(n);
        let mut lens = Vec::with_capacity(n);
        for off in 0..gap.len {
            let line = fd
                .context_line(
                    gap.old_start.saturating_add(off),
                    gap.new_start.saturating_add(off),
                )
                .unwrap_or("");
            starts.push(text.len());
            lens.push(line.len());
            text.push_str(line);
            text.push('\n');
        }
        let tokens: Rc<[Highlight]> = if !text.is_empty() {
            Highlighter::builtin().highlight(lang, &text)
        } else {
            Rc::from([])
        };
        drop(text);
        if tokens.is_empty() {
            return Self {
                line_highlights: Box::default(),
                line_token_ranges: Box::default(),
            };
        }
        slice_single_side_tokens(&starts, &lens, &tokens)
    }

    pub(super) fn line_highlights(&self, li: usize) -> &[Highlight] {
        self.line_token_ranges
            .get(li)
            .and_then(|r| self.line_highlights.get(r.clone()))
            .unwrap_or(&[])
    }

    fn heap_bytes(&self) -> usize {
        self.line_highlights
            .len()
            .saturating_mul(std::mem::size_of::<Highlight>())
            .saturating_add(
                self.line_token_ranges
                    .len()
                    .saturating_mul(std::mem::size_of::<Range<usize>>()),
            )
    }
}

/// Slices strictly forward, non-overlapping full-side syntax tokens into per-line relative ranges
/// in a single linear pass (`O(lines + tokens)`).
fn slice_tokens_by_line(
    h: &Hunk,
    starts: &[usize],
    old_tokens: &[Highlight],
    new_tokens: &[Highlight],
) -> PreparedHunk {
    let mut line_highlights = Vec::with_capacity(old_tokens.len().max(new_tokens.len()));
    let mut line_token_ranges = Vec::with_capacity(h.lines.len());
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;

    for (l, &at) in h.lines.iter().zip(starts.iter()) {
        let tok_start = line_highlights.len();
        let end = at + l.text.len();
        if at < end {
            let (tokens, cursor) = if l.kind == LineKind::Removed {
                (old_tokens, &mut old_cursor)
            } else {
                (new_tokens, &mut new_cursor)
            };
            while *cursor < tokens.len() && tokens[*cursor].0.end <= at {
                *cursor += 1;
            }
            let mut idx = *cursor;
            while idx < tokens.len() {
                let (r, paint) = &tokens[idx];
                if r.start >= end {
                    break;
                }
                let s = r.start.max(at) - at;
                let e = r.end.min(end) - at;
                if s < e {
                    line_highlights.push((s..e, *paint));
                }
                if r.end <= end {
                    *cursor = idx + 1;
                }
                idx += 1;
            }
        }
        line_token_ranges.push(tok_start..line_highlights.len());
    }

    PreparedHunk {
        line_highlights: line_highlights.into_boxed_slice(),
        line_token_ranges: line_token_ranges.into_boxed_slice(),
    }
}

/// Slices strictly forward, non-overlapping tokens for one joined unchanged gap into per-line
/// relative ranges in a single linear pass (`O(lines + tokens)`).
fn slice_single_side_tokens(
    starts: &[usize],
    lens: &[usize],
    tokens: &[Highlight],
) -> PreparedHunk {
    let mut line_highlights = Vec::with_capacity(tokens.len());
    let mut line_token_ranges = Vec::with_capacity(starts.len());
    let mut cursor = 0usize;

    for (&at, &len) in starts.iter().zip(lens.iter()) {
        let tok_start = line_highlights.len();
        let end = at + len;
        if at < end {
            while cursor < tokens.len() && tokens[cursor].0.end <= at {
                cursor += 1;
            }
            let mut idx = cursor;
            while idx < tokens.len() {
                let (r, paint) = &tokens[idx];
                if r.start >= end {
                    break;
                }
                let s = r.start.max(at) - at;
                let e = r.end.min(end) - at;
                if s < e {
                    line_highlights.push((s..e, *paint));
                }
                if r.end <= end {
                    cursor = idx + 1;
                }
                idx += 1;
            }
        }
        line_token_ranges.push(tok_start..line_highlights.len());
    }

    PreparedHunk {
        line_highlights: line_highlights.into_boxed_slice(),
        line_token_ranges: line_token_ranges.into_boxed_slice(),
    }
}

/// Width- and palette-independent prepared state for a single [`FileDiff`].
pub(super) struct PreparedDiff {
    id: u64,
    cached: bool,
    key: DiffKey,
    rows_version: u64,
    items: Box<[Item]>,
    hunks: Box<[OnceLock<PreparedHunk>]>,
    gaps: Box<[GapSpan]>,
    gap_hunks: Box<[OnceLock<PreparedHunk>]>,
    base_bytes: usize,
    hunk_bytes: AtomicUsize,
}

impl PreparedDiff {
    fn new(key: DiffKey, fd: &FileDiff, gaps: Vec<GapSpan>) -> Self {
        let id = NEXT_PREPARED_ID.fetch_add(1, Ordering::Relaxed);
        let mut vh = DefaultHasher::new();
        key.hash(&mut vh);
        let rows_version = vh.finish();

        let mut items = Vec::with_capacity(key.row_count);
        if gaps.is_empty() {
            for (hi, h) in fd.hunks.iter().enumerate() {
                if hi > 0 {
                    items.push(Item::Separator(hi));
                }
                items.extend((0..h.lines.len()).map(|li| Item::Line(hi, li)));
            }
        } else {
            for (hi, h) in fd.hunks.iter().enumerate() {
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
        let items = items.into_boxed_slice();
        let hunks: Box<[OnceLock<PreparedHunk>]> =
            (0..fd.hunks.len()).map(|_| OnceLock::new()).collect();
        let gaps = gaps.into_boxed_slice();
        let gap_hunks: Box<[OnceLock<PreparedHunk>]> =
            (0..gaps.len()).map(|_| OnceLock::new()).collect();

        let base_bytes = std::mem::size_of::<Self>()
            .saturating_add(items.len().saturating_mul(std::mem::size_of::<Item>()))
            .saturating_add(
                hunks
                    .len()
                    .saturating_mul(std::mem::size_of::<OnceLock<PreparedHunk>>()),
            )
            .saturating_add(gaps.len().saturating_mul(std::mem::size_of::<GapSpan>()))
            .saturating_add(
                gap_hunks
                    .len()
                    .saturating_mul(std::mem::size_of::<OnceLock<PreparedHunk>>()),
            );
        let cached = base_bytes <= DIFF_PREP_MAX_BYTES;

        Self {
            id,
            cached,
            key,
            rows_version,
            items,
            hunks,
            gaps,
            gap_hunks,
            base_bytes,
            hunk_bytes: AtomicUsize::new(0),
        }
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

    pub(super) fn hunk(&self, hi: usize, h: &Hunk) -> Option<&PreparedHunk> {
        let slot = self.hunks.get(hi)?;
        if let Some(prepared) = slot.get() {
            return Some(prepared);
        }
        let mut built_bytes = 0usize;
        let prepared = slot.get_or_init(|| {
            let built = PreparedHunk::build(h, self.key.lang);
            built_bytes = built.heap_bytes();
            built
        });
        if built_bytes > 0 {
            self.hunk_bytes.fetch_add(built_bytes, Ordering::Relaxed);
            enforce_budget();
        }
        Some(prepared)
    }

    pub(super) fn gap_hunk(&self, gi: usize, fd: &FileDiff) -> Option<&PreparedHunk> {
        let gap = *self.gaps.get(gi)?;
        let slot = self.gap_hunks.get(gi)?;
        if let Some(prepared) = slot.get() {
            return Some(prepared);
        }
        let mut built_bytes = 0usize;
        let prepared = slot.get_or_init(|| {
            let built = PreparedHunk::build_gap(fd, gap, self.key.lang);
            built_bytes = built.heap_bytes();
            built
        });
        if built_bytes > 0 {
            self.hunk_bytes.fetch_add(built_bytes, Ordering::Relaxed);
            enforce_budget();
        }
        Some(prepared)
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
