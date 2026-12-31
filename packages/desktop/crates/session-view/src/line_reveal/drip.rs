//! Continuous leaky-bucket Adaptive Drip state machine for one streaming assistant text part.

use std::num::NonZeroU64;

use super::snap::{DiagramCursor, initial_stream_seed, next_reveal_offset, snap_stream_slice_with_cursor};
use super::wake::EARLY_WAKE_GUARD;

/// How long a reply's remaining buffer drains once its turn ends: 90 ms, linearly.
const DRAIN: f64 = 0.09;
/// Main-thread freeze threshold above which buffered bytes enter [`DripPhase::Draining`].
const STALL_SNAP_SECS: f64 = 0.25;
/// Quiet pause after which a held partial Markdown table row releases instead of stranding.
const TABLE_HOLD_MAX_SECS: f64 = 0.18;
/// Per-step integration clamp during streaming (below `TABLE_HOLD_MAX_SECS` and `STALL_SNAP_SECS`).
const MAX_STREAM_DT: f64 = 0.14;
/// Upper bound on boundary-aligned streaming wakes: below both `MAX_STREAM_DT` (0.14 s, leaving
/// headroom for 60 Hz frame quantization) and the decelerating `smooth_tau` (0.14 s), keeping
/// cursor advance strictly monotonic over `[0, MAX_STREAM_DT]`.
const MAX_BOUNDARY_WAIT: f64 = 0.12;
/// Small margin above [`EARLY_WAKE_GUARD`] so boundary, hold, and drain wakes land on or after
/// their target threshold on the first poll.
const WAKE_MARGIN: f64 = EARLY_WAKE_GUARD + 0.5e-4;
/// Cover even the longest 0.4 s ink fade and its wake margin, but reject clock jumps.
pub const MAX_ARMED_SPAN: f64 = 0.45;
/// Settled-software streaming reveal interval (`<= 30 Hz`, ~33.3 ms) when `smoothTimelineV2` is
/// not explicitly overridden, coalescing rapid mid-stream arrivals to latest-content while still
/// emitting the first chunk and final completed text immediately.
const SOFTWARE_REVEAL_DT: f64 = 1.0 / 30.0;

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
    /// All bytes have reached layout. Keep the same Markdown tree while the last words fade.
    Inking { until: f64 },
    /// A locally stopped, still open step may receive another delta. No wake.
    AwaitingEnd,
    Done,
}

pub(super) struct DripEvent<'a> {
    pub(super) text: &'a str,
    pub(super) live: bool,
    pub(super) superseded: bool,
    pub(super) instant: bool,
    pub(super) coalesce: bool,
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
    Interrupted,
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

/// A late delimiter can force all the settled prefix blocks back into the
/// full document. Seed them once, including every measurement of that edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Document {
    #[default]
    Whole,
    Split,
    Joined(usize),
}

impl Document {
    pub(super) fn step(&mut self, split: bool, len: usize, fade: f32) -> f32 {
        *self = match (*self, split) {
            (_, true) => Self::Split,
            (Self::Split, false) => Self::Joined(len),
            (Self::Joined(at), false) if at == len => Self::Joined(at),
            _ => Self::Whole,
        };
        if matches!(self, Self::Joined(_)) { 0.0 } else { fade }
    }
}

/// A replacement has no reveal cursor. Only a verified append chain owns
/// a boundary between already readable bytes and newly arriving words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Origin {
    #[default]
    Snapshot,
    Append { epoch: NonZeroU64, prefix: usize },
}

impl Origin {
    pub(super) fn prefix(self, len: usize) -> usize {
        match self { Self::Snapshot => len, Self::Append { prefix, .. } => prefix }
    }
}

/// Continuous leaky-bucket Adaptive Drip state for one streaming text part.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Drip {
    pub(super) phase: DripPhase,
    pub(super) document: Document,
    pub(super) role: DripRole,
    pub(super) message: usize,
    cursor: f64,
    rate: f64,
    arr_rate: f64,
    pub(super) last_len: usize,
    last_arrival: f64,
    ema_batch_dt: f64,
    last_tick: f64,
    origin: Origin,
    generation: Option<NonZeroU64>,
    diagram: DiagramCursor,
    pub(super) shown: usize,
    pub(super) reasoning: bool,
}

impl Drip {
    pub(super) fn has_live_ink(&self) -> bool {
        matches!(self.origin, Origin::Append { prefix, .. } if self.shown > prefix)
    }

    pub(super) fn is_current(&self, generation: Option<NonZeroU64>) -> bool {
        generation.is_some() && generation == self.generation
    }

    /// Whether `epoch` matches this drip's append-only lineage and has not shrunk past `last_len`.
    pub(super) fn same_epoch(&self, epoch: NonZeroU64, len: usize) -> bool {
        matches!(self.origin, Origin::Append { epoch: current, .. } if current == epoch)
            && self.last_len <= len
    }

    /// Only a proven extension keeps the original readable prefix and cursor.
    pub(super) fn extend(&mut self, epoch: NonZeroU64, base: usize, len: usize, generation: Option<NonZeroU64>) -> bool {
        if let Origin::Append { epoch: current, .. } = self.origin
            && current == epoch && (base..=len).contains(&self.last_len)
        {
            self.generation = generation;
            return true;
        }
        false
    }

    pub(super) fn new(text: &str, live: bool, origin: Origin, generation: Option<NonZeroU64>, reduced: bool, coalesce: bool, now: f64) -> Self {
        let len = text.len();
        let history = origin.prefix(len);
        let start = if !live || reduced || coalesce || (history == 0 && len > 256) {
            len
        } else if history > 0 {
            history
        } else {
            initial_stream_seed(text)
        };
        let init_rate = ((len as f64) / 0.08).clamp(90.0, 420.0);
        Self {
            phase: if live { DripPhase::Streaming } else { DripPhase::Done },
            role: if live { DripRole::Live } else { DripRole::Settled },
            message: 0,
            document: Document::Whole,
            cursor: start as f64,
            rate: init_rate,
            arr_rate: init_rate,
            last_len: len,
            last_arrival: now,
            ema_batch_dt: 0.065,
            last_tick: now,
            origin,
            generation,
            diagram: DiagramCursor::default(),
            shown: start,
            reasoning: false,
        }
    }

    pub(super) fn draining(&self) -> bool {
        self.shown < self.last_len || matches!(self.phase, DripPhase::Inking { .. })
    }

    /// Keep the last released words mounted through their fade. Stop may
    /// still be followed by trailing deltas, even after the fade settles.
    pub(super) fn advance(&mut self, ev: DripEvent<'_>, fade: f64, open: bool) -> DripEffects {
        if ev.live || ev.superseded || ev.coalesce || fade <= 0.0 || ev.text.len() < self.last_len {
            return self.step(ev);
        }
        let now = ev.now;
        let until = match self.phase {
            DripPhase::Inking { .. } | DripPhase::AwaitingEnd if ev.text.len() > self.last_len => {
                self.phase = DripPhase::Draining { started_at: now, from: self.shown };
                None
            }
            DripPhase::Inking { until } => Some(until),
            DripPhase::AwaitingEnd => Some(now),
            _ => None,
        };
        let mut fx = if until.is_some() {
            DripEffects { shown_changed: false, next_wake: None }
        } else {
            self.step(ev)
        };
        if self.shown == self.last_len && self.has_live_ink() {
            let until = until.unwrap_or(now + fade);
            self.phase = if now < until {
                fx.next_wake = Some(until - now + WAKE_MARGIN);
                DripPhase::Inking { until }
            } else if open {
                DripPhase::AwaitingEnd
            } else {
                DripPhase::Done
            };
        }
        fx
    }

    pub(super) fn step(&mut self, ev: DripEvent<'_>) -> DripEffects {
        let DripEvent { text, live, superseded, instant, coalesce, now, step_dt } = ev;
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
            let hold_flush = !coalesce && matches!(self.phase, DripPhase::SupersededFlush { at } if now <= at);
            self.snap_to_end(len, now);
            if !coalesce && shown_changed {
                self.phase = DripPhase::SupersededFlush { at: now };
                return DripEffects { shown_changed, next_wake: Some(step_dt) };
            }
            if hold_flush {
                return DripEffects { shown_changed, next_wake: Some(step_dt) };
            }
            self.phase = DripPhase::Done;
            return DripEffects { shown_changed, next_wake: None };
        }
        if coalesce {
            return self.step_coalesced(len, live, now);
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
        let dt = if was_behind { (now - self.last_tick).clamp(0.0, MAX_STREAM_DT) } else { step_dt };
        self.last_tick = now;
        let target = match self.phase {
            DripPhase::Streaming | DripPhase::HoldingTable { .. } => {
                if self.cursor < len as f64 {
                    let (arr_rate, rate, cursor) = self.advance_streaming(len, now, dt);
                    self.arr_rate = arr_rate;
                    self.rate = rate;
                    self.cursor = cursor;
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
            DripPhase::SupersededFlush { .. } | DripPhase::Inking { .. } | DripPhase::AwaitingEnd | DripPhase::Done => {
                self.cursor = len as f64;
                len
            }
        };
        let quiet_release = target >= len && now - self.last_arrival >= TABLE_HOLD_MAX_SECS;
        let draining = matches!(self.phase, DripPhase::Draining { .. });
        if matches!(self.origin, Origin::Snapshot) && self.generation.is_none() {
            self.diagram = DiagramCursor::default();
        }
        let snapped = if target >= len && (draining || matches!(self.phase, DripPhase::Done)) {
            self.phase = if live { DripPhase::Streaming } else { DripPhase::Done };
            len
        } else {
            snap_stream_slice_with_cursor(text, target, quiet_release || draining, &mut self.diagram)
                .max(self.shown.min(len))
        };
        if matches!(self.phase, DripPhase::Streaming)
            && target >= len
            && !quiet_release
            && snapped < snap_stream_slice_with_cursor(text, len, true, &mut self.diagram)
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
                let next_k = next_reveal_offset(text, target, self.shown, quiet_release, self.diagram);
                Some(self.wake_dt_to_boundary(len, now, next_k, step_dt))
            }
            DripPhase::HoldingTable { release_at } => Some((release_at - now + WAKE_MARGIN).max(0.001)),
            DripPhase::Draining { started_at, from } if self.shown < len => {
                let rem = (started_at + DRAIN - now).max(0.0);
                let next_k = next_reveal_offset(text, target, self.shown, true, self.diagram);
                let dt_to_next = if next_k >= len || len <= from {
                    rem + WAKE_MARGIN
                } else {
                    let frac = (next_k.saturating_sub(from) as f64) / ((len - from) as f64);
                    (started_at + frac * DRAIN - now).max(0.0) + WAKE_MARGIN
                };
                Some(dt_to_next.max(step_dt).min(rem + WAKE_MARGIN))
            }
            _ => None,
        };
        DripEffects { shown_changed, next_wake }
    }

    /// Evaluates one leaky-bucket advance of `dt` seconds at timestamp `at`, shared by
    /// [`Self::step`] and [`Self::wake_dt_to_boundary`] so boundary wakes match the actual cursor
    /// trajectory. Decay applies only to the post-quiet portion of `dt` so `cursor(dt)` is
    /// continuous and strictly increasing across the quiet threshold on `[0, MAX_STREAM_DT]`.
    fn advance_streaming(&self, len: usize, at: f64, dt: f64) -> (f64, f64, f64) {
        let quiet_threshold = self.ema_batch_dt * 1.25;
        let dt_post = ((at - self.last_arrival) - quiet_threshold).clamp(0.0, dt.max(0.0));
        let arr_rate = if dt_post > 0.0 {
            (self.arr_rate * (-dt_post / 0.45).exp()).max(24.0)
        } else {
            self.arr_rate
        };
        let backlog = len as f64 - self.cursor;
        let tau = (self.ema_batch_dt * 1.45).clamp(0.075, 0.260);
        let c_des = arr_rate * (self.ema_batch_dt * 0.65).clamp(0.025, 0.140);
        let v_target = if backlog >= c_des {
            arr_rate + (backlog - c_des) / tau
        } else {
            (arr_rate * (backlog / c_des.max(8.0))).max(backlog / tau).max(18.0)
        };
        let smooth_tau = if v_target > self.rate { 0.065 } else { 0.140 };
        let alpha = if dt > 0.0 { 1.0 - (-dt / smooth_tau).exp() } else { 0.0 };
        let rate = self.rate + (v_target - self.rate) * alpha;
        let cursor = if dt > 0.0 { (self.cursor + rate * dt).min(len as f64) } else { self.cursor };
        (arr_rate, rate, cursor)
    }

    /// Solves for the earliest wake delay in `[step_dt, max_wait]` at which `cursor` crosses
    /// `next_k` via 10-step monotonic bisection (~120 µs resolution + `WAKE_MARGIN`), avoiding
    /// premature sub-word `noView` timer polls while `rate` ramps or decelerates. New SSE
    /// arrivals bypass the wake via transcript version changes.
    fn wake_dt_to_boundary(&self, len: usize, now: f64, next_k: usize, step_dt: f64) -> f64 {
        let max_wait = MAX_BOUNDARY_WAIT.max(step_dt);
        let goal = next_k.min(len) as f64;
        let reaches = |dt: f64| self.advance_streaming(len, now + dt, dt).2 >= goal;
        let min_probe = (step_dt - WAKE_MARGIN).max(0.0);
        if reaches(min_probe) {
            return step_dt;
        }
        let max_probe = (max_wait - WAKE_MARGIN).max(min_probe);
        if !reaches(max_probe) {
            return max_wait;
        }
        let (mut lo, mut hi) = (min_probe, max_probe);
        for _ in 0..10 {
            let mid = 0.5 * (lo + hi);
            if reaches(mid) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        (hi + WAKE_MARGIN).clamp(step_dt, max_wait)
    }

    /// Settled-software streaming reveal path: emits the first chunk (via `Drip::new`) and final
    /// completed text immediately, and coalesces rapid mid-stream arrivals to latest-content at
    /// `<= 30 Hz` (`SOFTWARE_REVEAL_DT`) with zero dropped text and zero post-turn drain tail.
    fn step_coalesced(&mut self, len: usize, live: bool, now: f64) -> DripEffects {
        if !live {
            let shown_changed = self.shown != len;
            self.snap_to_end(len, now);
            self.phase = DripPhase::Done;
            return DripEffects { shown_changed, next_wake: None };
        }
        if len > self.last_len {
            self.last_arrival = now;
            self.last_len = len;
        }
        self.phase = DripPhase::Streaming;
        if self.shown >= len {
            self.cursor = len as f64;
            return DripEffects { shown_changed: false, next_wake: None };
        }
        let next_due = self.last_tick + SOFTWARE_REVEAL_DT;
        if now < self.last_tick || now >= next_due {
            self.snap_to_end(len, now);
            return DripEffects { shown_changed: true, next_wake: None };
        }
        let wait = (next_due - now) + WAKE_MARGIN;
        DripEffects { shown_changed: false, next_wake: Some(wait) }
    }

    fn snap_to_end(&mut self, len: usize, now: f64) {
        if len < self.last_len {
            self.diagram = DiagramCursor::default();
        }
        self.cursor = len as f64;
        self.shown = len;
        self.last_len = len;
        self.last_arrival = now;
        self.last_tick = now;
    }
}
