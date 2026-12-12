//! State and transitions for verified and unverified streaming text scans.

use std::num::NonZeroU64;

use opencode_kit::model::TextAppendProof;

use super::{IncrementalCursor, TextScan, compute_full};

/// Hard byte cap on the unverified fallback prefix buffer retained in TLS when no `TextAppendProof`
/// is provided. Verified streaming parts never allocate a prefix buffer and have no size cliff.
const MAX_LIVE_PREFIX_BYTES: usize = 128 * 1024;
/// Minimum prefix length required before a settled-row miss with a new `part_gen` can adopt and
/// clear an unverified `LIVE_SCAN` slot (avoids evicting a live 1-word stream when scrolling).
const MIN_SETTLE_ADOPT_LEN: usize = 16;
/// Concurrent verified live streaming slots (covers interleaved tabs & split panes).
const MAX_VERIFIED_SLOTS: usize = 4;

struct VerifiedSlot {
    part_gen: NonZeroU64,
    epoch: NonZeroU64,
    used: u64,
    cursor: IncrementalCursor,
}

pub(super) struct VerifiedLive {
    slots: [Option<VerifiedSlot>; MAX_VERIFIED_SLOTS],
    clock: u64,
}

/// Explicit state machine for active streaming `Part::Text` scan slots.
pub(super) enum LiveState {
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

pub(super) enum LiveEvent<'a> {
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

pub(super) enum LiveEffect {
    None,
    EnsureRestHook,
    Promote(NonZeroU64, TextScan),
}

impl LiveState {
    pub(super) fn verified_slice(&mut self, epoch: u64, len: usize) -> Option<&mut IncrementalCursor> {
        let Self::Verified(live) = self else { return None };
        let slot = live.slots.iter_mut().flatten()
            .find(|s| s.epoch.get() == epoch && s.cursor.scanned_len == len)?;
        Some(&mut slot.cursor)
    }

    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Verified(live) => size_of::<VerifiedLive>()
                + live.slots.iter().flatten().map(|s| s.cursor.reply_bytes()).sum::<usize>(),
            Self::Unverified { prefix, .. } => prefix.capacity(),
            Self::Empty | Self::Oversized { .. } => 0,
        }
    }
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

pub(super) fn step_live(state: &mut LiveState, event: LiveEvent<'_>) -> (Option<TextScan>, LiveEffect) {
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
