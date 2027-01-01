//! A side region resize handle's gesture (`resize-handle-machine.ts`). The chat divider, the
//! split divider and the bottom dock's top edge each hold one (`SideState`).

use std::cell::{Cell, RefCell};

pub(crate) use rune_kit::headless::split_drag::{self, DragDirection};
use rune_kit::headless::split_drag::{
    SplitDragConfig, SplitDragEffect, SplitDragEffects, SplitDragEvent, SplitDragState,
};

use crate::host::PanelsHost;
use crate::state::{SessionSideState, SideState};

/// Coarse tracked phase of a side-region resize handle (changes only on `Down` and `Up`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResizePhase {
    #[default]
    Idle,
    Active,
}

/// One handle's gesture: a tracked [`ResizePhase`] paired with an untracked `Cell<SplitDragState>`
/// and the session's pre-drag `Option<f32>` so per-pixel `Move` updates never bump `Tracked` `SIDE`
/// and `Cancel` restores `None` or the prior size across [`SplitDragEvent::Reanchor`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resize {
    phase: ResizePhase,
    drag: Cell<SplitDragState>,
    was: Cell<Option<f32>>,
}

#[derive(Clone, Copy, Debug)]
pub enum ResizeEvent {
    /// A press on the handle: laid-out `size`, bounds `[min, max]`, the session's `stored`
    /// setting, and which click of a run it is (`clicks > 1` is ignored).
    Down { size: f32, min: f32, max: f32, stored: Option<f32>, clicks: u32 },
    /// Pointer travel along the handle's axis since press, signed by `direction`.
    Move { position: f32, direction: DragDirection },
    Up { cancelled: bool },
}

impl Resize {
    fn config(direction: DragDirection) -> SplitDragConfig {
        // Desktop's handle ignores the second press of a double click (`event.detail > 1`).
        SplitDragConfig::points()
            .direction(direction)
            .epsilon(0.0)
            .ignore_multi_click(true)
    }

    pub fn dragging(&self) -> bool {
        self.phase == ResizePhase::Active
    }

    fn step_inner(&self, event: SplitDragEvent, cfg: &SplitDragConfig) -> SplitDragEffects {
        let mut st = self.drag.get();
        let effects = split_drag::step(&mut st, event, cfg);
        self.drag.set(st);
        effects
    }

    /// Replaces the drag anchor (e.g. when promoting a compact pane to its full minimum on the
    /// first `Move`) while preserving `initial_value` and the original `stored` value on cancel.
    pub fn reanchor(&self, size: f32, min: f32, max: f32) {
        let _ = self.step_inner(
            SplitDragEvent::Reanchor { origin: 0.0, base_value: size, min, max },
            &Self::config(DragDirection::Forward),
        );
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

    /// Whether the side-region width slot is arming or flying on `SIDE_SPRING`.
    #[inline]
    pub fn is_side_flying(&self) -> bool {
        matches!(
            self.live_size.side_motion.phase.get(),
            SlotPhase::Arming(_) | SlotPhase::Flying(_)
        )
    }

    /// Whether the side card is being uncovered from its leading edge as it slides into Full
    /// panel: it already has the Full width and its trailing edge stays put, so a page still
    /// showing a frame from before the resize keeps it against that edge, not the hidden one.
    #[inline]
    pub fn reveals_from_end(&self) -> bool {
        matches!(
            self.transition.get(),
            crate::state::SideTransition::SlidingOpen { shown }
                | crate::state::SideTransition::ModeSwitch { shown, .. } if shown.expanded
        )
    }

    /// Whether any width or height slot is waiting for its seeding frame to latch.
    #[inline]
    pub fn any_slot_arming(&self) -> bool {
        let live = &self.live_size;
        matches!(live.side_motion.phase.get(), SlotPhase::Arming(_))
            || matches!(live.header_motion.phase.get(), SlotPhase::Arming(_))
            || matches!(live.bottom_motion.phase.get(), SlotPhase::Arming(_))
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

/// Width slots attach at the laid-out source, then publish their destination after
/// layout. Only the live property knows when it has actually arrived: an intervening
/// layout pass may already report the destination while the spring is still moving.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SlotPhase {
    Resting(f32),
    Arming(SlotFlight),
    Flying(SlotFlight),
    Dragging,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SlotFlight {
    pub from: f32,
    pub target: f32,
    pub token: u64,
    pub session: u64,
    pub seeded: bool,
}

pub(crate) struct SlotMotion {
    pub phase: Cell<SlotPhase>,
    pub seeded_frame: Cell<u64>,
    pub settled: rune::Tracked<()>,
}

impl SlotMotion {
    fn new(width: f32) -> std::rc::Rc<Self> {
        std::rc::Rc::new(Self {
            phase: Cell::new(SlotPhase::Resting(width)),
            seeded_frame: Cell::new(0),
            settled: rune::Tracked::new(()),
        })
    }
}

/// Per-window `Live<f32>` layout-dimension handles bound via `El::live_width` / `El::live_height`
/// during resize drags. The side slot, header spacer, and bottom dock also move on `SIDE_SPRING`.
#[derive(Clone)]
pub struct PanelLiveSizes {
    /// Outer `side-region` slot width (`w + 8.0` while open).
    pub side_slot_w: rune::Live<f32>,
    /// Per-window flight state machine for `side_slot_w`.
    pub(crate) side_motion: std::rc::Rc<SlotMotion>,
    /// Last `laid_w` observed by `side_region` so mid-flight width changes retarget even after
    /// `shell()` refreshes `SideState::laid_w` earlier in the same view build.
    pub(crate) side_slot_laid_w: Cell<f32>,
    /// Space in the chat header for the review toggle and its gap.
    pub header_slot_w: rune::Live<f32>,
    /// Per-window flight state machine for `header_slot_w`.
    pub(crate) header_motion: std::rc::Rc<SlotMotion>,
    /// Inner `side-column` width (`w`).
    pub side_w: rune::Live<f32>,
    /// Lower split pane height (`split_h.round()`).
    pub split_h: rune::Live<f32>,
    /// Outer `bottom-dock` height (`h + 16.0` while open).
    pub bottom_dock_h: rune::Live<f32>,
    /// Per-window flight state machine for `bottom_dock_h`.
    pub(crate) bottom_motion: std::rc::Rc<SlotMotion>,
    /// Inner `bottom-panel` card height (`h`).
    pub bottom_h: rune::Live<f32>,
    /// Reserved bottom spacer height above the bottom dock (`h + 8.0` while open).
    pub bottom_reserve_h: rune::Live<f32>,
}

impl Default for PanelLiveSizes {
    fn default() -> Self {
        Self {
            side_slot_w: rune::Live::new(0.0),
            side_motion: SlotMotion::new(0.0),
            side_slot_laid_w: Cell::new(0.0),
            header_slot_w: rune::Live::new(36.0),
            header_motion: SlotMotion::new(36.0),
            side_w: rune::Live::new(0.0),
            split_h: rune::Live::new(0.0),
            bottom_dock_h: rune::Live::new(0.0),
            bottom_motion: SlotMotion::new(0.0),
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

struct ResizeHooks<'a> {
    get_resize: &'a dyn Fn(&SideState) -> &Resize,
    set_phase: &'a mut dyn FnMut(&mut SideState, ResizePhase),
    map_next: &'a mut dyn FnMut(f32) -> Option<f32>,
    set_value: &'a mut dyn FnMut(&mut SessionSideState, Option<f32>),
}

fn write_session_value(
    side: &mut SideState,
    key: &str,
    val: Option<f32>,
    set_value: &mut dyn FnMut(&mut SessionSideState, Option<f32>),
) {
    if let Some(st) = side.sessions.get_mut(key) {
        set_value(st, val);
    } else {
        set_value(side.sessions.entry(key.to_owned()).or_default(), val);
    }
}

fn commit_phase(
    host: &mut dyn PanelsHost,
    phase_changed: bool,
    next_phase: ResizePhase,
    set_phase: &mut dyn FnMut(&mut SideState, ResizePhase),
    commit: Option<(String, Option<f32>)>,
    set_value: &mut dyn FnMut(&mut SessionSideState, Option<f32>),
) -> StepOutcome {
    if !phase_changed && commit.is_none() {
        return StepOutcome::Unchanged;
    }
    let side = host.side_mut();
    if phase_changed {
        set_phase(side, next_phase);
    }
    let root = commit.as_ref().map(|(k, _)| k.clone());
    if let Some((key, val)) = commit {
        write_session_value(side, &key, val, set_value);
    }
    side.resize_only.record(root.as_deref());
    StepOutcome::Committed
}

/// Steps a resize handle without calling `host.side_mut()` on `Move` frames or no-ops.
///
/// `Down` and `Up` perform one tracked `host.side_mut()` borrow (recording `resize_only`) so
/// `SIDE` subscribers observe drag start, exact release snap, and cancellation once. `Move`
/// writes changed dimensions to `SideState::live_drag` via interior mutability so outer layout
/// tracks the pointer continuously at 1 px without invalidating `resolve_side_region`,
/// `side-body`, `bottom-body`, or `poll.panels_native`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn step_resize_drag(
    host: &mut dyn PanelsHost,
    axis: DragAxis,
    event: ResizeEvent,
    get_resize: impl Fn(&SideState) -> &Resize,
    get_resize_mut: impl FnOnce(&mut SideState) -> &mut Resize,
    stored: Option<f32>,
    map_next: impl FnOnce(f32) -> Option<f32>,
    set_value: impl FnOnce(&mut SessionSideState, Option<f32>),
) -> StepOutcome {
    let mut get_resize_mut = Some(get_resize_mut);
    let mut map_next = Some(map_next);
    let mut set_value = Some(set_value);
    step_resize_drag_dyn(
        host,
        axis,
        event,
        stored,
        ResizeHooks {
            get_resize: &get_resize,
            set_phase: &mut |side, phase| {
                if let Some(f) = get_resize_mut.take() {
                    f(side).phase = phase;
                }
            },
            map_next: &mut |v| map_next.take().and_then(|f| f(v)),
            set_value: &mut |st, val| {
                if let Some(f) = set_value.take() {
                    f(st, val);
                }
            },
        },
    )
}

#[inline(never)]
fn step_resize_drag_dyn(
    host: &mut dyn PanelsHost,
    axis: DragAxis,
    event: ResizeEvent,
    stored: Option<f32>,
    hooks: ResizeHooks<'_>,
) -> StepOutcome {
    let resize = (hooks.get_resize)(host.side());
    match event {
        ResizeEvent::Move { position, direction } => {
            if !resize.dragging() {
                return StepOutcome::Unchanged;
            }
            let effects = resize.step_inner(SplitDragEvent::Moved { position }, &Resize::config(direction));
            let Some(mapped) = effects.live().and_then(hooks.map_next) else {
                return StepOutcome::Unchanged;
            };
            let prev = {
                let Some(sid) = host.panel_session_id() else { return StepOutcome::Unchanged };
                let root = host.panel_root(sid);
                let live_drag = &host.side().live_drag;
                let current = live_drag.get(axis, root).unwrap_or(stored);
                if current.map(f32::to_bits) == Some(mapped.to_bits()) {
                    return StepOutcome::Unchanged;
                }
                live_drag.set(axis, root, Some(mapped))
            };
            if let Some((prev_root, prev_val)) = prev {
                let side = host.side_mut();
                write_session_value(side, &prev_root, prev_val, hooks.set_value);
                side.resize_only.record(Some(&prev_root));
                return StepOutcome::Committed;
            }
            StepOutcome::LiveMoved(mapped)
        }
        ResizeEvent::Down { size, min, max, stored: was_stored, clicks } => {
            let mut fresh = SplitDragState::Idle;
            let _ = split_drag::step(
                &mut fresh,
                SplitDragEvent::press_clicks(0.0, size, min, max, clicks),
                &Resize::config(DragDirection::Forward),
            );
            if !fresh.is_active() {
                return StepOutcome::Unchanged;
            }
            let phase_changed = resize.phase != ResizePhase::Active;
            resize.drag.set(fresh);
            resize.was.set(was_stored);
            let pending = host.side().live_drag.take(axis);
            commit_phase(host, phase_changed, ResizePhase::Active, hooks.set_phase, pending, hooks.set_value)
        }
        ResizeEvent::Up { cancelled } => {
            let phase_changed = resize.phase != ResizePhase::Idle;
            let was = resize.was.take();
            let ev = if cancelled { SplitDragEvent::Cancel } else { SplitDragEvent::Release };
            let effect = resize.step_inner(ev, &Resize::config(DragDirection::Forward)).effect;
            let pending = host.side().live_drag.take(axis);
            // Only a released chat divider with a live value changes the window default.
            // A click, cancelled drag or programmatic resize leaves it alone.
            if matches!(axis, DragAxis::Chat) && !cancelled
                && let Some((_, Some(width))) = &pending
            {
                host.side_mut().default_session_width = Some(*width);
            }
            let commit = match effect {
                Some(SplitDragEffect::Cancel { .. }) => (stored.map(f32::to_bits) != was.map(f32::to_bits))
                    .then(|| {
                        host.panel_session_id()
                            .map(|sid| host.panel_root(sid).to_owned())
                            .or_else(|| pending.map(|(k, _)| k))
                            .map(|root| (root, was))
                    })
                    .flatten(),
                _ => pending,
            };
            commit_phase(host, phase_changed, ResizePhase::Idle, hooks.set_phase, commit, hooks.set_value)
        }
    }
}
