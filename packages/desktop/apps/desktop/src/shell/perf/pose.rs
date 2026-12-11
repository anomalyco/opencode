//! Per-window `PoseOnly` retained-scroll telemetry snapshot (`diagnostics.poseScroll` in
//! `rune.perf.v1` JSON exports and `PerfWindow::pose_telemetry` in Rust snapshots).
//!
//! - Sampled on the UI thread via `App::on_frame_drawn` strictly when the window's lazy
//!   `PresentBridge` is active (`Runtime::present_has_active_executor()`), keeping windows without
//!   retained layers on a single inline boolean check with zero allocations, zero locks, and zero
//!   `Tracked` touches.
//! - Retains both `16 B` content projection uniform metrics (`pose_only_*`) and `R1-W2a` bounded
//!   `128 B` declarative native scrollbar chrome metrics (`pose_chrome_frames`,
//!   `pose_chrome_quad_writes`, `pose_chrome_bytes_written`), plus exact per-reason rejections.

use std::cell::Cell;
use std::fmt::{self, Write as _};
use std::io::{self, Write};

use rune::present::{PoseRejectReason, PoseTelemetry};
use rune_perf_monitor::ui::format_bytes_gauge;

#[cfg(not(target_arch = "wasm32"))]
use crate::App;

const ALL_REJECT_REASONS: [PoseRejectReason; PoseRejectReason::COUNT] = [
    PoseRejectReason::NoArmedLayer,
    PoseRejectReason::MultipleRetainedLayers,
    PoseRejectReason::NonDirectCompositing,
    PoseRejectReason::OutsidePaintedCoverage,
    PoseRejectReason::AmbiguousOuterClip,
    PoseRejectReason::FractionalOuterClip,
    PoseRejectReason::EnclosingLayer,
    PoseRejectReason::InnerLayersOrEffects,
    PoseRejectReason::ResourceBudgetExceeded,
    PoseRejectReason::UnrelatedDirtyOrCommit,
    PoseRejectReason::ScrollChainHandoff,
    PoseRejectReason::UnsupportedSubtree,
    PoseRejectReason::GenerationMismatch,
    PoseRejectReason::ViewportOrDpiChanged,
    PoseRejectReason::AtlasOrBindingChanged,
    PoseRejectReason::CompositorOrEffectPass,
    PoseRejectReason::PostCompositeOverlay,
    PoseRejectReason::SurfaceOrDeviceLost,
    PoseRejectReason::SubmitFailed,
    PoseRejectReason::EmptyOrClippedOut,
    PoseRejectReason::DragOrResizeActive,
    PoseRejectReason::WheelHandlerOrModifier,
];

/// Per-window live + freeze-time `PoseTelemetry` holder inside [`super::WindowPerf`].
#[derive(Default)]
pub(super) struct WindowPoseTelemetry {
    live: Cell<PoseTelemetry>,
    #[cfg(not(target_arch = "wasm32"))]
    had_executor: Cell<bool>,
    frozen: Option<PoseTelemetry>,
}

impl WindowPoseTelemetry {
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    fn observe_runtime(&self, rt: &rune::Runtime<App>) {
        if rt.present_has_active_executor() {
            self.live.set(rt.present_pose_telemetry());
            self.had_executor.set(true);
        } else if self.had_executor.replace(false) {
            self.live.set(PoseTelemetry::default());
        }
    }

    #[inline]
    pub(super) fn freeze_if_unset(&mut self) {
        if self.frozen.is_none() {
            self.frozen = Some(self.live.get());
        }
    }

    #[inline]
    pub(super) fn clear_frozen(&mut self) {
        self.frozen = None;
    }

    #[inline]
    pub(super) fn has_frozen(&self) -> bool {
        self.frozen.is_some()
    }

    #[inline]
    pub(super) fn snapshot(&self, is_frozen: bool) -> PoseTelemetry {
        if is_frozen {
            self.frozen.unwrap_or_else(|| self.live.get())
        } else {
            self.live.get()
        }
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
    if active || slot.pose_telemetry.had_executor.get() {
        slot.pose_telemetry.observe_runtime(rt);
    }
    let pose = active.then(|| slot.pose_telemetry.live.get());
    super::timeline_veto::on_frame_drawn(&rt.state, slot, pose);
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
    let mut sep = " |";
    for reason in ALL_REJECT_REASONS {
        let count = tel.rejection_count(reason);
        if count > 0 {
            write!(out, "{sep} {}={count}", reason.as_str())?;
            sep = ",";
        }
    }
    Ok(())
}

/// Appends a compact `poseScroll:` line to `CopySummary` output when this window evaluated a
/// wheel frame or recorded a `PoseOnly` admission or rejection; omitted otherwise.
pub(super) fn append_summary(out: &mut String, tel: Option<&PoseTelemetry>) {
    let Some(tel) =
        tel.filter(|t| t.wheel_frames_total > 0 || t.pose_only_frames > 0 || t.rejected_total > 0)
    else {
        return;
    };
    if write_summary(out, tel).is_err() {
        // Writing to `String` is infallible; ignore unreachable fmt error.
    }
}

/// Writes strictly valid RFC 8259 JSON for `"diagnostics.poseScroll"` using compile-time static keys.
pub(in crate::shell::perf) fn write_json(
    tel: &PoseTelemetry,
    out: &mut impl Write,
) -> io::Result<()> {
    write!(
        out,
        "{{ \"wheelFramesTotal\": {}, \"poseOnlyFrames\": {}, \"poseOnly16bWrites\": {}, \
         \"poseOnlyBytesWritten\": {}, \"poseChromeFrames\": {}, \"poseChromeQuadWrites\": {}, \
         \"poseChromeBytesWritten\": {}, \"totalPosePayloadBytes\": {}, \"rejectedTotal\": {}, \
         \"rejections\": {{",
        tel.wheel_frames_total,
        tel.pose_only_frames,
        tel.pose_only_16b_writes,
        tel.pose_only_bytes_written,
        tel.pose_chrome_frames,
        tel.pose_chrome_quad_writes,
        tel.pose_chrome_bytes_written,
        tel.total_pose_payload_bytes(),
        tel.rejected_total,
    )?;
    let mut first = true;
    for reason in ALL_REJECT_REASONS {
        let count = tel.rejection_count(reason);
        if count > 0 {
            if first {
                out.write_all(b" ")?;
                first = false;
            } else {
                out.write_all(b", ")?;
            }
            write!(out, "\"{}\": {}", reason.as_str(), count)?;
        }
    }
    if !first {
        out.write_all(b" ")?;
    }
    out.write_all(b"} }")
}
