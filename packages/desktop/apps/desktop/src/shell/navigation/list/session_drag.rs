//! Dragging a session row in New navigation's Recent sidebar onto one of the sidebar's own
//! sections (folders): a press lifts the row after 4 pt (8 pt on touch), the row follows the
//! pointer, and the section header under the pointer lights up. Letting go moves the session into
//! that section (`tabs::sections::sessions::add`); Escape or a lost gesture puts it back, and the
//! click a drag ends with doesn't open the session.

use std::cell::RefCell;

use opencode_kernel::{KernelBuilder, Slot};
use rune::{Drag, El, Phase, Tx};
use rustc_hash::FxHashMap;

use super::super::cached_view;
use super::super::view_model::SectionHeading;
use crate::App;
use crate::view::sidebar::row_motion::GLIDE;

const MOUSE_SLOP: f32 = 4.0;
const TOUCH_SLOP: f32 = 8.0;
/// How far past a section's block a pointer still counts as over it.
const HIT_PAD: f32 = 4.0;

pub(crate) static SESSION_DRAG: Slot<SessionDrag> = Slot::new();
pub(crate) static SESSION_LIVE: Slot<SessionLive> = Slot::new();

/// Where each user section's block last laid out, by section id, read while a drag moves (no
/// redraw on report). User sections stay mounted even while the list band-culls rows, so every
/// folder keeps a current window-point rect through scrolling.
#[derive(Default)]
pub(crate) struct SessionLive {
    rects: RefCell<FxHashMap<String, [f32; 4]>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum SessionDrag {
    #[default]
    Idle,
    /// Row `uid` is down and the pointer hasn't gone past the slop.
    Pressed { uid: String, touch: bool },
    /// Row `uid` follows the pointer `dx`/`dy` from where it started, over user section `target`.
    Lifted { uid: String, dx: f32, dy: f32, target: Option<String> },
    /// Let go after a drag: the press the release sends to row `uid` doesn't open it. Cleared by
    /// that press, or by `poll` on the next tick when no press arrives.
    Dropped { uid: String },
}

pub(crate) enum Event<'a> {
    Down { uid: &'a str, touch: bool },
    /// The pointer, `dx`/`dy` from the press, over user section `target` if any.
    Move { dx: f32, dy: f32, target: Option<&'a str> },
    /// The pointer let go, or the gesture was taken away (`cancelled`, Escape included).
    Up { cancelled: bool, target: Option<&'a str> },
    /// Row `uid`'s press.
    Press { uid: &'a str },
    /// `poll` clears an unconsumed drop on the next tick.
    Flush,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Effect {
    None,
    Redraw,
    /// Move session `uid` into user section `section`.
    Move { uid: String, section: String },
    /// Drop the press: it ends a drag.
    Swallow,
}

impl SessionDrag {
    /// The user section currently under the dragged row, if any.
    pub(crate) fn target(&self) -> Option<&str> {
        match self {
            Self::Lifted { target: Some(id), .. } => Some(id),
            _ => None,
        }
    }

    /// `(dx, dy)` for lifted row `uid`.
    pub(crate) fn offset(&self, uid: &str) -> Option<(f32, f32)> {
        match self {
            Self::Lifted { uid: lifted, dx, dy, .. } if lifted == uid => Some((*dx, *dy)),
            _ => None,
        }
    }

    pub fn step(&mut self, event: Event<'_>) -> Effect {
        match (std::mem::take(self), event) {
            (_, Event::Down { uid, touch }) => {
                *self = Self::Pressed { uid: uid.to_owned(), touch };
                Effect::None
            }
            (Self::Pressed { uid, touch }, Event::Move { dx, dy, target }) => {
                let slop = if touch { TOUCH_SLOP } else { MOUSE_SLOP };
                if !dx.is_finite() || !dy.is_finite() || dx.hypot(dy) < slop {
                    *self = Self::Pressed { uid, touch };
                    return Effect::None;
                }
                *self = Self::Lifted { uid, dx, dy, target: target.map(str::to_owned) };
                Effect::Redraw
            }
            (Self::Lifted { uid, dx: old_dx, dy: old_dy, target: old_target }, Event::Move { dx, dy, target }) => {
                if !dx.is_finite() || !dy.is_finite() {
                    *self = Self::Lifted { uid, dx: old_dx, dy: old_dy, target: old_target };
                    return Effect::None;
                }
                let target = target.map(str::to_owned);
                let redraw = dx != old_dx || dy != old_dy || target != old_target;
                *self = Self::Lifted { uid, dx, dy, target };
                if redraw { Effect::Redraw } else { Effect::None }
            }
            (Self::Lifted { uid, .. }, Event::Up { cancelled, target }) => {
                if cancelled {
                    *self = Self::Idle;
                    return Effect::Redraw;
                }
                let section = target.map(str::to_owned);
                *self = Self::Dropped { uid: uid.clone() };
                match section {
                    Some(section) => Effect::Move { uid, section },
                    None => Effect::Redraw,
                }
            }
            (Self::Pressed { .. }, Event::Up { .. }) => Effect::None,
            (Self::Dropped { uid }, Event::Press { uid: pressed }) => {
                if uid == pressed { Effect::Swallow } else { Effect::None }
            }
            (Self::Dropped { .. }, Event::Flush) => Effect::None,
            (state, _) => {
                *self = state;
                Effect::None
            }
        }
    }
}

pub(crate) fn register(builder: &mut KernelBuilder<App>) {
    builder.register_slot(&SESSION_DRAG);
    builder.register_slot(&SESSION_LIVE);
}

/// The user section under `point` (window points), other than the section `uid` already belongs
/// to (or none, for a session outside the user sections).
fn target_at(s: &App, uid: &str, point: [f32; 2]) -> Option<String> {
    if !point.iter().all(|v| v.is_finite()) {
        return None;
    }
    let (_, view) = cached_view(s);
    let current = crate::tabs::sections::state(s).doc.section_of(uid).map(|sec| sec.id.clone());
    let live = s.kernel.slots.untracked(&SESSION_LIVE);
    let rects = live.rects.borrow();
    for sec in &view.sections {
        let Some(SectionHeading::User { id, .. }) = &sec.heading else { continue };
        if Some(id.as_str()) == current.as_deref() {
            continue;
        }
        let Some(r) = rects.get(id) else { continue };
        if !r.iter().all(|v| v.is_finite()) || r[2] <= 0.0 || r[3] <= 0.0 {
            continue;
        }
        if point[0] >= r[0] - HIT_PAD
            && point[0] <= r[0] + r[2] + HIT_PAD
            && point[1] >= r[1] - HIT_PAD
            && point[1] <= r[1] + r[3] + HIT_PAD
        {
            return Some(id.clone());
        }
    }
    None
}

fn note_rect(s: &App, id: &str, rect: [f32; 4]) {
    if !rect.iter().all(|v| v.is_finite()) {
        return;
    }
    let live = s.kernel.slots.untracked(&SESSION_LIVE);
    let mut rects = live.rects.borrow_mut();
    if rects.get(id) != Some(&rect) {
        rects.insert(id.to_owned(), rect);
    }
}

/// Swallows the press that ends a drag on row `uid`.
pub(crate) fn take_press(s: &mut App, uid: &str) -> bool {
    if s.kernel.slots.untracked(&SESSION_DRAG) == &SessionDrag::Idle {
        return false;
    }
    s.kernel.slots.get_mut(&SESSION_DRAG).step(Event::Press { uid }) == Effect::Swallow
}

/// Clears `Dropped` on the next tick when no trailing press consumed it, and drops a lingering
/// drag when the Sessions sidebar is no longer showing.
pub(crate) fn poll(s: &mut App) -> bool {
    if matches!(s.kernel.slots.untracked(&SESSION_DRAG), SessionDrag::Dropped { .. }) {
        s.kernel.slots.get_mut(&SESSION_DRAG).step(Event::Flush);
        return true;
    }
    let stale = matches!(s.kernel.slots.untracked(&SESSION_DRAG), SessionDrag::Pressed { .. } | SessionDrag::Lifted { .. })
        && (s.nav_surface() != crate::tabs::actions::NavSurface::Sessions || !(*s.sidebar_open || s.peek_state().shown()));
    if stale {
        *s.kernel.slots.get_mut(&SESSION_DRAG) = SessionDrag::Idle;
        return true;
    }
    false
}

/// Row `uid` dragged toward a folder: follows the pointer in both axes, raised while lifted.
pub(crate) fn attach(row_el: El, uid: &str, dx: f32, dy: f32, lifted: bool) -> El {
    let drag_uid = uid.to_owned();
    let row_el = row_el
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| on_drag(s, &drag_uid, d, tx))
        .offset(dx, dy);
    if lifted {
        row_el.raise().offset_motion(rune::Anim::INSTANT)
    } else {
        row_el.offset_motion(GLIDE)
    }
}

/// A user section's block: reports where it lays out so a dragged row can find its folder.
pub(crate) fn block(block: El, id: &str) -> El {
    let rect_id = id.to_owned();
    block.on_layout_tx(move |s: &mut App, rect: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        note_rect(s, &rect_id, rect);
    })
}

/// A session row's `on_drag`.
fn on_drag(s: &mut App, uid: &str, d: &mut Drag, tx: &mut Tx) {
    if tx.button() != rune::PointerButton::Primary {
        return;
    }
    let effect = match d.phase {
        Phase::Down => {
            let mods = tx.mods();
            if mods.cmd || mods.shift {
                *s.kernel.slots.get_mut(&SESSION_DRAG) = SessionDrag::Idle;
                return;
            }
            let touch = session_view::style::touch_controls();
            s.kernel.slots.get_mut(&SESSION_DRAG).step(Event::Down { uid, touch })
        }
        Phase::Move => {
            if matches!(s.kernel.slots.untracked(&SESSION_DRAG), SessionDrag::Idle | SessionDrag::Dropped { .. }) {
                return;
            }
            let target = target_at(s, uid, d.window_point());
            s.kernel.slots.get_mut(&SESSION_DRAG).step(Event::Move { dx: d.dx, dy: d.dy, target: target.as_deref() })
        }
        Phase::Up => {
            if matches!(s.kernel.slots.untracked(&SESSION_DRAG), SessionDrag::Idle | SessionDrag::Dropped { .. }) {
                return;
            }
            let cancelled = d.cancelled();
            let target = if cancelled { None } else { target_at(s, uid, d.window_point()) };
            s.kernel.slots.get_mut(&SESSION_DRAG).step(Event::Up { cancelled, target: target.as_deref() })
        }
    };
    match effect {
        Effect::Redraw => tx.animated(),
        Effect::Move { uid, section } => {
            tx.animated();
            crate::tabs::sections::sessions::add(s, &uid, &section);
        }
        Effect::None | Effect::Swallow => {}
    }
    if matches!(s.kernel.slots.untracked(&SESSION_DRAG), SessionDrag::Dropped { .. }) {
        // Wake the next poll tick to flush `Dropped` after any same-frame trailing press had its
        // chance to swallow it.
        tx.wake_after(std::time::Duration::ZERO);
    }
}
