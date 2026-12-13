//! Explicit trailing debounce state machines for `opencode-feature-restore`: route-switch draft
//! reconciliation, non-urgent preview encoding on route changes, and scheduled `restore.persist`.

use std::cell::Cell;

use super::RestoreVersions;

/// Trailing quiet delay before active-composer draft edits run `sync_active_draft`
/// (`encode_shown_draft` + mmap journal + `Storage::set_doc`).
pub(crate) const DRAFT_PERSIST_SETTLE_SECS: f64 = 0.20;
/// Maximum delay from the first unpersisted composer edit during continuous typing.
pub(crate) const DRAFT_PERSIST_MAX_WAIT_SECS: f64 = 1.0;
/// Keyed timer wake for [`DraftPersistDebounce`] so repeated keystrokes update one wake slot.
pub(crate) const DRAFT_PERSIST_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7273_745f_6472_6674);

/// Explicit trailing debounce state machine coalescing active-composer draft journaling
/// while keeping route switches, submits, blur/hide, close, quit, and `pagehide` immediate.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum DraftPersistDebounce {
    #[default]
    Clean,
    Pending {
        seen_composer: (u64, u64, u64, u64),
        first_dirty: f64,
        due: f64,
        wake_armed: f64,
    },
}

pub(crate) enum DraftPersistDebounceEvent {
    Dirty { composer: (u64, u64, u64, u64), now: f64 },
    Flushed,
}

pub(crate) enum DraftPersistDebounceEffect {
    Skip,
    WakeAt(f64),
    FlushNow,
}

impl DraftPersistDebounce {
    pub(crate) fn is_pending(self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    pub(crate) fn reset(cell: &Cell<Self>) {
        let mut d = cell.get();
        let _ = d.step(DraftPersistDebounceEvent::Flushed);
        cell.set(d);
    }

    pub(crate) fn step(&mut self, event: DraftPersistDebounceEvent) -> DraftPersistDebounceEffect {
        match (*self, event) {
            (_, DraftPersistDebounceEvent::Flushed) => {
                *self = Self::Clean;
                DraftPersistDebounceEffect::Skip
            }
            (_, DraftPersistDebounceEvent::Dirty { now, .. }) if !now.is_finite() => {
                *self = Self::Clean;
                DraftPersistDebounceEffect::FlushNow
            }
            (Self::Clean, DraftPersistDebounceEvent::Dirty { composer, now }) => {
                let due = now + DRAFT_PERSIST_SETTLE_SECS;
                *self = Self::Pending {
                    seen_composer: composer,
                    first_dirty: now,
                    due,
                    wake_armed: due,
                };
                DraftPersistDebounceEffect::WakeAt(due)
            }
            (
                Self::Pending { seen_composer, first_dirty, due, wake_armed },
                DraftPersistDebounceEvent::Dirty { composer, now },
            ) => {
                let origin = first_dirty.min(now);
                let next_due = if composer == seen_composer && now >= first_dirty {
                    due
                } else {
                    (now + DRAFT_PERSIST_SETTLE_SECS).min(origin + DRAFT_PERSIST_MAX_WAIT_SECS)
                };
                if now + 1e-6 >= next_due {
                    *self = Self::Clean;
                    DraftPersistDebounceEffect::FlushNow
                } else if wake_armed > now + 1e-6 && wake_armed <= next_due + 1e-6 {
                    *self = Self::Pending {
                        seen_composer: composer,
                        first_dirty: origin,
                        due: next_due,
                        wake_armed,
                    };
                    DraftPersistDebounceEffect::Skip
                } else {
                    *self = Self::Pending {
                        seen_composer: composer,
                        first_dirty: origin,
                        due: next_due,
                        wake_armed: next_due,
                    };
                    DraftPersistDebounceEffect::WakeAt(next_due)
                }
            }
        }
    }
}

/// Trailing quiet delay before route-switch-driven draft reconciliation runs `drafts_stamp`
/// and `sync_all_drafts` during rapid tab switching (`Alt+Down`).
pub(crate) const ROUTE_DRAFT_SETTLE_SECS: f64 = 0.25;
/// Maximum delay from the first route switch before reconciling drafts under continuous repeats.
pub(crate) const ROUTE_DRAFT_MAX_WAIT_SECS: f64 = 0.50;
/// Trailing quiet delay before `poll_preview(false)` encodes a newly-routed tab's boot preview
/// and queues background offline-copy encoding during rapid tab switching.
pub(crate) const PREVIEW_ROUTE_SETTLE_SECS: f64 = 0.25;

/// Explicit trailing debounce state machine coalescing route-switch-driven draft reconciliation
/// while keeping same-route typing, attachment, and quote edits immediate (`0 ms`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum RouteDraftDebounce {
    #[default]
    Clean,
    Pending {
        seen_route: u64,
        seen_composer: (u64, u64, u64, u64),
        first_dirty: f64,
        due: f64,
        wake_armed: f64,
    },
}

pub(crate) enum RouteDraftDebounceEvent {
    RouteDirty { route: u64, composer: (u64, u64, u64, u64), now: f64 },
    Flushed,
}

pub(crate) enum RouteDraftDebounceEffect {
    Skip,
    WakeAt(f64),
    FlushNow,
}

impl RouteDraftDebounce {
    pub(crate) fn is_pending(self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    pub(crate) fn reset(cell: &Cell<Self>) {
        let mut d = cell.get();
        let _ = d.step(RouteDraftDebounceEvent::Flushed);
        cell.set(d);
    }

    pub(crate) fn step(&mut self, event: RouteDraftDebounceEvent) -> RouteDraftDebounceEffect {
        match (*self, event) {
            (_, RouteDraftDebounceEvent::Flushed) => {
                *self = Self::Clean;
                RouteDraftDebounceEffect::Skip
            }
            (_, RouteDraftDebounceEvent::RouteDirty { now, .. }) if !now.is_finite() => {
                *self = Self::Clean;
                RouteDraftDebounceEffect::FlushNow
            }
            (Self::Clean, RouteDraftDebounceEvent::RouteDirty { route, composer, now }) => {
                let due = now + ROUTE_DRAFT_SETTLE_SECS;
                *self = Self::Pending {
                    seen_route: route,
                    seen_composer: composer,
                    first_dirty: now,
                    due,
                    wake_armed: due,
                };
                RouteDraftDebounceEffect::WakeAt(due)
            }
            (
                Self::Pending { seen_route, seen_composer, first_dirty, due, wake_armed },
                RouteDraftDebounceEvent::RouteDirty { route, composer, now },
            ) => {
                if route == seen_route && composer != seen_composer {
                    *self = Self::Clean;
                    return RouteDraftDebounceEffect::FlushNow;
                }
                let origin = first_dirty.min(now);
                let next_due = if route == seen_route && now >= first_dirty {
                    due
                } else {
                    (now + ROUTE_DRAFT_SETTLE_SECS).min(origin + ROUTE_DRAFT_MAX_WAIT_SECS)
                };
                if now + 1e-6 >= next_due {
                    *self = Self::Clean;
                    RouteDraftDebounceEffect::FlushNow
                } else if wake_armed > now + 1e-6 && wake_armed <= next_due + 1e-6 {
                    *self = Self::Pending {
                        seen_route: route,
                        seen_composer: composer,
                        first_dirty: origin,
                        due: next_due,
                        wake_armed,
                    };
                    RouteDraftDebounceEffect::Skip
                } else {
                    *self = Self::Pending {
                        seen_route: route,
                        seen_composer: composer,
                        first_dirty: origin,
                        due: next_due,
                        wake_armed: next_due,
                    };
                    RouteDraftDebounceEffect::WakeAt(next_due)
                }
            }
        }
    }
}

/// Explicit trailing debounce state machine for non-urgent `poll_preview(false)` route changes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PreviewRouteDebounce {
    #[default]
    Unseen,
    Settled { route_ver: u64 },
    Waiting { route_ver: u64, due: f64 },
}

pub(crate) enum PreviewDebounceEvent {
    Poll { route_ver: Option<u64>, now: f64, force: bool },
}

pub(crate) enum PreviewDebounceEffect {
    Run { flush_departed_live: bool },
    DeferIncoming { flush_departed_live: bool },
}

impl PreviewRouteDebounce {
    pub(crate) fn due(self) -> Option<f64> {
        match self {
            Self::Waiting { due, .. } => Some(due),
            Self::Unseen | Self::Settled { .. } => None,
        }
    }

    pub(crate) fn step(&mut self, event: PreviewDebounceEvent) -> PreviewDebounceEffect {
        let PreviewDebounceEvent::Poll { route_ver, now, force } = event;
        let Some(cur) = route_ver else {
            *self = Self::Unseen;
            return PreviewDebounceEffect::Run { flush_departed_live: true };
        };
        if force || !now.is_finite() {
            *self = Self::Settled { route_ver: cur };
            return PreviewDebounceEffect::Run { flush_departed_live: true };
        }
        match *self {
            Self::Unseen => {
                *self = Self::Settled { route_ver: cur };
                PreviewDebounceEffect::Run { flush_departed_live: true }
            }
            Self::Settled { route_ver: prev } if prev == cur => {
                PreviewDebounceEffect::Run { flush_departed_live: false }
            }
            Self::Settled { .. } => {
                *self = Self::Waiting { route_ver: cur, due: now + PREVIEW_ROUTE_SETTLE_SECS };
                PreviewDebounceEffect::DeferIncoming { flush_departed_live: true }
            }
            Self::Waiting { route_ver: prev, .. } if prev != cur => {
                *self = Self::Waiting { route_ver: cur, due: now + PREVIEW_ROUTE_SETTLE_SECS };
                PreviewDebounceEffect::DeferIncoming { flush_departed_live: false }
            }
            Self::Waiting { due, .. } if now + 1e-4 >= due => {
                *self = Self::Settled { route_ver: cur };
                PreviewDebounceEffect::Run { flush_departed_live: false }
            }
            Self::Waiting { .. } => PreviewDebounceEffect::DeferIncoming { flush_departed_live: false },
        }
    }
}

/// Trailing quiet delay before live `restore.persist` serializes and diffs dirty state.
pub(crate) const PERSIST_SETTLE_SECS: f64 = 1.0;
/// Maximum delay from the first unpersisted change during continuous drag, typing, or streaming.
pub(crate) const PERSIST_MAX_WAIT_SECS: f64 = 2.0;
/// Short deferral applied when a due flush lands on an actively scrolling/animating or
/// already-mutated frame so persistence never stacks onto heavy burst redraws.
pub(crate) const PERSIST_BUSY_DEFER_SECS: f64 = 0.032;
/// Hard upper bound from `first_dirty` after which a busy-deferred flush runs unconditionally.
pub(crate) const PERSIST_BUSY_MAX_WAIT_SECS: f64 = 5.0;

/// Explicit debounce state machine for scheduled `restore.persist` version changes.
/// Stored in a `Cell` on [`Restore`](super::Restore) so tracking dirty windows never bumps the tracked slot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PersistDebounce {
    #[default]
    Clean,
    Pending { seen: RestoreVersions, first_dirty: f64, due: f64, wake_armed: f64 },
}

pub(crate) enum PersistDebounceEvent {
    Poll { current: RestoreVersions, persisted: Option<RestoreVersions>, deferred_ready: bool, busy: bool, now: f64 },
    Flushed,
}

pub(crate) enum PersistDebounceEffect {
    Skip,
    WakeAt(f64),
    FlushNow,
}

impl PersistDebounce {
    pub(crate) fn step(&mut self, event: PersistDebounceEvent) -> PersistDebounceEffect {
        match (*self, event) {
            (_, PersistDebounceEvent::Flushed) => {
                *self = Self::Clean;
                PersistDebounceEffect::Skip
            }
            (_, PersistDebounceEvent::Poll { current, persisted: Some(prev), deferred_ready: false, .. })
                if current == prev =>
            {
                *self = Self::Clean;
                PersistDebounceEffect::Skip
            }
            // Initial poll, hydration transitions, and post-drag deferred side flush run immediately.
            (_, PersistDebounceEvent::Poll { current, persisted, deferred_ready, .. })
                if deferred_ready || persisted.is_none_or(|p| p.hydrated != current.hydrated) =>
            {
                *self = Self::Clean;
                PersistDebounceEffect::FlushNow
            }
            (Self::Clean, PersistDebounceEvent::Poll { current, now, .. }) => {
                let due = now + PERSIST_SETTLE_SECS;
                *self = Self::Pending { seen: current, first_dirty: now, due, wake_armed: due };
                PersistDebounceEffect::WakeAt(due)
            }
            (Self::Pending { seen, first_dirty, due, wake_armed }, PersistDebounceEvent::Poll { current, busy, now, .. }) => {
                let origin = first_dirty.min(now);
                let next_due = if current == seen && now >= first_dirty {
                    due
                } else {
                    (now + PERSIST_SETTLE_SECS).min(origin + PERSIST_MAX_WAIT_SECS).max(due)
                };
                if now + 1e-6 >= next_due {
                    let hard_cap = origin + PERSIST_BUSY_MAX_WAIT_SECS;
                    if busy && now + 1e-6 < hard_cap {
                        let defer_due = (now + PERSIST_BUSY_DEFER_SECS).min(hard_cap);
                        if wake_armed > now + 1e-6 && wake_armed <= defer_due + 1e-6 {
                            *self = Self::Pending { seen: current, first_dirty: origin, due: defer_due, wake_armed };
                            PersistDebounceEffect::Skip
                        } else {
                            *self = Self::Pending { seen: current, first_dirty: origin, due: defer_due, wake_armed: defer_due };
                            PersistDebounceEffect::WakeAt(defer_due)
                        }
                    } else {
                        *self = Self::Clean;
                        PersistDebounceEffect::FlushNow
                    }
                } else if wake_armed > now + 1e-6 && wake_armed <= next_due + 1e-6 {
                    *self = Self::Pending { seen: current, first_dirty: origin, due: next_due, wake_armed };
                    PersistDebounceEffect::Skip
                } else {
                    *self = Self::Pending { seen: current, first_dirty: origin, due: next_due, wake_armed: next_due };
                    PersistDebounceEffect::WakeAt(next_due)
                }
            }
        }
    }
}
