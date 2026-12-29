//! Readiness and poll cadence for parked background servers.

#![forbid(unsafe_code)]

use super::cadence::{
    CadenceWake, DRAG_BG_INTERVAL_SECS, QUIET_BG_SRV_INTERVAL_SECS, WakeEffect, want_wake,
    within_interval,
};
use super::host::{BgPlanStatus, TickCadenceHost};

/// Tri-state non-swapping readiness of parked background servers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParkedReadiness {
    #[default]
    Idle,
    ReadyNow,
    DueAt(rune::time::Instant),
}

impl ParkedReadiness {
    #[inline]
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::ReadyNow, _) | (_, Self::ReadyNow) => Self::ReadyNow,
            (Self::DueAt(a), Self::DueAt(b)) => Self::DueAt(if a <= b { a } else { b }),
            (Self::DueAt(t), Self::Idle) | (Self::Idle, Self::DueAt(t)) => Self::DueAt(t),
            (Self::Idle, Self::Idle) => Self::Idle,
        }
    }
    #[inline] pub const fn is_ready(self) -> bool { matches!(self, Self::ReadyNow) }
    #[inline]
    pub fn from_clock_due(due_secs: f64, now_secs: f64, now_inst: rune::time::Instant) -> Self {
        let rem = due_secs - now_secs;
        if !rem.is_finite() || rem <= 1e-6 {
            return Self::ReadyNow;
        }
        let dur = std::time::Duration::try_from_secs_f64(rem).unwrap_or(std::time::Duration::MAX);
        now_inst.checked_add(dur).map_or(Self::Idle, Self::DueAt)
    }
    #[inline]
    pub fn from_ms_due(due_ms: i64, now_ms: i64, now_inst: rune::time::Instant) -> Self {
        let rem = due_ms.saturating_sub(now_ms);
        if rem <= 0 { Self::ReadyNow } else { Self::DueAt(now_inst + std::time::Duration::from_millis(rem as u64)) }
    }
    #[inline]
    pub fn from_instant_due(due: rune::time::Instant, now_inst: rune::time::Instant) -> Self {
        if now_inst >= due { Self::ReadyNow } else { Self::DueAt(due) }
    }
}

/// O(1) UI-thread structural stamp covering non-waker inputs read by `Half::parked_readiness`,
/// parked snapshot staleness (`snap::is_parked_stale`), and archived fetches (server switches,
/// health, settings, menus/unread/preferences, permissions, sandboxes, layout, launch, queue).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct BgUiStamp {
    pub parked_len: usize,
    pub checkout_ver: u64,
    pub runtime_ver: u64,
    pub servers_ver: u64,
    pub servers_health_ver: u64,
    pub settings_ver: u64,
    pub launch_ver: u64,
    pub route_ver: u64,
    pub tabs_ver: u64,
    pub layout_ver: u64,
    pub server_links_ver: u64,
    pub session_states_ver: u64,
    pub queue_ver: u64,
    pub menus_ver: u64,
    pub menu_gens: (u64, u64),
    pub permissions_ver: u64,
    pub project_sandboxes_ver: u64,
    pub sidebar_redraw: bool,
}

/// Keyed wake state while [`BgServerCadence::Quiescent`] waits for a future parked deadline.
#[derive(Clone, Copy, Default)]
pub enum QuiescentWake { #[default] Idle, Armed { at: f64, due: rune::time::Instant } }

#[derive(Clone, Copy, Default)]
pub enum BgServerCadence {
    #[default]
    Idle,
    Throttled { last_polled_at: f64, wake: CadenceWake },
    Dragging { last_polled_at: f64, wake: CadenceWake },
    /// All parked servers reported `Idle` or `DueAt(due)` at `(wake_seq, ui_stamp)`:
    /// `BG_SRV_WAKE_KEY` is cancelled on `Idle` or armed once at the earliest future `due`;
    /// `Precheck` skips O(n) parked probes while `wake_seq` & `ui_stamp` match and `now < at`.
    Quiescent {
        last_polled_at: Option<f64>,
        wake: QuiescentWake,
        wake_seq: u64,
        ui_stamp: BgUiStamp,
    },
}

#[derive(Clone, Copy)]
pub enum BgServerEvent {
    Precheck { now: f64, throttle: bool, dragging: bool, wake_seq: u64, ui_stamp: BgUiStamp },
    Poll {
        now: f64,
        now_inst: rune::time::Instant,
        throttle: bool,
        dragging: bool,
        readiness: ParkedReadiness,
        wake_seq: u64,
        ui_stamp: BgUiStamp,
    },
    Deferred { now: f64, throttle: bool, dragging: bool },
    AfterDrain { due: f64 },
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

    /// Read-only O(1) check for `SkipPlan` (`SKIP_BG_SERVERS_QUIESCENT`): true when
    /// `servers.background` needs neither a wake update nor a parked-server scan this tick.
    pub fn can_skip_in_plan(
        self,
        host: &dyn TickCadenceHost,
        now: f64,
        throttle: bool,
        dragging: bool,
        wake_seq: u64,
    ) -> bool {
        match host.bg_plan_status(throttle) {
            BgPlanStatus::NotLive => return true,
            BgPlanStatus::Active => return false,
            BgPlanStatus::Empty => return matches!(self, Self::Idle),
            BgPlanStatus::CheckCadence => {}
        }
        match self {
            Self::Throttled { last_polled_at, wake: CadenceWake::Armed(due) } => {
                !dragging
                    && within_interval(now, last_polled_at, QUIET_BG_SRV_INTERVAL_SECS)
                    && due.to_bits() == (last_polled_at + QUIET_BG_SRV_INTERVAL_SECS).to_bits()
            }
            Self::Dragging { last_polled_at, wake: CadenceWake::Armed(due) } => {
                dragging
                    && within_interval(now, last_polled_at, DRAG_BG_INTERVAL_SECS)
                    && due.to_bits() == (last_polled_at + DRAG_BG_INTERVAL_SECS).to_bits()
            }
            Self::Quiescent { wake: QuiescentWake::Idle, wake_seq: prev_seq, ui_stamp, .. } => {
                wake_seq == prev_seq && host.capture_bg_ui_stamp() == ui_stamp
            }
            Self::Quiescent { wake: QuiescentWake::Armed { at, .. }, wake_seq: prev_seq, ui_stamp, .. } => {
                wake_seq == prev_seq && now + 1e-4 < at && host.capture_bg_ui_stamp() == ui_stamp
            }
            _ => false,
        }
    }

    /// Earliest window-clock deadline before which `can_skip_in_plan` remains valid (`INFINITY` if none).
    #[inline]
    pub fn next_due_clock(self) -> f64 {
        match self {
            Self::Idle | Self::Quiescent { wake: QuiescentWake::Idle, .. } => f64::INFINITY,
            Self::Quiescent { wake: QuiescentWake::Armed { at, .. }, .. } => at - 1e-4,
            Self::Throttled { last_polled_at, .. } => last_polled_at + QUIET_BG_SRV_INTERVAL_SECS - 1e-4,
            Self::Dragging { last_polled_at, .. } => last_polled_at + DRAG_BG_INTERVAL_SECS - 1e-4,
        }
    }
}

/// Event-driven cadence for parked background server halves: skips probing inside an active
/// `Throttled`, `Dragging`, or clean `Quiescent` window, cancels `BG_SRV_WAKE_KEY` on
/// `ParkedReadiness::Idle`, arms once at `earliest` on `ParkedReadiness::DueAt(earliest)`,
/// enforces 10 Hz on bursts, and flushes immediately on drag release or after an idle gap.
pub fn step_bg_server_cadence(state: &mut BgServerCadence, event: BgServerEvent) -> (bool, WakeEffect) {
    let mut armed = state.armed_wake();
    match event {
        BgServerEvent::Empty => {
            *state = BgServerCadence::Idle;
            (false, want_wake(&mut armed, WakeEffect::Cancel))
        }
        BgServerEvent::AfterDrain { due } => {
            // Keep the burst throttle and any earlier deferred stream wake.
            // A Stop deadline alone doesn't certify that all other work is idle.
            let wake = match state {
                BgServerCadence::Throttled { wake, .. } | BgServerCadence::Dragging { wake, .. } => wake,
                _ => return (false, WakeEffect::None),
            };
            let at = match *wake {
                CadenceWake::Armed(at) => at.min(due),
                CadenceWake::Idle => due,
            };
            (false, want_wake(wake, WakeEffect::At(at)))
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
        BgServerEvent::Precheck { now, throttle, dragging, wake_seq, ui_stamp } => {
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
                BgServerCadence::Quiescent { wake: QuiescentWake::Idle, wake_seq: prev_seq, ui_stamp: prev_ui, .. }
                    if wake_seq == prev_seq && ui_stamp == prev_ui =>
                {
                    (true, WakeEffect::None)
                }
                BgServerCadence::Quiescent { wake: QuiescentWake::Armed { at, .. }, wake_seq: prev_seq, ui_stamp: prev_ui, .. }
                    if wake_seq == prev_seq && ui_stamp == prev_ui && now + 1e-4 < at =>
                {
                    (true, WakeEffect::None)
                }
                _ => (false, WakeEffect::None),
            }
        }
        BgServerEvent::Poll { now, now_inst, throttle, dragging, readiness, wake_seq, ui_stamp } => {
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
                    *state = BgServerCadence::Quiescent { last_polled_at, wake: QuiescentWake::Idle, wake_seq, ui_stamp };
                    return (false, wake);
                }
                ParkedReadiness::DueAt(due) => {
                    let (last_polled_at, prev_q) = match *state {
                        BgServerCadence::Idle => (None, QuiescentWake::Idle),
                        BgServerCadence::Quiescent { last_polled_at, wake, .. } => (last_polled_at, wake),
                        BgServerCadence::Throttled { last_polled_at, .. } | BgServerCadence::Dragging { last_polled_at, .. } => (Some(last_polled_at), QuiescentWake::Idle),
                    };
                    if let QuiescentWake::Armed { at, due: prev_due } = prev_q && prev_due == due && now + 1e-4 < at {
                        *state = BgServerCadence::Quiescent { last_polled_at, wake: prev_q, wake_seq, ui_stamp };
                        return (false, WakeEffect::None);
                    }
                    let target = now + due.saturating_duration_since(now_inst).as_secs_f64().max(0.001);
                    *state = BgServerCadence::Quiescent { last_polled_at, wake: QuiescentWake::Armed { at: target, due }, wake_seq, ui_stamp };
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
