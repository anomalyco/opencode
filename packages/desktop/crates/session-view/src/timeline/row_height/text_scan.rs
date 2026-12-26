//! Incremental, single-pass content scanner and streamable SipHash for `Part::Text` and
//! `Part::Reasoning`.
//!
//! Replaces 9 separate full-body substring passes and full-body `DefaultHasher` re-hashing on
//! every streamed token with:
//! - One fused byte pass over `body` for cold/settled rows (cached in a 4-way set-associative
//!   8,192-slot LRU keyed by `Assistant::part_gen` with O(1) eviction),
//! - An explicit `LiveState` machine (`step_live`) that consumes verified `(append_epoch, prev_len)`
//!   proofs from `opencode_kit::model::Transcript::{text,reasoning}_append_proof` to advance
//!   strictly over `&body[cursor.scanned_len..]` in `O(delta)` with `0 B` prefix copy, zero
//!   `starts_with` verification, and no `128 KiB` cliff (falling back cleanly to exact prefix
//!   comparison / full scan whenever no proof is available, an epoch advances, or the text shrinks),
//!   and
//! - An explicit `PacedState` machine (`step_paced`) for Adaptive Drip prefixes so paced frames
//!   compute exact prefix flags and hashes in `O(1)` while held steady and `O(revealed_delta)` on
//!   advance without thrashing `LIVE_SCAN`.

mod live;
mod reply;
use reply::Reply;
pub(in crate::timeline) use reply::{reply_facts, thought_facts};

use std::cell::RefCell;
use std::hash::DefaultHasher;
use std::num::NonZeroU64;

use opencode_kit::model::TextAppendProof;

use super::super::lru::ensure_rest_hook;
use super::text_scan_bytes::{LineState, TableState, advance_incremental, compute_full, compute_full_parts};
use live::{LiveEffect, LiveEvent, LiveState, step_live};

pub(in crate::timeline) const FLAG_UI: u16 = 1 << 0;
pub(in crate::timeline) const FLAG_MERMAID: u16 = 1 << 1;
pub(in crate::timeline) const FLAG_FENCE: u16 = 1 << 2;
pub(in crate::timeline) const FLAG_MATH: u16 = 1 << 3;
pub(in crate::timeline) const FLAG_IMG: u16 = 1 << 4;
pub(in crate::timeline) const FLAG_LINK: u16 = 1 << 5;
pub(in crate::timeline) const FLAG_SES: u16 = 1 << 6;
pub(in crate::timeline) const FLAG_TICK: u16 = 1 << 7;
pub(in crate::timeline) const FLAG_VIDEO: u16 = 1 << 8;
pub(in crate::timeline) const FLAG_PIPE: u16 = 1 << 9;
pub(in crate::timeline) const FLAG_INDENT_FENCE: u16 = 1 << 10;
pub(in crate::timeline) const FLAG_SES_RAW: u16 = 1 << 11;
/// Whether `group_hash::may_have_table` holds (a GFM delimiter line after line 0), or a chip
/// rewrite may have introduced one on a pipe-containing reply. Shares bit 12 with
/// `text_scan_bytes`'s private `MONO_INLINE_MATH` helper (stripped by `PUBLIC_MONO_MASK` before
/// populating `TextScan::flags`).
pub(in crate::timeline) const FLAG_TABLE: u16 = 1 << 12;
/// Whether the body contains a bare CR (`\r` not followed by `\n`). Shares bit 13 with
/// `text_scan_bytes`'s private `MONO_MATH_WORD` helper (stripped by `PUBLIC_MONO_MASK` before
/// populating `TextScan::flags`).
pub(super) const FLAG_BARE_CR: u16 = 1 << 13;
// Bits 12..=14 are internal monotonic helpers in `text_scan_bytes::mono_flags` only.
pub(in crate::timeline) const FLAG_DISPLAY_MATH: u16 = 1 << 15;

/// 4-way set-associative slot count (`2048` sets × `4` ways) replacing the 512-entry O(N)-evict
/// `SessionLru` so mounted settled rows across multiple large tabs do not thrash or scan on evict.
const TEXT_SCAN_WAYS: usize = 4;
const TEXT_SCAN_SLOTS: usize = 8192;
const TEXT_SCAN_SETS: usize = TEXT_SCAN_SLOTS / TEXT_SCAN_WAYS;
const TEXT_SCAN_SHIFT: u32 = u64::BITS - TEXT_SCAN_SETS.trailing_zeros();

const _: () = {
    assert!(TEXT_SCAN_WAYS.is_power_of_two());
    assert!(TEXT_SCAN_SLOTS.is_power_of_two());
    assert!(TEXT_SCAN_SLOTS >= TEXT_SCAN_WAYS);
    assert!(TEXT_SCAN_SETS * TEXT_SCAN_WAYS == TEXT_SCAN_SLOTS);
    assert!(TEXT_SCAN_SETS > 1);
    assert!(TEXT_SCAN_SETS.is_power_of_two());
};

#[derive(Clone, Copy, Default)]
struct TextScanSlot {
    part_gen: u64,
    hash: u64,
    flags: u16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<TextScanSlot>() <= 24);

#[inline]
fn scan_set_base(raw_gen: u64) -> usize {
    (raw_gen.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> TEXT_SCAN_SHIFT) as usize * TEXT_SCAN_WAYS
}

struct TextScanCache {
    slots: Vec<TextScanSlot>,
}

impl TextScanCache {
    const fn new() -> Self {
        Self { slots: Vec::new() }
    }

    fn lookup(&mut self, part_gen: NonZeroU64) -> Option<TextScan> {
        let raw_gen = part_gen.get();
        let base = scan_set_base(raw_gen);
        let set = self.slots.get_mut(base..base + TEXT_SCAN_WAYS)?;
        let way = set.iter().position(|slot| slot.part_gen == raw_gen)?;
        let scan = TextScan {
            flags: set[way].flags,
            hash: set[way].hash,
        };
        if way != 0 {
            set[..=way].rotate_right(1);
        }
        Some(scan)
    }

    fn insert(&mut self, part_gen: NonZeroU64, scan: TextScan) -> bool {
        let need_hook = self.slots.is_empty();
        if need_hook {
            self.slots.resize_with(TEXT_SCAN_SLOTS, TextScanSlot::default);
        }
        let raw_gen = part_gen.get();
        let base = scan_set_base(raw_gen);
        let set = &mut self.slots[base..base + TEXT_SCAN_WAYS];
        // Occupied entries stay packed at the front of each set, so an empty slot never precedes a duplicate.
        let victim = set
            .iter()
            .position(|slot| slot.part_gen == raw_gen || slot.part_gen == 0)
            .unwrap_or(TEXT_SCAN_WAYS - 1);
        set[victim] = TextScanSlot {
            part_gen: raw_gen,
            hash: scan.hash,
            flags: scan.flags,
        };
        if victim != 0 {
            set[..=victim].rotate_right(1);
        }
        need_hook
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.slots.shrink_to_fit();
    }

    fn cache_bytes(&self) -> usize {
        self.slots.capacity().saturating_mul(size_of::<TextScanSlot>())
    }
}

/// Cached content-flag bitmask and full-body hash for a `Part::Text`.
#[derive(Clone, Copy)]
pub(in crate::timeline) struct TextScan {
    pub(in crate::timeline) flags: u16,
    pub(in crate::timeline) hash: u64,
}

impl TextScan {
    #[inline]
    pub(in crate::timeline) fn has(self, bit: u16) -> bool {
        self.flags & bit != 0
    }

    /// Builds [`crate::style::MarkdownHints`] from this scan's pre-computed content flags.
    #[inline]
    pub(in crate::timeline) fn markdown_hints(self) -> crate::style::MarkdownHints {
        let has_fence = self.has(FLAG_FENCE);
        crate::style::MarkdownHints {
            has_pipe: self.has(FLAG_PIPE),
            has_img: self.has(FLAG_IMG),
            has_link: self.has(FLAG_LINK),
            has_ses_raw: self.has(FLAG_SES_RAW),
            has_fence,
            // `FLAG_DISPLAY_MATH` also latches on `&`/`\`-escaped fence info tags (e.g. `merm&#97;id`),
            // and `FLAG_BARE_CR` guards bare-CR line endings that `scan_fence_lines` does not split.
            has_mermaid: self.has(FLAG_MERMAID)
                || (has_fence && (self.has(FLAG_DISPLAY_MATH) || self.has(FLAG_BARE_CR))),
        }
    }
}

/// Incremental scan cursor covering bytes `0..scanned_len` of one `Part::Text` (reply metadata is lazy).
struct IncrementalCursor {
    scanned_len: usize,
    reply: Option<Box<Reply>>,
    hasher: DefaultHasher,
    mono_flags: u16,
    settled_flags: u8,
    table_state: TableState,
    line_state: LineState,
    last_nl: usize,
    scan: TextScan,
}

impl IncrementalCursor {
    fn reply_bytes(&self) -> usize {
        self.reply.as_ref().map_or(0, |r| size_of::<Reply>() + r.split.heap_bytes())
    }

    fn from_full(body: &str) -> Self {
        let (scan, hasher, mono_flags, settled_flags, line_state, table_state, last_nl) =
            compute_full_parts(body);
        Self {
            scanned_len: body.len(),
            reply: None,
            hasher,
            mono_flags,
            settled_flags,
            table_state,
            line_state,
            last_nl,
            scan,
        }
    }

    /// Advances strictly across `&body[self.scanned_len..]` in `O(delta)`. Caller guarantees
    /// `body.len() >= self.scanned_len` and prefix identity via `TextAppendProof` or `starts_with`.
    fn advance(&mut self, body: &str) -> TextScan {
        if body.len() == self.scanned_len {
            return self.scan;
        }
        let next = advance_incremental(
            body,
            self.scanned_len,
            &mut self.hasher,
            &mut self.mono_flags,
            &mut self.settled_flags,
            &mut self.line_state,
            &mut self.table_state,
            &mut self.last_nl,
        );
        self.scanned_len = body.len();
        self.scan = next;
        next
    }
}

/// Explicit state machine for the active Adaptive Drip paced prefix (`&body[..paced_len]`).
enum PacedState {
    Empty,
    Verified {
        epoch: NonZeroU64,
        cursor: IncrementalCursor,
    },
}

enum PacedEvent<'a> {
    Prefix { epoch: NonZeroU64, body: &'a str },
    Trim,
}

thread_local! {
    static TEXT_SCANS: RefCell<TextScanCache> = const { RefCell::new(TextScanCache::new()) };
    static LIVE_SCAN: RefCell<LiveState> = const { RefCell::new(LiveState::Empty) };
    static PACED_SCAN: RefCell<PacedState> = const { RefCell::new(PacedState::Empty) };
}

fn step_paced(state: &mut PacedState, event: PacedEvent<'_>) -> (Option<TextScan>, bool) {
    match event {
        PacedEvent::Trim => {
            *state = PacedState::Empty;
            (None, false)
        }
        PacedEvent::Prefix { epoch, body } => {
            if let PacedState::Verified { epoch: cur, cursor } = state
                && *cur == epoch
                && body.len() >= cursor.scanned_len
            {
                return (Some(cursor.advance(body)), false);
            }
            let cursor = IncrementalCursor::from_full(body);
            let scan = cursor.scan;
            *state = PacedState::Verified { epoch, cursor };
            (Some(scan), true)
        }
    }
}

fn run_live_effect(effect: LiveEffect) {
    match effect {
        LiveEffect::None => {}
        LiveEffect::EnsureRestHook => ensure_rest_hook(),
        LiveEffect::Promote(g, scan) => {
            if TEXT_SCANS.with_borrow_mut(|m| m.insert(g, scan)) {
                ensure_rest_hook();
            }
        }
    }
}

/// Returns cached content flags and body hash keyed by authoritative `Assistant::part_gen`.
/// When `proof` carries a verified `Transcript::{text,reasoning}_append_proof` epoch, streaming
/// (`live`) and coalesced settle transitions advance strictly over `&body[scanned_len..]` in
/// `O(delta)` with `0 B` prefix copy and no `128 KiB` cliff; otherwise falls back to exact prefix
/// compare / full scan so replacements and same-length middle rewrites never produce stale flags
/// or hashes.
pub(in crate::timeline) fn text_scan(
    part_gen: Option<NonZeroU64>,
    proof: Option<TextAppendProof>,
    body: &str,
    live: bool,
) -> TextScan {
    let Some(g) = part_gen else {
        return compute_full(body);
    };
    if live {
        let (scan, effect) = LIVE_SCAN
            .with_borrow_mut(|state| step_live(state, LiveEvent::Stream { g, proof, body }));
        run_live_effect(effect);
        return scan.unwrap_or_else(|| compute_full(body));
    }
    if let Some(hit) = TEXT_SCANS.with_borrow_mut(|m| m.lookup(g)) {
        return hit;
    }
    let (promoted, effect) =
        LIVE_SCAN.with_borrow_mut(|state| step_live(state, LiveEvent::Settle { g, proof, body }));
    run_live_effect(effect);
    if let Some(scan) = promoted {
        return scan;
    }
    let scan = compute_full(body);
    if TEXT_SCANS.with_borrow_mut(|m| m.insert(g, scan)) {
        ensure_rest_hook();
    }
    scan
}

/// Like [`text_scan`], avoiding decompressing settled [`opencode_kit::model::ProseText`] on
/// `TEXT_SCANS` cache hits.
pub(in crate::timeline) fn text_scan_prose(
    part_gen: Option<NonZeroU64>,
    proof: Option<TextAppendProof>,
    body: &opencode_kit::model::ProseText,
    live: bool,
) -> TextScan {
    if !live
        && let Some(g) = part_gen
        && let Some(hit) = TEXT_SCANS.with_borrow_mut(|m| m.lookup(g))
    {
        return hit;
    }
    body.with_str(|s| text_scan(part_gen, proof, s, live))
}

/// Resolves a sound `TextScan` (exact flags and prefix hash) for an Adaptive Drip paced prefix
/// `body` (`body.len() <= full_len`) without thrashing `LIVE_SCAN`.
pub(in crate::timeline) fn text_scan_prefix(
    full_scan: Option<TextScan>,
    proof: Option<TextAppendProof>,
    body: &str,
    full_len: usize,
) -> Option<TextScan> {
    if body.len() == full_len {
        return full_scan;
    }
    let p = proof?;
    if body.len() > full_len || p.prev_len > full_len {
        return None;
    }
    let (scan, need_hook) = PACED_SCAN.with_borrow_mut(|state| {
        step_paced(
            state,
            PacedEvent::Prefix {
                epoch: p.epoch,
                body,
            },
        )
    });
    if need_hook {
        ensure_rest_hook();
    }
    scan
}

/// Only borrow a checkpoint from the exact verified slice that owns it. A
/// shorter reveal, a dropped proof or a rewritten Markdown body starts cold.
pub(in crate::timeline) fn with_reply<T>(
    epoch: Option<u64>,
    len: usize,
    read: impl Fn(&mut Reply) -> T,
) -> T {
    if let Some(epoch) = epoch {
        let live = LIVE_SCAN.with_borrow_mut(|state| {
            let cursor = state.verified_slice(epoch, len)?;
            Some(read(cursor.reply.get_or_insert_default()))
        });
        if let Some(value) = live {
            return value;
        }
        let paced = PACED_SCAN.with_borrow_mut(|state| {
            if let PacedState::Verified { epoch: id, cursor } = state
                && id.get() == epoch && cursor.scanned_len == len
            {
                return Some(read(cursor.reply.get_or_insert_default()));
            }
            None
        });
        if let Some(value) = paced {
            return value;
        }
    }
    read(&mut Reply::default())
}

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    if full_rest || !has_active {
        TEXT_SCANS.with(|c| {
            if let Ok(mut m) = c.try_borrow_mut() {
                m.clear();
            }
        });
    }
    LIVE_SCAN.with(|c| {
        if let Ok(mut s) = c.try_borrow_mut() {
            let (_, effect) = step_live(&mut s, LiveEvent::Trim);
            run_live_effect(effect);
        }
    });
    PACED_SCAN.with(|c| {
        if let Ok(mut s) = c.try_borrow_mut() {
            let _ = step_paced(&mut s, PacedEvent::Trim);
        }
    });
}

pub(super) fn cache_bytes() -> usize {
    TEXT_SCANS
        .with(|c| c.try_borrow().map_or(0, |m| m.cache_bytes()))
        .saturating_add(PACED_SCAN.with(|c| c.try_borrow().map_or(0, |s| match &*s {
            PacedState::Verified { cursor, .. } => cursor.reply_bytes(),
            PacedState::Empty => 0,
        })))
        .saturating_add(LIVE_SCAN.with(|c| c.try_borrow().map_or(0, |s| s.heap_bytes())))
}
