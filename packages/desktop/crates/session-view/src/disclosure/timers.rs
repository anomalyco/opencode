//! O(1) active-timer tracking and keyed wake state machine for [`super::Disclosures`].

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{Tx, WakeKey};

use super::{Disclosure, Disclosures};

/// Domain-prefixed even `WakeKey` allocator (LSB `0`, disjoint from `cold_pack`'s odd keys,
/// `line_reveal`'s `0xD1..`, `working`'s `0xD2..`, and static ASCII keys) so multiple
/// `Disclosures` instances in one runtime never collide.
static NEXT_DISCLOSURE_WAKE_KEY: AtomicU64 = AtomicU64::new(0xD300_0000_0000_0002);

fn next_wake_key() -> WakeKey {
    WakeKey::new(NEXT_DISCLOSURE_WAKE_KEY.fetch_add(2, Ordering::Relaxed))
}

/// Cached earliest deadline across all currently timed disclosures (`timed_count > 0`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum EarliestDue {
    #[default]
    Unknown,
    Known(f64),
}

/// Explicit timer-arm state on the app clock (deduplicates wakes and avoids allocating `TxCold`
/// on idle frames when already disarmed or armed at the same deadline).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum WakeState {
    #[default]
    Disarmed,
    Armed {
        key: WakeKey,
        due: f64,
    },
}

/// Interior-mutable wrapper around `WakeState` whose `Clone` starts disarmed so cloned
/// `Disclosures` values never alias a live runtime `WakeKey`.
#[derive(Debug, Default)]
struct WakeCell(Cell<WakeState>);

impl Clone for WakeCell {
    fn clone(&self) -> Self {
        Self(Cell::new(WakeState::Disarmed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WakeEvent {
    Sync { now: Option<f64>, due: Option<f64> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WakeEffect {
    None,
    WakeAt(WakeKey, f64),
    Cancel(WakeKey),
}

impl WakeState {
    fn step(&mut self, WakeEvent::Sync { now, due }: WakeEvent) -> WakeEffect {
        match (*self, due) {
            (Self::Disarmed, None) => WakeEffect::None,
            (Self::Armed { key, .. }, None) => {
                *self = Self::Disarmed;
                WakeEffect::Cancel(key)
            }
            (Self::Armed { due: armed, .. }, Some(next))
                if armed.to_bits() == next.to_bits() && now.is_none_or(|t| t + 1e-9 < armed) =>
            {
                WakeEffect::None
            }
            (Self::Armed { key, .. }, Some(next)) => {
                *self = Self::Armed { key, due: next };
                WakeEffect::WakeAt(key, next)
            }
            (Self::Disarmed, Some(next)) => {
                let key = next_wake_key();
                *self = Self::Armed { key, due: next };
                WakeEffect::WakeAt(key, next)
            }
        }
    }
}

/// O(1) active-timer counter, cached earliest deadline, and keyed wake cell for [`super::Disclosures`].
#[derive(Clone, Debug, Default)]
pub(super) struct Timers {
    timed_count: usize,
    earliest_due: Cell<EarliestDue>,
    wake: WakeCell,
}

impl Timers {
    #[inline]
    pub(super) fn has_timed(&self) -> bool {
        self.timed_count > 0
    }

    /// Updates `timed_count` and cached `earliest_due` when a map entry transitions from `prev`
    /// to `next`.
    #[inline]
    pub(super) fn on_replace(&mut self, prev: Option<f64>, next: Option<f64>) {
        match (prev, next) {
            (None, None) => return,
            (None, Some(_)) => self.timed_count += 1,
            (Some(_), None) => self.timed_count = self.timed_count.saturating_sub(1),
            (Some(_), Some(_)) => {}
        }
        if self.timed_count == 0 {
            self.earliest_due.set(EarliestDue::Unknown);
            return;
        }
        if self.timed_count == 1
            && let Some(due) = next
        {
            self.earliest_due.set(EarliestDue::Known(due));
            return;
        }
        match (prev, next, self.earliest_due.get()) {
            (None, Some(new_due), EarliestDue::Known(cur)) => {
                self.earliest_due.set(EarliestDue::Known(cur.min(new_due)));
            }
            (Some(old_due), next_due, EarliestDue::Known(cur)) if old_due > cur + 1e-9 => {
                let updated = next_due.map_or(cur, |n| cur.min(n));
                self.earliest_due.set(EarliestDue::Known(updated));
            }
            (Some(_), _, _) => self.earliest_due.set(EarliestDue::Unknown),
            (None, None, _) | (None, Some(_), EarliestDue::Unknown) => {}
        }
    }

    /// Sets the exact `(timed_count, earliest_due)` after a single-pass `Event::Tick` sweep.
    #[inline]
    pub(super) fn set_exact(&mut self, timed_count: usize, earliest_due: Option<f64>) {
        self.timed_count = timed_count;
        self.earliest_due.set(earliest_due.map_or(EarliestDue::Unknown, EarliestDue::Known));
    }

    /// Recomputes `timed_count` and `earliest_due` after bulk map pruning (`retain_for`).
    pub(super) fn recompute(&mut self, map: &HashMap<String, Disclosure>) {
        let mut count = 0usize;
        let mut min_due: Option<f64> = None;
        for due in map.values().filter_map(Disclosure::due) {
            count += 1;
            min_due = Some(min_due.map_or(due, |cur| cur.min(due)));
        }
        self.set_exact(count, min_due);
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.timed_count = 0;
        self.earliest_due.set(EarliestDue::Unknown);
    }

    /// Returns the earliest deadline across all timed disclosures in O(1) when `timed_count == 0`
    /// or cached, lazily scanning once only after removing an earlier concurrent timer.
    #[inline]
    pub(super) fn earliest_due(&self, map: &HashMap<String, Disclosure>) -> Option<f64> {
        if self.timed_count == 0 {
            return None;
        }
        if let EarliestDue::Known(due) = self.earliest_due.get() {
            return Some(due);
        }
        let due = map.values().filter_map(Disclosure::due).reduce(f64::min);
        if let Some(d) = due {
            self.earliest_due.set(EarliestDue::Known(d));
        }
        due
    }

    /// Reconciles this instance's keyed wake against `due` (`None` cancels an armed wake;
    /// when `now` is given, a consumed wake with `now + 1e-9 >= armed` is re-armed rather than
    /// deduplicated).
    #[inline]
    pub(super) fn sync_wake(&self, now: Option<f64>, due: Option<f64>, tx: &mut Tx) {
        let mut state = self.wake.0.get();
        let effect = state.step(WakeEvent::Sync { now, due });
        match effect {
            WakeEffect::None => {}
            WakeEffect::WakeAt(key, target) => {
                self.wake.0.set(state);
                tx.wake_at_key(key, target);
            }
            WakeEffect::Cancel(key) => {
                self.wake.0.set(state);
                tx.cancel_wake(key);
            }
        }
    }
}

impl Disclosures {
    /// Returns `true` when at least one disclosure holds an active deadline (`O(1)`).
    #[inline]
    pub(crate) fn has_timed(&self) -> bool {
        self.3.has_timed()
    }
}
