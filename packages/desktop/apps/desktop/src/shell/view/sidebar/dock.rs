//! One publication starts the dock, its header spacer and travelling toggle. Rune seeds
//! newly attached smoothed bindings with a snap; publish the destination only after layout,
//! as for the right panel's width slot. Reversals retarget the already latched bindings.

use std::cell::Cell;

use rune::AnimExt as _;

use super::*;

#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Idle,
    Arming,
    Flying,
}

enum Event {
    Toggle,
    LaidOut,
    Stop,
}

#[derive(Default)]
pub(super) struct Dock {
    phase: Cell<Phase>,
}

impl Dock {
    fn step(&self, event: Event) {
        let next = match (self.phase.get(), event) {
            (_, Event::Stop) => Phase::Idle,
            (Phase::Idle, Event::Toggle) => Phase::Arming,
            (Phase::Arming, Event::Toggle) => Phase::Idle,
            (Phase::Arming, Event::LaidOut) => Phase::Flying,
            (phase, _) => phase,
        };
        self.phase.set(next);
    }

    pub(super) fn cancel(&self) {
        self.step(Event::Stop);
    }
}

pub(crate) fn toggle_dock(s: &App, tx: &mut Tx) {
    s.kernel.slots.untracked(&SIDEBAR_LIVE).dock.step(Event::Toggle);
    tx.animated();
}

pub(crate) fn dock_arming(s: &App) -> bool {
    matches!(s.kernel.slots.untracked(&SIDEBAR_LIVE).dock.phase.get(), Phase::Arming)
}

/// Subscribe only to landing, never to the changing width. The header can build before
/// the aside, so both read the same projection rather than depending on build order.
pub(crate) fn docked_flight(s: &App) -> bool {
    if matches!(s.kernel.slots.untracked(&SIDEBAR_LIVE).dock.phase.get(), Phase::Idle)
        || !s.shows_sidebar()
        || s.switching_layout()
        || *s.appearance_state.reduced_motion
        || matches!(*s.gestures.sidebar_drag, Resize::Dragging(_))
    {
        return false;
    }
    let target = s.sidebar_shown_w() + GAP_ROOM;
    // On the very first toggle the key may not be in Rune's layout-read cache yet.
    // Keep the source width through that first pass, before the measured pass.
    rune::memo::layout_with("sidebar", move |r| (r[2] - target).abs() > 0.001).unwrap_or(true)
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
        lv.aside_w.set(self.aside);
        lv.space_w.set(self.space);
        lv.toggle_offset.set(self.toggle);
    }
}

pub(super) fn width(s: &App, node: El, w: f32, open: bool) -> El {
    let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
    if !docked_flight(s) {
        lv.dock.cancel();
        let width = if open { w } else { 0.0 } + GAP_ROOM;
        lv.aside_w.snap(width);
        let node = node.w(width);
        return if open && matches!(*s.gestures.sidebar_drag, Resize::Dragging(_)) {
            node.live_width(&lv.aside_w)
        } else {
            node
        };
    }

    let token = s.sidebar_flight_token();
    // Complete on the live property, not the frame that layout lands every tick.
    let node = node.live_width(lv.aside_w.smooth_with(SIDEBAR_SPRING.completion(token)).rest_within(0.01));
    let node = if token != 0 {
        node.on_anim_complete(|s: &mut App, token, _, _| s.on_sidebar_flight_settled(token))
    } else {
        node
    };
    let to = Pose::new(w, open);
    if let Phase::Arming = lv.dock.phase.get() {
        Pose::new(w, !open).snap(lv);
        return node.on_layout_tx(move |s: &mut App, _, tx: &mut Tx| {
            let lv = s.kernel.slots.untracked(&SIDEBAR_LIVE);
            if matches!(lv.dock.phase.get(), Phase::Arming) {
                lv.dock.step(Event::LaidOut);
                to.publish(lv);
                let window = s.kernel.slots.untracked(&crate::panels::SIDE).laid_w.get();
                lv.bottom_dock_w.set((window - s.sidebar_shown_w()).max(0.0));
            }
            tx.live_only();
        });
    }
    to.publish(lv);
    node
}
