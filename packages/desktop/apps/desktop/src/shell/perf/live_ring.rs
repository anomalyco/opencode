//! Fixed-capacity L1D-resident live bar ring and explicit Y-axis ceiling hysteresis machine.
//!
//! Fed directly on the UI thread by [`super::WindowHandle::observe`] from `WindowMonitor::latest_frame`
//! in O(1) with zero heap allocation, and sampled directly during paint by `El::shape_with_rev`
//! without going through the 4 Hz JS snapshot bridge.

#![forbid(unsafe_code)]

use std::time::Duration;

use rune::time::Instant;
use rune_perf_monitor::FrameSample;

use super::snapshot::{PerfPoint, dur_ms};

pub(crate) const PLOT_CAP: usize = 180;
pub(crate) const DEFAULT_BUDGET_MS: f32 = 5.0;
pub(crate) const BASE_CEIL_MS: f32 = 8.0;
pub(crate) const CEIL_RUNGS: [f32; 6] = [8.0, 16.0, 24.0, 32.0, 48.0, 64.0];

/// Downward ceiling hold duration so transient spikes do not ping-pong Y-axis labels.
pub(crate) const CEIL_HOLD_DOWN: Duration = Duration::from_millis(1800);

#[inline]
pub(crate) fn sanitize_budget_ms(budget_ms: f32) -> f32 {
    if budget_ms.is_finite() && budget_ms > 0.0 { budget_ms } else { DEFAULT_BUDGET_MS }
}

#[inline]
pub(crate) fn base_ceil_for_budget(budget_ms: f32) -> f32 {
    let budget = f64::from(sanitize_budget_ms(budget_ms));
    f64::from(BASE_CEIL_MS).max(budget * 1.6) as f32
}

/// Selects the smallest rung in [`CEIL_RUNGS`] covering `max_seen * 1.08`, staying at
/// `max(8.0, budget * 1.6)` when `max_seen <= base_ceil`.
pub(crate) fn ceil_rung_for_max(max_seen: f64, budget_ms: f32) -> f32 {
    let budget = f64::from(sanitize_budget_ms(budget_ms));
    let base_ceil = f64::from(BASE_CEIL_MS).max(budget * 1.6);
    if !max_seen.is_finite() || max_seen <= base_ceil {
        return base_ceil as f32;
    }
    let target = max_seen * 1.08;
    for rung in CEIL_RUNGS {
        let r = f64::from(rung);
        if r >= target && r >= base_ceil {
            return rung;
        }
    }
    CEIL_RUNGS[CEIL_RUNGS.len() - 1].max(base_ceil as f32)
}

/// Compact per-frame GPU bar sample stored in [`LiveBarRing`].
///
/// Negative `work_ms` or `p995_ms` represents `None` / unavailable.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LiveBar {
    pub work_ms: f32,
    pub p995_ms: f32,
    pub alloc_bytes: Option<u64>,
}

impl Default for LiveBar {
    fn default() -> Self {
        Self { work_ms: -1.0, p995_ms: -1.0, alloc_bytes: None }
    }
}

impl LiveBar {
    #[inline]
    pub(crate) fn from_sample(s: &FrameSample) -> Self {
        let work_ms = s
            .work
            .map(|d| dur_ms(d) as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        // Rolling P99.5 bin lower bound, matching `snapshot::project_point`.
        let p995_ms = s
            .rolling_p995
            .map(|b| dur_ms(b.lower) as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        Self { work_ms, p995_ms, alloc_bytes: s.ui_alloc.map(|a| a.bytes) }
    }

    #[inline]
    pub(crate) fn from_point(pt: &PerfPoint) -> Self {
        let work_ms = pt
            .work_ms
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        let p995_ms = pt
            .rolling_p995
            .as_ref()
            .map(|b| b.lower_ms as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(-1.0);
        Self { work_ms, p995_ms, alloc_bytes: pt.ui_alloc_bytes }
    }

    #[inline]
    pub(crate) fn work_ms_pos(self) -> Option<f32> {
        (self.work_ms.is_finite() && self.work_ms > 0.0).then_some(self.work_ms)
    }

    #[inline]
    pub(crate) fn p995_ms_opt(self) -> Option<f32> {
        (self.p995_ms.is_finite() && self.p995_ms >= 0.0).then_some(self.p995_ms)
    }
}

/// Fixed 180-slot circular buffer of [`LiveBar`] entries (zero heap allocation, O(1) push/index).
pub(crate) struct LiveBarRing {
    buf: [LiveBar; PLOT_CAP],
    head: usize,
    len: usize,
}

impl LiveBarRing {
    pub(crate) fn new() -> Self {
        Self { buf: [LiveBar::default(); PLOT_CAP], head: 0, len: 0 }
    }

    #[inline]
    pub(crate) fn push(&mut self, bar: LiveBar) {
        self.buf[self.head] = bar;
        self.head = (self.head + 1) % PLOT_CAP;
        if self.len < PLOT_CAP {
            self.len += 1;
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub(crate) fn get_oldest(&self, i: usize) -> LiveBar {
        debug_assert!(i < self.len);
        let start = (self.head + PLOT_CAP - self.len) % PLOT_CAP;
        self.buf[(start + i) % PLOT_CAP]
    }

    /// Yields up to `n` newest bars in oldest-to-newest order.
    #[inline]
    pub(crate) fn iter_tail(&self, n: usize) -> impl Iterator<Item = LiveBar> + '_ {
        let count = n.min(self.len);
        let skip = self.len - count;
        (skip..self.len).map(move |i| self.get_oldest(i))
    }

    /// Maximum retained UI allocation bytes across the entire ring (prevents sudden vertical pops
    /// when a single spike exits the leftmost visible pixel column).
    pub(crate) fn max_alloc_bytes(&self) -> u64 {
        let mut max_b = 0u64;
        for i in 0..self.len {
            if let Some(b) = self.get_oldest(i).alloc_bytes {
                max_b = max_b.max(b);
            }
        }
        max_b
    }

    /// Raw unsmoothed ceiling rung across all retained bars plus the current rolling P99.5.
    pub(crate) fn raw_ceil_rung(&self, budget_ms: f32, latest_p995: Option<f32>) -> f32 {
        let mut max_seen = 0.0f64;
        for i in 0..self.len {
            let b = self.get_oldest(i);
            if let Some(ms) = b.work_ms_pos() {
                max_seen = max_seen.max(f64::from(ms));
            }
            if let Some(q) = b.p995_ms_opt() {
                max_seen = max_seen.max(f64::from(q));
            }
        }
        if let Some(lp) = latest_p995.filter(|v| v.is_finite()) {
            max_seen = max_seen.max(f64::from(lp));
        }
        ceil_rung_for_max(max_seen, budget_ms)
    }
}

/// Explicit downward-hysteresis state machine for the frame chart Y-axis ceiling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CeilState {
    Settled { rung_ms: f32 },
    HoldingDown { rung_ms: f32, hold_until: Instant },
}

/// Inputs to [`step_ceil`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum CeilEvent {
    Sample { raw_rung: f32, now: Instant },
    Clear { base_ceil: f32 },
    Frozen,
}

impl CeilState {
    #[inline]
    pub(crate) fn new(budget_ms: f32) -> Self {
        Self::Settled { rung_ms: base_ceil_for_budget(budget_ms) }
    }

    #[inline]
    pub(crate) fn rung_ms(self) -> f32 {
        match self {
            Self::Settled { rung_ms } | Self::HoldingDown { rung_ms, .. } => rung_ms,
        }
    }
}

/// Advances [`CeilState`]. Upward steps commit immediately (`state.rs::ceil_rose` detects rises
/// against the last published ceiling for atomic label sync); downward drops hold for
/// [`CEIL_HOLD_DOWN`] and never arm an idle wake on their own.
pub(crate) fn step_ceil(state: &mut CeilState, event: CeilEvent) {
    match event {
        CeilEvent::Frozen => {}
        CeilEvent::Clear { base_ceil } => {
            *state = CeilState::Settled { rung_ms: base_ceil };
        }
        CeilEvent::Sample { raw_rung, now } => {
            let cur = state.rung_ms();
            if raw_rung >= cur {
                *state = CeilState::Settled { rung_ms: raw_rung };
            } else {
                match *state {
                    CeilState::Settled { .. } => {
                        *state = CeilState::HoldingDown {
                            rung_ms: cur,
                            hold_until: now + CEIL_HOLD_DOWN,
                        };
                    }
                    CeilState::HoldingDown { hold_until, .. } if now >= hold_until => {
                        *state = CeilState::Settled { rung_ms: raw_rung };
                    }
                    CeilState::HoldingDown { .. } => {}
                }
            }
        }
    }
}

/// Integer device-pixel bar grid shared across horizontal and vertical bar charts so scrolling by
/// one bar per frame never strobes subpixel bar widths (`1<->2 px` at `1x`, `3<->4 px` at `2x`).
#[derive(Clone, Copy)]
pub(crate) struct PixelGrid {
    pub(crate) span_px: f32,
    pub(crate) step_px: f32,
    pub(crate) visible: usize,
    pub(crate) bar_pt: f32,
    pub(crate) px: f32,
}

impl PixelGrid {
    #[inline]
    pub(crate) fn for_span(span_pt: f32, scale: f32) -> Self {
        let span_px = (span_pt * scale).floor().max(1.0);
        let step_px = (span_px / PLOT_CAP as f32).ceil().max(1.0);
        let visible = (span_px / step_px).floor().max(1.0).min(PLOT_CAP as f32) as usize;
        let bar_px = match step_px as u32 {
            0..=2 => 1.0,
            3 => 2.0,
            s => (s - (s / 4).max(1)) as f32,
        };
        let px = 1.0 / scale;
        Self { span_px, step_px, visible, bar_pt: bar_px * px, px }
    }

    /// Trailing-edge anchored leading coordinate in points. The newest slot (`count - 1`) ends
    /// flush to `span_px`, leaving a `step_px - bar_px` trailing gap after the bar.
    #[inline]
    pub(crate) fn slot_pos(self, i: usize, count: usize) -> f32 {
        (self.span_px - (count.saturating_sub(i) as f32 * self.step_px)) * self.px
    }
}

/// Appends `[x, y]` while collapsing consecutive collinear horizontal runs (`p995` polyline).
#[inline]
pub(crate) fn push_collinear_pt(pts: &mut Vec<[f32; 2]>, x: f32, y: f32) {
    let n = pts.len();
    if n >= 2 && (pts[n - 1][1] - y).abs() <= 1e-4 && (pts[n - 2][1] - y).abs() <= 1e-4 {
        pts[n - 1][0] = x;
    } else {
        pts.push([x, y]);
    }
}
