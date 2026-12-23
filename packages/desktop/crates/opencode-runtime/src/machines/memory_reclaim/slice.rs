//! Explicit pacing and phase state machine slicing active and maintenance reclaim passes across quiet polls.

/// Gentle inter-slice spacing on quiet polls (`50 ms`) so slices never stack on back-to-back
/// 60/120 Hz frames while completing well under the 10-second `App::on_rest` window.
pub const SLICE_GAP_SECS: f64 = 0.050;
/// Quiet-settle retry delay (`120 ms`) when a slice pauses for `is_persist_frame_busy()`,
/// `is_scroll_or_drag_active()`, or `tx.input_waiting()`.
const PAUSE_RETRY_SECS: f64 = 0.120;
/// Hard cap (`5 s`) while `!input_waiting` so continuous streaming or spinner frames cannot starve
/// an incremental maintenance pass indefinitely.
const MAX_DEFER_SECS: f64 = 5.0;
const DUE_EPS_SECS: f64 = 1e-4;

/// Explicit pacing sub-state for an active [`MaintenanceSlice`] (no encoded `Option`/bool flags).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SlicePace {
    /// Ready to advance on the next quiet poll at or after `due`.
    Scheduled { due: f64, wake_armed: f64 },
    /// Deferred by `is_persist_frame_busy()`, `is_scroll_or_drag_active()`, or `tx.input_waiting()`; preserves `earliest_due` so
    /// the 50 ms inter-slice gap is never bypassed if the window settles early, retries at
    /// `wake_armed`, and forces one bounded slice (while `!input_waiting`) once `MAX_DEFER_SECS`
    /// elapses past `first_paused`.
    Paused {
        earliest_due: f64,
        first_paused: f64,
        wake_armed: f64,
    },
}

/// Explicit state machine stepping a 30-second `SweepMode::Active` or 5-minute
/// `SweepMode::Maintenance` sweep one bounded slice per quiet poll. The accumulator `A` is boxed so
/// `Idle` keeps the host slot compact (`<= 64 B`).
#[derive(Default)]
pub enum MaintenanceSlice<K, A> {
    #[default]
    Idle,
    SweepingServers {
        keys: Vec<K>,
        idx: usize,
        acc: Box<A>,
        pace: SlicePace,
    },
    PruningTables {
        acc: Box<A>,
        pace: SlicePace,
    },
    RetainingUsersAndMaps {
        acc: Box<A>,
        pace: SlicePace,
    },
    ActiveTailHooks {
        acc: Box<A>,
        pace: SlicePace,
    },
    QuietTailCleanups {
        pace: SlicePace,
    },
    PluginGcAndHeap {
        pace: SlicePace,
    },
}

impl<K, A> MaintenanceSlice<K, A> {
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub fn pace_mut(&mut self) -> Option<&mut SlicePace> {
        match self {
            Self::Idle => None,
            Self::SweepingServers { pace, .. }
            | Self::PruningTables { pace, .. }
            | Self::RetainingUsersAndMaps { pace, .. }
            | Self::ActiveTailHooks { pace, .. }
            | Self::QuietTailCleanups { pace }
            | Self::PluginGcAndHeap { pace } => Some(pace),
        }
    }
}

pub enum SliceEvent<K, A> {
    Start {
        now: f64,
        keys: Vec<K>,
        acc: Box<A>,
    },
    Poll {
        now: f64,
        busy: bool,
        input_waiting: bool,
    },
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SliceEffect {
    None,
    WakeAt(f64),
    RunStep,
    Cancelled,
}

pub fn next_pace(now: f64) -> SlicePace {
    let due = now + SLICE_GAP_SECS;
    SlicePace::Scheduled {
        due,
        wake_armed: due,
    }
}

pub fn pause_pace(pace: &mut SlicePace, now: f64, allow_cap: bool) -> SliceEffect {
    if !now.is_finite() {
        return if allow_cap {
            SliceEffect::RunStep
        } else {
            SliceEffect::None
        };
    }
    match *pace {
        SlicePace::Scheduled { due, wake_armed } => {
            let next_due = (now + PAUSE_RETRY_SECS).max(due);
            if wake_armed > now + DUE_EPS_SECS && wake_armed <= next_due + DUE_EPS_SECS {
                *pace = SlicePace::Paused {
                    earliest_due: due,
                    first_paused: now,
                    wake_armed,
                };
                SliceEffect::None
            } else {
                *pace = SlicePace::Paused {
                    earliest_due: due,
                    first_paused: now,
                    wake_armed: next_due,
                };
                SliceEffect::WakeAt(next_due)
            }
        }
        SlicePace::Paused {
            earliest_due,
            first_paused,
            wake_armed,
        } => {
            let origin = first_paused.min(now);
            let hard_cap = (origin + MAX_DEFER_SECS).max(earliest_due);
            if allow_cap && now + DUE_EPS_SECS >= hard_cap {
                return SliceEffect::RunStep;
            }
            let next_due = if allow_cap {
                (now + PAUSE_RETRY_SECS).max(earliest_due).min(hard_cap)
            } else {
                (now + PAUSE_RETRY_SECS).max(earliest_due)
            };
            if wake_armed > now + DUE_EPS_SECS && wake_armed <= next_due + DUE_EPS_SECS {
                *pace = SlicePace::Paused {
                    earliest_due,
                    first_paused: origin,
                    wake_armed,
                };
                SliceEffect::None
            } else {
                *pace = SlicePace::Paused {
                    earliest_due,
                    first_paused: origin,
                    wake_armed: next_due,
                };
                SliceEffect::WakeAt(next_due)
            }
        }
    }
}

/// Non-generic inter-slice polling transition kept out of [`step_slice`] so monomorphizing
/// `step_slice` for a host's `(K, A)` stays minimal.
pub fn poll_pace(pace: &mut SlicePace, now: f64, busy: bool, input_waiting: bool) -> SliceEffect {
    if input_waiting {
        return pause_pace(pace, now, false);
    }
    if busy {
        return pause_pace(pace, now, true);
    }
    match *pace {
        SlicePace::Scheduled { due, .. } if now.is_finite() && now + DUE_EPS_SECS < due => {
            SliceEffect::None
        }
        SlicePace::Paused {
            earliest_due,
            wake_armed,
            ..
        } if now.is_finite() && now + DUE_EPS_SECS < earliest_due => {
            *pace = SlicePace::Scheduled {
                due: earliest_due,
                wake_armed: earliest_due,
            };
            if wake_armed > earliest_due + DUE_EPS_SECS || wake_armed <= now + DUE_EPS_SECS {
                SliceEffect::WakeAt(earliest_due)
            } else {
                SliceEffect::None
            }
        }
        _ => SliceEffect::RunStep,
    }
}

pub fn step_slice<K, A>(
    state: &mut MaintenanceSlice<K, A>,
    event: SliceEvent<K, A>,
) -> SliceEffect {
    match event {
        SliceEvent::Start { now, keys, acc } => {
            if state.is_active() {
                return SliceEffect::None;
            }
            let pace = SlicePace::Scheduled {
                due: now,
                wake_armed: now,
            };
            *state = if keys.is_empty() {
                MaintenanceSlice::PruningTables { acc, pace }
            } else {
                MaintenanceSlice::SweepingServers {
                    keys,
                    idx: 0,
                    acc,
                    pace,
                }
            };
            SliceEffect::RunStep
        }
        SliceEvent::Poll {
            now,
            busy,
            input_waiting,
        } => {
            let Some(pace) = state.pace_mut() else {
                return SliceEffect::None;
            };
            poll_pace(pace, now, busy, input_waiting)
        }
        SliceEvent::Cancel => {
            if !state.is_active() {
                return SliceEffect::None;
            }
            *state = MaintenanceSlice::Idle;
            SliceEffect::Cancelled
        }
    }
}
