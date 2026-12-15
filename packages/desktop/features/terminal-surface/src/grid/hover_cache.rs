//! Row-identity 2-slot LRU cache for hovered terminal link spans and URL checks, shared between
//! pointer move/leave handling (`pointer.rs`) and screen painting (`paint.rs`).
//!
//! Keyed by the hovered logical soft-wrapped line's `(first_row, row_count, combined_id,
//! combined_hash, snap.cols, col, row)` rather than whole-screen `content_gen`, so 2 Hz cursor
//! blinks and 120-240 Hz PTY output on non-hovered rows hit in O(1) with zero link scans and zero
//! heap allocations.

use std::cell::RefCell;
use std::rc::Rc;

use terminal::TerminalSnapshot;

use crate::links;

/// Zero-allocation cached link runs for a hovered cell: empty and single-row links live inline
/// without heap allocation, while multi-row soft-wrapped links share an `Rc` slice.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) enum HoverSpans {
    #[default]
    Empty,
    Single((u16, u16, u16)),
    Multi(Rc<[(u16, u16, u16)]>),
}

impl HoverSpans {
    #[inline]
    pub(super) fn as_slice(&self) -> &[(u16, u16, u16)] {
        match self {
            Self::Empty => &[],
            Self::Single(run) => std::slice::from_ref(run),
            Self::Multi(runs) => runs,
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    fn from_vec(v: Vec<(u16, u16, u16)>) -> Self {
        match v.as_slice() {
            [] => Self::Empty,
            &[run] => Self::Single(run),
            _ => Self::Multi(Rc::from(v)),
        }
    }

    fn estimated_bytes(&self) -> usize {
        match self {
            Self::Empty | Self::Single(_) => 0,
            Self::Multi(runs) => {
                std::mem::size_of::<usize>()
                    .saturating_mul(2)
                    .saturating_add(runs.len().saturating_mul(std::mem::size_of::<(u16, u16, u16)>()))
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LineKey {
    combined_id: u128,
    combined_hash: u64,
    row_count: u32,
    first_row: u16,
    cols: u16,
    col: u16,
    row: u16,
}

#[inline]
fn mix_u64(acc: u64, val: u64) -> u64 {
    (acc ^ val).wrapping_mul(0x0100_0000_01b3)
}

#[inline]
fn mix_u128(acc: u128, val: u128) -> u128 {
    let lo = mix_u64(acc as u64, val as u64);
    let hi = mix_u64((acc >> 64) as u64, (val >> 64) as u64 ^ lo.rotate_left(17));
    u128::from(lo) | (u128::from(hi) << 64)
}

/// Computes the identity key of the logical soft-wrapped line containing `(col, row)`, walking
/// backwards and forwards across `wrapped` flags so multi-row URLs invalidate accurately.
#[inline]
fn line_key(snap: &TerminalSnapshot, col: u16, row: u16) -> Option<LineKey> {
    let rows = &snap.screen_rows;
    let r = usize::from(row);
    rows.get(r)?;
    let mut first = r;
    while first > 0 && rows[first - 1].wrapped {
        first -= 1;
    }
    let mut last = r;
    while rows[last].wrapped && last + 1 < rows.len() {
        last += 1;
    }
    let first_data = &rows[first];
    let mut combined_id = first_data.id;
    let mut combined_hash = first_data.content_hash;
    for row_data in &rows[first + 1..=last] {
        combined_id = mix_u128(combined_id, row_data.id);
        combined_hash = mix_u64(combined_hash, row_data.content_hash);
    }
    Some(LineKey {
        combined_id,
        combined_hash,
        row_count: (last - first + 1) as u32,
        first_row: first as u16,
        cols: snap.cols,
        col,
        row,
    })
}

#[derive(Default)]
struct HoverSpanEntry {
    ws_key: String,
    tab_id: String,
    key: Option<LineKey>,
    is_url: Option<bool>,
    span: Option<HoverSpans>,
}

impl HoverSpanEntry {
    #[inline]
    fn matches(&self, ws_key: &str, tab_id: &str, key: LineKey) -> bool {
        self.key == Some(key) && self.tab_id == tab_id && self.ws_key == ws_key
    }

    fn reset(&mut self, ws_key: &str, tab_id: &str, key: LineKey) {
        self.ws_key.clear();
        self.ws_key.push_str(ws_key);
        if self.ws_key.capacity() > 128 && self.ws_key.len() <= 64 {
            self.ws_key.shrink_to(64);
        }
        self.tab_id.clear();
        self.tab_id.push_str(tab_id);
        if self.tab_id.capacity() > 64 && self.tab_id.len() <= 32 {
            self.tab_id.shrink_to(32);
        }
        self.key = Some(key);
        self.is_url = None;
        self.span = None;
    }

    fn clear(&mut self) {
        self.ws_key.clear();
        self.ws_key.shrink_to(0);
        self.tab_id.clear();
        self.tab_id.shrink_to(0);
        self.key = None;
        self.is_url = None;
        self.span = None;
    }
}

/// Bounded 2-slot LRU cache keyed by logical-line identity so stationary hover across streaming
/// output, cursor blinks, and pointer motion across adjacent cells never re-scans unchanged spans.
#[derive(Default)]
struct HoverSpanCache {
    slots: [HoverSpanEntry; 2],
    next_evict: usize,
}

impl HoverSpanCache {
    fn find_or_alloc(
        &mut self,
        ws_key: &str,
        tab_id: &str,
        key: LineKey,
        avoid_slot: Option<usize>,
    ) -> usize {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.matches(ws_key, tab_id, key) {
                self.next_evict = i ^ 1;
                return i;
            }
        }
        let idx = match avoid_slot {
            Some(avoid) => avoid ^ 1,
            None => self.next_evict & 1,
        };
        self.next_evict = idx ^ 1;
        self.slots[idx].reset(ws_key, tab_id, key);
        idx
    }

    fn ensure_span(
        &mut self,
        ws_key: &str,
        tab_id: &str,
        snap: &TerminalSnapshot,
        key: LineKey,
        avoid_slot: Option<usize>,
    ) -> usize {
        let idx = self.find_or_alloc(ws_key, tab_id, key, avoid_slot);
        let slot = &mut self.slots[idx];
        if slot.span.is_none() {
            slot.span = Some(HoverSpans::from_vec(links::span(snap, key.col, key.row)));
        }
        idx
    }
}

thread_local! {
    static HOVER_SPAN_CACHE: RefCell<HoverSpanCache> = RefCell::new(HoverSpanCache::default());
}

/// Cached [`links::is_url_at`] lookup keyed by the hovered logical line's row identity.
pub(super) fn is_url_at(
    ws_key: &str,
    tab_id: &str,
    snap: &TerminalSnapshot,
    col: u16,
    row: u16,
) -> bool {
    let Some(key) = line_key(snap, col, row) else {
        return false;
    };
    HOVER_SPAN_CACHE.with_borrow_mut(|cache| {
        let idx = cache.find_or_alloc(ws_key, tab_id, key, None);
        *cache.slots[idx]
            .is_url
            .get_or_insert_with(|| links::is_url_at(snap, col, row))
    })
}

/// Cached [`links::span`] lookup keyed by the hovered logical line's row identity.
pub(super) fn span(
    ws_key: &str,
    tab_id: &str,
    snap: &TerminalSnapshot,
    col: u16,
    row: u16,
) -> HoverSpans {
    let Some(key) = line_key(snap, col, row) else {
        return HoverSpans::Empty;
    };
    HOVER_SPAN_CACHE.with_borrow_mut(|cache| {
        let idx = cache.ensure_span(ws_key, tab_id, snap, key, None);
        cache.slots[idx].span.clone().unwrap_or_default()
    })
}

/// Returns whether moving hover from `was` to `now` draws the exact same link underline and cursor
/// state, probing `was` first so the 2-slot LRU preserves both cells without evicting `was`.
pub(super) fn spans_match_for_hover(
    ws_key: &str,
    tab_id: &str,
    snap: &TerminalSnapshot,
    was: (u16, u16),
    now: (u16, u16),
    same_follow: bool,
) -> bool {
    let was_key = line_key(snap, was.0, was.1);
    let now_key = line_key(snap, now.0, now.1);
    HOVER_SPAN_CACHE.with_borrow_mut(|cache| {
        let was_idx = was_key.map(|k| cache.ensure_span(ws_key, tab_id, snap, k, None));
        let now_idx = now_key.map(|k| cache.ensure_span(ws_key, tab_id, snap, k, was_idx));
        let was_slice = was_idx
            .and_then(|i| cache.slots[i].span.as_ref())
            .map_or(&[], HoverSpans::as_slice);
        let now_slice = now_idx
            .and_then(|i| cache.slots[i].span.as_ref())
            .map_or(&[], HoverSpans::as_slice);
        now_slice == was_slice && (now_slice.is_empty() || same_follow)
    })
}

/// Drops any cached hover span slot belonging to a closed, exited, or hidden tab.
pub(super) fn evict_tab(tab_id: &str) {
    HOVER_SPAN_CACHE.with_borrow_mut(|cache| {
        for slot in &mut cache.slots {
            if slot.tab_id == tab_id {
                slot.clear();
            }
        }
    });
}

/// Drops cached hover span slots for tabs where `is_visible(tab_id)` returns `false`.
pub(super) fn retain_tabs(is_visible: &impl Fn(&str) -> bool) {
    HOVER_SPAN_CACHE.with_borrow_mut(|cache| {
        for slot in &mut cache.slots {
            if slot.key.is_some() && !is_visible(&slot.tab_id) {
                slot.clear();
            }
        }
    });
}

/// Approximate heap bytes retained by the thread-local hover link span cache.
pub(super) fn estimated_bytes() -> usize {
    HOVER_SPAN_CACHE.with_borrow(|cache| {
        cache
            .slots
            .iter()
            .map(|slot| {
                slot.ws_key
                    .capacity()
                    .saturating_add(slot.tab_id.capacity())
                    .saturating_add(slot.span.as_ref().map_or(0, HoverSpans::estimated_bytes))
            })
            .fold(0usize, usize::saturating_add)
    })
}