//! One publication starts the dock, its header spacer and travelling toggle. Rune seeds
//! newly attached smoothed bindings with a snap; publish the destination only after the seeding
//! frame latches, as for the right panel's width slot. Reversals retarget the already latched
//! bindings, and settlement comes from `on_anim_complete` rather than `memo::layout_with`.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rune::AnimExt as _;

use super::*;

const DOCK_EPS: f32 = 0.5;

#[derive(Clone, Copy)]
struct DockFlight {
    token: u64,
    open: bool,
    w: f32,
    seeded: bool,
}

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    /// Toggled since the last sidebar view build; snaps outgoing pose once `width` runs.
    Pending,
    /// Outgoing pose snapped on `aside`; awaiting the next frame (after `latch_live`) to fly.
    Arming(DockFlight),
    Flying(DockFlight),
}

fn next_token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default)]
pub(super) struct Dock {
    phase: Cell<Phase>,
    seeded_frame: Cell<u64>,
    resting_w: Cell<f32>,
    settled: rune::Tracked<()>,
}

impl Dock {
    pub(super) fn cancel(&self) {
        let prev = self.phase.replace(Phase::Idle);
        if !matches!(prev, Phase::Idle) {
            rune::Tracked::touch(&self.settled);
        }
    }

    fn on_mount(&self, token: u64, frame: u64) -> Phase {
        let prev = self.phase.get();
        let next = match prev {
            Phase::Arming(mut f) if f.token == token => {
                if !f.seeded {
                    f.seeded = true;
                    self.seeded_frame.set(frame);
                }
                Phase::Arming(f)
            }
            Phase::Flying(f) if f.token == token => Phase::Idle,
            _ => prev,
        };
        self.phase.set(next);
        if matches!(prev, Phase::Flying(_)) && matches!(next, Phase::Idle) {
            rune::Tracked::touch(&self.settled);
        }
        next
    }

    fn on_complete(&self, token: u64) -> bool {
        if matches!(self.phase.get(), Phase::Flying(f) if f.token == token) {
            self.phase.set(Phase::Idle);
            rune::Tracked::touch(&self.settled);
            true
        } else {
            false
        }
    }
}

fn can_animate(s: &App) -> bool {
    s.shows_sidebar()
        && !s.switching_layout()
        && !*s.appearance_state.reduced_motion
        && !opencode_ui::style::settled_software()
        && !matches!(*s.gestures.sidebar_drag, Resize::Dragging(_))
}

/// Forces a `KIND_SNAP -> KIND_SET` transition so `Live`'s `op_seq` advances even across
/// same-frame `A -> B -> A` split-commit reversals. Both writes hit the single-slot seqlock
/// synchronously before `latch_live` runs, so `alt` is never observed.
fn force_set_f32(slot: &rune::Live<f32>, value: f32) {
    if value.is_nan() {
        return;
    }
    let alt = if value == 0.0 { 1.0 } else { 0.0 };
    slot.snap(alt);
    slot.set(value);
}

fn force_set_vec2(slot: &rune::Live<[f32; 2]>, value: [f32; 2]) {
    if value[0].is_nan() || value[1].is_nan() {
        return;
    }
    let alt = [if value[0] == 0.0 { 1.0 } else { 0.0 }, value[1]];
    slot.snap(alt);
    slot.set(value);
}

pub(crate) fn toggle_dock(s: &App, tx: &mut Tx) {
    let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
    if !can_animate(s) {
        lv.dock.cancel();
        return;
    }
    let prev = lv.dock.phase.get();
    let next = match prev {
        Phase::Idle => Phase::Pending,
        Phase::Pending | Phase::Arming(_) => Phase::Idle,
        Phase::Flying(f) => Phase::Flying(f),
    };
    lv.dock.phase.set(next);
    if matches!(prev, Phase::Pending | Phase::Arming(_)) {
        rune::Tracked::touch(&lv.dock.settled);
    }
    if matches!(next, Phase::Pending) {
        tx.wake_after(Duration::ZERO);
    }
    tx.animated();
}

pub(crate) fn dock_arming(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SIDEBAR_LIVE).is_some_and(|lv| {
        matches!(lv.dock.phase.get(), Phase::Pending | Phase::Arming(_))
    })
}

pub(crate) fn end_poll(s: &App, tx: &mut Tx) {
    let Some(lv) = s.kernel.slots.try_untracked(&SIDEBAR_LIVE) else {
        return;
    };
    match lv.dock.phase.get() {
        Phase::Pending => {
            if !can_animate(s) {
                lv.dock.cancel();
                return;
            }
            // A same-frame instant poll must not snap the dock's dim or toggle glyphs.
            tx.animated();
        }
        Phase::Arming(mut f) => {
            let frame = tx.frame_id();
            // Hidden/covered `poll_alone` runs outside an outer frame (`frame == 0`); skip
            // mutating arming state or re-arming `Duration::ZERO` wakes until a real frame runs.
            if frame == 0 {
                return;
            }
            if !can_animate(s) {
                lv.dock.cancel();
                return;
            }
            tx.animated();
            if f.seeded && frame != lv.dock.seeded_frame.get() {
                arm_now(s, f.token, Pose::new(f.w, f.open));
            } else {
                if !f.seeded {
                    f.seeded = true;
                    lv.dock.phase.set(Phase::Arming(f));
                    lv.dock.seeded_frame.set(frame);
                }
                tx.wake_after(Duration::ZERO);
            }
        }
        Phase::Idle | Phase::Flying(_) => {}
    }
}

/// Subscribe only to landing, never to the changing width. The header can build before
/// the aside, so both read the same projection rather than depending on build order.
pub(crate) fn docked_flight(s: &App) -> bool {
    let Some(lv) = s.kernel.slots.try_untracked(&SIDEBAR_LIVE) else {
        return false;
    };
    if matches!(lv.dock.phase.get(), Phase::Idle) || !can_animate(s) {
        return false;
    }
    rune::Tracked::token(&lv.dock.settled).record();
    true
}

#[derive(Clone, Copy)]
struct Pose {
    aside: f32,
    space: f32,
    toggle: [f32; 2],
}

impl Pose {
    fn new(w: f32, open: bool) -> Self {
        let width = if open { w } else { 0.0 };
        let dx = chrome().toggle_at(open, w).0 - chrome().toggle_at(false, w).0;
        Self {
            aside: width + GAP_ROOM,
            space: chrome().toggle_space(open),
            toggle: [sidebar_direction().apply(dx), 0.0],
        }
    }

    fn snap(self, lv: &SidebarLive) {
        lv.aside_w.snap(self.aside);
        lv.space_w.snap(self.space);
        lv.toggle_offset.snap(self.toggle);
    }

    fn publish(self, lv: &SidebarLive) {
        force_set_f32(&lv.aside_w, self.aside);
        force_set_f32(&lv.space_w, self.space);
        force_set_vec2(&lv.toggle_offset, self.toggle);
    }
}

fn arm_now(s: &App, token: u64, to: Pose) {
    let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
    if let Phase::Arming(f) = lv.dock.phase.get()
        && f.token == token
    {
        lv.dock.phase.set(Phase::Flying(f));
        to.publish(lv);
        if let Some(side) = s.kernel.slots.try_untracked(&crate::panels::SIDE) {
            let window = side.laid_w.get();
            force_set_f32(&lv.bottom_dock_w, (window - s.sidebar_shown_w()).max(0.0));
        }
    }
}

pub(super) fn width(s: &App, node: El, w: f32, open: bool) -> El {
    let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
    let resting = |node: El| {
        lv.dock.cancel();
        if open && w.is_finite() && w > 0.0 {
            lv.dock.resting_w.set(w);
        }
        let width = if open { w } else { 0.0 } + GAP_ROOM;
        lv.aside_w.snap(width);
        let node = node.w(width);
        if open && matches!(*s.gestures.sidebar_drag, Resize::Dragging(_)) {
            node.live_width(&lv.aside_w)
        } else {
            node
        }
    };
    if !docked_flight(s) {
        return resting(node);
    }

    let to = Pose::new(w, open);
    let from_pose = |fallback_w: f32| {
        let prev_w = lv.dock.resting_w.get();
        let from_w = if !open && prev_w.is_finite() && prev_w > 0.0 {
            prev_w
        } else {
            fallback_w
        };
        Pose::new(from_w, !open)
    };
    let (flight, arming, publish) = match lv.dock.phase.get() {
        Phase::Idle => return resting(node),
        Phase::Pending => {
            let from = from_pose(w);
            if (to.aside - from.aside).abs() <= DOCK_EPS {
                return resting(node);
            }
            from.snap(lv);
            (
                DockFlight {
                    token: next_token(),
                    open,
                    w,
                    seeded: false,
                },
                true,
                false,
            )
        }
        Phase::Arming(f) if f.open != open => return resting(node),
        Phase::Arming(f) if (f.w - w).abs() <= DOCK_EPS => (f, true, false),
        Phase::Arming(f) => {
            from_pose(f.w).snap(lv);
            (
                DockFlight {
                    token: next_token(),
                    open,
                    w,
                    seeded: f.seeded,
                },
                true,
                false,
            )
        }
        Phase::Flying(f) if f.open == open && (f.w - w).abs() <= DOCK_EPS => (f, false, false),
        Phase::Flying(_) => (
            DockFlight {
                token: next_token(),
                open,
                w,
                seeded: true,
            },
            false,
            true,
        ),
    };
    lv.dock.phase.set(if arming {
        Phase::Arming(flight)
    } else {
        Phase::Flying(flight)
    });
    if publish {
        to.publish(lv);
    }
    let token = flight.token;

    let mut node = node.live_width(
        lv.aside_w
            .smooth_with(SIDEBAR_SPRING.completion(token))
            .rest_within(0.25),
    );
    if arming {
        node = node.on_layout_tx(move |s: &mut App, _, tx: &mut Tx| {
            arm_now(s, token, to);
            tx.live_only();
        });
    }
    node.on_mount(move |s: &mut App, tx: &mut Tx| {
        let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
        let phase = lv.dock.on_mount(token, tx.frame_id());
        if matches!(phase, Phase::Arming(f) if f.token == token) {
            tx.wake_after(Duration::ZERO);
        }
        if !matches!(phase, Phase::Idle) {
            tx.live_only();
        }
    })
    .on_anim_complete(move |s: &mut App, done, _, tx: &mut Tx| {
        if s.kernel.slots.untracked(&SIDEBAR_LIVE).dock.on_complete(done) {
            // If a same-frame re-toggle re-arms on this same node, `on_mount` stays seen
            // and will not re-fire; wake the next frame's poll as a fallback.
            tx.wake_after(Duration::ZERO);
        }
    })
}
