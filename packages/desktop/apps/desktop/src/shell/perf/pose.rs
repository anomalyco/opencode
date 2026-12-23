//! Per-window `PoseOnly` retained-scroll telemetry snapshot (`diagnostics.poseScroll` in
//! `rune.perf.v1` JSON exports and `PerfWindow::pose_telemetry` in Rust snapshots).
//!
//! - Sampled on the UI thread via `App::on_frame_drawn` strictly when the window's lazy
//!   `PresentBridge` is active (`Runtime::present_has_active_executor()`), keeping windows without
//!   retained layers on a single inline boolean check with zero allocations, zero locks, and zero
//!   `Tracked` touches.
//! - Uses an explicit interval-baseline state machine (`Idle | Live | Frozen`) so pre-capture
//!   wheel history before Perf Panel opens, frames scrolled while hidden or frozen, and counters
//!   prior to `Control::Clear` never leak into `diagnostics.poseScroll`.
//! - Retains both `16 B` content projection uniform metrics (`pose_only_*`) and `R1-W2a` bounded
//!   `128 B` declarative native scrollbar chrome metrics (`pose_chrome_frames`,
//!   `pose_chrome_quad_writes`, `pose_chrome_bytes_written`), plus exact per-reason rejections.

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::io::{self, Write};

use rune::present::{PoseRejectReason, PoseTelemetry};
use rune_perf_monitor::ui::format_bytes_gauge;
// Re-exported from `rune_present` by `rune_perf_monitor` (`rune::present` omits the subreason enums).
use rune_perf_monitor::{PoseDirtySubreason, PoseNoArmedReason};

#[cfg(not(target_arch = "wasm32"))]
use super::{PanelMode, WindowPerf};
#[cfg(not(target_arch = "wasm32"))]
use crate::App;

/// Latest raw cumulative `PoseTelemetry` observed from the window's `PresentBridge`.
#[cfg(not(target_arch = "wasm32"))]
// Inline `PoseTelemetry` keeps `on_frame_drawn` per-frame sampling strictly zero-allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RawPose {
    #[default]
    Inactive,
    Active(PoseTelemetry),
}

#[cfg(not(target_arch = "wasm32"))]
impl RawPose {
    #[inline]
    fn counters(self) -> PoseTelemetry {
        match self {
            Self::Inactive => PoseTelemetry::default(),
            Self::Active(tel) => tel,
        }
    }
}

/// Window perf-panel capture phase observed during `on_frame_drawn`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapturePhase {
    Inactive,
    Live,
    Frozen,
}

/// Explicit per-window interval capture state for `diagnostics.poseScroll`.
#[cfg(not(target_arch = "wasm32"))]
// Inline `PoseTelemetry` keeps `on_frame_drawn` per-frame sampling strictly zero-allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CaptureState {
    /// Not capturing (closed or paused without a frozen snapshot): reports zero counters so
    /// pre-capture scroll history never leaks.
    #[default]
    Idle,
    /// Actively capturing live deltas anchored at `baseline`, plus any `accumulated` delta banked
    /// across an executor drop or counter reset.
    Live {
        accumulated: PoseTelemetry,
        baseline: PoseTelemetry,
    },
    /// Freeze-time interval snapshot preserved across hide/reopen until unfreeze or `Clear`.
    Frozen(PoseTelemetry),
}

#[cfg(not(target_arch = "wasm32"))]
// Inline `PoseTelemetry` keeps `on_frame_drawn` per-frame sampling strictly zero-allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PoseEvent {
    Frame { raw: RawPose, phase: CapturePhase },
    BeginCapture,
    StopCapture,
    ResetLive,
    Freeze,
    FreezeEmpty,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PoseMachine {
    raw: RawPose,
    capture: CaptureState,
}

#[cfg(not(target_arch = "wasm32"))]
fn saturating_delta(current: &PoseTelemetry, baseline: &PoseTelemetry) -> PoseTelemetry {
    let mut rejections = [0u64; PoseRejectReason::COUNT];
    for (dst, (cur, base)) in rejections
        .iter_mut()
        .zip(current.rejections.iter().zip(baseline.rejections.iter()))
    {
        *dst = cur.saturating_sub(*base);
    }
    PoseTelemetry {
        wheel_frames_total: current
            .wheel_frames_total
            .saturating_sub(baseline.wheel_frames_total),
        pose_only_frames: current
            .pose_only_frames
            .saturating_sub(baseline.pose_only_frames),
        pose_only_16b_writes: current
            .pose_only_16b_writes
            .saturating_sub(baseline.pose_only_16b_writes),
        pose_only_bytes_written: current
            .pose_only_bytes_written
            .saturating_sub(baseline.pose_only_bytes_written),
        pose_chrome_frames: current
            .pose_chrome_frames
            .saturating_sub(baseline.pose_chrome_frames),
        pose_chrome_quad_writes: current
            .pose_chrome_quad_writes
            .saturating_sub(baseline.pose_chrome_quad_writes),
        pose_chrome_bytes_written: current
            .pose_chrome_bytes_written
            .saturating_sub(baseline.pose_chrome_bytes_written),
        rejected_total: current
            .rejected_total
            .saturating_sub(baseline.rejected_total),
        rejections,
        no_armed_subreasons: std::array::from_fn(|i| {
            current.no_armed_subreasons[i].saturating_sub(baseline.no_armed_subreasons[i])
        }),
        dirty_subreasons: std::array::from_fn(|i| {
            current.dirty_subreasons[i].saturating_sub(baseline.dirty_subreasons[i])
        }),
        blocking_anim_sources_mask: current.blocking_anim_sources_mask,
        arms_committed: current
            .arms_committed
            .saturating_sub(baseline.arms_committed),
        zero_yield_suppressions: current
            .zero_yield_suppressions
            .saturating_sub(baseline.zero_yield_suppressions),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn saturating_add(lhs: &PoseTelemetry, rhs: &PoseTelemetry) -> PoseTelemetry {
    let mut rejections = [0u64; PoseRejectReason::COUNT];
    for (dst, (a, b)) in rejections
        .iter_mut()
        .zip(lhs.rejections.iter().zip(rhs.rejections.iter()))
    {
        *dst = a.saturating_add(*b);
    }
    PoseTelemetry {
        wheel_frames_total: lhs
            .wheel_frames_total
            .saturating_add(rhs.wheel_frames_total),
        pose_only_frames: lhs.pose_only_frames.saturating_add(rhs.pose_only_frames),
        pose_only_16b_writes: lhs
            .pose_only_16b_writes
            .saturating_add(rhs.pose_only_16b_writes),
        pose_only_bytes_written: lhs
            .pose_only_bytes_written
            .saturating_add(rhs.pose_only_bytes_written),
        pose_chrome_frames: lhs
            .pose_chrome_frames
            .saturating_add(rhs.pose_chrome_frames),
        pose_chrome_quad_writes: lhs
            .pose_chrome_quad_writes
            .saturating_add(rhs.pose_chrome_quad_writes),
        pose_chrome_bytes_written: lhs
            .pose_chrome_bytes_written
            .saturating_add(rhs.pose_chrome_bytes_written),
        rejected_total: lhs.rejected_total.saturating_add(rhs.rejected_total),
        rejections,
        no_armed_subreasons: std::array::from_fn(|i| {
            lhs.no_armed_subreasons[i].saturating_add(rhs.no_armed_subreasons[i])
        }),
        dirty_subreasons: std::array::from_fn(|i| {
            lhs.dirty_subreasons[i].saturating_add(rhs.dirty_subreasons[i])
        }),
        blocking_anim_sources_mask: lhs.blocking_anim_sources_mask | rhs.blocking_anim_sources_mask,
        arms_committed: lhs.arms_committed.saturating_add(rhs.arms_committed),
        zero_yield_suppressions: lhs
            .zero_yield_suppressions
            .saturating_add(rhs.zero_yield_suppressions),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn raw_regressed(prev: &PoseTelemetry, next: &PoseTelemetry) -> bool {
    next.wheel_frames_total < prev.wheel_frames_total
        || next.pose_only_frames < prev.pose_only_frames
        || next.pose_only_16b_writes < prev.pose_only_16b_writes
        || next.pose_only_bytes_written < prev.pose_only_bytes_written
        || next.pose_chrome_frames < prev.pose_chrome_frames
        || next.pose_chrome_quad_writes < prev.pose_chrome_quad_writes
        || next.pose_chrome_bytes_written < prev.pose_chrome_bytes_written
        || next.rejected_total < prev.rejected_total
        || next.arms_committed < prev.arms_committed
        || next.zero_yield_suppressions < prev.zero_yield_suppressions
        || next
            .rejections
            .iter()
            .zip(prev.rejections.iter())
            .any(|(n, p)| n < p)
        || next
            .no_armed_subreasons
            .iter()
            .zip(prev.no_armed_subreasons.iter())
            .any(|(n, p)| n < p)
        || next
            .dirty_subreasons
            .iter()
            .zip(prev.dirty_subreasons.iter())
            .any(|(n, p)| n < p)
}

#[cfg(not(target_arch = "wasm32"))]
impl PoseMachine {
    #[inline]
    fn live_delta(
        accumulated: &PoseTelemetry,
        baseline: &PoseTelemetry,
        raw: RawPose,
    ) -> PoseTelemetry {
        saturating_add(accumulated, &saturating_delta(&raw.counters(), baseline))
    }

    #[inline]
    fn snapshot(&self, is_frozen: bool) -> PoseTelemetry {
        match (self.capture, is_frozen) {
            (CaptureState::Frozen(snap), true) => snap,
            (
                CaptureState::Live {
                    accumulated,
                    baseline,
                },
                _,
            ) => Self::live_delta(&accumulated, &baseline, self.raw),
            _ => PoseTelemetry::default(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn step(state: &mut PoseMachine, event: PoseEvent) {
    match event {
        PoseEvent::Frame {
            raw: next_raw,
            phase,
        } => {
            if let CaptureState::Live {
                accumulated,
                baseline,
            } = &mut state.capture
                && let RawPose::Active(prev) = state.raw
                && match next_raw {
                    RawPose::Inactive => true,
                    RawPose::Active(next) => raw_regressed(&prev, &next),
                }
            {
                *accumulated = saturating_add(accumulated, &saturating_delta(&prev, baseline));
                *baseline = PoseTelemetry::default();
            }
            state.raw = next_raw;
            state.capture = match (state.capture, phase) {
                (CaptureState::Idle, CapturePhase::Live) => CaptureState::Live {
                    accumulated: PoseTelemetry::default(),
                    baseline: next_raw.counters(),
                },
                (
                    CaptureState::Live {
                        accumulated,
                        baseline,
                    },
                    CapturePhase::Frozen,
                ) => {
                    CaptureState::Frozen(PoseMachine::live_delta(&accumulated, &baseline, next_raw))
                }
                (CaptureState::Live { .. }, CapturePhase::Inactive) => CaptureState::Idle,
                (other, _) => other,
            };
        }
        PoseEvent::BeginCapture => {
            if !matches!(state.capture, CaptureState::Frozen(_)) {
                state.capture = CaptureState::Live {
                    accumulated: PoseTelemetry::default(),
                    baseline: state.raw.counters(),
                };
            }
        }
        PoseEvent::StopCapture => {
            state.capture = CaptureState::Idle;
        }
        PoseEvent::ResetLive => {
            state.capture = CaptureState::Live {
                accumulated: PoseTelemetry::default(),
                baseline: state.raw.counters(),
            };
        }
        PoseEvent::Freeze => {
            state.capture = match state.capture {
                CaptureState::Frozen(snap) => CaptureState::Frozen(snap),
                CaptureState::Live {
                    accumulated,
                    baseline,
                } => CaptureState::Frozen(PoseMachine::live_delta(
                    &accumulated,
                    &baseline,
                    state.raw,
                )),
                CaptureState::Idle => CaptureState::Frozen(PoseTelemetry::default()),
            };
        }
        PoseEvent::FreezeEmpty => {
            state.capture = CaptureState::Frozen(PoseTelemetry::default());
        }
    }
}

/// Zero-sized placeholder on `wasm32`, where `on_frame_drawn` never samples pose telemetry.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(super) struct WindowPoseTelemetry {}

#[cfg(target_arch = "wasm32")]
impl WindowPoseTelemetry {
    #[inline]
    pub(super) fn begin_capture(&mut self) {}

    #[inline]
    pub(super) fn stop_capture(&mut self) {}

    #[inline]
    pub(super) fn reset_live(&mut self) {}

    #[inline]
    pub(super) fn freeze_if_unset(&mut self) {}

    #[inline]
    pub(super) fn freeze_empty(&mut self) {}

    #[inline]
    pub(super) fn has_frozen(&self) -> bool {
        false
    }

    #[inline]
    pub(super) fn snapshot(&self, _is_frozen: bool) -> PoseTelemetry {
        PoseTelemetry::default()
    }
}

/// Per-window interval-baselined + freeze-time `PoseTelemetry` holder inside [`super::WindowPerf`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(super) struct WindowPoseTelemetry {
    state: RefCell<PoseMachine>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindowPoseTelemetry {
    #[inline]
    pub(super) fn begin_capture(&mut self) {
        step(self.state.get_mut(), PoseEvent::BeginCapture);
    }

    #[inline]
    pub(super) fn stop_capture(&mut self) {
        step(self.state.get_mut(), PoseEvent::StopCapture);
    }

    #[inline]
    pub(super) fn reset_live(&mut self) {
        step(self.state.get_mut(), PoseEvent::ResetLive);
    }

    #[inline]
    pub(super) fn freeze_if_unset(&mut self) {
        step(self.state.get_mut(), PoseEvent::Freeze);
    }

    #[inline]
    pub(super) fn freeze_empty(&mut self) {
        step(self.state.get_mut(), PoseEvent::FreezeEmpty);
    }

    #[inline]
    pub(super) fn has_frozen(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| matches!(s.capture, CaptureState::Frozen(_)))
    }

    #[inline]
    pub(super) fn snapshot(&self, is_frozen: bool) -> PoseTelemetry {
        self.state
            .try_borrow()
            .map_or_else(|_| PoseTelemetry::default(), |s| s.snapshot(is_frozen))
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn capture_phase(slot: &WindowPerf) -> CapturePhase {
    if slot.mode == PanelMode::Open && slot.state.is_visible() {
        if slot.state.is_frozen() {
            CapturePhase::Frozen
        } else {
            CapturePhase::Live
        }
    } else {
        CapturePhase::Inactive
    }
}

/// Captures the window's latest `PoseTelemetry` after each drawn frame (`PoseOnly` frames included),
/// then lets the opt-in timeline veto probe read it (`None` without an active present executor).
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn on_frame_drawn(rt: &rune::Runtime<App>) {
    let active = rt.present_has_active_executor();
    let Some(slot) = rt.state.kernel.slots.try_untracked(&super::PERF) else {
        return;
    };
    let phase = capture_phase(slot);
    let pose = if active {
        let raw = rt.present_pose_telemetry();
        if let Ok(mut state) = slot.pose_telemetry.state.try_borrow_mut() {
            step(
                &mut state,
                PoseEvent::Frame {
                    raw: RawPose::Active(raw),
                    phase,
                },
            );
        }
        Some(raw)
    } else {
        if let Ok(mut state) = slot.pose_telemetry.state.try_borrow_mut()
            && (matches!(state.raw, RawPose::Active(_))
                || matches!(
                    (state.capture, phase),
                    (CaptureState::Idle, CapturePhase::Live)
                        | (
                            CaptureState::Live { .. },
                            CapturePhase::Frozen | CapturePhase::Inactive,
                        )
                ))
        {
            step(
                &mut state,
                PoseEvent::Frame {
                    raw: RawPose::Inactive,
                    phase,
                },
            );
        }
        None
    };
    super::timeline_veto::on_frame_drawn(&rt.state, slot, pose);
}

#[inline(never)]
fn write_summary_pairs(
    out: &mut String,
    prefix: &str,
    entries: &mut dyn Iterator<Item = (&'static str, u64)>,
) -> fmt::Result {
    let mut sep = prefix;
    for (name, count) in entries {
        if count > 0 {
            write!(out, "{sep} {name}={count}")?;
            sep = ",";
        }
    }
    Ok(())
}

fn write_summary(out: &mut String, tel: &PoseTelemetry) -> fmt::Result {
    write!(
        out,
        "\nposeScroll: wheelFrames {} poseOnlyFrames {} chromeFrames {} rejected {} payload {}",
        tel.wheel_frames_total,
        tel.pose_only_frames,
        tel.pose_chrome_frames,
        tel.rejected_total,
        format_bytes_gauge(tel.total_pose_payload_bytes()),
    )?;
    if tel.arms_committed > 0 {
        write!(out, " arms {}", tel.arms_committed)?;
    }
    if tel.zero_yield_suppressions > 0 {
        write!(out, " zeroYield {}", tel.zero_yield_suppressions)?;
    }
    write_summary_pairs(
        out,
        " |",
        &mut PoseRejectReason::ALL
            .into_iter()
            .map(|r| (r.as_str(), tel.rejection_count(r))),
    )?;
    write_summary_pairs(
        out,
        " | noArmed:",
        &mut PoseNoArmedReason::ALL
            .into_iter()
            .map(|r| (r.as_str(), tel.no_armed_subreason_count(r))),
    )?;
    write_summary_pairs(
        out,
        " | dirty:",
        &mut PoseDirtySubreason::ALL
            .into_iter()
            .map(|r| (r.as_str(), tel.dirty_subreason_count(r))),
    )
}

/// Appends a compact `poseScroll:` line to `CopySummary` output when this window evaluated a
/// wheel frame, committed a retained pose arm, suppressed a zero-yield attempt, or recorded a
/// `PoseOnly` admission or rejection; omitted otherwise.
pub(super) fn append_summary(out: &mut String, tel: Option<&PoseTelemetry>) {
    let Some(tel) = tel.filter(|t| {
        t.wheel_frames_total > 0
            || t.pose_only_frames > 0
            || t.rejected_total > 0
            || t.arms_committed > 0
            || t.zero_yield_suppressions > 0
    }) else {
        return;
    };
    if write_summary(out, tel).is_err() {
        // Writing to `String` is infallible; ignore unreachable fmt error.
    }
}

#[inline(never)]
fn write_nonzero_map(
    out: &mut dyn Write,
    entries: &mut dyn Iterator<Item = (&'static str, u64)>,
) -> io::Result<()> {
    out.write_all(b"{")?;
    let mut first = true;
    for (key, count) in entries {
        if count == 0 {
            continue;
        }
        out.write_all(if first { b" " } else { b", " })?;
        first = false;
        write!(out, "\"{key}\": {count}")?;
    }
    out.write_all(if first { b"}" } else { b" }" })
}

/// Writes strictly valid RFC 8259 JSON for `"diagnostics.poseScroll"` using compile-time static keys.
#[inline(never)]
pub(in crate::shell::perf) fn write_json(
    tel: &PoseTelemetry,
    out: &mut dyn Write,
) -> io::Result<()> {
    write!(
        out,
        "{{ \"wheelFramesTotal\": {}, \"poseOnlyFrames\": {}, \"poseOnly16bWrites\": {}, \
         \"poseOnlyBytesWritten\": {}, \"poseChromeFrames\": {}, \"poseChromeQuadWrites\": {}, \
         \"poseChromeBytesWritten\": {}, \"totalPosePayloadBytes\": {}, \"rejectedTotal\": {}, \
         \"armsCommitted\": {}, \"zeroYieldSuppressions\": {}, \"blockingAnimSourcesMask\": {}, \
         \"rejections\": ",
        tel.wheel_frames_total,
        tel.pose_only_frames,
        tel.pose_only_16b_writes,
        tel.pose_only_bytes_written,
        tel.pose_chrome_frames,
        tel.pose_chrome_quad_writes,
        tel.pose_chrome_bytes_written,
        tel.total_pose_payload_bytes(),
        tel.rejected_total,
        tel.arms_committed,
        tel.zero_yield_suppressions,
        tel.blocking_anim_sources_mask,
    )?;
    write_nonzero_map(
        out,
        &mut PoseRejectReason::ALL
            .into_iter()
            .map(|r| (r.as_str(), tel.rejection_count(r))),
    )?;
    out.write_all(b", \"noArmedSubreasons\": ")?;
    write_nonzero_map(
        out,
        &mut PoseNoArmedReason::ALL
            .into_iter()
            .map(|r| (r.as_str(), tel.no_armed_subreason_count(r))),
    )?;
    out.write_all(b", \"dirtySubreasons\": ")?;
    write_nonzero_map(
        out,
        &mut PoseDirtySubreason::ALL
            .into_iter()
            .map(|r| (r.as_str(), tel.dirty_subreason_count(r))),
    )?;
    out.write_all(b" }")
}
