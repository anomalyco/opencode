//! Horizontal tear-out of a sidebar row into a preview window, with hysteresis for leaving and
//! re-entering the sidebar so crossing its edge doesn't churn preview windows.

use super::*;
use crate::App;
use rune::{Drag, Phase, Tx};
use rune_kit::shell::{TabTearMove, TabTearOut};

/// Horizontal tear-out threshold out of a vertical strip (`tab_strip.rs:105`: 48 pt).
const TEAR_DX: f32 = 48.0;
/// Coming back within this horizontal distance of the press reattaches even outside the sidebar.
const REATTACH_DX: f32 = 36.0;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum State {
    /// Pressed on a row, not torn out yet.
    #[default]
    In,
    /// Preview window follows the pointer, which has not left the sidebar yet.
    Torn,
    /// Preview window still follows the pointer, which is outside the source sidebar (it may be
    /// over another window or the desktop).
    Away,
    /// Pointer returned to the source sidebar with the preview closed: the tab is back on the
    /// source list; leaving it again reopens the preview.
    Back,
    /// Escape or window blur cancelled the gesture; swallow it until the next press or release.
    Cancelled,
}

/// What happened to the pointer. `Move.dx` is absolute distance from the press and `inside`
/// already includes the leaving slack for the state it was measured in.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Event {
    Press,
    Abort,
    Move { dx: f32, inside: bool },
    Release { cancelled: bool },
}

/// What the caller does after a transition: pass the event to the list drag, follow the pointer
/// with the preview, close the preview (`tear_back`), or release the torn tab — and whether the
/// event is swallowed instead of reaching the list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Effect {
    Pass,
    Follow,
    ClosePass,
    CloseSwallow,
    Release,
    Swallow,
}

impl State {
    fn torn(self) -> bool {
        matches!(self, Self::Torn | Self::Away)
    }
}

/// The one transition function. Pure: it records the next state and returns the effects for the
/// caller to run.
fn step(state: &mut State, event: Event) -> Effect {
    match event {
        Event::Press => {
            let effect = if *state == State::In { Effect::Pass } else { Effect::ClosePass };
            *state = State::In;
            effect
        }
        Event::Abort => {
            *state = State::Cancelled;
            Effect::CloseSwallow
        }
        Event::Release { cancelled } => match *state {
            State::In | State::Back => {
                *state = State::In;
                Effect::Pass
            }
            State::Torn | State::Away => {
                *state = State::In;
                if cancelled { Effect::CloseSwallow } else { Effect::Release }
            }
            State::Cancelled => {
                *state = State::In;
                Effect::Swallow
            }
        },
        Event::Move { dx, inside } => match *state {
            State::Cancelled => Effect::Swallow,
            State::In if dx >= TEAR_DX => {
                *state = State::Torn;
                Effect::Follow
            }
            State::In => Effect::Pass,
            State::Torn if dx < REATTACH_DX => {
                *state = State::In;
                Effect::ClosePass
            }
            State::Torn if inside => Effect::Follow,
            State::Torn => {
                *state = State::Away;
                Effect::Follow
            }
            State::Away if dx < REATTACH_DX => {
                *state = State::In;
                Effect::ClosePass
            }
            State::Away if inside => {
                *state = State::Back;
                Effect::ClosePass
            }
            State::Away => Effect::Follow,
            State::Back if !inside && dx >= REATTACH_DX => {
                *state = State::Away;
                Effect::Follow
            }
            State::Back if dx < REATTACH_DX => {
                *state = State::In;
                Effect::Pass
            }
            State::Back => Effect::Pass,
        },
    }
}

/// Runs one transition and stores its result — the only write to the tear state, and only when
/// it changed, so pointer moves that stay in a state do not mutate the slot.
fn advance(s: &App, event: Event) -> Effect {
    let before = s.kernel.slots.untracked(&LIVE).tearing.get();
    let mut state = before;
    let effect = step(&mut state, event);
    if state != before {
        s.kernel.slots.untracked(&LIVE).tearing.set(state);
    }
    effect
}

pub(crate) fn torn_out(s: &App) -> bool {
    s.kernel.slots.untracked(&LIVE).tearing.get().torn()
}

/// Clears a stale horizontal tear-out (a new press or a resize): the preview closes and the state
/// returns to resting.
pub(super) fn cancel_tab_tear(s: &mut App) {
    if matches!(advance(s, Event::Press), Effect::ClosePass | Effect::CloseSwallow) {
        s.tear_back();
    }
}

/// Escape or window blur: close the preview and swallow the rest of this gesture until a new
/// press or release.
pub(super) fn abort(s: &mut App) {
    if matches!(advance(s, Event::Abort), Effect::CloseSwallow) {
        s.tear_back();
    }
}

/// Whether window point `p` is inside this window's sidebar list (`LIVE.scroll_rect` drawn rect,
/// falling back to the strip content rect) with `slack` points of hysteresis. `p` is in view
/// points; the strip rect is in window points, so the fallback is divided by the zoom.
fn in_sidebar(s: &App, p: [f32; 2], slack: f32) -> bool {
    let [x, y, w, h] = s.kernel.slots.untracked(&LIVE).scroll_rect.get();
    let [x, y, w, h] = if w > 0.0 && h > 0.0 {
        [x, y, w, h]
    } else if let Some(r) = s.window.strip {
        let zoom = s.effective_zoom();
        [r[0] / zoom, r[1] / zoom, r[2] / zoom, r[3] / zoom]
    } else {
        return false;
    };
    p[0] >= x - slack && p[0] <= x + w + slack && p[1] >= y - slack && p[1] <= y + h + slack
}

fn tear_move(s: &mut App, uid: &str, tab_index: usize, d: &Drag, tx: &mut Tx) {
    let mv = TabTearMove {
        id: uid.to_owned(),
        index: tab_index,
        torn: true,
        grab: [16.0, 14.0],
        window_point: d.window_point(),
        screen_point: d.screen_point(),
    };
    s.tear_move(mv, tx);
}

/// A tab dragged sideways out of the list tears out into its own window, as the vertical strip's.
/// Returns whether the event was swallowed instead of reaching the list drag.
pub(super) fn handle_tab_tear(s: &mut App, uid: &str, tab_index: usize, d: &Drag, tx: &mut Tx) -> bool {
    let state = s.kernel.slots.untracked(&LIVE).tearing.get();
    // A cancelled gesture swallows its remaining moves and release even where tear-out is off.
    if !s.can_tear() && state != State::Cancelled {
        return false;
    }
    // Stay inside the sidebar for 12 pt after leaving (Torn/Back) and require entering the exact
    // rect from outside (Away), so crossing the edge never churns previews.
    let event = match d.phase {
        Phase::Down => Event::Press,
        Phase::Move => {
            let slack = if matches!(state, State::Torn | State::Back) { 12.0 } else { 0.0 };
            Event::Move { dx: d.dx.abs(), inside: in_sidebar(s, d.window_point(), slack) }
        }
        Phase::Up => Event::Release { cancelled: d.cancelled() },
    };
    match advance(s, event) {
        Effect::Pass => false,
        Effect::ClosePass => {
            s.tear_back();
            false
        }
        Effect::Follow => {
            tear_move(s, uid, tab_index, d, tx);
            true
        }
        Effect::Release => {
            let out = TabTearOut {
                id: uid.to_owned(),
                index: tab_index,
                offset: [d.dx, d.dy],
                window_point: Some(d.window_point()),
                screen_point: d.screen_point(),
            };
            s.tear_release(out, tx);
            true
        }
        Effect::CloseSwallow => {
            s.tear_back();
            true
        }
        Effect::Swallow => true,
    }
}
