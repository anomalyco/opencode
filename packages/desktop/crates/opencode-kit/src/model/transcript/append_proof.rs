//! Verified append-only lineage proofs for streaming `Part::Text` and `Part::Reasoning` slots on a [`super::Transcript`].
//!
//! Stored as a tiny, strictly bounded sidecar on [`super::Transcript`] (never on `Part`,
//! `Assistant`, `Message`, or `SessionInfo` — `0 B` growth on historical parts and `0 B` heap
//! allocation on loaded transcripts; only the final run's text proofs survive idle).
//!
//! # Soundness invariant
//! Every returned [`TextAppendProof`] guarantees that the `Part::Text` or `Part::Reasoning` at `(msg_id, part_idx)`
//! reached its current `(part_gen, len)` strictly through zero or more in-place
//! `String::push_str` appends since `epoch` began:
//! - Any non-append mutation (initial part creation, overwrite, `session.{text,reasoning}.ended` replacement,
//!   snapshot `merge_from` replacement, step retry/restamp, revert, cold-chunk packing, or
//!   `Transcript` clone) assigns a fresh monotonic `epoch` or drops the sidecar entry.
//! - Any out-of-band `Parts` mutation (`update`/`set`/`restamp`/`retain`; `Parts::update_each`
//!   callers must return `true` when mutating text) assigns a fresh `NonZeroU64` `part_gen` (or
//!   shifts slot indices), so the `part_gen` + `len` check on lookup fails and returns `None`.

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

use super::super::{Message, Part};

/// Maximum concurrently tracked streaming text slots per `Transcript`.
const MAX_TRACKED_SLOTS: usize = 8;

fn next_append_epoch() -> NonZeroU64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let raw = NEXT.fetch_add(1, Ordering::Relaxed);
        if let Some(nz) = NonZeroU64::new(raw) {
            return nz;
        }
    }
}

/// Verified append-only lineage proof for a `Part::Text` or `Part::Reasoning` slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextAppendProof {
    /// Globally unique monotonic epoch shared strictly across consecutive verified in-place
    /// appends of one `Part::Text` or `Part::Reasoning`. Advances or disappears on any
    /// replacement, rewrite, snapshot merge, retry, or new part.
    pub epoch: NonZeroU64,
    /// Verified byte length immediately preceding the latest append (or initial length on start).
    pub prev_len: usize,
}

#[derive(Debug)]
struct AppendSlot {
    msg_id: Box<str>,
    part_idx: u32,
    epoch: NonZeroU64,
    part_gen: NonZeroU64,
    len: usize,
    base_len: usize,
    prev_len: usize,
}

#[derive(Debug)]
pub(in crate::model) struct AppendSlots {
    /// Oldest first: a ring buffer, so evicting the oldest slot at [`MAX_TRACKED_SLOTS`] is O(1).
    entries: VecDeque<AppendSlot>,
}

/// Explicit state machine for per-transcript verified append tracking (`0 B` heap when `Empty`).
#[derive(Debug, Default)]
pub(in crate::model) enum TextAppendTracker {
    #[default]
    Empty,
    Active(Box<AppendSlots>),
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<TextAppendTracker>() == 8);
    assert!(size_of::<TextAppendProof>() == 16);
};

impl Clone for TextAppendTracker {
    /// Cloned transcripts start with an empty tracker so two independent clones can never diverge
    /// with different deltas under the same `append_epoch`.
    fn clone(&self) -> Self {
        Self::Empty
    }
}

/// Events driving [`TextAppendTracker::step`].
pub(in crate::model) enum AppendEvent<'a> {
    /// A text part was freshly created or overwritten (always begins a new epoch).
    Start {
        msg_id: &'a str,
        part_idx: usize,
        part_gen: NonZeroU64,
        len: usize,
    },
    /// A text part was mutated strictly by in-place `String::push_str(delta)`.
    /// Preserves `epoch` only when `(msg_id, part_idx, before_gen, before_len)` matches the
    /// tracked slot; otherwise begins a fresh epoch.
    Append {
        msg_id: &'a str,
        part_idx: usize,
        before_gen: Option<NonZeroU64>,
        before_len: usize,
        after_gen: NonZeroU64,
        after_len: usize,
    },
    /// A text part's `part_gen` bumped without modifying its bytes (`session.text.ended` without
    /// replacement text). Preserves `epoch` only on exact `(before_gen, len)` match.
    NoopGenBump {
        msg_id: &'a str,
        part_idx: usize,
        before_gen: Option<NonZeroU64>,
        after_gen: NonZeroU64,
        len: usize,
    },
    /// One text part was replaced or rewritten.
    InvalidatePart { msg_id: &'a str, part_idx: usize },
    /// An entire assistant message was replaced, retried, or restamped.
    InvalidateMessage { msg_id: &'a str },
    /// A slice of messages was truncated or packed into cold chunks.
    InvalidateMessages(&'a [Message]),
    /// A fetched assistant was restamped; retain only proven identical text.
    Refresh { old: &'a Message, new: &'a Message },
    /// The run ended, possibly in the same batch as the last append.
    Finish(&'a [Message]),
    /// The entire transcript was replaced.
    ClearAll,
}

impl TextAppendTracker {
    fn entries_mut(&mut self) -> &mut VecDeque<AppendSlot> {
        if matches!(self, Self::Empty) {
            *self = Self::Active(Box::new(AppendSlots {
                entries: VecDeque::with_capacity(2),
            }));
        }
        match self {
            Self::Active(b) => &mut b.entries,
            Self::Empty => unreachable!(),
        }
    }

    fn collapse_if_empty(&mut self) {
        if matches!(self, Self::Active(b) if b.entries.is_empty()) {
            *self = Self::Empty;
        }
    }

    fn push_bounded(slots: &mut VecDeque<AppendSlot>, entry: AppendSlot) {
        if slots.len() >= MAX_TRACKED_SLOTS {
            slots.pop_front();
        }
        if slots.len() == slots.capacity() {
            let next = slots.len().saturating_mul(2).clamp(2, MAX_TRACKED_SLOTS);
            slots.reserve_exact(next - slots.len());
        }
        slots.push_back(entry);
    }

    fn find_slot(slots: &VecDeque<AppendSlot>, msg_id: &str, idx: u32) -> Option<usize> {
        slots
            .iter()
            .rposition(|s| s.part_idx == idx && s.msg_id.as_ref() == msg_id)
    }

    pub(in crate::model) fn step(&mut self, event: AppendEvent<'_>) {
        match event {
            AppendEvent::Refresh { old, new } => {
                if let Self::Active(b) = self {
                    b.entries.retain_mut(|slot| {
                        if slot.msg_id.as_ref() != old.id() { return true; }
                        let (Message::Assistant(a), Message::Assistant(b)) = (old, new) else { return false };
                        let k = slot.part_idx as usize;
                        let (Some(Part::Text { text }), Some(Part::Text { text: fresh }), Some(generation)) =
                            (a.parts.get(k), b.parts.get(k), b.part_gen(k)) else { return false };
                        if a.part_gen(k) != Some(slot.part_gen) || text != fresh { return false; }
                        slot.part_gen = generation;
                        true
                    });
                    self.collapse_if_empty();
                }
            }
            AppendEvent::Finish(messages) => {
                // Idle, reasoning and an empty final part can all arrive with
                // the last delta. Keep the text still draining from this run.
                if let Self::Active(b) = self {
                    let end = messages.iter().rposition(|m| matches!(m, Message::Assistant(_) | Message::User { .. }))
                        .map_or(0, |i| i + 1);
                    let run = messages[..end].iter().rev().take_while(|m| !matches!(m, Message::User { .. })
                        && !matches!(m, Message::Notice(n) if matches!(n.kind, super::super::NoticeKind::Idle(_))));
                    b.entries.retain(|slot| run.clone().any(|m| matches!(m, Message::Assistant(a)
                        if a.id == slot.msg_id.as_ref()
                            && matches!(a.parts.get(slot.part_idx as usize), Some(Part::Text { text }) if !text.is_blank()))));
                    b.entries.shrink_to_fit();
                    self.collapse_if_empty();
                }
            }
            AppendEvent::ClearAll => *self = Self::Empty,
            AppendEvent::Start {
                msg_id,
                part_idx,
                part_gen,
                len,
            } => {
                let Ok(idx) = u32::try_from(part_idx) else {
                    return;
                };
                let slots = self.entries_mut();
                if let Some(pos) = Self::find_slot(slots, msg_id, idx) {
                    slots.remove(pos);
                }
                Self::push_bounded(
                    slots,
                    AppendSlot {
                        msg_id: msg_id.into(),
                        part_idx: idx,
                        epoch: next_append_epoch(),
                        part_gen,
                        len,
                        base_len: 0,
                        prev_len: len,
                    },
                );
            }
            AppendEvent::Append {
                msg_id,
                part_idx,
                before_gen,
                before_len,
                after_gen,
                after_len,
            } => {
                let Ok(idx) = u32::try_from(part_idx) else {
                    return;
                };
                let slots = self.entries_mut();
                if let Some(pos) = Self::find_slot(slots, msg_id, idx) {
                    let s = &mut slots[pos];
                    if Some(s.part_gen) == before_gen
                        && s.len == before_len
                        && after_len >= before_len
                    {
                        s.part_gen = after_gen;
                        s.prev_len = before_len;
                        s.len = after_len;
                        let last = slots.len() - 1;
                        if pos != last
                            && let Some(entry) = slots.remove(pos)
                        {
                            slots.push_back(entry);
                        }
                        return;
                    }
                    slots.remove(pos);
                }
                if after_len >= before_len {
                    Self::push_bounded(
                        slots,
                        AppendSlot {
                            msg_id: msg_id.into(),
                            part_idx: idx,
                            epoch: next_append_epoch(),
                            part_gen: after_gen,
                            len: after_len,
                            base_len: before_len,
                            prev_len: before_len,
                        },
                    );
                }
            }
            AppendEvent::NoopGenBump {
                msg_id,
                part_idx,
                before_gen,
                after_gen,
                len,
            } => {
                let Ok(idx) = u32::try_from(part_idx) else {
                    return;
                };
                if let Self::Active(b) = self
                    && let Some(pos) = Self::find_slot(&b.entries, msg_id, idx)
                {
                    let s = &mut b.entries[pos];
                    if Some(s.part_gen) == before_gen && s.len == len {
                        s.part_gen = after_gen;
                        s.prev_len = len;
                    } else {
                        b.entries.remove(pos);
                        self.collapse_if_empty();
                    }
                }
            }
            AppendEvent::InvalidatePart { msg_id, part_idx } => {
                let Ok(idx) = u32::try_from(part_idx) else {
                    return;
                };
                if let Self::Active(b) = self {
                    if let Some(pos) = Self::find_slot(&b.entries, msg_id, idx) {
                        b.entries.remove(pos);
                    }
                    self.collapse_if_empty();
                }
            }
            AppendEvent::InvalidateMessage { msg_id } => {
                if let Self::Active(b) = self {
                    b.entries.retain(|s| s.msg_id.as_ref() != msg_id);
                    self.collapse_if_empty();
                }
            }
            AppendEvent::InvalidateMessages(slice) => {
                if let Self::Active(b) = self {
                    // `b.entries` is capped at `MAX_TRACKED_SLOTS` (8); scan `slice` once instead
                    // of rescanning up to 8x or allocating an `O(slice.len())` `HashSet`.
                    for m in slice {
                        if let Message::Assistant(a) = m {
                            b.entries.retain(|s| s.msg_id.as_ref() != a.id.as_str());
                            if b.entries.is_empty() {
                                break;
                            }
                        }
                    }
                    self.collapse_if_empty();
                }
            }
        }
    }

    pub(in crate::model) fn proof_for(
        &self,
        msg_id: &str,
        part_idx: usize,
        part_gen: NonZeroU64,
        len: usize,
    ) -> Option<(TextAppendProof, usize)> {
        let Self::Active(b) = self else {
            return None;
        };
        let idx = u32::try_from(part_idx).ok()?;
        b.entries.iter().rev().find_map(|s| {
            (s.part_idx == idx
                && s.part_gen == part_gen
                && s.len == len
                && s.msg_id.as_ref() == msg_id)
                .then_some((TextAppendProof { epoch: s.epoch, prev_len: s.prev_len }, s.base_len))
        })
    }

    pub(in crate::model) fn heap_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Active(b) => size_of::<AppendSlots>()
                .saturating_add(b.entries.capacity().saturating_mul(size_of::<AppendSlot>()))
                .saturating_add(
                    b.entries
                        .iter()
                        .fold(0usize, |acc, s| acc.saturating_add(s.msg_id.len())),
                ),
        }
    }
}
