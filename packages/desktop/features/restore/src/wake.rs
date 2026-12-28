//! Keyed, deduplicated timer wakes and debounce-deadline helpers for restore polling.

use std::cell::Cell;
use std::time::Duration;

use rune::{Tx, WakeKey};

use crate::Restore;
use crate::state::{DraftPersistDebounce, PersistDebounce, PreviewRouteDebounce, RouteDraftDebounce};

/// Even static `WakeKey` (`b"rstr_und"`, LSB `0`, disjoint from odd keys) for draft undo settle.
pub(crate) const RESTORE_UNDO_WAKE_KEY: WakeKey = WakeKey::new(0x7273_7472_5f75_6e64);
/// Even static `WakeKey` (`b"rstr_prr"`, LSB `0`) for scheduled `PersistDebounce` wakes.
pub(crate) const RESTORE_PERSIST_WAKE_KEY: WakeKey = WakeKey::new(0x7273_7472_5f70_7272);
/// Even static `WakeKey` (`b"rstr_psb"`, LSB `0`) for independent `RouteDraftDebounce` wakes.
pub(crate) const RESTORE_ROUTE_DRAFT_WAKE_KEY: WakeKey = WakeKey::new(0x7273_7472_5f70_7362);
/// Even static `WakeKey` (`b"rstr_plb"`, LSB `0`) for timeline-places settle and preview-dwell wakes.
pub(crate) const RESTORE_PLACES_WAKE_KEY: WakeKey = WakeKey::new(0x7273_7472_5f70_6c62);

/// Per-window shadow of one keyed [`Tx`] deadline (`Cell`: zero tracked slot bumps).
#[derive(Clone, Debug, Default)]
pub(crate) struct ArmedWake(Cell<Option<f64>>);

impl ArmedWake {
    pub(crate) fn arm_at(&self, tx: &mut Tx, key: WakeKey, at: f64) { arm_cell(&self.0, tx, key, at); }

    /// Arms a keyed `Duration::ZERO` wake; stores `NEG_INFINITY` so `cancel` still disarms it
    /// without ever deduplicating against a subsequent finite `arm_at` deadline.
    pub(crate) fn arm_immediate(&self, tx: &mut Tx, key: WakeKey) {
        self.0.set(Some(f64::NEG_INFINITY));
        tx.wake_after_key(key, Duration::ZERO);
    }

    pub(crate) fn cancel(&self, tx: &mut Tx, key: WakeKey) { cancel_cell(&self.0, tx, key); }
}

pub(crate) fn arm_cell(slot: &Cell<Option<f64>>, tx: &mut Tx, key: WakeKey, at: f64) {
    if !at.is_finite() { cancel_cell(slot, tx, key); return; }
    let clock = tx.clock();
    if slot.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) { return; }
    slot.set(Some(at));
    tx.wake_at_key(key, at);
}

pub(crate) fn cancel_cell(slot: &Cell<Option<f64>>, tx: &mut Tx, key: WakeKey) {
    if slot.take().is_some() { tx.cancel_wake(key); }
}

/// Reconciles both independent persist wake keys against the current debounce cell states,
/// cancelling any stale or already-elapsed armed wake left behind by a `Tx`-less flush,
/// state reset, or early return before stepping (so past deadlines never re-arm every poll).
pub(crate) fn sync_persist(r: &Restore, tx: &mut Tx) {
    let clock = tx.clock();
    match r.route_draft_debounce.get() {
        RouteDraftDebounce::Pending { wake_armed, .. } if wake_armed.is_finite() && wake_armed > clock => {
            r.undo.route_draft_wake.arm_at(tx, RESTORE_ROUTE_DRAFT_WAKE_KEY, wake_armed);
        }
        RouteDraftDebounce::Pending { .. } | RouteDraftDebounce::Clean => {
            r.undo.route_draft_wake.cancel(tx, RESTORE_ROUTE_DRAFT_WAKE_KEY);
        }
    }
    match r.debounce.get() {
        PersistDebounce::Pending { wake_armed, .. } if wake_armed.is_finite() && wake_armed > clock => {
            r.undo.persist_wake.arm_at(tx, RESTORE_PERSIST_WAKE_KEY, wake_armed);
        }
        PersistDebounce::Pending { .. } | PersistDebounce::Clean => {
            r.undo.persist_wake.cancel(tx, RESTORE_PERSIST_WAKE_KEY);
        }
    }
}

pub(crate) fn next_debounce_due(r: &Restore, now: f64, is_settings: bool) -> Option<f64> {
    let mut next = f64::INFINITY;
    let mut tighten = |limit: f64| {
        if !limit.is_finite() || now >= limit { return None; }
        next = next.min(limit);
        Some(())
    };
    if !is_settings {
        if let PersistDebounce::Pending { due, wake_armed, .. } = r.debounce.get() { tighten(due.min(wake_armed) - 1e-5)?; }
        if let RouteDraftDebounce::Pending { due, wake_armed, .. } = r.route_draft_debounce.get() { tighten(due.min(wake_armed) - 1e-5)?; }
        if let DraftPersistDebounce::Pending { due, wake_armed, .. } = r.draft_debounce.get() { tighten(due.min(wake_armed) - 1e-5)?; }
    }
    match r.preview_debounce.get() {
        PreviewRouteDebounce::Unseen => None,
        PreviewRouteDebounce::Settled { .. } => Some(next),
        PreviewRouteDebounce::Waiting { due, .. } => { tighten(due - 2e-4)?; Some(next) }
    }
}
