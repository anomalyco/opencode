//! Explicit timer-arm state machine for Adaptive Drip wakes on the app clock.

use std::{cell::Cell, sync::atomic::{AtomicU64, Ordering}};

use rune::{Tx, WakeKey};

/// Tolerance (seconds) within which an armed wake is treated as due in `watch::poll_watched`,
/// shared with `drip::WAKE_MARGIN` so boundary, hold, and drain wakes land on or after their
/// target threshold on the first poll.
pub(super) const EARLY_WAKE_GUARD: f64 = 1e-4;

/// Domain-prefixed even `WakeKey` allocator (LSB `0`, disjoint from `cold_pack`'s odd keys and
/// static ASCII keys) so multiple `Hold` instances in one runtime never collide.
static NEXT_LINE_REVEAL_WAKE_KEY: AtomicU64 = AtomicU64::new(0xD100_0000_0000_0002);

fn next_wake_key() -> WakeKey {
    WakeKey::new(NEXT_LINE_REVEAL_WAKE_KEY.fetch_add(2, Ordering::Relaxed))
}

/// Explicit timer-arm state on the app clock (deduplicates sub-frame polls and avoids allocating
/// `TxCold` on idle frames when already disarmed).
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum WakeState {
    #[default]
    Disarmed,
    Armed { key: WakeKey, due: f64 },
}

impl PartialEq for WakeState {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Disarmed, Self::Disarmed) => true,
            (Self::Armed { due: a, .. }, Self::Armed { due: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// Interior-mutable wrapper around `WakeState` whose `Clone` starts disarmed so cloned `Hold`
/// values never alias a live runtime `WakeKey`.
#[derive(Default)]
pub(super) struct WakeCell(Cell<WakeState>);

impl WakeCell {
    #[inline]
    pub(super) fn get(&self) -> WakeState {
        self.0.get()
    }

    #[inline]
    fn set(&self, state: WakeState) {
        self.0.set(state);
    }
}

impl Clone for WakeCell {
    fn clone(&self) -> Self {
        Self(Cell::new(WakeState::Disarmed))
    }
}

impl PartialEq for WakeCell {
    fn eq(&self, other: &Self) -> bool {
        self.0.get() == other.0.get()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WakeEvent {
    Arm { now: f64, wait: f64 },
    Disarm,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WakeEffect {
    None,
    WakeAt(WakeKey, f64),
    Cancel(WakeKey),
}

impl WakeState {
    fn step(&mut self, event: WakeEvent) -> WakeEffect {
        match (*self, event) {
            (Self::Disarmed, WakeEvent::Disarm) => WakeEffect::None,
            (Self::Armed { key, .. }, WakeEvent::Disarm) => {
                *self = Self::Disarmed;
                WakeEffect::Cancel(key)
            }
            (Self::Armed { due: armed, .. }, WakeEvent::Arm { now, wait })
                if armed > now + EARLY_WAKE_GUARD && (armed - (now + wait)).abs() <= 1e-6 =>
            {
                WakeEffect::None
            }
            (Self::Armed { key, .. }, WakeEvent::Arm { now, wait }) => {
                let due = now + wait;
                *self = Self::Armed { key, due };
                WakeEffect::WakeAt(key, due)
            }
            (Self::Disarmed, WakeEvent::Arm { now, wait }) => {
                let key = next_wake_key();
                let due = now + wait;
                *self = Self::Armed { key, due };
                WakeEffect::WakeAt(key, due)
            }
        }
    }
}

pub(super) fn apply_wake(cell: &WakeCell, event: WakeEvent, tx: &mut Tx) {
    let mut state = cell.get();
    let effect = state.step(event);
    cell.set(state);
    match effect {
        WakeEffect::None => {}
        WakeEffect::WakeAt(key, due) => tx.wake_at_key(key, due),
        WakeEffect::Cancel(key) => tx.cancel_wake(key),
    }
}
