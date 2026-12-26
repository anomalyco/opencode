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
use rune::{Drag, El, Phase, Tx};
use rustc_hash::FxHashMap;

use super::view_model::{Row, SectionKind};
use crate::App;
use crate::tabs::pins::{self, PinItem, PinRef};

const MOUSE_SLOP: f32 = 4.0;
const TOUCH_SLOP: f32 = 8.0;
/// The gap between vertical pinned rows (`pinned_area.rs`) and list rows (`row.rs` `ROW_GAP`).
const GAP: f32 = 3.0;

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
    /// `slots`), is over slot `to`, `dy` from where it started.
    Lifted { uid: String, uids: Vec<String>, slots: Vec<[f32; 2]>, from: usize, to: usize, dy: f32 },
    /// Let go after a drag: the press the release sends to row `uid` doesn't open it. Cleared by
    /// that press, or by `poll` on the next tick when no press arrives.
    Dropped { uid: String },
}

pub(crate) enum Event<'a> {
    Down { uid: &'a str, touch: bool },
    /// The pointer, `dx`/`dy` from the press; `rows` is the section's pinned rows now, each with
    /// its top and height.
    Move { dx: f32, dy: f32, rows: &'a [(String, [f32; 2])] },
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
    /// Drop the press: it ends a drag.
    Swallow,
}

impl PinDrag {
    pub fn lifted(&self, uid: &str) -> bool {
        matches!(self, Self::Lifted { uid: u, .. } if u == uid)
    }

    /// `(offset, lifted)` for pinned session `(server, id)` without allocating a UID while idle.
    pub(crate) fn state_for(&self, server: &ServerKey, id: &str) -> (f32, bool) {
        if !matches!(self, Self::Lifted { .. }) {
            return (0.0, false);
        }
        let uid = crate::tabs::session_uid(server, id);
        (self.offset(&uid), self.lifted(&uid))
    }

    /// How far row `uid` sits from its place: the lifted row where the pointer has it, and a row
    /// between its place and the slot it's over one row toward its place.
    pub fn offset(&self, uid: &str) -> f32 {
        let Self::Lifted { uid: lifted, uids, slots, from, to, dy } = self else { return 0.0 };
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
            (Self::Pressed { uid, touch }, Event::Move { dx, dy, rows }) => {
                let from = rows.iter().position(|(u, _)| *u == uid);
                let slop = if touch { TOUCH_SLOP } else { MOUSE_SLOP };
                let Some(from) = from.filter(|_| rows.len() > 1 && dx.is_finite() && dy.is_finite() && dx.hypot(dy) >= slop) else {
                    *self = Self::Pressed { uid, touch };
                    return Effect::None;
                };
                let (uids, slots) = rows.iter().cloned().unzip();
                *self = Self::Lifted { uid, uids, slots, from, to: from, dy: 0.0 };
                self.step(Event::Move { dx, dy, rows })
            }
            (Self::Lifted { uid, uids, slots, from, .. }, Event::Move { dy, .. }) => {
                let (first, last, own) = (slots[0], slots[slots.len() - 1], slots[from]);
                let min_dy = f64::from(first[0]) - f64::from(own[0]);
                let max_dy = ((f64::from(last[0]) + f64::from(last[1])) - (f64::from(own[0]) + f64::from(own[1]))).max(min_dy);
                let clamped = if dy.is_finite() && min_dy.is_finite() && max_dy.is_finite() {
                    f64::from(dy).clamp(min_dy, max_dy)
                } else {
                    0.0
                };
                let to = if clamped == 0.0 {
                    from
                } else if clamped < 0.0 && clamped <= min_dy {
                    0
                } else if clamped > 0.0 && clamped >= max_dy {
                    slots.len() - 1
                } else {
                    let center = f64::from(own[0]) + f64::from(own[1]) / 2.0 + clamped;
                    slots
                        .iter()
                        .enumerate()
                        .filter(|&(i, s)| {
                            let mid = f64::from(s[0]) + f64::from(s[1]) / 2.0;
                            (i < from && mid < center) || (i > from && mid <= center)
                        })
                        .count()
                };
                *self = Self::Lifted { uid, uids, slots, from, to, dy: clamped as f32 };
                Effect::Redraw
            }
            (Self::Lifted { uid, mut uids, from, to, .. }, Event::Up { cancelled }) => {
                if cancelled {
                    *self = Self::Idle;
                    return Effect::Redraw;
                }
                *self = Self::Dropped { uid };
                if from == to {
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

/// The contiguous sibling pinned rows in vertical `pinned_area` containing the pin matched by
/// `target`: either a contiguous run of visible loose sessions (so dragging never slides a row
/// through a pin group header) or the visible sessions of one pin group.
fn area_rows_for(s: &App, target: impl Fn(&PinRef) -> bool) -> Vec<(String, PinRef)> {
    let mut run: Vec<PinRef> = Vec::new();
    let mut in_run = false;
    for item in pins::visible_items(s) {
        match item {
            PinItem::Session(r) => {
                if !in_run && target(&r) {
                    in_run = true;
                }
                run.push(r);
            }
            PinItem::Group(g) => {
                if in_run {
                    break;
                }
                run.clear();
                let visible: Vec<PinRef> = pins::visible_in_group(s, &g).into_iter().cloned().collect();
                if visible.iter().any(&target) {
                    return visible.into_iter().map(|r| (r.uid(), r)).collect();
                }
            }
        }
    }
    if in_run { run.into_iter().map(|r| (r.uid(), r)).collect() } else { Vec::new() }
}

fn write_order(s: &mut App, order: Vec<PinRef>) {
    pins::update(s, |d| d.reorder(&order));
}

fn position_in(rows: &[(String, PinRef)], server: &ServerKey, id: &str) -> Option<(usize, usize)> {
    let at = rows.iter().position(|(_, r)| r.server == *server && r.session_id == id)?;
    Some((at, rows.len()))
}

fn move_in(s: &mut App, mut order: Vec<PinRef>, server: &ServerKey, id: &str, delta: isize) {
    let Some(at) = order.iter().position(|r| r.server == *server && r.session_id == id) else { return };
    let Some(to) = at.checked_add_signed(delta).filter(|&to| to < order.len()) else { return };
    order.swap(at, to);
    write_order(s, order);
}

/// Pinned session `id`'s place among the Pinned section's rows, and how many there are.
pub(crate) fn position(s: &App, server: &ServerKey, id: &str) -> Option<(usize, usize)> {
    position_in(&pinned_rows(s), server, id)
}

/// Pinned session `id`'s place among its contiguous vertical sibling rows in `pinned_area`.
pub(crate) fn position_in_area(s: &App, server: &ServerKey, id: &str) -> Option<(usize, usize)> {
    position_in(&area_rows_for(s, |r| r.server == *server && r.session_id == id), server, id)
}

/// Moves pinned session `id` one row up (`-1`) or down (`1`) (Move up / Move down).
pub(crate) fn move_by(s: &mut App, server: &ServerKey, id: &str, delta: isize) {
    let order: Vec<PinRef> = pinned_rows(s).into_iter().map(|(_, r)| r).collect();
    move_in(s, order, server, id, delta);
}

/// Moves pinned session `id` one row up (`-1`) or down (`1`) among its `pinned_area` siblings.
pub(crate) fn move_in_area(s: &mut App, server: &ServerKey, id: &str, delta: isize) {
    let order: Vec<PinRef> = area_rows_for(s, |r| r.server == *server && r.session_id == id).into_iter().map(|(_, r)| r).collect();
    move_in(s, order, server, id, delta);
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

/// Whether a pinned row was just let go after a drag, this frame or the last.
pub(crate) fn dropped(s: &App) -> bool {
    matches!(s.kernel.slots.untracked(&PIN_DRAG), PinDrag::Dropped { .. })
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

/// Wires vertical drag-to-reorder onto a pinned row in `pinned_area`, matching `row.rs`.
pub(crate) fn attach_area(row_el: El, pin: &PinRef, title: &str, offset: f32, lifted: bool) -> El {
    let (uid, server, id) = (pin.uid(), pin.server.clone(), pin.session_id.clone());
    let title = crate::tabs::tab_title(title).to_string();
    let rect_uid = uid.clone();
    let row_el = row_el
        .on_layout_tx(move |s: &mut App, rect: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            note_rect(s, &rect_uid, rect);
        })
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            // Dropping on the chat splits it, so the reorder is called off.
            if crate::view::splits::drop::on_drag(s, &server, &id, &title, &uid, d, tx) && d.phase == Phase::Up {
                d.cancelled = true;
            }
            on_drag_in_area(s, &uid, d, tx)
        })
        .offset(0.0, offset);
    if lifted {
        row_el.raise().offset_motion(rune::Anim::INSTANT)
    } else {
        row_el.offset_motion(crate::view::sidebar::row_motion::GLIDE)
    }
}

/// A pinned row's `on_drag`.
pub(crate) fn on_drag(s: &mut App, uid: &str, d: &mut Drag, tx: &mut Tx) {
    handle_drag(s, uid, d, tx, pinned_rows, |_, rows| rows.iter().map(|(u, _)| u.clone()).collect());
}

fn on_drag_in_area(s: &mut App, uid: &str, d: &mut Drag, tx: &mut Tx) {
    let rows = |s: &App| area_rows_for(s, |r| crate::tabs::session_uid_eq(&r.server, &r.session_id, uid));
    handle_drag(s, uid, d, tx, rows, |s, _| pins::visible_uids(s));
}

fn handle_drag(
    s: &mut App,
    uid: &str,
    d: &mut Drag,
    tx: &mut Tx,
    get_rows: impl Fn(&App) -> Vec<(String, PinRef)>,
    keep_uids: impl FnOnce(&App, &[(String, PinRef)]) -> Vec<String>,
) {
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
            s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Down { uid, touch })
        }
        Phase::Move => {
            let rows = match s.kernel.slots.untracked(&PIN_DRAG) {
                PinDrag::Idle | PinDrag::Dropped { .. } => return,
                PinDrag::Pressed { .. } => {
                    let peer_rows = get_rows(s);
                    let keep = keep_uids(s, &peer_rows);
                    lift_rows_from(s, peer_rows, &keep)
                }
                PinDrag::Lifted { .. } => Vec::new(),
            };
            s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Move { dx: d.dx, dy: d.dy, rows: &rows })
        }
        Phase::Up => s.kernel.slots.get_mut(&PIN_DRAG).step(Event::Up { cancelled: d.cancelled() }),
    };
    match effect {
        Effect::Redraw => tx.animated(),
        Effect::Reorder { uids } => {
            let mut by_uid: FxHashMap<String, PinRef> = get_rows(s).into_iter().collect();
            let order: Vec<PinRef> = uids.iter().filter_map(|u| by_uid.remove(u)).collect();
            tx.animated();
            write_order(s, order);
        }
        Effect::None | Effect::Swallow => {}
    }
    if matches!(s.kernel.slots.untracked(&PIN_DRAG), PinDrag::Dropped { .. }) {
        // Wake the next poll tick to flush `Dropped` after any same-frame trailing press had its
        // chance to swallow it.
        tx.wake_after(std::time::Duration::ZERO);
    }
}

/// The pinned rows with their tops and heights, from their last layout; retains cached rects for
/// `keep` so dragging inside one group or run does not evict another group's rects.
fn lift_rows_from(s: &App, rows: Vec<(String, PinRef)>, keep: &[String]) -> Vec<(String, [f32; 2])> {
    let live = s.kernel.slots.untracked(&PIN_LIVE);
    let mut rects = live.rects.borrow_mut();
    rects.retain(|uid, _| keep.iter().any(|u| u == uid));
    rows.into_iter().filter_map(|(uid, _)| rects.get(&uid).map(|r| (uid, [r[1], r[3]]))).collect()
}
