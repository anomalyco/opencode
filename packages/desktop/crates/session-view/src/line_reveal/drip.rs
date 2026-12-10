//! Continuous leaky-bucket Adaptive Drip state machine for one streaming assistant text part.

use super::snap::{initial_stream_seed, next_reveal_offset, snap_stream_slice_with};

/// How long a reply's remaining buffer drains once its turn ends: 90 ms, linearly.
const DRAIN: f64 = 0.09;
/// Main-thread freeze threshold above which buffered bytes enter [`DripPhase::Draining`].
const STALL_SNAP_SECS: f64 = 0.25;
/// Quiet pause after which a held partial Markdown table row releases instead of stranding.
const TABLE_HOLD_MAX_SECS: f64 = 0.18;
/// Upper bound on boundary-aligned streaming wakes (strictly below the 100 ms `dt` clamp and `STALL_SNAP_SECS`).
const MAX_BOUNDARY_WAIT: f64 = 0.08;
/// Upper bound on a legitimately armed wake horizon (matches `STALL_SNAP_SECS`, guards against backward clock jumps).
pub(super) const MAX_ARMED_SPAN: f64 = STALL_SNAP_SECS;

/// Target drip cadence: 120 Hz on ProMotion displays, 60 Hz otherwise.
pub(super) fn drip_step(hz: Option<f64>) -> f64 {
    let hz = hz.filter(|h| h.is_finite() && *h >= 30.0).unwrap_or(60.0).clamp(60.0, 120.0);
    1.0 / hz
}

/// Explicit lifecycle phase for one dripping text part.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum DripPhase {
    #[default]
    Streaming,
    /// Caught up to an incomplete trailing Markdown table row until `\n` arrives or `release_at`.
    HoldingTable { release_at: f64 },
    /// Superseded mid-turn by later content: commits full length for one frame with `paced` active
    /// so `.reveal(fade)` fades the flushed tail, then retires to [`Self::Done`] on the next wake.
    SupersededFlush { at: f64 },
    /// Turn ended (or hitched past `STALL_SNAP_SECS`) with buffered bytes; drains over [`DRAIN`].
    Draining { started_at: f64, from: usize },
    /// Fully caught up after the turn ended or a superseded flush retired.
    Done,
}

pub(super) struct DripEvent<'a> {
    pub(super) text: &'a str,
    pub(super) live: bool,
    pub(super) superseded: bool,
    pub(super) instant: bool,
    pub(super) now: f64,
    pub(super) step_dt: f64,
}

pub(super) struct DripEffects {
    pub(super) shown_changed: bool,
    pub(super) next_wake: Option<f64>,
}

/// Explicit turn-structure role cached on each [`Drip`] from the last transcript sync so
/// sub-delta frames step pending drips in place without rescanning `t.messages`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DripRole {
    Live,
    Superseded,
    #[default]
    Settled,
}

impl DripRole {
    #[inline]
    pub(super) fn from_flags(live: bool, superseded: bool) -> Self {
        if superseded {
            Self::Superseded
        } else if live {
            Self::Live
        } else {
            Self::Settled
        }
    }

    #[inline]
    pub(super) fn is_live(self) -> bool {
        matches!(self, Self::Live)
    }

    #[inline]
    pub(super) fn is_superseded(self) -> bool {
        matches!(self, Self::Superseded)
    }
}

/// Continuous leaky-bucket Adaptive Drip state for one streaming text part.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Drip {
    pub(super) phase: DripPhase,
    pub(super) role: DripRole,
    pub(super) message: usize,
    cursor: f64,
    rate: f64,
    arr_rate: f64,
    pub(super) last_len: usize,
    last_arrival: f64,
    ema_batch_dt: f64,
    last_tick: f64,
    pub(super) shown: usize,
}

impl Drip {
    pub(super) fn new(text: &str, live: bool, already_seen: bool, reduced: bool, now: f64) -> Self {
        let len = text.len();
        let start = if live && !already_seen && !reduced && len <= 256 {
            initial_stream_seed(text)
        } else {
            len
        };
        let init_rate = ((len as f64) / 0.08).clamp(90.0, 420.0);
        Self {
            phase: if live { DripPhase::Streaming } else { DripPhase::Done },
            role: if live { DripRole::Live } else { DripRole::Settled },
            message: 0,
            cursor: start as f64,
            rate: init_rate,
            arr_rate: init_rate,
            last_len: len,
            last_arrival: now,
            ema_batch_dt: 0.065,
            last_tick: now,
            shown: start,
        }
    }

    /// Advances the drip state machine against `ev.text` at `ev.now`.
    pub(super) fn step(&mut self, ev: DripEvent<'_>) -> DripEffects {
        let DripEvent { text, live, superseded, instant, now, step_dt } = ev;
        let len = text.len();
        let was_behind = (matches!(self.phase, DripPhase::Streaming) && self.cursor < self.last_len as f64)
            || (matches!(self.phase, DripPhase::Draining { .. }) && self.shown < self.last_len);
        let stalled = was_behind && (now - self.last_tick) > STALL_SNAP_SECS;
        if instant || len < self.last_len {
            let shown_changed = self.shown != len;
            self.snap_to_end(len, now);
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
            return DripEffects { shown_changed, next_wake: None };
        }
        if superseded {
            let shown_changed = self.shown < len;
            let hold_flush = matches!(self.phase, DripPhase::SupersededFlush { at } if now <= at);
            self.snap_to_end(len, now);
            if shown_changed {
                self.phase = DripPhase::SupersededFlush { at: now };
                return DripEffects { shown_changed, next_wake: Some(step_dt) };
            }
            if hold_flush {
                return DripEffects { shown_changed, next_wake: Some(step_dt) };
            }
            self.phase = DripPhase::Done;
            return DripEffects { shown_changed, next_wake: None };
        }
        if len > self.last_len {
            let added = (len - self.last_len) as f64;
            let gap = (now - self.last_arrival).clamp(0.016, 0.35);
            let inst_rate = (added / gap).clamp(24.0, 2400.0);
            let w = 1.0 - (-gap / 0.28).exp();
            self.arr_rate += (inst_rate - self.arr_rate) * w;
            self.ema_batch_dt = self.ema_batch_dt * 0.65 + gap * 0.35;
            self.last_arrival = now;
            self.last_len = len;
        }
        self.phase = if stalled && self.shown < len {
            DripPhase::Draining { started_at: now, from: self.shown }
        } else {
            match (self.phase, live) {
                (DripPhase::Draining { started_at, from }, _) if self.shown < len => {
                    DripPhase::Draining { started_at, from }
                }
                (_, true) => DripPhase::Streaming,
                (DripPhase::Streaming | DripPhase::HoldingTable { .. }, false) if self.shown < len => {
                    DripPhase::Draining { started_at: now, from: self.shown }
                }
                _ => DripPhase::Done,
            }
        };
        let dt = if was_behind { (now - self.last_tick).clamp(0.0, 0.1) } else { step_dt };
        self.last_tick = now;
        let mut streaming_v_target = 0.0f64;
        let target = match self.phase {
            DripPhase::Streaming | DripPhase::HoldingTable { .. } => {
                if self.cursor < len as f64 {
                    if now - self.last_arrival > self.ema_batch_dt * 1.25 && dt > 0.0 {
                        self.arr_rate = (self.arr_rate * (-dt / 0.45).exp()).max(24.0);
                    }
                    let backlog = len as f64 - self.cursor;
                    let tau = (self.ema_batch_dt * 1.45).clamp(0.075, 0.260);
                    let c_des = self.arr_rate * (self.ema_batch_dt * 0.65).clamp(0.025, 0.140);
                    let v_target = if backlog >= c_des {
                        self.arr_rate + (backlog - c_des) / tau
                    } else {
                        (self.arr_rate * (backlog / c_des.max(8.0))).max(backlog / tau).max(18.0)
                    };
                    streaming_v_target = v_target;
                    let smooth_tau = if v_target > self.rate { 0.065 } else { 0.140 };
                    let alpha = if dt > 0.0 { 1.0 - (-dt / smooth_tau).exp() } else { 0.0 };
                    self.rate += (v_target - self.rate) * alpha;
                    if dt > 0.0 {
                        self.cursor = (self.cursor + self.rate * dt).min(len as f64);
                    }
                }
                self.cursor.floor() as usize
            }
            DripPhase::Draining { started_at, from } => {
                if now >= started_at + DRAIN {
                    self.cursor = len as f64;
                    len
                } else {
                    let done = ((now - started_at) / DRAIN).clamp(0.0, 1.0);
                    let c = from as f64 + (len.saturating_sub(from) as f64) * done;
                    self.cursor = c.max(self.cursor).min(len as f64);
                    self.cursor.floor() as usize
                }
            }
            DripPhase::SupersededFlush { .. } | DripPhase::Done => {
                self.cursor = len as f64;
                len
            }
        };
        let quiet_release = target >= len && now - self.last_arrival >= TABLE_HOLD_MAX_SECS;
        let draining = matches!(self.phase, DripPhase::Draining { .. });
        let snapped = if target >= len && (draining || matches!(self.phase, DripPhase::Done)) {
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
            len
        } else {
            snap_stream_slice_with(text, target, quiet_release || draining).max(self.shown.min(len))
        };
        if matches!(self.phase, DripPhase::Streaming)
            && target >= len
            && !quiet_release
            && snapped < snap_stream_slice_with(text, len, true)
        {
            self.phase = DripPhase::HoldingTable { release_at: self.last_arrival + TABLE_HOLD_MAX_SECS };
        }
        let shown_changed = snapped != self.shown;
        self.shown = snapped;
        if self.shown >= len {
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
        }
        let next_wake = match self.phase {
            DripPhase::Streaming if self.cursor < len as f64 => {
                let next_k = next_reveal_offset(text, target, self.shown, quiet_release);
                let eff_rate = self.rate.max(streaming_v_target).max(18.0);
                let dt_to_next = ((next_k as f64 - self.cursor).max(0.0) + 0.05) / eff_rate;
                Some(dt_to_next.clamp(step_dt, MAX_BOUNDARY_WAIT.max(step_dt)))
            }
            DripPhase::HoldingTable { release_at } => Some((release_at - now).max(0.001)),
            DripPhase::Draining { started_at, from } if self.shown < len => {
                let rem = (started_at + DRAIN - now).max(0.0);
                let next_k = next_reveal_offset(text, target, self.shown, true);
                let dt_to_next = if next_k >= len || len <= from {
                    rem
                } else {
                    let frac = (next_k.saturating_sub(from) as f64) / ((len - from) as f64);
                    (started_at + frac * DRAIN - now).max(0.0)
                };
                Some(dt_to_next.max(step_dt).min(rem))
            }
            _ => None,
        };
        DripEffects { shown_changed, next_wake }
    }

    fn snap_to_end(&mut self, len: usize, now: f64) {
        self.cursor = len as f64;
        self.shown = len;
        self.last_len = len;
        self.last_arrival = now;
        self.last_tick = now;
    }
}
