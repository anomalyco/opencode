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

mod live;
mod reply;
use reply::Reply;
pub(in crate::timeline) use reply::{reply_facts, thought_facts};

use std::cell::RefCell;
use std::hash::DefaultHasher;
use std::num::NonZeroU64;

use opencode_kit::model::TextAppendProof;

use super::super::lru::{SessionLru, ensure_rest_hook};
use super::text_scan_bytes::{LineState, advance_incremental, compute_full, compute_full_parts};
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
/// Whether `group_hash::may_have_table` holds (`|` and `-` on the same line plus `\n`), or a chip
/// rewrite may have introduced one on a pipe-containing reply. Shares bit 12 with
/// `text_scan_bytes`'s private `MONO_INLINE_MATH` helper (stripped by `PUBLIC_MONO_MASK` before
/// populating `TextScan::flags`).
pub(in crate::timeline) const FLAG_TABLE: u16 = 1 << 12;
// Bits 12..=14 are internal monotonic helpers in `text_scan_bytes::mono_flags` only.
pub(in crate::timeline) const FLAG_DISPLAY_MATH: u16 = 1 << 15;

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

/// Incremental scan cursor covering bytes `0..scanned_len` of one `Part::Text` (reply metadata is lazy).
struct IncrementalCursor {
    scanned_len: usize,
    reply: Option<Box<Reply>>,
    hasher: DefaultHasher,
    mono_flags: u16,
    settled_mermaid: bool,
    table_state: u8,
    line_state: LineState,
    last_nl: usize,
    scan: TextScan,
}

impl IncrementalCursor {
    fn reply_bytes(&self) -> usize {
        self.reply.as_ref().map_or(0, |r| size_of::<Reply>() + r.split.heap_bytes())
    }

    fn from_full(body: &str) -> Self {
        let (scan, hasher, mono_flags, settled_mermaid, line_state, table_state, last_nl) =
            compute_full_parts(body);
        Self {
            scanned_len: body.len(),
            reply: None,
            hasher,
            mono_flags,
            settled_mermaid,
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
            &mut self.settled_mermaid,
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
    static TEXT_SCANS: RefCell<SessionLru<NonZeroU64, TextScan, TEXT_SCAN_KEPT>> = RefCell::new(SessionLru::new());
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
        .saturating_add(PACED_SCAN.with(|c| c.try_borrow().map_or(0, |s| match &*s {
            PacedState::Verified { cursor, .. } => cursor.reply_bytes(),
            PacedState::Empty => 0,
        })))
        .saturating_add(LIVE_SCAN.with(|c| c.try_borrow().map_or(0, |s| s.heap_bytes())))
}
