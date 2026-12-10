//! Incremental, single-pass content scanner and streamable SipHash for `Part::Text` and
//! `Part::Reasoning`.
//!
//! Replaces 9 separate full-body substring passes and full-body `DefaultHasher` re-hashing on
//! every streamed token with:
//! - One fused byte pass over `body` for cold/settled rows (cached in a 512-entry LRU keyed by
//!   `Assistant::part_gen`),
//! - An explicit `LiveState` machine (`step_live`) that consumes verified `(append_epoch, prev_len)`
//!   proofs from `opencode_kit::model::Transcript::{text,reasoning}_append_proof` to advance
//!   strictly over `&body[cursor.scanned_len..]` in `O(delta)` with `0 B` prefix copy, zero
//!   `starts_with` verification, and no `128 KiB` cliff (falling back cleanly to exact prefix
//!   comparison / full scan whenever no proof is available, an epoch advances, or the text shrinks),
//!   and
//! - An explicit `PacedState` machine (`step_paced`) for Adaptive Drip prefixes so paced frames
//!   compute exact prefix flags and hashes in `O(1)` while held steady and `O(revealed_delta)` on
//!   advance without thrashing `LIVE_SCAN`.

use std::cell::RefCell;
use std::hash::DefaultHasher;
use std::num::NonZeroU64;

use opencode_kit::model::TextAppendProof;

use super::super::lru::{SessionLru, ensure_rest_hook};
use super::text_scan_bytes::{advance_incremental, compute_full, compute_full_parts};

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

/// Hard byte cap on the unverified fallback prefix buffer retained in TLS when no `TextAppendProof`
/// is provided. Verified streaming parts never allocate a prefix buffer and have no size cliff.
const MAX_LIVE_PREFIX_BYTES: usize = 128 * 1024;
/// Minimum prefix length required before a settled-row miss with a new `part_gen` can adopt and
/// clear an unverified `LIVE_SCAN` slot (avoids evicting a live 1-word stream when scrolling).
const MIN_SETTLE_ADOPT_LEN: usize = 16;
/// Concurrent verified live streaming slots (covers interleaved tabs & split panes).
const MAX_VERIFIED_SLOTS: usize = 4;
const TEXT_SCAN_KEPT: usize = 512;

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
        crate::style::MarkdownHints {
            has_pipe: self.has(FLAG_PIPE),
            has_img: self.has(FLAG_IMG),
            has_link: self.has(FLAG_LINK),
            has_ses_raw: self.has(FLAG_SES_RAW),
            has_fence: self.has(FLAG_FENCE),
        }
    }
}

/// Incremental scan cursor covering bytes `0..scanned_len` of one `Part::Text` (`0 B` heap).
struct IncrementalCursor {
    scanned_len: usize,
    hasher: DefaultHasher,
    mono_flags: u16,
    settled_mermaid: bool,
    last_nl: usize,
    scan: TextScan,
}

impl IncrementalCursor {
    fn from_full(body: &str) -> Self {
        let (scan, hasher, mono_flags, settled_mermaid, last_nl) = compute_full_parts(body);
        Self {
            scanned_len: body.len(),
            hasher,
            mono_flags,
            settled_mermaid,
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
            &mut self.settled_mermaid,
            &mut self.last_nl,
        );
        self.scanned_len = body.len();
        self.scan = next;
        next
    }
}

struct VerifiedSlot {
    part_gen: NonZeroU64,
    epoch: NonZeroU64,
    used: u64,
    cursor: IncrementalCursor,
}

struct VerifiedLive {
    slots: [Option<VerifiedSlot>; MAX_VERIFIED_SLOTS],
    clock: u64,
}

/// Explicit state machine for active streaming `Part::Text` scan slots.
enum LiveState {
    Empty,
    /// Verified append-only lineage (zero prefix copy, zero `starts_with`, no `128 KiB` cliff).
    Verified(Box<VerifiedLive>),
    /// Unverified fallback for callers without `TextAppendProof` (`<= 128 KiB` prefix copy).
    Unverified {
        part_gen: NonZeroU64,
        prefix: String,
        cursor: IncrementalCursor,
    },
    /// Unverified stream exceeding `MAX_LIVE_PREFIX_BYTES`.
    Oversized {
        part_gen: NonZeroU64,
        scan: TextScan,
    },
}

enum LiveEvent<'a> {
    Stream {
        g: NonZeroU64,
        proof: Option<TextAppendProof>,
        body: &'a str,
    },
    Settle {
        g: NonZeroU64,
        proof: Option<TextAppendProof>,
        body: &'a str,
    },
    Trim,
}

enum LiveEffect {
    None,
    EnsureRestHook,
    Promote(NonZeroU64, TextScan),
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

impl LiveState {
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Verified(_) => size_of::<VerifiedLive>(),
            Self::Unverified { prefix, .. } => prefix.capacity(),
            Self::Empty | Self::Oversized { .. } => 0,
        }
    }
}

thread_local! {
    static TEXT_SCANS: RefCell<SessionLru<NonZeroU64, TextScan, TEXT_SCAN_KEPT>> = RefCell::new(SessionLru::new());
    static LIVE_SCAN: RefCell<LiveState> = const { RefCell::new(LiveState::Empty) };
    static PACED_SCAN: RefCell<PacedState> = const { RefCell::new(PacedState::Empty) };
}

/// Geometric growth capped at `cap` so `prefix.capacity()` never overshoots `MAX_LIVE_PREFIX_BYTES`.
fn push_str_capped(buf: &mut String, s: &str, cap: usize) {
    let needed = buf.len() + s.len();
    if needed > buf.capacity() {
        let target = buf
            .capacity()
            .max(256)
            .saturating_mul(2)
            .max(needed)
            .min(cap);
        buf.reserve_exact(target - buf.len());
    }
    buf.push_str(s);
}

fn verified_state_one(
    part_gen: NonZeroU64,
    epoch: NonZeroU64,
    cursor: IncrementalCursor,
) -> LiveState {
    LiveState::Verified(Box::new(VerifiedLive {
        slots: [
            Some(VerifiedSlot {
                part_gen,
                epoch,
                used: 1,
                cursor,
            }),
            None,
            None,
            None,
        ],
        clock: 1,
    }))
}

fn step_verified_stream(
    live: &mut VerifiedLive,
    g: NonZeroU64,
    p: TextAppendProof,
    body: &str,
) -> TextScan {
    if let Some(slot) = live.slots.iter_mut().flatten().find(|s| s.epoch == p.epoch) {
        live.clock = live.clock.wrapping_add(1);
        slot.used = live.clock;
        if slot.part_gen == g && body.len() == slot.cursor.scanned_len {
            return slot.cursor.scan;
        }
        if body.len() >= slot.cursor.scanned_len {
            let next = slot.cursor.advance(body);
            slot.part_gen = g;
            return next;
        }
        slot.cursor = IncrementalCursor::from_full(body);
        slot.part_gen = g;
        return slot.cursor.scan;
    }
    let cursor = IncrementalCursor::from_full(body);
    let scan = cursor.scan;
    live.clock = live.clock.wrapping_add(1);
    let target = live
        .slots
        .iter()
        .position(Option::is_none)
        .unwrap_or_else(|| {
            live.slots
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.as_ref().map_or(0, |v| v.used))
                .map_or(0, |(i, _)| i)
        });
    live.slots[target] = Some(VerifiedSlot {
        part_gen: g,
        epoch: p.epoch,
        used: live.clock,
        cursor,
    });
    scan
}

fn step_live(state: &mut LiveState, event: LiveEvent<'_>) -> (Option<TextScan>, LiveEffect) {
    match event {
        LiveEvent::Trim => {
            *state = LiveState::Empty;
            (None, LiveEffect::None)
        }
        LiveEvent::Settle { g, proof, body } => {
            let valid_proof = proof.filter(|p| p.prev_len <= body.len());
            match state {
                LiveState::Verified(live) => {
                    let hit = live
                        .slots
                        .iter()
                        .position(|s| {
                            s.as_ref().is_some_and(|v| {
                                v.part_gen == g
                                    && body.len() == v.cursor.scanned_len
                                    && valid_proof.is_none_or(|p| p.epoch == v.epoch)
                            })
                        })
                        .or_else(|| {
                            let p = valid_proof?;
                            live.slots.iter().position(|s| {
                                s.as_ref().is_some_and(|v| {
                                    v.epoch == p.epoch && body.len() >= v.cursor.scanned_len
                                })
                            })
                        });
                    let Some(idx) = hit else {
                        return (None, LiveEffect::None);
                    };
                    let Some(mut slot) = live.slots[idx].take() else {
                        return (None, LiveEffect::None);
                    };
                    let out = if slot.part_gen == g && body.len() == slot.cursor.scanned_len {
                        slot.cursor.scan
                    } else {
                        slot.cursor.advance(body)
                    };
                    if live.slots.iter().all(Option::is_none) {
                        *state = LiveState::Empty;
                    }
                    (Some(out), LiveEffect::Promote(g, out))
                }
                LiveState::Unverified {
                    part_gen, cursor, ..
                } if *part_gen == g && body.len() == cursor.scanned_len => {
                    let out = cursor.scan;
                    *state = LiveState::Empty;
                    (Some(out), LiveEffect::Promote(g, out))
                }
                LiveState::Oversized { part_gen, scan } if *part_gen == g => {
                    let out = *scan;
                    *state = LiveState::Empty;
                    (Some(out), LiveEffect::Promote(g, out))
                }
                LiveState::Unverified { prefix, cursor, .. }
                    if !prefix.is_empty()
                        && body.len() >= prefix.len()
                        && (prefix.len() >= MIN_SETTLE_ADOPT_LEN || body == prefix.as_str())
                        && body.as_bytes().starts_with(prefix.as_bytes()) =>
                {
                    let out = cursor.advance(body);
                    *state = LiveState::Empty;
                    (Some(out), LiveEffect::Promote(g, out))
                }
                _ => (None, LiveEffect::None),
            }
        }
        LiveEvent::Stream { g, proof, body } => {
            if let Some(p) = proof.filter(|p| p.prev_len <= body.len()) {
                if let LiveState::Verified(live) = state {
                    return (
                        Some(step_verified_stream(live, g, p, body)),
                        LiveEffect::None,
                    );
                }
                if matches!(
                    state,
                    LiveState::Unverified { part_gen, cursor, .. }
                        if *part_gen == g && body.len() == cursor.scanned_len
                ) && let LiveState::Unverified { cursor, .. } =
                    std::mem::replace(state, LiveState::Empty)
                {
                    let scan = cursor.scan;
                    *state = verified_state_one(g, p.epoch, cursor);
                    return (Some(scan), LiveEffect::None);
                }
                let cursor = IncrementalCursor::from_full(body);
                let scan = cursor.scan;
                *state = verified_state_one(g, p.epoch, cursor);
                return (Some(scan), LiveEffect::EnsureRestHook);
            }
            match state {
                LiveState::Verified(live) => {
                    if let Some(s) = live
                        .slots
                        .iter()
                        .flatten()
                        .find(|v| v.part_gen == g && body.len() == v.cursor.scanned_len)
                    {
                        return (Some(s.cursor.scan), LiveEffect::None);
                    }
                    // Scan unverified live parts directly rather than replacing `LiveState::Verified`
                    // with `Unverified`/`Oversized` and wiping active verified streaming slots.
                    return (Some(compute_full(body)), LiveEffect::None);
                }
                LiveState::Unverified {
                    part_gen, cursor, ..
                } if *part_gen == g && body.len() == cursor.scanned_len => {
                    return (Some(cursor.scan), LiveEffect::None);
                }
                LiveState::Oversized { part_gen, scan } if *part_gen == g => {
                    return (Some(*scan), LiveEffect::None);
                }
                LiveState::Unverified {
                    part_gen,
                    prefix,
                    cursor,
                } if body.len() >= prefix.len()
                    && body.as_bytes().starts_with(prefix.as_bytes()) =>
                {
                    let prev_len = prefix.len();
                    let next_scan = cursor.advance(body);
                    if body.len() <= MAX_LIVE_PREFIX_BYTES {
                        push_str_capped(prefix, &body[prev_len..], MAX_LIVE_PREFIX_BYTES);
                        *part_gen = g;
                    } else {
                        *state = LiveState::Oversized {
                            part_gen: g,
                            scan: next_scan,
                        };
                    }
                    return (Some(next_scan), LiveEffect::None);
                }
                _ => {}
            }
            if body.len() <= MAX_LIVE_PREFIX_BYTES {
                let cursor = IncrementalCursor::from_full(body);
                let scan = cursor.scan;
                let mut prefix = String::new();
                push_str_capped(&mut prefix, body, MAX_LIVE_PREFIX_BYTES);
                *state = LiveState::Unverified {
                    part_gen: g,
                    prefix,
                    cursor,
                };
                (Some(scan), LiveEffect::EnsureRestHook)
            } else {
                let scan = compute_full(body);
                *state = LiveState::Oversized { part_gen: g, scan };
                (Some(scan), LiveEffect::None)
            }
        }
    }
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
            TEXT_SCANS.with_borrow_mut(|m| {
                m.insert_or_evict(g, scan);
            });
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
    if let Some(hit) = TEXT_SCANS.with_borrow_mut(|m| m.get_mut(&g).copied()) {
        return hit;
    }
    let (promoted, effect) =
        LIVE_SCAN.with_borrow_mut(|state| step_live(state, LiveEvent::Settle { g, proof, body }));
    run_live_effect(effect);
    if let Some(scan) = promoted {
        return scan;
    }
    TEXT_SCANS.with_borrow_mut(|m| *m.get_or_insert_with(g, || compute_full(body)).0)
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
        && let Some(hit) = TEXT_SCANS.with_borrow_mut(|m| m.get_mut(&g).copied())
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

pub(super) fn rest_trim(has_active: bool, full_rest: bool) {
    TEXT_SCANS.with(|c| {
        if let Ok(mut m) = c.try_borrow_mut() {
            m.trim_to(if !has_active {
                0
            } else if full_rest {
                64
            } else {
                128
            });
        }
    });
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
        .with(|c| c.try_borrow().map_or(0, |m| m.table_bytes()))
        .saturating_add(LIVE_SCAN.with(|c| c.try_borrow().map_or(0, |s| s.heap_bytes())))
}
