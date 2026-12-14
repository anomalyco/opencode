//! Explicit fetch-lifecycle and wake-timer state machines for Automations polling.

/// Whether a new revalidation was requested while a list GET was already in flight.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Revalidate {
    #[default]
    None,
    /// One follow-up GET is owed as soon as the in-flight response settles.
    Queued,
}

/// Explicit per-server fetch lifecycle for `GET /api/experimental/automation`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FetchPhase {
    #[default]
    Idle,
    Loading {
        revalidate: Revalidate,
    },
    Loaded {
        last_at: f64,
    },
    /// Cached rows stay visible while an immediate revalidation GET is queued.
    Stale {
        last_at: f64,
    },
    /// Revalidation GET is in flight while cached rows stay visible.
    Refreshing {
        last_at: f64,
        revalidate: Revalidate,
    },
    Unsupported,
    Failed {
        last_at: f64,
    },
}

impl FetchPhase {
    #[inline]
    pub const fn is_loading(self) -> bool {
        matches!(self, Self::Idle | Self::Loading { .. })
    }

    #[inline]
    pub const fn is_loaded(self) -> bool {
        matches!(
            self,
            Self::Loaded { .. } | Self::Stale { .. } | Self::Refreshing { .. }
        )
    }

    #[inline]
    pub const fn is_healthy_or_inflight(self) -> bool {
        matches!(
            self,
            Self::Loaded { .. }
                | Self::Stale { .. }
                | Self::Loading { .. }
                | Self::Refreshing { .. }
        )
    }

    #[inline]
    pub const fn is_failed(self) -> bool {
        matches!(self, Self::Failed { .. })
    }

    #[inline]
    pub const fn is_due_now(self) -> bool {
        matches!(self, Self::Idle | Self::Stale { .. })
    }

    /// `(last_at, interval)` when periodic polling should fire for this phase.
    ///
    /// While the Automations screen is open, any supported server keeps polling on the open
    /// cadence even when `rows` is currently empty and `/automation` is not yet cached as offered.
    /// While hidden, empty servers without `/automation` stay quiet.
    #[inline]
    pub const fn refresh_window(
        self,
        open: bool,
        has_rows: bool,
        offered: bool,
        interval: f64,
    ) -> Option<(f64, f64)> {
        match self {
            Self::Loaded { last_at } if open || has_rows || offered => Some((last_at, interval)),
            Self::Failed { last_at } if open || offered => Some((last_at, interval)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum FetchEvent {
    EnterTab,
    Invalidate,
    ServerChanged,
    StartFetch,
    SpawnFailed,
    ListSupported { now: f64 },
    ListUnsupported,
    ListFailed { now: f64 },
}

pub(super) fn step_fetch(phase: &mut FetchPhase, event: FetchEvent) -> bool {
    let next = match (*phase, event) {
        (_, FetchEvent::ServerChanged) => FetchPhase::Idle,
        (FetchPhase::Idle, FetchEvent::EnterTab | FetchEvent::Invalidate) => FetchPhase::Idle,
        (FetchPhase::Unsupported, FetchEvent::EnterTab | FetchEvent::Invalidate) => {
            FetchPhase::Unsupported
        }
        (FetchPhase::Failed { .. }, FetchEvent::EnterTab | FetchEvent::Invalidate) => {
            FetchPhase::Idle
        }
        (
            FetchPhase::Loaded { last_at } | FetchPhase::Stale { last_at },
            FetchEvent::EnterTab | FetchEvent::Invalidate,
        ) => FetchPhase::Stale { last_at },
        (FetchPhase::Loading { .. }, FetchEvent::EnterTab | FetchEvent::Invalidate) => {
            FetchPhase::Loading {
                revalidate: Revalidate::Queued,
            }
        }
        (FetchPhase::Refreshing { last_at, .. }, FetchEvent::EnterTab | FetchEvent::Invalidate) => {
            FetchPhase::Refreshing {
                last_at,
                revalidate: Revalidate::Queued,
            }
        }
        (FetchPhase::Idle | FetchPhase::Failed { .. }, FetchEvent::StartFetch) => {
            FetchPhase::Loading {
                revalidate: Revalidate::None,
            }
        }
        (
            FetchPhase::Loaded { last_at } | FetchPhase::Stale { last_at },
            FetchEvent::StartFetch,
        ) => FetchPhase::Refreshing {
            last_at,
            revalidate: Revalidate::None,
        },
        (
            p @ (FetchPhase::Loading { .. }
            | FetchPhase::Refreshing { .. }
            | FetchPhase::Unsupported),
            FetchEvent::StartFetch,
        ) => p,
        (FetchPhase::Loading { .. }, FetchEvent::SpawnFailed) => FetchPhase::Idle,
        (FetchPhase::Refreshing { last_at, .. }, FetchEvent::SpawnFailed) => {
            FetchPhase::Stale { last_at }
        }
        (p, FetchEvent::SpawnFailed) => p,
        (
            FetchPhase::Loading {
                revalidate: Revalidate::Queued,
            }
            | FetchPhase::Refreshing {
                revalidate: Revalidate::Queued,
                ..
            },
            FetchEvent::ListSupported { now },
        ) => FetchPhase::Stale { last_at: now },
        (_, FetchEvent::ListSupported { now }) => FetchPhase::Loaded { last_at: now },
        (_, FetchEvent::ListUnsupported) => FetchPhase::Unsupported,
        (_, FetchEvent::ListFailed { now }) => FetchPhase::Failed { last_at: now },
    };
    let changed = *phase != next;
    *phase = next;
    changed
}

/// Explicit timer-arming state machine for automations polling so each due deadline is
/// scheduled once instead of pushing a fresh relative `wake_after` on every poll (which creates a
/// self-sustaining idle wake echo chamber).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum PollWake {
    #[default]
    Idle,
    Armed {
        due: f64,
    },
}

pub(super) enum WakeEvent {
    Sync { now: f64, want_due: Option<f64> },
}

pub(super) fn step_wake(state: &mut PollWake, event: WakeEvent) -> Option<f64> {
    let WakeEvent::Sync { now, want_due } = event;
    match (*state, want_due) {
        (_, None) => {
            *state = PollWake::Idle;
            None
        }
        (PollWake::Armed { due: prev }, Some(due)) if prev > now + 1e-6 && prev <= due + 1e-6 => {
            None
        }
        (_, Some(due)) => {
            *state = PollWake::Armed { due };
            Some(due)
        }
    }
}
