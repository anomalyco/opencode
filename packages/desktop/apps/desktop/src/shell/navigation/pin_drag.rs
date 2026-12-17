//! Reordering the pinned sessions at the top of New navigation's list, by dragging a row or with Move
//! up / Move down in its menu.
//!
//! Rune-only on purpose: official New navigation has no way to reorder pins
//! (`packages/app/src/shell/navigation`). This follows official's Recent sidebar, whose pinned
//! strip reorders by drag and by `sidebar.recent.moveUp` / `moveDown`, and the mobile drawer
//! (`opencode-mobile/ios`, `DrawerPinDrag.swift`), so pins keep one order on every surface.
//!
//! A press on a pinned row lifts it after 4 pt (8 pt on touch). It follows the pointer inside the
//! section, the rows it passes step aside, and letting go writes the new order. Escape or a lost
//! gesture puts it back, and the click a drag ends with doesn't open the session.

use std::cell::RefCell;

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::{Drag, Phase, Tx};
use rustc_hash::FxHashMap;

use super::view_model::{Row, SectionKind};
use super::group_drag;
use crate::App;
use crate::tabs::pins::{self, PinRef};

const MOUSE_SLOP: f32 = 4.0;
const TOUCH_SLOP: f32 = 8.0;
/// The gap between rows in the list (`list.rs` `space_above`).
const GAP: f32 = 2.0;

pub(crate) static PIN_DRAG: Slot<PinDrag> = Slot::new();
pub(crate) static PIN_LIVE: Slot<PinLive> = Slot::new();

/// Where each pinned row last laid out, by uid, read when a drag lifts (no redraw on report).
#[derive(Default)]
pub(crate) struct PinLive {
    rects: RefCell<FxHashMap<String, [f32; 4]>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum PinDrag {
    #[default]
    Idle,
    /// Row `uid` is down and the pointer hasn't gone past the slop.
    Pressed { uid: String, touch: bool },
    /// Row `uid` follows the pointer: it started at `from` of `uids` (top and height of each in
    /// `slots`), is over slot `to`, `dy` from where it started. `external` names a manual group
    /// the row is over instead (dragging a pinned session out of Pinned and into that group).
    Lifted { uid: String, uids: Vec<String>, slots: Vec<[f32; 2]>, from: usize, to: usize, dy: f32, external: Option<String> },
    /// Let go after a drag: the press the release sends to row `uid` doesn't open it. Cleared by
    /// that press, or by `poll` on the next tick when no press arrives.
    Dropped { uid: String },
}

pub(crate) enum Event<'a> {
    Down { uid: &'a str, touch: bool },
    /// The pointer, `dx`/`dy` from the press; `rows` is the section's pinned rows now, each with
    /// its top and height; `external` is the manual group under the lifted row, if any.
    Move { dx: f32, dy: f32, rows: &'a [(String, [f32; 2])], external: Option<&'a str> },
    /// The pointer let go, or the gesture was taken away (`cancelled`, Escape included).
    Up { cancelled: bool },
    /// Row `uid`'s press.
    Press { uid: &'a str },
    /// `poll` clears an unconsumed drop on the next tick.
    Flush,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Effect {
    None,
    Redraw,
    /// The pinned rows in their new order.
    Reorder { uids: Vec<String> },
    /// The lifted pinned row was dropped on manual group `gid`.
    AssignGroup { uid: String, gid: String },
    /// Drop the press: it ends a drag.
    Swallow,
}

impl PinDrag {
    pub fn lifted(&self, uid: &str) -> bool {
        matches!(self, Self::Lifted { uid: u, .. } if u == uid)
    }

    /// How far row `uid` sits from its place: the lifted row where the pointer has it, and a row
    /// between its place and the slot it's over one row toward its place.
    pub fn offset(&self, uid: &str) -> f32 {
        let Self::Lifted { uid: lifted, uids, slots, from, to, dy, .. } = self else { return 0.0 };
        if uid == lifted {
            return *dy;
        }
        let Some(i) = uids.iter().position(|u| u == uid) else { return 0.0 };
        let step = slots[*from][1] + GAP;
        if *from < i && i <= *to {
            -step
        } else if *to <= i && i < *from {
            step
        } else {
            0.0
        }
    }

    pub fn step(&mut self, event: Event<'_>) -> Effect {
        match (std::mem::take(self), event) {
            (_, Event::Down { uid, touch }) => {
                *self = Self::Pressed { uid: uid.to_owned(), touch };
                Effect::None
            }
            (Self::Pressed { uid, touch }, Event::Move { dx, dy, rows, external }) => {
                let from = rows.iter().position(|(u, _)| *u == uid);
                let slop = if touch { TOUCH_SLOP } else { MOUSE_SLOP };
                let Some(from) = from.filter(|_| !rows.is_empty() && dx.is_finite() && dy.is_finite() && dx.hypot(dy) >= slop) else {
                    *self = Self::Pressed { uid, touch };
                    return Effect::None;
                };
                let (uids, slots) = rows.iter().cloned().unzip();
                *self = Self::Lifted { uid, uids, slots, from, to: from, dy: 0.0, external: None };
                self.step(Event::Move { dx, dy, rows, external })
            }
            (Self::Lifted { uid, uids, slots, from, external: _, .. }, Event::Move { dy, external, .. }) => {
                if let Some(gid) = external {
                    // Over a manual group: no pin reorder, follow the pointer freely so the row can
                    // leave the Pinned block, and remember where it would land.
                    *self = Self::Lifted {
                        uid,
                        uids,
                        slots,
                        from,
                        to: from,
                        dy: if dy.is_finite() { dy } else { 0.0 },
                        external: Some(gid.to_owned()),
                    };
                    return Effect::Redraw;
                }
                let (first, last, own) = (slots[0], slots[slots.len() - 1], slots[from]);
                let min_dy = first[0] - own[0];
                let max_dy = ((last[0] + last[1]) - (own[0] + own[1])).max(min_dy);
                let dy = if dy.is_finite() && min_dy.is_finite() && max_dy.is_finite() {
                    dy.clamp(min_dy, max_dy)
                } else {
                    0.0
                };
                let center = own[0] + own[1] / 2.0 + dy;
                let to = slots.iter().enumerate().filter(|&(i, s)| i != from && s[0] + s[1] / 2.0 < center).count();
                *self = Self::Lifted { uid, uids, slots, from, to, dy, external: None };
                Effect::Redraw
            }
            (Self::Lifted { uid, mut uids, from, to, external, .. }, Event::Up { cancelled }) => {
                if cancelled {
                    *self = Self::Idle;
                    return Effect::Redraw;
                }
                *self = Self::Dropped { uid: uid.clone() };
                if let Some(gid) = external {
                    return Effect::AssignGroup { uid, gid };
                }
                if from == to || uids.len() < 2 {
                    return Effect::Redraw;
                }
                let moved = uids.remove(from);
                uids.insert(to, moved);
                Effect::Reorder { uids }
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

/// The Pinned section's top-level rows, in order, as uid and pin.
fn pinned_rows(s: &App) -> Vec<(String, PinRef)> {
    let (_, view) = super::cached_view(s);
    let Some(sec) = view.sections.iter().find(|sec| sec.kind == SectionKind::Pinned) else { return Vec::new() };
    sec.rows
        .iter()
        .filter_map(|r| match r {
            Row::Session(sr) if sr.depth == 0 && sr.pinned => {
                Some((sr.uid().to_owned(), PinRef::new(sr.session.server.clone(), sr.session.id.clone())))
            }
            _ => None,
        })
        .collect()
}

fn write_order(s: &mut App, order: Vec<PinRef>) {
    pins::update(s, |d| d.reorder(&order));
}

/// Pinned session `id`'s place among the Pinned section's rows, and how many there are.
pub(crate) fn position(s: &App, server: &ServerKey, id: &str) -> Option<(usize, usize)> {
    let rows = pinned_rows(s);
    let at = rows.iter().position(|(_, r)| r.server == *server && r.session_id == id)?;
    Some((at, rows.len()))
}

/// Moves pinned session `id` one row up (`-1`) or down (`1`) (Move up / Move down).
pub(crate) fn move_by(s: &mut App, server: &ServerKey, id: &str, delta: isize) {
    let mut order: Vec<PinRef> = pinned_rows(s).into_iter().map(|(_, r)| r).collect();
    let Some(at) = order.iter().position(|r| r.server == *server && r.session_id == id) else { return };
    let Some(to) = at.checked_add_signed(delta).filter(|&to| to < order.len()) else { return };
    order.swap(at, to);
    write_order(s, order);
}

/// Records pinned row `uid`'s laid-out rect for the next lift.
pub(crate) fn note_rect(s: &App, uid: &str, rect: [f32; 4]) {
    if !rect.iter().all(|v| v.is_finite()) || matches!(s.kernel.slots.untracked(&PIN_DRAG), PinDrag::Lifted { .. }) {
        return;
    }
    let live = s.kernel.slots.untracked(&PIN_LIVE);
    let mut rects = live.rects.borrow_mut();
    if rects.get(uid) != Some(&rect) {
        rects.insert(uid.to_owned(), rect);
    }
}

/// Swallows the press that ends a drag on row `uid`.
pub(crate) fn take_press(s: &mut App, uid: &str) -> bool {
    if s.kernel.slots.untracked(&PIN_DRAG) == &PinDrag::Idle {
        return false;
    }
    s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Press { uid }) == Effect::Swallow
}

/// Clears `Dropped` on the next tick when no trailing press consumed it (for example a drag
/// released away from the row, or a cancelled gesture), so keyboard activation isn't swallowed.
pub(crate) fn poll(s: &mut App) -> bool {
    if !matches!(s.kernel.slots.untracked(&PIN_DRAG), PinDrag::Dropped { .. }) {
        return false;
    }
    s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Flush);
    true
}

/// A pinned row's `on_drag`.
pub(crate) fn on_drag(s: &mut App, uid: &str, d: &mut Drag, tx: &mut Tx) {
    if tx.button() != rune::PointerButton::Primary {
        return;
    }
    let effect = match d.phase {
        Phase::Down => {
            let mods = tx.mods();
            if mods.cmd || mods.shift {
                *s.kernel.slots.get_mut(&PIN_DRAG) = PinDrag::Idle;
                return;
            }
            let touch = session_view::style::touch_controls();
            *s.kernel.slots.get_mut(&group_drag::EXTERNAL_HOVER) = None;
            s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Down { uid, touch })
        }
        Phase::Move => {
            let state = s.kernel.slots.untracked(&PIN_DRAG).clone();
            let lifted_uid = match &state {
                PinDrag::Pressed { uid, .. } | PinDrag::Lifted { uid, .. } => Some(uid.clone()),
                _ => None,
            };
            let Some(uid) = lifted_uid else { return };
            // The row's original rect (note_rect ignores reports while lifted) tells where it is.
            let rect = s.kernel.slots.untracked(&PIN_LIVE).rects.borrow().get(&uid).copied();
            let group = rect.and_then(|r| group_drag::group_at_point(s, r, d.dy));
            *s.kernel.slots.get_mut(&group_drag::EXTERNAL_HOVER) = group.as_deref().map(|gid| group_drag::Zone::Group(gid.to_owned()));
            let rows = lift_rows(s);
            s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Move { dx: d.dx, dy: d.dy, rows: &rows, external: group.as_deref() })
        }
        Phase::Up => {
            *s.kernel.slots.get_mut(&group_drag::EXTERNAL_HOVER) = None;
            s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Up { cancelled: d.cancelled() })
        }
    };
    match effect {
        Effect::Redraw => tx.animated(),
        Effect::Reorder { uids } => {
            let mut by_uid: FxHashMap<String, PinRef> = pinned_rows(s).into_iter().collect();
            let order: Vec<PinRef> = uids.iter().filter_map(|u| by_uid.remove(u)).collect();
            tx.animated();
            write_order(s, order);
        }
        Effect::AssignGroup { uid, gid } => {
            // Out of Pinned and into the manual group: unpin first, then assign.
            if let Some((_, r)) = pinned_rows(s).into_iter().find(|(u, _)| *u == uid) {
                let key = super::groups::nav_key(&r.server, &r.session_id);
                pins::update(s, |d| d.unpin(&r));
                super::groups::drop_assign(s, &key, Some(&gid), tx);
                tx.animated();
            }
        }
        Effect::None | Effect::Swallow => {}
    }
    if matches!(s.kernel.slots.untracked(&PIN_DRAG), PinDrag::Dropped { .. }) {
        // Wake the next poll tick to flush `Dropped` after any same-frame trailing press had its
        // chance to swallow it.
        tx.wake_after(std::time::Duration::ZERO);
    }
}

/// The pinned rows with their tops and heights, from their last layout; while lifted the slots
/// the lift took are used instead, so this only reads layout before the lift.
fn lift_rows(s: &App) -> Vec<(String, [f32; 2])> {
    if matches!(s.kernel.slots.untracked(&PIN_DRAG), PinDrag::Lifted { .. }) {
        return Vec::new();
    }
    let rows = pinned_rows(s);
    let live = s.kernel.slots.untracked(&PIN_LIVE);
    let mut rects = live.rects.borrow_mut();
    rects.retain(|uid, _| rows.iter().any(|(u, _)| u == uid));
    let out: Vec<(String, [f32; 2])> = rows.into_iter().filter_map(|(uid, _)| rects.get(&uid).map(|r| (uid, [r[1], r[3]]))).collect();
    out
}
