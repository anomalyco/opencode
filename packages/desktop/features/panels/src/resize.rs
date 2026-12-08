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

    /// Total single-borrow resize-only mutations recorded on this `SideState`.
    /// Subtracting from `slots.version(&SIDE)` yields a structural version unchanged across pure resize drags.
    #[inline]
    pub fn resize_only_bumps(&self) -> u64 {
        self.resize_only.bumps
    }

    /// Returns `(resize_only_bumps, all_targets_hot)` and resets the accumulated target tracker
    /// via interior mutability (without bumping `SIDE`'s tracked version).
    pub fn take_resize_only(&self, is_hot: impl Fn(&str) -> bool) -> (u64, bool) {
        self.resize_only.take_snapshot(is_hot)
    }
}

/// Per-window `Live<f32>` layout-dimension handles bound via `El::live_width` / `El::live_height`
/// only while their corresponding resize drag is active, keeping resting `SIDE_SPRING`
/// open/close animations completely untouched.
#[derive(Clone)]
pub struct PanelLiveSizes {
    /// Outer `side-region` slot width (`w + 8.0` while open).
    pub side_slot_w: rune::Live<f32>,
    /// Inner `side-column` width (`w`).
    pub side_w: rune::Live<f32>,
    /// Lower split pane height (`split_h.round()`).
    pub split_h: rune::Live<f32>,
    /// Outer `bottom-dock` height (`h + 16.0` while open).
    pub bottom_dock_h: rune::Live<f32>,
    /// Inner `bottom-panel` card height (`h`).
    pub bottom_h: rune::Live<f32>,
    /// Reserved bottom spacer height above the bottom dock (`h + 8.0` while open).
    pub bottom_reserve_h: rune::Live<f32>,
}

impl Default for PanelLiveSizes {
    fn default() -> Self {
        Self {
            side_slot_w: rune::Live::new(0.0),
            side_w: rune::Live::new(0.0),
            split_h: rune::Live::new(0.0),
            bottom_dock_h: rune::Live::new(0.0),
            bottom_h: rune::Live::new(0.0),
            bottom_reserve_h: rune::Live::new(0.0),
        }
    }
}

/// Outcome of [`step_resize_drag`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StepOutcome {
    /// No state or size change (caller may use `tx.live_only()`).
    Unchanged,
    /// `Phase::Move` updated `live_drag` via interior mutability without mutating tracked `SIDE`.
    LiveMoved(f32),
    /// Tracked state mutated (`Phase::Down`, `Phase::Up`, cancel, or mid-drag session-switch flush).
    Committed,
}

/// Which resize handle owns an active live-drag dimension override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DragAxis {
    Chat = 0,
    Split = 1,
    Bottom = 2,
}

/// Interior-mutable live drag sizes updated on `Phase::Move` without bumping `panels::SIDE`'s
/// `Tracked` version. Flushed into `SideState::sessions` in a single tracked write on `Phase::Up`.
/// Callers always gate reads on the corresponding `Resize::dragging()` state so stale overrides
/// are unreachable once a drag ends.
type LiveDragSlot = Option<(String, Option<f32>)>;

#[derive(Debug, Default)]
pub(crate) struct LiveDragSizes {
    slots: RefCell<[LiveDragSlot; 3]>,
}

impl LiveDragSizes {
    pub(crate) fn get(&self, axis: DragAxis, root: &str) -> Option<Option<f32>> {
        self.slots.borrow()[axis as usize]
            .as_ref()
            .filter(|(k, _)| k == root)
            .map(|(_, v)| *v)
    }

    pub(crate) fn set(&self, axis: DragAxis, root: &str, value: Option<f32>) -> LiveDragSlot {
        let mut slots = self.slots.borrow_mut();
        let slot = &mut slots[axis as usize];
        if let Some((k, v)) = slot.as_mut()
            && k == root
        {
            *v = value;
            return None;
        }
        slot.replace((root.to_owned(), value))
    }

    pub(crate) fn take(&self, axis: DragAxis) -> Option<(String, Option<f32>)> {
        self.slots.borrow_mut()[axis as usize].take()
    }

    pub(crate) fn clear(&self, axis: DragAxis) {
        self.slots.borrow_mut()[axis as usize] = None;
    }
}

/// Steps a resize handle without calling `host.side_mut()` on `Move` frames or no-ops.
///
/// `Down` and `Up` perform one tracked `host.side_mut()` borrow (recording `resize_only`) so
/// `SIDE` subscribers observe drag start, exact release snap, and cancellation once. `Move`
/// writes changed dimensions to `SideState::live_drag` via interior mutability so outer layout
/// tracks the pointer continuously at 1 px without invalidating `resolve_side_region`,
/// `side-body`, `bottom-body`, or `poll.panels_native`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn step_resize_drag(
    host: &mut dyn PanelsHost,
    axis: DragAxis,
    event: ResizeEvent,
    get_resize: impl Fn(&SideState) -> Resize,
    set_resize: impl FnOnce(&mut SideState, Resize),
    stored: Option<f32>,
    clamp_next: impl FnOnce(f32) -> Option<f32>,
    set_value: impl FnOnce(&mut SessionSideState, Option<f32>),
) -> StepOutcome {
    let prev = get_resize(host.side());
    let mut next = prev;
    let effect = next.step(event);
    if matches!(event, ResizeEvent::Move { .. }) {
        let ResizeEffect::Size(v) = effect else { return StepOutcome::Unchanged };
        let Some(clamped) = clamp_next(v) else { return StepOutcome::Unchanged };
        let Some(root) = host.panel_session_id().map(|sid| host.panel_root(sid).to_owned()) else {
            return StepOutcome::Unchanged;
        };
        let current = host.side().live_drag.get(axis, &root).unwrap_or(stored);
        if current.map(f32::to_bits) == Some(clamped.to_bits()) {
            return StepOutcome::Unchanged;
        }
        if let Some((prev_root, prev_val)) = host.side().live_drag.set(axis, &root, Some(clamped)) {
            let side = host.side_mut();
            if let Some(st) = side.sessions.get_mut(&prev_root) {
                set_value(st, prev_val);
            } else {
                set_value(side.sessions.entry(prev_root.clone()).or_default(), prev_val);
            }
            side.resize_only.record(Some(&prev_root));
            return StepOutcome::Committed;
        }
        return StepOutcome::LiveMoved(clamped);
    }
    let resize_changed = !next.same_bits(prev);
    let pending = host.side().live_drag.take(axis);
    let (commit_root, commit_val) = match effect {
        ResizeEffect::Restore(was) => {
            if stored.map(f32::to_bits) != was.map(f32::to_bits) {
                let root = host
                    .panel_session_id()
                    .map(|sid| host.panel_root(sid).to_owned())
                    .or_else(|| pending.map(|(k, _)| k));
                (root, Some(was))
            } else {
                (None, None)
            }
        }
        ResizeEffect::None => match pending {
            Some((k, val)) => (Some(k), Some(val)),
            None => (None, None),
        },
        ResizeEffect::Size(v) => match clamp_next(v).filter(|&v| stored.map(f32::to_bits) != Some(v.to_bits())) {
            Some(val) => (host.panel_session_id().map(|sid| host.panel_root(sid).to_owned()), Some(Some(val))),
            None => (None, None),
        },
    };
    if !resize_changed && (commit_val.is_none() || commit_root.is_none()) {
        return StepOutcome::Unchanged;
    }
    let side = host.side_mut();
    if resize_changed {
        set_resize(side, next);
    }
    if let (Some(val), Some(key)) = (commit_val, commit_root.as_deref()) {
        if let Some(st) = side.sessions.get_mut(key) {
            set_value(st, val);
        } else {
            set_value(side.sessions.entry(key.to_owned()).or_default(), val);
        }
    }
    side.resize_only.record(commit_root.as_deref());
    StepOutcome::Committed
}
