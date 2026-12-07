//! A side region resize handle's gesture (`resize-handle-machine.ts`). The chat divider, the
//! split divider and the bottom dock's top edge each hold one (`SideState`).

use std::cell::RefCell;

use crate::host::PanelsHost;
use crate::state::{SessionSideState, SideState};

/// One handle's gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Resize {
    #[default]
    Idle,
    /// Dragging, from the size the pane had as the press came and what the session stored then.
    Dragging { from: f32, was: Option<f32> },
}

#[derive(Clone, Copy, Debug)]
pub enum ResizeEvent {
    /// A press on the handle: the pane's laid-out `size`, the session's `stored` setting, and
    /// which click of a run it is.
    Down { size: f32, stored: Option<f32>, clicks: u32 },
    /// Replaces the drag anchor (e.g. when promoting a compact pane to its full minimum on the
    /// first `Move`) while preserving the original `stored` value for drag cancellation.
    Reanchor { size: f32 },
    /// The pointer moved `by` points, in the direction the pane grows, since the press.
    Move { by: f32 },
    Up { cancelled: bool },
}

/// What the handle's owner does after a step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResizeEffect {
    None,
    /// Size the pane to this, before its owner clamps it.
    Size(f32),
    /// Put back what the session stored as the drag began.
    Restore(Option<f32>),
}

impl Resize {
    pub fn dragging(self) -> bool {
        self != Self::Idle
    }

    pub fn same_bits(self, other: Self) -> bool {
        match (self, other) {
            (Self::Idle, Self::Idle) => true,
            (Self::Dragging { from: a, was: wa }, Self::Dragging { from: b, was: wb }) => {
                a.to_bits() == b.to_bits() && wa.map(f32::to_bits) == wb.map(f32::to_bits)
            }
            _ => false,
        }
    }

    pub fn step(&mut self, event: ResizeEvent) -> ResizeEffect {
        let (next, effect) = match (*self, event) {
            // Desktop's handle ignores the second press of a double click (`event.detail > 1`).
            (_, ResizeEvent::Down { size, stored, clicks: ..=1 }) => (Self::Dragging { from: size, was: stored }, ResizeEffect::None),
            (Self::Dragging { was, .. }, ResizeEvent::Reanchor { size }) => (Self::Dragging { from: size, was }, ResizeEffect::None),
            (Self::Dragging { from, was }, ResizeEvent::Move { by }) => (Self::Dragging { from, was }, ResizeEffect::Size(from + by)),
            (Self::Dragging { was, .. }, ResizeEvent::Up { cancelled: true }) => (Self::Idle, ResizeEffect::Restore(was)),
            (_, ResizeEvent::Up { .. }) => (Self::Idle, ResizeEffect::None),
            (state, ResizeEvent::Down { .. } | ResizeEvent::Reanchor { .. } | ResizeEvent::Move { .. }) => (state, ResizeEffect::None),
        };
        *self = next;
        effect
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
enum ResizeTarget {
    #[default]
    None,
    One(String),
    Many,
}

/// Tracks single-borrow resize-only `SideState` mutations so `restore` can skip re-hashing
/// non-hot `side.rest` sessions when `slots.version(&SIDE)` advanced by the exact same delta
/// and every resized session is matched by `is_hot`.
///
/// Any non-resize `side_mut()` / `get_mut(&SIDE)` call advances the slot version without
/// bumping `bumps`, automatically forcing a full `side.rest` stamp check.
#[derive(Debug, Default)]
pub(crate) struct ResizeOnlyTrack {
    bumps: u64,
    target: RefCell<ResizeTarget>,
}

impl ResizeOnlyTrack {
    pub(crate) fn record(&mut self, sid: Option<&str>) {
        self.bumps = self.bumps.wrapping_add(1);
        let Some(sid) = sid else { return };
        let target = self.target.get_mut();
        match target {
            ResizeTarget::None => *target = ResizeTarget::One(sid.to_owned()),
            ResizeTarget::One(existing) if existing == sid => {}
            ResizeTarget::One(_) | ResizeTarget::Many => *target = ResizeTarget::Many,
        }
    }

    pub(crate) fn take_snapshot(&self, is_hot: impl Fn(&str) -> bool) -> (u64, bool) {
        let taken = std::mem::take(&mut *self.target.borrow_mut());
        let all_hot = match taken {
            ResizeTarget::None => true,
            ResizeTarget::One(sid) => is_hot(&sid),
            ResizeTarget::Many => false,
        };
        (self.bumps, all_hot)
    }
}

impl SideState {
    /// Whether any side, split, or bottom resize handle is actively dragging.
    pub fn is_resizing(&self) -> bool {
        self.chat_resize.dragging() || self.split_resize.dragging() || self.bottom_resize.dragging()
    }

    /// Returns `(resize_only_bumps, all_targets_hot)` and resets the accumulated target tracker
    /// via interior mutability (without bumping `SIDE`'s tracked version).
    pub fn take_resize_only(&self, is_hot: impl Fn(&str) -> bool) -> (u64, bool) {
        self.resize_only.take_snapshot(is_hot)
    }
}

/// Steps a resize handle without calling `host.side_mut()` on no-op or clamped `Move` frames.
/// When a state or dimension change is required, performs one `host.side_mut()` borrow,
/// records it in `SideState::resize_only`, and returns `true`. Returns `false` on no-op so
/// callers can invoke `tx.live_only()` and skip a full view commit.
pub(crate) fn step_resize_drag(
    host: &mut dyn PanelsHost,
    event: ResizeEvent,
    get_resize: impl Fn(&SideState) -> Resize,
    set_resize: impl FnOnce(&mut SideState, Resize),
    stored: Option<f32>,
    clamp_next: impl FnOnce(f32) -> Option<f32>,
    set_value: impl FnOnce(&mut SessionSideState, Option<f32>),
) -> bool {
    let prev = get_resize(host.side());
    let mut next = prev;
    let effect = next.step(event);
    let resize_changed = !matches!(event, ResizeEvent::Move { .. }) && !next.same_bits(prev);
    let next_value = match effect {
        ResizeEffect::Size(v) => clamp_next(v)
            .filter(|&v| stored.map(f32::to_bits) != Some(v.to_bits()))
            .map(Some),
        ResizeEffect::Restore(was) => (stored.map(f32::to_bits) != was.map(f32::to_bits)).then_some(was),
        ResizeEffect::None => None,
    };
    if !resize_changed && next_value.is_none() {
        return false;
    }
    let root = next_value
        .is_some()
        .then(|| host.panel_session_id().map(|sid| host.panel_root(sid).to_owned()))
        .flatten();
    if !resize_changed && root.is_none() {
        return false;
    }
    let side = host.side_mut();
    if resize_changed {
        set_resize(side, next);
    }
    if let (Some(val), Some(key)) = (next_value, root.as_deref()) {
        if let Some(st) = side.sessions.get_mut(key) {
            set_value(st, val);
        } else {
            set_value(side.sessions.entry(key.to_owned()).or_default(), val);
        }
    }
    side.resize_only.record(root.as_deref());
    true
}
