//! Tracks Full-panel (`Closed`/`Split` <-> `Expanded`) slide flights so the chat card holds a
//! fixed width while sliding into or out of `main-content`, keeping `header-side-slot` and the
//! floating composer anchored until `side_region` settles.

use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use opencode_kernel::{AppEnv, KernelBuilder, Slot};

use super::{SIDE, state, width};
use crate::App;

#[derive(Clone, Copy, Default)]
enum MainFocusFlight {
    #[default]
    Idle,
    Entering { hold_w: f32, sid: u64, from_closed: bool },
    Focused,
    Leaving { hold_w: f32, sid: u64 },
}

static MAIN_FOCUS_FLIGHT: Slot<Cell<MainFocusFlight>> = Slot::new();

pub(super) fn register_slot(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&MAIN_FOCUS_FLIGHT);
}

fn current(s: &App) -> MainFocusFlight {
    s.kernel.slots.try_untracked(&MAIN_FOCUS_FLIGHT).map_or(MainFocusFlight::Idle, Cell::get)
}

fn valid_hold_w(w: f32) -> Option<f32> {
    (w.is_finite() && w > 200.0).then_some(w)
}

/// Whether `header-side-slot` stays at 36 pt because the chat card is sliding out from `Closed`.
pub(crate) fn hold_header_side_slot(s: &App) -> bool {
    matches!(current(s), MainFocusFlight::Entering { from_closed: true, .. })
}

/// Resting chat-panel width while the chat card is sliding back in from `Expanded`.
pub(crate) fn leaving_panel_w(s: &App) -> Option<f32> {
    match current(s) {
        MainFocusFlight::Leaving { hold_w, .. } => valid_hold_w(hold_w),
        _ => None,
    }
}

/// Steps Full-panel flight state before `side_region` consumes `pane_flight`;
/// returns `(mount_main, hold_panel_w)`.
pub(crate) fn main_focus_view(
    s: &App,
    win_w: f32,
    sidebar_dragging: bool,
    focused: bool,
    inset_x: f32,
) -> (bool, Option<f32>) {
    use MainFocusFlight::{Entering, Focused, Idle, Leaving};
    let slot = s.kernel.slots.try_untracked(&MAIN_FOCUS_FLIGHT);
    let rest = if focused { Focused } else { Idle };
    let prev = slot.map_or(Idle, Cell::get);
    if matches!((prev, focused), (Idle, false) | (Focused, true)) {
        return (!focused, None);
    }
    let side = s.kernel.slots.untracked(&SIDE);
    let laid_w = if win_w > 0.0 { win_w } else { side.laid_w.get() };
    let owed = side.pane_flight.get() == state::flight::PaneFlight::Owed;
    let flying = side.is_side_flying();
    let active = (flying || owed)
        && laid_w > 0.0
        && s.active_session_id().is_some()
        // The flight slides one chat card and centers its composer. Split panes switch at once.
        && !crate::view::splits::shown(s)
        && !s.narrow()
        && !s.settings_open()
        && !side.chat_resize.dragging()
        && !sidebar_dragging
        && !opencode_ui::style::settled_software()
        && !AppEnv::reduced_motion(s);
    let next = if !active {
        rest
    } else {
        let cur = side.live_size.side_slot_w.get();
        let side_w = width::side_width(s, laid_w);
        let mut h = DefaultHasher::new();
        s.active_session_id().hash(&mut h);
        let sid = h.finish();
        let target = if !s.side_open() || side_w <= 0.0 { 0.0 } else { width::side_slot_width(side_w) };
        let moves = (target - cur).abs() > 0.5;
        let dest = |t: f32| (laid_w - t - inset_x * 2.0).max(0.0);
        let leaving_w = || dest(s.sidebar_shown_w() + target);
        let from_closed = cur <= 0.5;
        match (prev, focused) {
            (Idle, true) if owed && moves => {
                let layout_w = |key: &str| {
                    rune::memo::layout_with(key, |r| r[2]).filter(|w| w.is_finite() && *w > 0.0)
                };
                let hold_w = layout_w("panel-frame")
                    .or_else(|| layout_w("panel"))
                    .unwrap_or_else(|| {
                        let prev_sb = if crate::view::sidebar::docked_flight(s) {
                            crate::view::sidebar::effective_w(s)
                        } else {
                            s.sidebar_shown_w()
                        };
                        dest(prev_sb + cur)
                    });
                Entering { hold_w, sid, from_closed }
            }
            (Entering { hold_w, sid: ps, from_closed }, true) if flying && ps == sid => {
                Entering { hold_w, sid, from_closed }
            }
            (Entering { sid: ps, .. }, false) if ps == sid && (!owed || moves) => {
                Leaving { hold_w: leaving_w(), sid }
            }
            (Focused, false) if owed && moves => Leaving { hold_w: leaving_w(), sid },
            (Leaving { hold_w, sid: ps }, false) if flying && ps == sid => {
                let hold_w = if owed || crate::view::sidebar::docked_flight(s) { leaving_w() } else { hold_w };
                Leaving { hold_w, sid }
            }
            (Leaving { hold_w, sid: ps }, true) if ps == sid && (!owed || moves) => {
                Entering { hold_w, sid, from_closed }
            }
            _ => rest,
        }
    };
    if let Some(cell) = slot {
        cell.set(next);
    }
    match next {
        Idle => (true, None),
        Focused => (false, None),
        Entering { hold_w, .. } | Leaving { hold_w, .. } => (true, valid_hold_w(hold_w)),
    }
}
