//! Epoch allocation and the per-session edit rings behind `TranscriptEdits`.

use std::sync::atomic::{AtomicU64, Ordering};

use super::child_summary::SummaryImpact;

const RING_CAP: usize = 16;
pub(super) const LOCAL_BITS: u32 = 26;
pub(super) const LOCAL_MASK: u64 = (1 << LOCAL_BITS) - 1;
pub(super) const EPOCH_MASK: u64 = (1 << (64 - LOCAL_BITS)) - 1;

/// Process-wide monotonic epoch allocator (2^38 = 274 billion unique epochs per process).
/// Guarantees every `TranscriptEdits` instance, `Tracked` cell, and reopened session gets a
/// globally unique non-reusable epoch with zero cell-ID bit truncation.
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_epoch() -> u64 {
    let ep = NEXT_EPOCH.fetch_add(1, Ordering::Relaxed);
    assert!(ep <= EPOCH_MASK, "TranscriptEdits epoch space exhausted");
    ep
}

pub(super) fn pack_version(epoch: u64, local: u64) -> u64 {
    ((epoch & EPOCH_MASK) << LOCAL_BITS) | (local & LOCAL_MASK)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditKind {
    From(usize),
    Prepend(usize),
}

impl Default for EditKind {
    fn default() -> Self { Self::From(0) }
}

#[derive(Clone, Copy, Default)]
struct RingSpan { from_edit: u64, to_edit: u64, kind: EditKind }

#[derive(Default)]
pub(super) struct EditRing { pub(super) edits: u64, ring: [RingSpan; RING_CAP], head: usize, len: usize }

impl EditRing {
    fn note(&mut self, low: usize) -> bool { self.note_kind(EditKind::From(low)) }

    fn note_kind(&mut self, kind: EditKind) -> bool {
        if self.edits >= LOCAL_MASK { return false; }
        let edit = self.edits + 1;
        self.edits = edit;
        if matches!(kind, EditKind::From(_)) && self.len > 0 {
            let last = (self.head + self.len - 1) % RING_CAP;
            if self.ring[last].kind == kind && self.ring[last].to_edit + 1 == edit {
                self.ring[last].to_edit = edit;
                return true;
            }
        }
        let span = RingSpan { from_edit: edit, to_edit: edit, kind };
        if self.len < RING_CAP {
            let idx = (self.head + self.len) % RING_CAP;
            self.ring[idx] = span;
            self.len += 1;
        } else {
            self.ring[self.head] = span;
            self.head = (self.head + 1) % RING_CAP;
        }
        true
    }

    /// Returns `(prepended, dirty_from)` in current indices: `0..prepended` were inserted ahead of
    /// the prior slice, `prepended..dirty_from` stayed byte-identical to prior
    /// `0..(dirty_from - prepended)`, and `dirty_from..` may have changed.
    pub(super) fn change_since(&self, since_local: u64) -> Option<(usize, usize)> {
        if since_local == self.edits { return Some((0, usize::MAX)); }
        if since_local > self.edits || self.len == 0 || self.ring[self.head].from_edit > since_local + 1 { return None; }
        let (mut prepended, mut dirty) = (0usize, usize::MAX);
        for i in 0..self.len {
            let span = self.ring[(self.head + i) % RING_CAP];
            if span.to_edit <= since_local { continue; }
            match span.kind {
                EditKind::Prepend(by) => {
                    let Some(next_p) = prepended.checked_add(by) else { return Some((0, 0)); };
                    prepended = next_p;
                    if dirty != usize::MAX {
                        let Some(next_d) = dirty.checked_add(by).filter(|&d| d < usize::MAX) else { return Some((0, 0)); };
                        dirty = next_d;
                    }
                }
                EditKind::From(at) => {
                    if at < prepended { return Some((0, 0)); }
                    dirty = dirty.min(at);
                }
            }
        }
        Some((prepended, dirty))
    }

    pub(super) fn changed_from(&self, since_local: u64) -> Option<usize> {
        self.change_since(since_local).map(|(prepended, dirty)| if prepended > 0 { 0 } else { dirty })
    }
}

pub(super) struct SessionEditLog {
    pub(super) epoch: u64,
    /// `own_version` held right before edit 1 when this log started on an already-present
    /// transcript (`Some(pack_version(base_epoch, 0))`), or `None` when freshly inserted.
    pub(super) prev_base: Option<u64>,
    /// All accounted edits to this session's transcript (`own_version` / `changed_from`).
    pub(super) all: EditRing,
    /// Accounted edits that may change parent-visible child-card summary bits
    /// (`SummaryImpact::From(low)`).
    pub(super) summary: EditRing,
    /// Monotonic local counter bumped whenever a settled (`!is_running`) open-assistant
    /// `first_line_trimmed` digest may have changed (`RunningInvariant` or `From`).
    pub(super) settled_edits: u64,
}

impl SessionEditLog {
    pub(super) fn new(prev_base: Option<u64>) -> Self {
        Self { epoch: next_epoch(), prev_base, all: EditRing::default(), summary: EditRing::default(), settled_edits: 0 }
    }

    pub(super) fn note_kind(&mut self, kind: EditKind, impact: SummaryImpact) -> bool {
        if !self.all.note_kind(kind) { return false; }
        match impact {
            SummaryImpact::None => true,
            SummaryImpact::RunningInvariant | SummaryImpact::From(_) => {
                if self.settled_edits >= LOCAL_MASK { return false; }
                self.settled_edits += 1;
                match impact { SummaryImpact::From(at) => self.summary.note(at), _ => true }
            }
        }
    }

    pub(super) fn sparse_version(&self, edits: u64) -> u64 {
        if edits > 0 { pack_version(self.epoch, edits) } else { self.prev_base.unwrap_or_else(|| pack_version(self.epoch, 0)) }
    }
}
