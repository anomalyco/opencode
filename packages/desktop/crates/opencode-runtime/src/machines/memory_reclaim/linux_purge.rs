//! Linux/other-Unix mimalloc purge cadence and sharp-drop gate for the active sweeps.

use std::time::Duration;

use rune::time::Instant;

const PURGE_DROP_BYTES: u64 = 8 * 1024 * 1024;
const FAST_PURGE_DROP_BYTES: u64 = 16 * 1024 * 1024;
const FAST_DROP_COOLDOWN: Duration = Duration::from_secs(30);
const FAST_DROP_ARM_TTL: Duration = Duration::from_secs(10);
const PURGE_OVERHEAD_BYTES: u64 = 64 * 1024 * 1024;
/// Quantization hysteresis for updating the intra-sweep peak on `poll`.
const PEAK_HYSTERESIS_BYTES: u64 = 1024 * 1024;
const HIGH_OVERHEAD_SWEEPS: u8 = 2;
const PERIODIC_PURGE_SWEEPS: u8 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PurgeTracker {
    #[default]
    Unprimed,
    Tracking {
        peak_live: u64,
        baseline_retained: Option<u64>,
        soft_sweeps: u8,
    },
    Uncounted {
        soft_sweeps: u8,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SweepKind {
    Periodic,
    FastDrop,
}

#[derive(Clone, Copy, Debug)]
pub enum PurgeEvent {
    ObserveLive(u64),
    ActiveSweep {
        live: Option<u64>,
        os_retained: Option<u64>,
        kind: SweepKind,
    },
    AfterForcePurge {
        live: Option<u64>,
        os_retained: Option<u64>,
    },
    ExternalPurge {
        live: Option<u64>,
    },
    FullRest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PurgeAction {
    None,
    Soft,
    Force,
}

impl PurgeTracker {
    pub fn needs_os_retained(self, live: Option<u64>, kind: SweepKind) -> bool {
        let (Some(live), SweepKind::Periodic) = (live, kind) else {
            return false;
        };
        match self {
            Self::Unprimed => true,
            Self::Tracking {
                peak_live,
                baseline_retained,
                soft_sweeps,
            } => {
                let elapsed = soft_sweeps.saturating_add(1);
                let dropped = peak_live.saturating_sub(live) >= PURGE_DROP_BYTES;
                !dropped
                    && elapsed < PERIODIC_PURGE_SWEEPS
                    && (baseline_retained.is_none() || elapsed >= HIGH_OVERHEAD_SWEEPS)
            }
            Self::Uncounted { soft_sweeps } => (HIGH_OVERHEAD_SWEEPS..PERIODIC_PURGE_SWEEPS)
                .contains(&soft_sweeps.saturating_add(1)),
        }
    }

    pub fn has_sharp_drop(self, live: u64) -> bool {
        matches!(self, Self::Tracking { peak_live, .. } if peak_live.saturating_sub(live) >= FAST_PURGE_DROP_BYTES)
    }
}

pub fn step_purge(state: &mut PurgeTracker, event: PurgeEvent) -> PurgeAction {
    match (*state, event) {
        (_, PurgeEvent::FullRest) => {
            *state = PurgeTracker::Unprimed;
            PurgeAction::None
        }
        (PurgeTracker::Unprimed, PurgeEvent::ObserveLive(live)) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: None,
                soft_sweeps: 0,
            };
            PurgeAction::None
        }
        (
            PurgeTracker::Tracking {
                peak_live,
                baseline_retained,
                soft_sweeps,
            },
            PurgeEvent::ObserveLive(live),
        ) => {
            if live >= peak_live.saturating_add(PEAK_HYSTERESIS_BYTES) {
                *state = PurgeTracker::Tracking {
                    peak_live: live,
                    baseline_retained,
                    soft_sweeps,
                };
            }
            PurgeAction::None
        }
        (PurgeTracker::Uncounted { soft_sweeps }, PurgeEvent::ObserveLive(live)) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: None,
                soft_sweeps,
            };
            PurgeAction::None
        }
        (
            _,
            PurgeEvent::AfterForcePurge {
                live: Some(live),
                os_retained,
            },
        ) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: os_retained,
                soft_sweeps: 0,
            };
            PurgeAction::None
        }
        (_, PurgeEvent::ExternalPurge { live: Some(live) }) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: None,
                soft_sweeps: 0,
            };
            PurgeAction::None
        }
        (
            _,
            PurgeEvent::AfterForcePurge { live: None, .. }
            | PurgeEvent::ExternalPurge { live: None },
        ) => {
            *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
            PurgeAction::None
        }
        (
            cur,
            PurgeEvent::ActiveSweep {
                live: Some(live),
                os_retained,
                kind,
            },
        ) => {
            let (peak_live, prev_baseline, prev_soft) = match cur {
                PurgeTracker::Unprimed => (live, None, 0),
                PurgeTracker::Tracking {
                    peak_live,
                    baseline_retained,
                    soft_sweeps,
                } => (peak_live.max(live), baseline_retained, soft_sweeps),
                PurgeTracker::Uncounted { soft_sweeps } => (live, None, soft_sweeps),
            };
            let elapsed = prev_soft.saturating_add(1);
            let dropped = peak_live.saturating_sub(live) >= PURGE_DROP_BYTES;
            let high_overhead = matches!(
                (prev_baseline, os_retained),
                (Some(base), Some(os)) if os.saturating_sub(base) >= PURGE_OVERHEAD_BYTES
            );
            let due_periodic = kind == SweepKind::Periodic
                && (elapsed >= PERIODIC_PURGE_SWEEPS
                    || (high_overhead && elapsed >= HIGH_OVERHEAD_SWEEPS));
            if dropped || due_periodic {
                *state = PurgeTracker::Tracking {
                    peak_live: live,
                    baseline_retained: prev_baseline,
                    soft_sweeps: 0,
                };
                PurgeAction::Force
            } else {
                let baseline_retained = match (prev_baseline, os_retained) {
                    (Some(base), Some(os)) => Some(base.min(os)),
                    (None, Some(os)) => Some(os),
                    (prev, None) => prev,
                };
                // A rebounded or duplicate fast-drop sweep must not advance the 30 s counter.
                let soft_sweeps = if kind == SweepKind::Periodic {
                    elapsed
                } else {
                    prev_soft
                };
                *state = PurgeTracker::Tracking {
                    peak_live,
                    baseline_retained,
                    soft_sweeps,
                };
                PurgeAction::Soft
            }
        }
        (
            cur,
            PurgeEvent::ActiveSweep {
                live: None, kind, ..
            },
        ) => {
            let prev_soft = match cur {
                PurgeTracker::Unprimed => 0,
                PurgeTracker::Tracking { soft_sweeps, .. }
                | PurgeTracker::Uncounted { soft_sweeps } => soft_sweeps,
            };
            let elapsed = prev_soft.saturating_add(1);
            if kind == SweepKind::Periodic && elapsed >= PERIODIC_PURGE_SWEEPS {
                *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
                PurgeAction::Force
            } else {
                *state = PurgeTracker::Uncounted {
                    soft_sweeps: if kind == SweepKind::Periodic {
                        elapsed
                    } else {
                        prev_soft
                    },
                };
                PurgeAction::Soft
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
enum FastSweepPhase {
    #[default]
    Ready,
    Armed {
        until: Instant,
    },
    Cooling {
        until: Instant,
    },
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FastSweepGate {
    epoch: u64,
    phase: FastSweepPhase,
}

impl FastSweepGate {
    pub const fn new() -> Self {
        Self {
            epoch: 0,
            phase: FastSweepPhase::Ready,
        }
    }

    pub fn try_arm(&mut self, now: Instant) -> Option<u64> {
        let allow = match self.phase {
            FastSweepPhase::Ready => true,
            FastSweepPhase::Armed { until } | FastSweepPhase::Cooling { until } => now >= until,
        };
        if !allow {
            return None;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.phase = FastSweepPhase::Armed {
            until: now + FAST_DROP_ARM_TTL,
        };
        Some(self.epoch)
    }

    pub fn claim(&mut self, epoch: u64, now: Instant) -> bool {
        if self.epoch == epoch && matches!(self.phase, FastSweepPhase::Armed { .. }) {
            self.phase = FastSweepPhase::Cooling {
                until: now + FAST_DROP_COOLDOWN,
            };
            true
        } else {
            false
        }
    }

    pub fn cancel_armed(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if matches!(self.phase, FastSweepPhase::Armed { .. }) {
            self.phase = FastSweepPhase::Ready;
        }
    }
}
