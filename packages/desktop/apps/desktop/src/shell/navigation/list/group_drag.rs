//! Reordering Group by Project's groups in the Recent sidebar by dragging a group's header.
//!
//! The groups start in alphabetical order and keep their places as sessions update; a dragged
//! order is Manual's Group by Project's (`tabs::sections` `group_order`, saved beside its folds),
//! so the groups list alike in both sorts. A project not in it yet goes after the dragged ones,
//! by name.
//!
//! A project leading the list because a session in it needs the person (`SectionHeading::Project`
//! `leads`) is out of that order while it does: it doesn't drag, the others drag below it, and it
//! keeps its place among them for when it returns. A drag goes by the projects that led as it
//! lifted, whichever lead when it drops.
//!
//! Follows the pinned rows' drag (`pin_drag.rs`): a press on a project's header lifts its group,
//! header and rows together, after 4 pt (8 pt on touch). It follows the pointer among the groups,
//! the groups it passes step aside, and letting go writes the new order. Escape or a lost gesture
//! puts it back, and the click a drag ends with doesn't fold the group.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use opencode_kernel::{KernelBuilder, Slot};
use rune::{Drag, El, Live, Phase, ScrollPos, Tx};
use rustc_hash::FxHashMap;

use super::super::view_model::{NO_PROJECT, Section, SectionHeading};
use crate::App;
use crate::view::sidebar::row_motion::GLIDE;

const MOUSE_SLOP: f32 = 4.0;
const TOUCH_SLOP: f32 = 8.0;
/// The space above each section's block (`list.rs` `above`).
const GAP: f32 = crate::view::sidebar::section_head::GROUP_GAP;

pub(crate) static GROUP_DRAG: Slot<GroupDrag> = Slot::new();
pub(crate) static GROUP_LIVE: Slot<GroupLive> = Slot::new();

/// Where each group's block last laid out, by section id, plus the scroll viewport's rect and
/// offset for mid-drag scrolling and edge auto-scroll (no redraw on report while idle).
pub(crate) struct GroupLive {
    rects: RefCell<FxHashMap<String, [f32; 4]>>,
    /// Whether `list::view` is currently band-culling sections. While set, offscreen groups omit
    /// `on_layout_tx` reports and previously visited ones would retain stale window-Y rects after
    /// scrolling, so `lift_groups` reads complete list-local spans from `list::project_group_spans`.
    banded: Cell<bool>,
    scroll_rect: Live<[f32; 4]>,
    scroll_pos: Cell<ScrollPos>,
    /// Last `tx.clock()` timestamp when `auto_scroll` stepped, keeping velocity uniform at 60/120 Hz.
    last_auto_scroll_at: Cell<Option<f64>>,
}

impl Default for GroupLive {
    fn default() -> Self {
        Self {
            rects: RefCell::new(FxHashMap::default()),
            banded: Cell::new(false),
            scroll_rect: Live::new([0.0; 4]),
            scroll_pos: Cell::new(ScrollPos::default()),
            last_auto_scroll_at: Cell::new(None),
        }
    }
}

/// Records whether `list::view` is band-culling sections, clearing cached window-Y rects when
/// entering banded mode so stale scrolled-off coordinates cannot leak into a later unbanded lift.
pub(super) fn set_banded(s: &App, banded: bool) {
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    let was_banded = live.banded.replace(banded);
    if banded && !was_banded {
        live.rects.borrow_mut().clear();
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum GroupDrag {
    #[default]
    Idle,
    /// Group `id`'s header is down and the pointer hasn't gone past the slop.
    Pressed { id: String, touch: bool, start_scroll: f32 },
    /// Group `id` follows the pointer: it started at `from` of `ids` (top and height of each in
    /// `slots`) with the list at `start_scroll`, is over slot `to`, `dy` from where it started
    /// (`pointer_dy` plus the scroll delta, clamped to the groups' span). `leading` are the
    /// groups that led the list then, out of `ids`: each with its place among them all, lowest first.
    Lifted {
        id: String,
        ids: Vec<String>,
        leading: Vec<(usize, String)>,
        slots: Vec<[f32; 2]>,
        from: usize,
        to: usize,
        start_scroll: f32,
        pointer_dy: f32,
        dy: f32,
    },
    /// Let go after a drag: the press the release sends to group `id`'s header doesn't fold it.
    /// Cleared by that press, or by `poll` on the next tick when no press arrives.
    Dropped { id: String },
}

pub(crate) enum Event<'a> {
    Down { id: &'a str, touch: bool, start_scroll: f32 },
    /// The pointer, `dx`/`dy` from the press, with the list's vertical scroll offset; `groups` is
    /// the list's groups that drag now, each with its block's top and height, and `leading` the
    /// ones that lead it, each with its place among them all, lowest first.
    Move { dx: f32, dy: f32, scroll_y: f32, groups: &'a [(String, [f32; 2])], leading: &'a [(usize, String)] },
    /// The list scrolled to `scroll_y` while the pointer stayed put.
    Scroll { scroll_y: f32 },
    /// The pointer let go, or the gesture was taken away (`cancelled`, Escape included).
    Up { cancelled: bool },
    /// Group `id`'s header press.
    Press { id: &'a str },
    /// `poll` clears an unconsumed drop on the next tick.
    Flush,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Effect {
    None,
    Redraw,
    /// The groups in their new order, the ones that led the list back at their places.
    Reorder { ids: Vec<String> },
    /// Drop the press: it ends a drag.
    Swallow,
}

impl GroupDrag {
    pub fn lifted(&self, id: &str) -> bool {
        matches!(self, Self::Lifted { id: lifted, .. } if lifted == id)
    }

    /// How far group `id` sits from its place: the lifted group where the pointer has it, and a
    /// group between its place and the slot it's over one block toward its place.
    pub fn offset(&self, id: &str) -> f32 {
        let Self::Lifted { id: lifted, ids, slots, from, to, dy, .. } = self else { return 0.0 };
        if id == lifted {
            return *dy;
        }
        let Some(i) = ids.iter().position(|g| g == id) else { return 0.0 };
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
            (_, Event::Down { id, touch, start_scroll }) => {
                let start_scroll = if start_scroll.is_finite() { start_scroll } else { 0.0 };
                *self = Self::Pressed { id: id.to_owned(), touch, start_scroll };
                Effect::None
            }
            (Self::Pressed { id, touch, start_scroll }, Event::Move { dx, dy, scroll_y, groups, leading }) => {
                let from = groups.iter().position(|(g, _)| *g == id);
                let slop = if touch { TOUCH_SLOP } else { MOUSE_SLOP };
                let Some(from) = from.filter(|_| groups.len() > 1 && dx.is_finite() && dy.is_finite() && dx.hypot(dy) >= slop) else {
                    *self = Self::Pressed { id, touch, start_scroll };
                    return Effect::None;
                };
                let (ids, slots) = groups.iter().cloned().unzip();
                *self = Self::Lifted { id, ids, leading: leading.to_vec(), slots, from, to: from, start_scroll, pointer_dy: dy, dy: 0.0 };
                self.step(Event::Move { dx, dy, scroll_y, groups, leading })
            }
            (Self::Lifted { id, ids, leading, slots, from, start_scroll, .. }, Event::Move { dy: pointer_dy, scroll_y, .. }) => {
                let scroll_delta = if scroll_y.is_finite() { scroll_y - start_scroll } else { 0.0 };
                let (to, dy) = place(&slots, from, pointer_dy + scroll_delta);
                *self = Self::Lifted { id, ids, leading, slots, from, to, start_scroll, pointer_dy, dy };
                Effect::Redraw
            }
            (Self::Lifted { id, ids, leading, slots, from, to: prev_to, start_scroll, pointer_dy, dy: prev_dy }, Event::Scroll { scroll_y }) => {
                let scroll_delta = if scroll_y.is_finite() { scroll_y - start_scroll } else { 0.0 };
                let (to, dy) = place(&slots, from, pointer_dy + scroll_delta);
                *self = Self::Lifted { id, ids, leading, slots, from, to, start_scroll, pointer_dy, dy };
                if to != prev_to || (dy - prev_dy).abs() > f32::EPSILON { Effect::Redraw } else { Effect::None }
            }
            (Self::Lifted { id, mut ids, leading, from, to, .. }, Event::Up { cancelled }) => {
                if cancelled {
                    *self = Self::Idle;
                    return Effect::Redraw;
                }
                *self = Self::Dropped { id };
                if from == to {
                    return Effect::Redraw;
                }
                let moved = ids.remove(from);
                ids.insert(to, moved);
                for (at, id) in leading {
                    ids.insert(at.min(ids.len()), id);
                }
                Effect::Reorder { ids }
            }
            (Self::Pressed { .. }, Event::Up { .. }) => Effect::None,
            (Self::Dropped { id }, Event::Press { id: pressed }) => {
                if id == pressed { Effect::Swallow } else { Effect::None }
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
    builder.register_slot(&GROUP_DRAG);
    builder.register_slot(&GROUP_LIVE);
}

/// Whether `sec` is a project group in its dragged place: one leading the list isn't.
pub(super) fn drags(sec: &Section) -> bool {
    matches!(sec.heading, Some(SectionHeading::Project { leads: None, .. }))
}

/// The list's project groups that drag, in order, by section id.
fn group_ids(s: &App) -> Vec<String> {
    let (_, view) = super::super::cached_view(s);
    view.sections.iter().filter(|sec| drags(sec)).map(|sec| sec.id.clone()).collect()
}

/// The list's project groups that lead it, each with the place it has among them all, lowest
/// first: a drop puts them back in that order, so each lands where it was.
fn leading_groups(s: &App) -> Vec<(usize, String)> {
    let (_, view) = super::super::cached_view(s);
    let mut leading: Vec<(usize, String)> = view
        .sections
        .iter()
        .filter_map(|sec| match sec.heading {
            Some(SectionHeading::Project { leads: Some(at), .. }) => Some((at, sec.id.clone())),
            _ => None,
        })
        .collect();
    leading.sort_unstable();
    leading
}

/// Saves `ids`' order as Manual's, whose no-project group is `GROUP` alone.
fn write_order(s: &mut App, ids: &[String]) {
    use crate::tabs::sections::model::GROUP;
    let order: Vec<String> = ids.iter().map(|id| if id == NO_PROJECT { GROUP.to_owned() } else { id.clone() }).collect();
    crate::tabs::sections::order_groups(s, &order);
}

/// Records group `id`'s laid-out block for the next lift.
fn note_rect(s: &App, id: &str, rect: [f32; 4]) {
    if !rect.iter().all(|v| v.is_finite()) || matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Lifted { .. }) {
        return;
    }
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    if live.banded.get() {
        return;
    }
    let mut rects = live.rects.borrow_mut();
    if rects.get(id) != Some(&rect) {
        rects.insert(id.to_owned(), rect);
    }
}

/// Swallows the press that ends a drag on group `id`'s header.
pub(crate) fn take_press(s: &mut App, id: &str) -> bool {
    if s.kernel.slots.untracked(&GROUP_DRAG) == &GroupDrag::Idle {
        return false;
    }
    s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Press { id }) == Effect::Swallow
}

/// Clears `Dropped` on the next tick when no trailing press consumed it, so keyboard activation
/// isn't swallowed.
pub(crate) fn poll(s: &mut App) -> bool {
    if !matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Dropped { .. }) {
        return false;
    }
    s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Flush);
    true
}

fn place(slots: &[[f32; 2]], from: usize, raw_dy: f32) -> (usize, f32) {
    let (first, last, own) = (slots[0], slots[slots.len() - 1], slots[from]);
    let min_dy = first[0] - own[0];
    let max_dy = ((last[0] + last[1]) - (own[0] + own[1])).max(min_dy);
    let dy = if raw_dy.is_finite() && min_dy.is_finite() && max_dy.is_finite() { raw_dy.clamp(min_dy, max_dy) } else { 0.0 };
    // A group passes another once its leading edge crosses the other's middle, as
    // Manual's sections do (`tabs::sections::drag::section_slot`); groups differ in height.
    let mid = |s: &[f32; 2]| s[0] + s[1] / 2.0;
    let to = if dy < 0.0 {
        let top = own[0] + dy;
        from - slots[..from].iter().filter(|s| top < mid(s)).count()
    } else {
        let bottom = own[0] + own[1] + dy;
        from + slots[from + 1..].iter().filter(|s| bottom > mid(s)).count()
    };
    (to, dy)
}

fn scroll_offset(s: &App) -> f32 {
    s.kernel.slots.untracked(&GROUP_LIVE).scroll_pos.get().offset[1]
}

fn reset_auto_scroll(s: &App) {
    s.kernel.slots.untracked(&GROUP_LIVE).last_auto_scroll_at.set(None);
}

/// Scrolls `nav-sessions-scroll` smoothly when a dragged project group approaches or passes the
/// top or bottom edge of the viewport, scheduling 120 Hz drag repeats while held there.
fn auto_scroll(s: &App, d: &Drag, tx: &mut Tx) -> bool {
    const VELOCITY: f32 = 540.0;
    const TOLERANCE: f32 = 48.0;
    const FRAME: Duration = Duration::from_micros(8_333);

    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    let (at, [x, y, w, h]) = (live.scroll_pos.get(), live.scroll_rect.get());
    if h <= 0.0 || at.max[1] <= 0.0 {
        live.last_auto_scroll_at.set(None);
        return false;
    }
    let p = d.window_point();
    if !(x - TOLERANCE..=x + w + TOLERANCE).contains(&p[0]) {
        live.last_auto_scroll_at.set(None);
        return false;
    }
    let band = (h * 0.12).clamp(24.0, 44.0);
    let pos = p[1] - y;
    let rate = if pos <= band && at.offset[1] > 0.0 {
        -VELOCITY * ((band - pos) / band).clamp(0.0, 1.5)
    } else if pos >= h - band && at.offset[1] < at.max[1] {
        VELOCITY * ((pos - (h - band)) / band).clamp(0.0, 1.5)
    } else {
        0.0
    };
    if rate == 0.0 {
        live.last_auto_scroll_at.set(None);
        return false;
    }
    let now = tx.clock();
    let dt = match live.last_auto_scroll_at.get() {
        Some(prev) if now <= prev => return false,
        Some(prev) => (now - prev).clamp(1.0 / 240.0, 0.05) as f32,
        None => 1.0 / 120.0,
    };
    live.last_auto_scroll_at.set(Some(now));
    let to = (at.offset[1] + rate * dt).clamp(0.0, at.max[1]);
    if (to - at.offset[1]).abs() <= 0.01 {
        return false;
    }
    let mut moved = at;
    moved.offset[1] = to;
    live.scroll_pos.set(moved);
    tx.scroll_to_instant(super::SCROLL_KEY, 0.0, to);
    tx.drag_repeat_after(FRAME);
    true
}

fn on_scroll(s: &mut App, pos: ScrollPos, tx: &mut Tx) {
    let prev_y = s.kernel.slots.untracked(&GROUP_LIVE).scroll_pos.replace(pos).offset[1];
    if !matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Lifted { .. })
        || (pos.offset[1] - prev_y).abs() <= f32::EPSILON
    {
        tx.live_only();
        return;
    }
    if s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Scroll { scroll_y: pos.offset[1] }) == Effect::Redraw {
        tx.animated();
    } else {
        tx.live_only();
    }
}

/// Attaches scroll-viewport tracking to `nav-sessions-scroll` so a lifted group tracks scroll
/// changes (including wheel scrolling while the pointer is still) and auto-scrolls near the edges.
pub(super) fn viewport(s: &App, viewport: El) -> El {
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    viewport.drawn_rect_into(&live.scroll_rect).on_scroll_offset_state(on_scroll)
}

/// A project group header's `on_drag`.
pub(crate) fn on_drag(s: &mut App, id: &str, d: &mut Drag, tx: &mut Tx) {
    if tx.button() != rune::PointerButton::Primary {
        return;
    }
    let effect = match d.phase {
        Phase::Down => {
            reset_auto_scroll(s);
            let mods = tx.mods();
            if mods.cmd || mods.shift {
                *s.kernel.slots.get_mut(&GROUP_DRAG) = GroupDrag::Idle;
                return;
            }
            let touch = session_view::style::touch_controls();
            let start_scroll = scroll_offset(s);
            s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Down { id, touch, start_scroll })
        }
        Phase::Move => {
            let was_lifted = match s.kernel.slots.untracked(&GROUP_DRAG) {
                GroupDrag::Idle | GroupDrag::Dropped { .. } => return,
                GroupDrag::Lifted { .. } => true,
                GroupDrag::Pressed { .. } => false,
            };
            if was_lifted {
                auto_scroll(s, d, tx);
            }
            let groups = lift_groups(s);
            // Read as the group lifts: once lifted, the drag keeps the ones it took then.
            let leading = if was_lifted { Vec::new() } else { leading_groups(s) };
            let scroll_y = scroll_offset(s);
            let effect = s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Move { dx: d.dx, dy: d.dy, scroll_y, groups: &groups, leading: &leading });
            if !was_lifted && matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Lifted { .. }) && auto_scroll(s, d, tx) {
                let scroll_y = scroll_offset(s);
                let _ = s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Scroll { scroll_y });
            }
            effect
        }
        Phase::Up => {
            reset_auto_scroll(s);
            s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Up { cancelled: d.cancelled() })
        }
    };
    match effect {
        Effect::Redraw => tx.animated(),
        Effect::Reorder { ids } => {
            tx.animated();
            write_order(s, &ids);
        }
        Effect::None | Effect::Swallow => {}
    }
    if matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Dropped { .. }) {
        // Wake the next poll tick to flush `Dropped` after any same-frame trailing press had its
        // chance to swallow it.
        tx.wake_after(Duration::ZERO);
    }
}

/// The groups with their blocks' tops and heights, from their last layout when every group is
/// mounted and measured, or complete list-local spans from `list::project_group_spans` while
/// band-culling (or if any group has not yet reported a layout rect) so culled groups are never
/// omitted from the saved drag order. While lifted the slots the lift took are used instead, so
/// this only reads layout before the lift.
fn lift_groups(s: &App) -> Vec<(String, [f32; 2])> {
    if matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Lifted { .. }) {
        return Vec::new();
    }
    if s.kernel.slots.untracked(&GROUP_LIVE).banded.get() {
        return super::project_group_spans(s);
    }
    let ids = group_ids(s);
    let out: Option<Vec<(String, [f32; 2])>> = {
        let live = s.kernel.slots.untracked(&GROUP_LIVE);
        let mut rects = live.rects.borrow_mut();
        rects.retain(|id, _| ids.contains(id));
        ids.into_iter().map(|id| rects.get(&id).map(|r| (id, [r[1], r[3]]))).collect()
    };
    out.unwrap_or_else(|| super::project_group_spans(s))
}

/// Group `id`'s block: reports where it lays out, follows the pointer above the other groups
/// while lifted, and steps aside as another passes it.
pub(crate) fn block(block: El, id: &str, drag: &GroupDrag) -> El {
    let rect_id = id.to_owned();
    let block = block
        .on_layout_tx(move |s: &mut App, rect: [f32; 4], tx: &mut Tx| {
            tx.live_only();
            note_rect(s, &rect_id, rect);
        })
        .offset(0.0, drag.offset(id));
    if drag.lifted(id) {
        block.raise().offset_motion(rune::Anim::INSTANT)
    } else {
        block.offset_motion(GLIDE)
    }
}
