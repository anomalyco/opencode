//! Opt-in timeline fast-scroll veto-blocker telemetry (`diagnostics.timelineVeto` in
//! `rune.perf.v1` exports and a `timelineVeto:` `CopySummary` line).
//!
//! Structural observation only: it never layers, replays input, or changes a sticky, fade or
//! observer. While this window's perf panel captures (open, visible, not frozen), each drawn
//! frame asks the window's `recall::Recall` which timeline's rows moved inside their viewport,
//! reading the rects the frame already wrote (no tree, anchor or instance walk). One unit is one
//! drawn frame: wheel deltas coalesced into a frame count once, and a frame where two timelines
//! moved is `ambiguous`, never multiplied across lists. On the single moved timeline (the actual
//! scroll target) it records *every* candidate blocker at once, so overlaps stay visible:
//!
//! - Root facts from the timeline's last build (`session_view::recall::ScrollFacts`).
//! - Whether it was following its end, and the pose gate's rejection reasons that advanced in the
//!   same frame (window-level `PoseTelemetry`, only while a present executor is active).
//!
//! Capture-only predicates (virtual-window state, painted coverage, emitted instances and
//! effects, retained capture) are listed as unevaluated: missing data is never "would pass".
//! The surface class is always `timeline`; no session ID or other string is kept or exported.
//! A window that is not capturing pays one `PERF` slot lookup and a few loads per drawn frame.

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
use std::fmt::{self, Write as _};
use std::io::{self, Write};

#[cfg(not(target_arch = "wasm32"))]
use rune::present::{PoseRejectReason, PoseTelemetry};
#[cfg(not(target_arch = "wasm32"))]
use session_view::recall::{ScrollFacts, ScrollProbe};

#[cfg(not(target_arch = "wasm32"))]
use super::{PanelMode, WindowPerf};
#[cfg(not(target_arch = "wasm32"))]
use crate::App;

const BLOCKER_COUNT: usize = 13;

/// Candidate blockers, one bit each in a combination mask (bit `i` is `BLOCKERS[i]`).
const BLOCKERS: [&str; BLOCKER_COUNT] = [
    "stickBottom",
    "fade",
    "stickyHeader",
    "rootObserver",
    "rowsObserver",
    "nonVirtualList",
    "nestedScroller",
    "following",
    "poseScrollChainHandoff",
    "poseWheelHandler",
    "poseNoArmedLayer",
    "poseOtherReject",
    "poseDeclined",
];
#[cfg(not(target_arch = "wasm32"))]
const FOLLOWING: usize = 7;
#[cfg(not(target_arch = "wasm32"))]
const POSE_HANDOFF: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const POSE_WHEEL_HANDLER: usize = 9;
#[cfg(not(target_arch = "wasm32"))]
const POSE_NO_ARMED_LAYER: usize = 10;
#[cfg(not(target_arch = "wasm32"))]
const POSE_OTHER: usize = 11;
#[cfg(not(target_arch = "wasm32"))]
const POSE_DECLINED: usize = 12;

/// Root facts mapped onto blocker bits `0..=6`.
#[cfg(not(target_arch = "wasm32"))]
const FACT_BLOCKERS: [(u16, usize); 7] = [
    (ScrollFacts::STICK_BOTTOM, 0),
    (ScrollFacts::FADE, 1),
    (ScrollFacts::STICKY_HEADER, 2),
    (ScrollFacts::ROOT_OBSERVER, 3),
    (ScrollFacts::ROWS_OBSERVER, 4),
    (ScrollFacts::EAGER_LIST | ScrollFacts::NO_LIST, 5),
    (ScrollFacts::NESTED_SCROLLER, 6),
];

/// Gate predicates this probe cannot observe from the app: unevaluated on every attributed frame.
const UNEVALUATED: [&str; 4] = [
    "virtualWindowState",
    "paintedCoverage",
    "emittedInstancesEffects",
    "retainedCapture",
];

/// Distinct blocker combinations kept exactly; any more go to `combo_overflow`.
const COMBO_SLOTS: usize = 16;

/// How the frame's scroll reached the timeline, from the window's `PoseTelemetry`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    /// The pose gate evaluated at least one wheel frame.
    Wheel,
    /// A present executor was active but evaluated no wheel frame (a glide, momentum, a plain
    /// targeted wheel, stick-to-end, paging, or a layout shift).
    NoWheel,
    /// No present executor: the route is unknown.
    Unobserved,
}

/// One exact blocker combination and the attributed frames that had it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Combo {
    pub mask: u16,
    pub frames: u64,
}

/// Fixed-size interval counters. Reconciles as `moved = attributed + ambiguous + unbuilt` and
/// `attributed = wheel + noWheel + unobserved = zero + sole + multi = combos + overflow`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TimelineVetoReport {
    /// Drawn frames observed while armed (the probe's own denominator).
    pub probed_frames: u64,
    /// Frames where at least one timeline's rows moved inside their viewport.
    pub moved_frames: u64,
    /// Moved frames with exactly one built timeline target: blockers recorded.
    pub attributed_frames: u64,
    /// Moved frames where more than one timeline moved: not attributed.
    pub ambiguous_frames: u64,
    /// Moved frames whose one target had no recorded build facts: not attributed.
    pub unbuilt_frames: u64,
    pub route_wheel: u64,
    pub route_no_wheel: u64,
    pub route_unobserved: u64,
    /// Pose-gate wheel frames evaluated during attributed frames, and during frames where no
    /// timeline moved (a nested scroller, another pane, or a scroll already at its end).
    pub pose_wheel_frames: u64,
    pub pose_wheel_frames_elsewhere: u64,
    /// Attributed frames the pose gate admitted.
    pub pose_admitted: u64,
    /// Context counts over attributed frames: no identity header, and older messages to load.
    pub narrow_frames: u64,
    pub more_above_frames: u64,
    pub zero_blocker_frames: u64,
    pub sole_blocker_frames: u64,
    pub blockers: [u64; BLOCKER_COUNT],
    /// Frames where blocker `i` was the only one.
    pub sole: [u64; BLOCKER_COUNT],
    pub combos: [Combo; COMBO_SLOTS],
    pub combo_overflow: u64,
}

impl TimelineVetoReport {
    #[cfg(not(target_arch = "wasm32"))]
    fn record(&mut self, mask: u16, route: Route, facts: ScrollFacts, pose: PoseDelta) {
        self.attributed_frames += 1;
        match route {
            Route::Wheel => self.route_wheel += 1,
            Route::NoWheel => self.route_no_wheel += 1,
            Route::Unobserved => self.route_unobserved += 1,
        }
        self.pose_wheel_frames += pose.wheel;
        self.pose_admitted += u64::from(pose.admitted > 0);
        self.narrow_frames += u64::from(!facts.has(ScrollFacts::IDENTITY_HEADER) && !facts.has(ScrollFacts::STICKY_HEADER));
        self.more_above_frames += u64::from(facts.has(ScrollFacts::MORE_ABOVE));
        for (i, n) in self.blockers.iter_mut().enumerate() {
            *n += u64::from(mask & (1 << i) != 0);
        }
        match mask.count_ones() {
            0 => self.zero_blocker_frames += 1,
            1 => {
                self.sole_blocker_frames += 1;
                self.sole[mask.trailing_zeros() as usize] += 1;
            }
            _ => {}
        }
        // Mask 0 is a real combination, so a free slot is one with no frames yet.
        match self
            .combos
            .iter_mut()
            .find(|c| c.frames > 0 && c.mask == mask)
        {
            Some(c) => c.frames += 1,
            None => match self.combos.iter_mut().find(|c| c.frames == 0) {
                Some(c) => *c = Combo { mask, frames: 1 },
                None => self.combo_overflow += 1,
            },
        }
    }

    fn multi_blocker_frames(&self) -> u64 {
        self.attributed_frames
            .saturating_sub(self.zero_blocker_frames + self.sole_blocker_frames)
    }
}

/// Per-frame change of the window's cumulative `PoseTelemetry`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default)]
struct PoseDelta {
    wheel: u64,
    admitted: u64,
    handoff: u64,
    wheel_handler: u64,
    no_armed_layer: u64,
    other: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl PoseDelta {
    fn between(prev: &PoseTelemetry, now: &PoseTelemetry) -> Self {
        let d = |a: u64, b: u64| b.saturating_sub(a);
        let count = |t: &PoseTelemetry, r: PoseRejectReason| t.rejection_count(r);
        let handoff = PoseRejectReason::ScrollChainHandoff;
        let handler = PoseRejectReason::WheelHandlerOrModifier;
        let no_armed = PoseRejectReason::NoArmedLayer;
        let h = d(count(prev, handoff), count(now, handoff));
        let w = d(count(prev, handler), count(now, handler));
        let n = d(count(prev, no_armed), count(now, no_armed));
        Self {
            wheel: d(prev.wheel_frames_total, now.wheel_frames_total),
            admitted: d(prev.pose_only_frames, now.pose_only_frames),
            handoff: h,
            wheel_handler: w,
            no_armed_layer: n,
            other: d(prev.rejected_total, now.rejected_total)
                .saturating_sub(h.saturating_add(w).saturating_add(n)),
        }
    }
}

/// Live interval counters plus the last frame's pose baseline (boxed: only probed windows pay).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Probe {
    report: TimelineVetoReport,
    pose_prev: Option<PoseTelemetry>,
}

/// The probe's lifecycle for one window.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
enum ProbeState {
    /// Never captured, or `Clear`ed: nothing to publish.
    #[default]
    Idle,
    /// The panel captures live: each drawn frame is sampled against the last one's baselines.
    Armed(Box<Probe>),
    /// The panel stopped capturing (closed, hidden or frozen): the interval is kept, and the next
    /// capturing frame only re-baselines, so nothing that moved meanwhile counts as a scroll.
    Paused(Box<Probe>),
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeEvent {
    Frame { capturing: bool },
    Clear,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeEffect {
    None,
    /// Reset every timeline's movement baseline and take this frame's pose baseline.
    Rebaseline,
    /// Count this frame.
    Sample,
}

#[cfg(not(target_arch = "wasm32"))]
fn step(state: &mut ProbeState, event: ProbeEvent) -> ProbeEffect {
    let (next, effect) = match (std::mem::take(state), event) {
        (_, ProbeEvent::Clear) => (ProbeState::Idle, ProbeEffect::None),
        (ProbeState::Idle, ProbeEvent::Frame { capturing: true }) => {
            (ProbeState::Armed(Box::default()), ProbeEffect::Rebaseline)
        }
        (ProbeState::Paused(p), ProbeEvent::Frame { capturing: true }) => {
            (ProbeState::Armed(p), ProbeEffect::Rebaseline)
        }
        (ProbeState::Armed(p), ProbeEvent::Frame { capturing: true }) => {
            (ProbeState::Armed(p), ProbeEffect::Sample)
        }
        (ProbeState::Armed(p) | ProbeState::Paused(p), ProbeEvent::Frame { capturing: false }) => {
            (ProbeState::Paused(p), ProbeEffect::None)
        }
        (ProbeState::Idle, ProbeEvent::Frame { capturing: false }) => {
            (ProbeState::Idle, ProbeEffect::None)
        }
    };
    *state = next;
    effect
}

/// Zero-sized placeholder on `wasm32`, where `on_frame_drawn` never samples timeline vetos.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(super) struct WindowTimelineVeto;

#[cfg(target_arch = "wasm32")]
impl WindowTimelineVeto {
    #[inline]
    pub(super) fn freeze_if_unset(&mut self) {}
    #[inline]
    pub(super) fn clear_frozen(&mut self) {}
    #[inline]
    pub(super) fn has_frozen(&self) -> bool {
        false
    }
    #[inline]
    pub(super) fn reset_live(&mut self) {}
    #[inline]
    pub(super) fn snapshot(&self, _is_frozen: bool) -> Option<TimelineVetoReport> {
        None
    }
}

/// Per-window holder inside [`super::WindowPerf`], with `poseScroll`'s freeze semantics and
/// `fastPaths`' reset on `Clear`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(super) struct WindowTimelineVeto {
    state: RefCell<ProbeState>,
    frozen: Option<Box<TimelineVetoReport>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WindowTimelineVeto {
    #[inline]
    pub(super) fn freeze_if_unset(&mut self) {
        if self.frozen.is_none() {
            self.frozen = live_report(self.state.get_mut()).map(Box::new);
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

    /// `Clear`: drops the interval; the next capturing frame starts a fresh one.
    pub(super) fn reset_live(&mut self) {
        let _ = step(self.state.get_mut(), ProbeEvent::Clear);
    }

    /// The interval to publish: the frozen copy while frozen, else the live counters.
    pub(super) fn snapshot(&self, is_frozen: bool) -> Option<TimelineVetoReport> {
        if is_frozen && let Some(f) = &self.frozen {
            return Some(**f);
        }
        live_report(&*self.state.try_borrow().ok()?)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn live_report(state: &ProbeState) -> Option<TimelineVetoReport> {
    match state {
        ProbeState::Idle => None,
        ProbeState::Armed(p) | ProbeState::Paused(p) => Some(p.report),
    }
}

/// Samples one drawn frame into `probe`.
#[cfg(not(target_arch = "wasm32"))]
fn sample(probe: &mut Probe, app: &App, pose: Option<PoseTelemetry>) {
    let delta = match (&probe.pose_prev, &pose) {
        (Some(prev), Some(now)) => Some(PoseDelta::between(prev, now)),
        _ => None,
    };
    probe.pose_prev = pose;
    let mut target: Option<ScrollProbe> = None;
    let recall = &session_view::TimelineHost::ends(app).recall;
    let moved = recall.probe_scroll(&mut |p| target = Some(p));
    let pose = delta.unwrap_or_default();
    let r = &mut probe.report;
    r.probed_frames += 1;
    match (moved, target) {
        (0, _) | (_, None) => r.pose_wheel_frames_elsewhere += pose.wheel,
        (1, Some(t)) if t.facts.has(ScrollFacts::BUILT) => {
            r.moved_frames += 1;
            let route = match delta {
                None => Route::Unobserved,
                Some(d) if d.wheel > 0 => Route::Wheel,
                Some(_) => Route::NoWheel,
            };
            let displayed = match rune::Tracked::untracked(&app.route) {
                crate::Route::Session { id, .. } => {
                    let _paused = rune::tracked::Paused::new();
                    app.displayed_session(id)
                }
                _ => None,
            };
            let pose_declined = displayed
                .is_none_or(|shown| crate::view::pose::timeline_owns_pose(app) != Some(shown));
            r.record(blocker_mask(t, pose, pose_declined), route, t.facts, pose);
        }
        (1, Some(_)) => {
            r.moved_frames += 1;
            r.unbuilt_frames += 1;
        }
        _ => {
            r.moved_frames += 1;
            r.ambiguous_frames += 1;
        }
    }
}

/// Every candidate blocker on the target this frame, at once (never first-failure order).
#[cfg(not(target_arch = "wasm32"))]
fn blocker_mask(t: ScrollProbe, pose: PoseDelta, pose_declined: bool) -> u16 {
    let mut mask = 0u16;
    for (fact, bit) in FACT_BLOCKERS {
        let certified = (fact == ScrollFacts::STICK_BOTTOM
            && t.facts.has(ScrollFacts::CERTIFIED_STICK_BOTTOM))
            || (fact == ScrollFacts::FADE && t.facts.has(ScrollFacts::CERTIFIED_FADE))
            || (fact == ScrollFacts::STICKY_HEADER
                && t.facts.has(ScrollFacts::CERTIFIED_STICKY_HEADER))
            || (fact == ScrollFacts::ROWS_OBSERVER
                && t.facts.has(ScrollFacts::CERTIFIED_ROWS_OBSERVER));
        if !certified && t.facts.0 & fact != 0 {
            mask |= 1 << bit;
        }
    }
    let dynamic = [
        (t.at_bottom, FOLLOWING),
        (pose.handoff > 0, POSE_HANDOFF),
        (pose.wheel_handler > 0, POSE_WHEEL_HANDLER),
        (pose.no_armed_layer > 0, POSE_NO_ARMED_LAYER),
        (pose.other > 0, POSE_OTHER),
        (pose_declined, POSE_DECLINED),
    ];
    for (on, bit) in dynamic {
        if on {
            mask |= 1 << bit;
        }
    }
    mask
}

/// Steps this window's probe after a drawn frame; samples only while its panel captures live.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn on_frame_drawn(app: &App, slot: &WindowPerf, pose: Option<PoseTelemetry>) {
    let capturing =
        slot.mode == PanelMode::Open && slot.state.is_visible() && !slot.state.is_frozen();
    let Ok(mut state) = slot.timeline_veto.state.try_borrow_mut() else {
        return;
    };
    let effect = step(&mut state, ProbeEvent::Frame { capturing });
    let ProbeState::Armed(probe) = &mut *state else {
        return;
    };
    match effect {
        ProbeEffect::None => {}
        ProbeEffect::Rebaseline => {
            session_view::TimelineHost::ends(app)
                .recall
                .reset_scroll_probe();
            probe.pose_prev = pose;
        }
        ProbeEffect::Sample => sample(probe, app, pose),
    }
}

fn write_names(out: &mut String, mask: u16) -> fmt::Result {
    let mut sep = "";
    for (i, name) in BLOCKERS.iter().enumerate() {
        if mask & (1 << i) != 0 {
            write!(out, "{sep}{name}")?;
            sep = "+";
        }
    }
    if sep.is_empty() {
        out.push_str("none");
    }
    Ok(())
}

fn write_summary(out: &mut String, r: &TimelineVetoReport) -> fmt::Result {
    write!(
        out,
        "\ntimelineVeto: frames {} moved {} ambiguous {} unbuilt {} | route wheel {} noWheel {} \
         unobserved {} | poseWheel {} elsewhere {} admitted {} | zero {} sole {} multi {}",
        r.attributed_frames,
        r.moved_frames,
        r.ambiguous_frames,
        r.unbuilt_frames,
        r.route_wheel,
        r.route_no_wheel,
        r.route_unobserved,
        r.pose_wheel_frames,
        r.pose_wheel_frames_elsewhere,
        r.pose_admitted,
        r.zero_blocker_frames,
        r.sole_blocker_frames,
        r.multi_blocker_frames(),
    )?;
    let mut sep = " |";
    for (name, n) in BLOCKERS.iter().zip(r.blockers) {
        if n > 0 {
            write!(out, "{sep} {name}={n}")?;
            sep = ",";
        }
    }
    let mut sep = " | combos";
    for c in r.combos.iter().filter(|c| c.frames > 0) {
        write!(out, "{sep} ")?;
        write_names(out, c.mask)?;
        write!(out, "={}", c.frames)?;
        sep = ";";
    }
    if r.combo_overflow > 0 {
        write!(out, "; overflow={}", r.combo_overflow)?;
    }
    write!(out, " | unevaluated {}", UNEVALUATED.len())
}

/// Appends the compact `timelineVeto:` line once this window has probed a frame.
pub(super) fn append_summary(out: &mut String, r: Option<&TimelineVetoReport>) {
    let Some(r) = r.filter(|r| r.probed_frames > 0) else {
        return;
    };
    if write_summary(out, r).is_err() {
        // Writing to `String` is infallible; ignore unreachable fmt error.
    }
}

/// Writes the optional `,\n    "timelineVeto": {..}` member of `"diagnostics"`, omitted until
/// this window has probed a frame (existing members and their order stay as they were).
#[inline(never)]
pub(in crate::shell::perf) fn write_field(
    r: Option<&TimelineVetoReport>,
    out: &mut dyn Write,
) -> io::Result<()> {
    match r.filter(|r| r.probed_frames > 0) {
        Some(r) => {
            out.write_all(b",\n    \"timelineVeto\": ")?;
            write_json(r, out)
        }
        None => Ok(()),
    }
}

/// Writes RFC 8259 JSON for `"diagnostics.timelineVeto"`; every key and string is static.
#[inline(never)]
fn write_json(r: &TimelineVetoReport, out: &mut dyn Write) -> io::Result<()> {
    write!(
        out,
        "{{ \"surface\": \"timeline\", \"unit\": \"drawnFrame\", \"probedFrames\": {}, \
         \"movedFrames\": {}, \"attributedFrames\": {}, \"ambiguousFrames\": {}, \
         \"unbuiltFrames\": {}, \"route\": {{ \"wheel\": {}, \"noWheel\": {}, \
         \"unobserved\": {} }}, \"poseWheelFrames\": {}, \"poseWheelFramesElsewhere\": {}, \
         \"poseAdmittedFrames\": {}, \"narrowFrames\": {}, \"moreAboveFrames\": {}, \
         \"zeroBlockerFrames\": {}, \"soleBlockerFrames\": {}, \"multiBlockerFrames\": {}, \
         \"blockers\": {{",
        r.probed_frames,
        r.moved_frames,
        r.attributed_frames,
        r.ambiguous_frames,
        r.unbuilt_frames,
        r.route_wheel,
        r.route_no_wheel,
        r.route_unobserved,
        r.pose_wheel_frames,
        r.pose_wheel_frames_elsewhere,
        r.pose_admitted,
        r.narrow_frames,
        r.more_above_frames,
        r.zero_blocker_frames,
        r.sole_blocker_frames,
        r.multi_blocker_frames(),
    )?;
    for (i, name) in BLOCKERS.iter().enumerate() {
        let sep = if i == 0 { " " } else { ", " };
        write!(
            out,
            "{sep}\"{name}\": {{ \"frames\": {}, \"sole\": {} }}",
            r.blockers[i], r.sole[i]
        )?;
    }
    out.write_all(b" }, \"combinations\": [")?;
    for (i, c) in r.combos.iter().filter(|c| c.frames > 0).enumerate() {
        let sep = if i == 0 { " " } else { ", " };
        write!(
            out,
            "{sep}{{ \"mask\": {}, \"frames\": {}, \"blockers\": [",
            c.mask, c.frames
        )?;
        let mut first = true;
        for (b, name) in BLOCKERS.iter().enumerate() {
            if c.mask & (1 << b) != 0 {
                write!(out, "{}\"{name}\"", if first { "" } else { ", " })?;
                first = false;
            }
        }
        out.write_all(b"] }")?;
    }
    write!(
        out,
        " ], \"combinationOverflow\": {}, \"unevaluated\": {{ \"frames\": {}, \"predicates\": [",
        r.combo_overflow, r.attributed_frames,
    )?;
    for (i, name) in UNEVALUATED.iter().enumerate() {
        write!(out, "{}\"{name}\"", if i == 0 { "" } else { ", " })?;
    }
    out.write_all(b"] } }")
}
