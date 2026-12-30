//! Width- and wrap-independent settled Markdown height summary cache.
//!
//! Stores the exact structural facts scanned by [`super::estimate_markdown`] (prose block/heading
//! widths in tenths of a point, wrappable fenced-code line widths, fixed code line count, table
//! row count, and bailout) once per settled `Assistant::part_gen` inside a bounded, 4-way
//! set-associative cache. Crossing 4 pt width buckets during divider drags or toggling code wrapping re-evaluates
//! [`super::wrapped_lines`] directly from the cached summary without rescanning UTF-8 or Markdown
//! syntax, producing bit-identical `Option<f32>` heights while preserving unversioned/streaming
//! fallback and rest-trim reclamation.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;

use rustc_hash::FxHasher;

use super::super::lru::ensure_rest_hook;
use super::{
    CODE_LINE_H, ESTIMATE_MAX_BYTES, MIN_ROW_ESTIMATE, MarkdownSink, PROSE_LINE_H, TABLE_ROW_H,
    code_line_tenths, estimate_markdown, estimate_user, finalize_estimate, scan_markdown,
    wrapped_lines,
};

/// Direct-mapped slot count for unmeasured `User` prompt height estimates (`(msg_id, len, width_px)`).
const USER_EST_SLOTS: usize = 1024;

/// 4-way set-associative slot count (`2048` sets × `4` ways) for settled `TurnText` height
/// estimates and summaries so multi-tab working sets avoid direct-mapped stride thrashing.
const EST_CACHE_WAYS: usize = 4;
const EST_CACHE_SLOTS: usize = 8192;
const EST_CACHE_SETS: usize = EST_CACHE_SLOTS / EST_CACHE_WAYS;
const EST_CACHE_SHIFT: u32 = u64::BITS - EST_CACHE_SETS.trailing_zeros();
/// Hard ceiling on total heap payload bytes retained across cached [`MarkdownSummary`] slices.
const EST_SUMMARY_MAX_BYTES: usize = 128 * 1024;
/// Retained summary payload ceiling after an active-session maintenance trim.
const EST_SUMMARY_MAINT_BYTES: usize = 64 * 1024;

const _: () = {
    assert!(EST_CACHE_WAYS.is_power_of_two());
    assert!(EST_CACHE_SLOTS.is_power_of_two());
    assert!(EST_CACHE_SLOTS >= EST_CACHE_WAYS);
    assert!(EST_CACHE_SETS * EST_CACHE_WAYS == EST_CACHE_SLOTS);
    assert!(EST_CACHE_SETS > 1);
    assert!(EST_CACHE_SETS.is_power_of_two());
    assert!(ESTIMATE_MAX_BYTES + 1 <= u16::MAX as usize);
};

/// Golden-ratio multiplicative set index for trusted monotonic `Assistant::part_gen` IDs so
/// power-of-two strides (e.g. alternating tool and text parts) spread evenly across sets.
#[inline]
fn est_set_base(raw_gen: u64) -> usize {
    (raw_gen.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> EST_CACHE_SHIFT) as usize * EST_CACHE_WAYS
}

/// Width- and wrap-independent structural summary scanned once per settled Markdown part.
struct MarkdownSummary {
    /// Packed line tenths: `tenths[..prose_len]` are flushed prose blocks/headings (`> 0`),
    /// `tenths[prose_len..]` are wrappable fenced code lines (`> 1`).
    tenths: Box<[u32]>,
    max_prose: u32,
    max_code: u32,
    prose_len: u16,
    code_fixed: u16,
    table_rows: u16,
}

impl MarkdownSummary {
    #[inline]
    fn heap_bytes(&self) -> usize {
        self.tenths.len().saturating_mul(std::mem::size_of::<u32>())
    }

    fn eval(&self, col_w_tenths: usize, wrap_code: bool) -> Option<f32> {
        let (prose, code) = self.tenths.split_at(self.prose_len as usize);
        let prose_lines = if col_w_tenths == 0 || (self.max_prose as usize) <= col_w_tenths {
            prose.len()
        } else {
            prose
                .iter()
                .fold(0usize, |a, &t| a.saturating_add(wrapped_lines(t as usize, col_w_tenths)))
        };
        let code_lines = (self.code_fixed as usize).saturating_add(
            if !wrap_code || col_w_tenths == 0 || (self.max_code as usize) <= col_w_tenths {
                code.len()
            } else {
                code.iter()
                    .fold(0usize, |a, &t| a.saturating_add(wrapped_lines(t as usize, col_w_tenths)))
            },
        );
        finalize_estimate(
            (prose_lines as f32) * PROSE_LINE_H
                + (code_lines as f32) * CODE_LINE_H
                + (self.table_rows as f32) * TABLE_ROW_H,
        )
    }
}

const SUMMARY_SCRATCH_MAX_CAP: usize = 4096;

thread_local! {
    static SUMMARY_SCRATCH: RefCell<(Vec<u32>, Vec<u32>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}

struct SummaryBuild<'a> {
    prose: &'a mut Vec<u32>,
    code: &'a mut Vec<u32>,
    max_prose: u32,
    max_code: u32,
    code_fixed: u16,
    table_rows: u16,
}

impl MarkdownSink for SummaryBuild<'_> {
    #[inline]
    fn push_prose(&mut self, tenths: usize) {
        if tenths == 0 {
            return;
        }
        let t = tenths.min(u32::MAX as usize) as u32;
        self.prose.push(t);
        self.max_prose = self.max_prose.max(t);
    }

    #[inline]
    fn push_code(&mut self, wrappable: bool, body: &str) {
        if wrappable {
            let tenths = code_line_tenths(body);
            if tenths <= 1 {
                self.code_fixed = self.code_fixed.saturating_add(1);
            } else {
                let t = tenths.min(u32::MAX as usize) as u32;
                self.code.push(t);
                self.max_code = self.max_code.max(t);
            }
        } else {
            self.code_fixed = self.code_fixed.saturating_add(1);
        }
    }

    #[inline]
    fn push_table_row(&mut self) {
        self.table_rows = self.table_rows.saturating_add(1);
    }
}

impl SummaryBuild<'_> {
    fn finish(self) -> MarkdownSummary {
        let prose_len = self.prose.len().min(u16::MAX as usize) as u16;
        let total = self.prose.len() + self.code.len();
        let tenths = if total == 0 {
            Box::new([])
        } else {
            let mut out = Vec::with_capacity(total);
            out.extend_from_slice(self.prose);
            out.extend_from_slice(self.code);
            out.into_boxed_slice()
        };
        MarkdownSummary {
            tenths,
            max_prose: self.max_prose,
            max_code: self.max_code,
            prose_len,
            code_fixed: self.code_fixed,
            table_rows: self.table_rows,
        }
    }
}

fn scan_with_bufs(body: &str, prose: &mut Vec<u32>, code: &mut Vec<u32>) -> Option<MarkdownSummary> {
    struct Guard<'a>(&'a mut Vec<u32>, &'a mut Vec<u32>);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            self.0.clear();
            self.1.clear();
            if self.0.capacity() > SUMMARY_SCRATCH_MAX_CAP { self.0.shrink_to(SUMMARY_SCRATCH_MAX_CAP); }
            if self.1.capacity() > SUMMARY_SCRATCH_MAX_CAP { self.1.shrink_to(SUMMARY_SCRATCH_MAX_CAP); }
        }
    }
    prose.clear();
    code.clear();
    let g = Guard(prose, code);
    let mut build = SummaryBuild { prose: g.0, code: g.1, max_prose: 0, max_code: 0, code_fixed: 0, table_rows: 0 };
    scan_markdown(body, &mut build).then(|| build.finish())
}

fn scan_markdown_summary(body: &str) -> Option<MarkdownSummary> {
    SUMMARY_SCRATCH
        .try_with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                let (prose, code) = &mut *guard;
                scan_with_bufs(body, prose, code)
            } else {
                let (mut prose, mut code) = (Vec::new(), Vec::new());
                scan_with_bufs(body, &mut prose, &mut code)
            }
        })
        .unwrap_or_else(|_| {
            let (mut prose, mut code) = (Vec::new(), Vec::new());
            scan_with_bufs(body, &mut prose, &mut code)
        })
}

/// Retention state of a slot's width-independent [`MarkdownSummary`] payload.
#[derive(Default)]
enum SummaryState {
    /// Width- and wrap-independent summary available for re-evaluation at any width/wrap.
    Present(MarkdownSummary),
    /// Scanner bailed out (`None` height at every width and code-wrap setting for this `part_gen`).
    Bailout,
    /// Summary payload was dropped (active trim or payload cap) while retaining `(part_gen, cfg,
    /// height)` so same-width/wrap lookups still hit in O(1) without rescanning.
    #[default]
    Evicted,
}

#[derive(Default)]
struct EstSlot {
    part_gen: u64,
    cfg: u32,
    height: f32,
    summary: SummaryState,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<EstSlot>() <= 56);

impl EstSlot {
    #[inline]
    fn payload_bytes(&self) -> usize {
        match &self.summary {
            SummaryState::Present(s) => s.heap_bytes(),
            SummaryState::Bailout | SummaryState::Evicted => 0,
        }
    }
}

struct EstCache {
    slots: Vec<EstSlot>,
    payload_bytes: usize,
    evict_cursor: usize,
}

impl EstCache {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            payload_bytes: 0,
            evict_cursor: 0,
        }
    }

    fn lookup(
        &mut self,
        base: usize,
        raw_gen: u64,
        cfg: u32,
        col_w_tenths: usize,
        wrap_code: bool,
    ) -> Option<Option<f32>> {
        let set = self.slots.get_mut(base..base + EST_CACHE_WAYS)?;
        let way = set.iter().position(|slot| slot.part_gen == raw_gen)?;
        let hit = {
            let slot = &mut set[way];
            if slot.cfg == cfg {
                (slot.height >= MIN_ROW_ESTIMATE).then_some(slot.height)
            } else {
                let est = match &slot.summary {
                    SummaryState::Present(s) => s.eval(col_w_tenths, wrap_code),
                    SummaryState::Bailout => None,
                    SummaryState::Evicted => return None,
                };
                slot.cfg = cfg;
                slot.height = est.unwrap_or(0.0);
                est
            }
        };
        if way != 0 {
            set[..=way].rotate_right(1);
        }
        Some(hit)
    }

    fn evict_payload_to(&mut self, target_bytes: usize, skip_idx: usize) {
        if self.slots.is_empty() || self.payload_bytes <= target_bytes {
            return;
        }
        for _ in 0..EST_CACHE_SLOTS {
            if self.payload_bytes <= target_bytes {
                break;
            }
            let i = self.evict_cursor;
            self.evict_cursor = (i + 1) & (EST_CACHE_SLOTS - 1);
            if i == skip_idx {
                continue;
            }
            let freed = self.slots[i].payload_bytes();
            if freed > 0 {
                self.slots[i].summary = SummaryState::Evicted;
                self.payload_bytes = self.payload_bytes.saturating_sub(freed);
            }
        }
    }

    fn insert(
        &mut self,
        base: usize,
        part_gen: u64,
        cfg: u32,
        height: f32,
        summary: Option<MarkdownSummary>,
    ) -> bool {
        let need_hook = self.slots.is_empty();
        if need_hook {
            self.slots.resize_with(EST_CACHE_SLOTS, EstSlot::default);
        }
        // Occupied entries stay packed at the front of each set, so an empty slot never precedes a duplicate.
        let victim = self.slots[base..base + EST_CACHE_WAYS]
            .iter()
            .position(|slot| slot.part_gen == part_gen || slot.part_gen == 0)
            .unwrap_or(EST_CACHE_WAYS - 1);
        let idx = base + victim;
        let old_bytes = self.slots[idx].payload_bytes();
        self.payload_bytes = self.payload_bytes.saturating_sub(old_bytes);
        self.slots[idx] = EstSlot::default();
        let (summary, new_bytes) = match summary {
            Some(s) => {
                let bytes = s.heap_bytes();
                if bytes > EST_SUMMARY_MAX_BYTES {
                    (SummaryState::Evicted, 0)
                } else {
                    (SummaryState::Present(s), bytes)
                }
            }
            None => (SummaryState::Bailout, 0),
        };
        if new_bytes > 0 {
            self.evict_payload_to(EST_SUMMARY_MAX_BYTES - new_bytes, idx);
        }
        self.slots[idx] = EstSlot {
            part_gen,
            cfg,
            height,
            summary,
        };
        self.payload_bytes = self.payload_bytes.saturating_add(new_bytes);
        if victim != 0 {
            self.slots[base..=idx].rotate_right(1);
        }
        need_hook
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.slots.shrink_to_fit();
        self.payload_bytes = 0;
        self.evict_cursor = 0;
    }

    fn cache_bytes(&self) -> usize {
        self.slots
            .capacity()
            .saturating_mul(std::mem::size_of::<EstSlot>())
            .saturating_add(self.payload_bytes)
    }
}

thread_local! {
    static EST_CACHE: RefCell<EstCache> = const { RefCell::new(EstCache::new()) };
}

pub(super) fn cached_markdown_estimate(
    part_gen: Option<NonZeroU64>,
    body: &opencode_kit::model::ProseText,
    col_w_tenths: usize,
    wrap_code: bool,
) -> Option<f32> {
    if let Some(lines) = body.canonical_md_lines(col_w_tenths, wrap_code) {
        return lines.and_then(|n| finalize_estimate((n as f32) * PROSE_LINE_H));
    }
    let Some(g) = part_gen else {
        return body.with_prefix_str(ESTIMATE_MAX_BYTES, |s| {
            estimate_markdown(s, col_w_tenths, wrap_code)
        });
    };
    let (raw_gen, cfg) = (
        g.get(),
        ((col_w_tenths.min(0x7fff_ffff) as u32) << 1) | u32::from(wrap_code),
    );
    let base = est_set_base(raw_gen);
    if let Some(hit) =
        EST_CACHE.with_borrow_mut(|c| c.lookup(base, raw_gen, cfg, col_w_tenths, wrap_code))
    {
        return hit;
    }
    let summary = body.with_prefix_str(ESTIMATE_MAX_BYTES, scan_markdown_summary);
    let est = summary.as_ref().and_then(|s| s.eval(col_w_tenths, wrap_code));
    let need_hook =
        EST_CACHE.with_borrow_mut(|c| c.insert(base, raw_gen, cfg, est.unwrap_or(0.0), summary));
    if need_hook {
        ensure_rest_hook();
    }
    est
}

const _: () = assert!(USER_EST_SLOTS.is_power_of_two());

#[derive(Default)]
struct UserEstSlot {
    id: Box<str>,
    len: usize,
    content_sig: u64,
    mentions_sig: u64,
    width_px: u32,
    bubble_max_px: u32,
    extras_gen: u64,
    flags: u8,
    populated: bool,
    height: f32,
}

#[derive(Clone, Copy)]
struct UserEstKey {
    len: usize,
    content_sig: u64,
    mentions_sig: u64,
    width_px: u32,
    bubble_max_px: u32,
    extras_gen: u64,
    flags: u8,
}

struct UserEstCache {
    slots: Vec<UserEstSlot>,
}

impl UserEstCache {
    const fn new() -> Self {
        Self { slots: Vec::new() }
    }

    fn lookup(&self, idx: usize, id: &str, key: UserEstKey) -> Option<Option<f32>> {
        let slot = self.slots.get(idx)?;
        if !slot.populated
            || slot.len != key.len
            || slot.width_px != key.width_px
            || slot.bubble_max_px != key.bubble_max_px
            || slot.flags != key.flags
            || slot.extras_gen != key.extras_gen
            || slot.mentions_sig != key.mentions_sig
            || slot.content_sig != key.content_sig
            || &*slot.id != id
        {
            return None;
        }
        Some((slot.height >= MIN_ROW_ESTIMATE).then_some(slot.height))
    }

    fn insert(&mut self, idx: usize, id: &str, key: UserEstKey, height: f32) -> bool {
        let need_hook = self.slots.is_empty();
        if need_hook {
            self.slots.resize_with(USER_EST_SLOTS, UserEstSlot::default);
        }
        self.slots[idx] = UserEstSlot {
            id: Box::from(id),
            len: key.len,
            content_sig: key.content_sig,
            mentions_sig: key.mentions_sig,
            width_px: key.width_px,
            bubble_max_px: key.bubble_max_px,
            extras_gen: key.extras_gen,
            flags: key.flags,
            populated: true,
            height,
        };
        need_hook
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.slots.shrink_to_fit();
    }

    fn cache_bytes(&self) -> usize {
        let table = self.slots.capacity().saturating_mul(std::mem::size_of::<UserEstSlot>());
        let ids: usize = self.slots.iter().map(|s| s.id.len()).sum();
        table.saturating_add(ids)
    }
}

thread_local! {
    static USER_EST_CACHE: RefCell<UserEstCache> = const { RefCell::new(UserEstCache::new()) };
}

fn user_content_sig(text: &opencode_kit::model::ProseText) -> u64 {
    if text.is_settled() {
        return text.content_hash();
    }
    let Some(s) = text.as_live_str() else { return 0 };
    let mut h = FxHasher::default();
    s.as_bytes().hash(&mut h);
    h.finish()
}

fn user_mentions_sig(mentions: &[opencode_kit::mention::UserMention]) -> u64 {
    if mentions.is_empty() {
        return 0;
    }
    let mut h = FxHasher::default();
    mentions.len().hash(&mut h);
    for m in mentions {
        (m.range.start, m.range.end, &m.kind).hash(&mut h);
    }
    h.finish()
}

/// Cached conservative lower-bound height estimate for unmeasured `User` prompts, keyed on
/// `(msg_id, len, full content hash, mentions, width_px, bubble_max, flags, prompt_extras_gen)`
/// so unmeasured prompts are neither decompressed nor char-wrap re-scanned on row appends.
pub(super) fn cached_user_estimate(
    id: &str,
    text: &opencode_kit::model::ProseText,
    col_w: f32,
    fold_user: bool,
) -> Option<f32> {
    let len = text.len();
    if len == 0 {
        return None;
    }
    let oversized = len > crate::user_markdown::MAX_USER_MARKDOWN_BYTES;
    let user_md = crate::user_markdown::enabled();
    if user_md && len > ESTIMATE_MAX_BYTES && !oversized {
        return None;
    }
    let mentions = opencode_kit::mention::user_mentions(id);
    if !mentions.is_empty() {
        return None;
    }
    if (len <= ESTIMATE_MAX_BYTES && text.may_have_session_id())
        || (col_w * 0.82 < 342.0 && !opencode_kit::model::user_comments(id).is_empty())
    {
        return None;
    }
    let key = UserEstKey {
        len,
        content_sig: user_content_sig(text),
        mentions_sig: user_mentions_sig(&mentions),
        width_px: col_w.to_bits(),
        bubble_max_px: crate::style::bubble_max().to_bits(),
        extras_gen: opencode_kit::model::prompt_extras_generation(),
        flags: u8::from(fold_user) | (u8::from(user_md) << 1),
    };
    let mut h = FxHasher::default();
    (id, key.len, key.width_px, key.bubble_max_px, key.flags, key.mentions_sig).hash(&mut h);
    let idx = (h.finish() as usize) & (USER_EST_SLOTS - 1);
    if let Some(hit) = USER_EST_CACHE.with_borrow(|c| c.lookup(idx, id, key)) {
        return hit;
    }
    let cached_scan = user_md
        .then(|| crate::user_markdown::scan_prose_cached(text))
        .flatten();
    let est = if cached_scan.is_some_and(crate::user_markdown::UserMarkdownScan::has_markdown) {
        None
    } else {
        // Decode `ColdStr` at most once (bounded to `ESTIMATE_MAX_BYTES`) into TLS scratch on cold
        // misses; `user_md` already returned `None` above when `len > ESTIMATE_MAX_BYTES`.
        text.with_prefix_str(ESTIMATE_MAX_BYTES, |text_slice| {
            let is_md = user_md
                && cached_scan.map_or_else(
                    || {
                        let hash = if text.is_settled() {
                            key.content_sig
                        } else {
                            crate::user_markdown::content_hash(text_slice)
                        };
                        crate::user_markdown::scan_str_with_hash(text_slice, hash).has_markdown()
                    },
                    crate::user_markdown::UserMarkdownScan::has_markdown,
                );
            if is_md {
                None
            } else {
                estimate_user(id, text_slice, col_w, fold_user, oversized)
            }
        })
    };
    let need_hook = USER_EST_CACHE.with_borrow_mut(|c| c.insert(idx, id, key, est.unwrap_or(0.0)));
    if need_hook {
        ensure_rest_hook();
    }
    est
}

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    EST_CACHE.with(|c| {
        if let Ok(mut cache) = c.try_borrow_mut() {
            if full_rest || !has_active {
                cache.clear();
            } else {
                cache.evict_payload_to(EST_SUMMARY_MAINT_BYTES, usize::MAX);
            }
        }
    });
    if full_rest || !has_active {
        USER_EST_CACHE.with(|c| {
            if let Ok(mut cache) = c.try_borrow_mut() {
                cache.clear();
            }
        });
        SUMMARY_SCRATCH.with(|c| {
            if let Ok(mut guard) = c.try_borrow_mut() {
                guard.0.clear();
                guard.0.shrink_to_fit();
                guard.1.clear();
                guard.1.shrink_to_fit();
            }
        });
    }
}

pub(super) fn cache_bytes() -> usize {
    let md = EST_CACHE.with(|c| c.try_borrow().map_or(0, |cache| cache.cache_bytes()));
    let user = USER_EST_CACHE.with(|c| c.try_borrow().map_or(0, |cache| cache.cache_bytes()));
    let scratch = SUMMARY_SCRATCH.with(|c| {
        c.try_borrow().map_or(0, |g| {
            g.0.capacity()
                .saturating_add(g.1.capacity())
                .saturating_mul(std::mem::size_of::<u32>())
        })
    });
    md.saturating_add(user).saturating_add(scratch)
}
