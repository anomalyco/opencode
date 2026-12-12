//! Readiness and poll cadence for parked background servers.

use super::{
    CadenceWake, DRAG_BG_INTERVAL_SECS, QUIET_BG_SRV_INTERVAL_SECS, WakeEffect, want_wake,
    within_interval,
};

/// Tri-state non-swapping readiness of parked background servers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ParkedReadiness {
    #[default]
    Idle,
    ReadyNow,
    DueAt(rune::time::Instant),
}

impl ParkedReadiness {
    #[inline]
    pub(crate) fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::ReadyNow, _) | (_, Self::ReadyNow) => Self::ReadyNow,
            (Self::DueAt(a), Self::DueAt(b)) => Self::DueAt(if a <= b { a } else { b }),
            (Self::DueAt(t), Self::Idle) | (Self::Idle, Self::DueAt(t)) => Self::DueAt(t),
            (Self::Idle, Self::Idle) => Self::Idle,
        }
    }
    #[inline] pub(crate) const fn is_ready(self) -> bool { matches!(self, Self::ReadyNow) }
    #[inline]
    pub(crate) fn from_clock_due(due_secs: f64, now_secs: f64, now_inst: rune::time::Instant) -> Self {
        let rem = due_secs - now_secs;
        if !rem.is_finite() || rem <= 1e-6 { Self::ReadyNow } else { Self::DueAt(now_inst + std::time::Duration::from_secs_f64(rem)) }
    }
    #[inline]
    pub(crate) fn from_ms_due(due_ms: i64, now_ms: i64, now_inst: rune::time::Instant) -> Self {
        let rem = due_ms.saturating_sub(now_ms);
        if rem <= 0 { Self::ReadyNow } else { Self::DueAt(now_inst + std::time::Duration::from_millis(rem as u64)) }
    }
    #[inline]
    pub(crate) fn from_instant_due(due: rune::time::Instant, now_inst: rune::time::Instant) -> Self {
        if now_inst >= due { Self::ReadyNow } else { Self::DueAt(due) }
    }
}

/// Keyed wake state while [`BgServerCadence::Quiescent`] waits for a future parked deadline.
#[derive(Clone, Copy, Default)]
pub(crate) enum QuiescentWake { #[default] Idle, Armed { at: f64, due: rune::time::Instant } }

#[derive(Clone, Copy, Default)]
pub(crate) enum BgServerCadence {
    #[default]
    Idle,
    Throttled { last_polled_at: f64, wake: CadenceWake },
    Dragging { last_polled_at: f64, wake: CadenceWake },
    /// All parked servers reported `Idle` or `DueAt(due)`: `BG_SRV_WAKE_KEY` is cancelled on
    /// `Idle` or armed once at the earliest future `due`; `last_polled_at` preserves the 10 Hz cap.
    Quiescent { last_polled_at: Option<f64>, wake: QuiescentWake },
}

#[derive(Clone, Copy)]
pub(crate) enum BgServerEvent {
    Precheck { now: f64, throttle: bool, dragging: bool },
    Poll { now: f64, now_inst: rune::time::Instant, throttle: bool, dragging: bool, readiness: ParkedReadiness },
    Deferred { now: f64, throttle: bool, dragging: bool },
    Empty,
}

impl BgServerCadence {
    #[inline]
    fn armed_wake(self) -> CadenceWake {
        match self {
            Self::Idle | Self::Quiescent { wake: QuiescentWake::Idle, .. } => CadenceWake::Idle,
            Self::Quiescent { wake: QuiescentWake::Armed { at, .. }, .. } => CadenceWake::Armed(at),
            Self::Throttled { wake, .. } | Self::Dragging { wake, .. } => wake,
        }
    }
}

/// Event-driven cadence for parked background server halves: skips probing inside an active
/// `Throttled` / `Dragging` window, cancels `BG_SRV_WAKE_KEY` on `ParkedReadiness::Idle`, arms
/// once at `earliest` on `ParkedReadiness::DueAt(earliest)`, enforces 10 Hz on bursts, and flushes
/// immediately on drag release or after an idle gap.
pub(crate) fn step_bg_server_cadence(state: &mut BgServerCadence, event: BgServerEvent) -> (bool, WakeEffect) {
    let mut armed = state.armed_wake();
    match event {
        BgServerEvent::Empty => {
            *state = BgServerCadence::Idle;
            (false, want_wake(&mut armed, WakeEffect::Cancel))
        }
        BgServerEvent::Deferred { now, throttle, dragging } => {
            if !throttle {
                return (false, WakeEffect::None);
            }
            match *state {
                BgServerCadence::Throttled { last_polled_at, mut wake } => {
                    let due = (last_polled_at + QUIET_BG_SRV_INTERVAL_SECS).max(now + 0.001);
                    let fx = want_wake(&mut wake, WakeEffect::At(due));
                    *state = BgServerCadence::Throttled { last_polled_at, wake };
                    (false, fx)
                }
                BgServerCadence::Dragging { last_polled_at, mut wake } => {
                    let due = (last_polled_at + DRAG_BG_INTERVAL_SECS).max(now + 0.001);
                    let fx = want_wake(&mut wake, WakeEffect::At(due));
                    *state = BgServerCadence::Dragging { last_polled_at, wake };
                    (false, fx)
                }
                BgServerCadence::Idle | BgServerCadence::Quiescent { .. } => {
                    let due = now + if dragging { DRAG_BG_INTERVAL_SECS } else { QUIET_BG_SRV_INTERVAL_SECS };
                    let fx = want_wake(&mut armed, WakeEffect::At(due));
                    *state = if dragging {
                        BgServerCadence::Dragging { last_polled_at: now, wake: armed }
                    } else {
                        BgServerCadence::Throttled { last_polled_at: now, wake: armed }
                    };
                    (false, fx)
                }
            }
        }
        BgServerEvent::Precheck { now, throttle, dragging } => {
            if !throttle { return (false, WakeEffect::None); }
            match *state {
                BgServerCadence::Throttled { last_polled_at, mut wake }
                    if !dragging && within_interval(now, last_polled_at, QUIET_BG_SRV_INTERVAL_SECS) =>
                {
                    let fx = want_wake(&mut wake, WakeEffect::At(last_polled_at + QUIET_BG_SRV_INTERVAL_SECS));
                    *state = BgServerCadence::Throttled { last_polled_at, wake };
                    (true, fx)
                }
                BgServerCadence::Dragging { last_polled_at, mut wake }
                    if dragging && within_interval(now, last_polled_at, DRAG_BG_INTERVAL_SECS) =>
                {
                    let fx = want_wake(&mut wake, WakeEffect::At(last_polled_at + DRAG_BG_INTERVAL_SECS));
                    *state = BgServerCadence::Dragging { last_polled_at, wake };
                    (true, fx)
                }
                _ => (false, WakeEffect::None),
            }
        }
        BgServerEvent::Poll { now, now_inst, throttle, dragging, readiness } => {
            if !throttle {
                let wake = want_wake(&mut armed, WakeEffect::Cancel);
                *state = if dragging { BgServerCadence::Dragging { last_polled_at: now, wake: armed } }
                else { BgServerCadence::Throttled { last_polled_at: now, wake: armed } };
                return (true, wake);
            }
            let effective = match readiness {
                ParkedReadiness::DueAt(due) if now_inst >= due => ParkedReadiness::ReadyNow,
                other => other,
            };
            match effective {
                ParkedReadiness::Idle => {
                    let last_polled_at = match *state {
                        BgServerCadence::Idle => None,
                        BgServerCadence::Quiescent { last_polled_at, .. } => last_polled_at,
                        BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Dragging { last_polled_at, .. } => Some(last_polled_at),
                    };
                    let wake = want_wake(&mut armed, WakeEffect::Cancel);
                    *state = BgServerCadence::Quiescent { last_polled_at, wake: QuiescentWake::Idle };
                    return (false, wake);
                }
                ParkedReadiness::DueAt(due) => {
                    let (last_polled_at, prev_q) = match *state {
                        BgServerCadence::Idle => (None, QuiescentWake::Idle),
                        BgServerCadence::Quiescent { last_polled_at, wake } => (last_polled_at, wake),
                        BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Dragging { last_polled_at, .. } => (Some(last_polled_at), QuiescentWake::Idle),
                    };
                    if let QuiescentWake::Armed { at, due: prev_due } = prev_q && prev_due == due && now + 1e-4 < at {
                        return (false, WakeEffect::None);
                    }
                    let target = now + due.saturating_duration_since(now_inst).as_secs_f64().max(0.001);
                    *state = BgServerCadence::Quiescent { last_polled_at, wake: QuiescentWake::Armed { at: target, due } };
                    return (false, WakeEffect::At(target));
                }
                ParkedReadiness::ReadyNow => {}
            }
            let (poll_now, want, next_drag, last_polled_at) = match (*state, dragging) {
                (BgServerCadence::Dragging { .. }, false) => (true, WakeEffect::Cancel, false, now),
                (BgServerCadence::Dragging { last_polled_at, .. } | BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Quiescent { last_polled_at: Some(last_polled_at), .. }, true)
                    if within_interval(now, last_polled_at, DRAG_BG_INTERVAL_SECS) =>
                {
                    (false, WakeEffect::At(last_polled_at + DRAG_BG_INTERVAL_SECS), true, last_polled_at)
                }
                (_, true) => (true, WakeEffect::Cancel, true, now),
                (BgServerCadence::Idle | BgServerCadence::Quiescent { last_polled_at: None, .. }, false) => (true, WakeEffect::Cancel, false, now),
                (BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Quiescent { last_polled_at: Some(last_polled_at), .. }, false) => {
                    if within_interval(now, last_polled_at, QUIET_BG_SRV_INTERVAL_SECS) {
                        (false, WakeEffect::At(last_polled_at + QUIET_BG_SRV_INTERVAL_SECS), false, last_polled_at)
                    } else {
                        (true, WakeEffect::Cancel, false, now)
                    }
                }
            };
            let wake = want_wake(&mut armed, want);
            *state = if next_drag { BgServerCadence::Dragging { last_polled_at, wake: armed } }
            else { BgServerCadence::Throttled { last_polled_at, wake: armed } };
            (poll_now, wake)
        }
    }
}
