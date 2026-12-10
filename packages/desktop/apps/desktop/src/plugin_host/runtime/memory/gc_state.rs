//! Pure explicit state machines for active PsychoScript VM garbage collection and cursors.

use rustc_hash::FxHashMap;

/// Post-GC live heap ceiling (`8 MiB`) above which a VM defers active full collection to
/// `App::on_rest` and runs only bounded incremental `Session::gc_step()` so large plugins never
/// stall a UI frame.
const MAX_ACTIVE_FULL_GC_BYTES: usize = 8 * 1024 * 1024;

/// Consecutive active sweeps a continuously mutating VM may defer before running a shrinking
/// `Script::collect_garbage()` anyway (draining stranded `8k–64k`-slot bursts during streaming).
const MAX_DIRTY_DEFER_SWEEPS: u8 = 2;

/// Lightweight, allocation-free execution watermark for one running PsychoScript VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VmActivity {
    vm_calls: u64,
    renders: u64,
    rows: u64,
    version: u64,
    epoch: u64,
}

impl VmActivity {
    pub(super) fn sample(script: &rune_psychoscript::Script, half: &super::super::plugin::Half) -> Self {
        let m = script.metrics();
        Self {
            vm_calls: m.vm_calls,
            renders: m.renders,
            rows: m.rows,
            version: script.version(),
            epoch: half.epoch.get(),
        }
    }
}

/// Explicit per-VM active GC state machine:
/// - `LiveSession::enter` already triggers `gc_live_exit` under `GcShrinkMode::Idle` (`8k`-slot
///   `IDLE_ROOM`, `~1.56 MiB` headroom); active shrinking drops settled/stale VMs down to
///   `GcShrinkMode::Full` (`4k`-slot `ARENA_SHRINK_FLOOR`) and drains stranded `8k–64k`-slot
///   bursts in `<= 3.5 min` once warmed instead of `21–70 min` (`~0.5–2 MiB` steady, `~5–20 MiB`
///   burst drain).
/// - Freshly booted `Uncollected` VMs always run one bounded incremental `Session::gc_step()`
///   first (`Uncollected -> Warming`) instead of a blind `FullCollect` with no settle window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum VmGcState {
    #[default]
    Uncollected,
    /// Stepped incrementally once since start; waits to settle before its initial `FullCollect`.
    Warming { last_activity: VmActivity, dirty_sweeps: u8 },
    /// Shrunk via `Script::collect_garbage()` at `activity` with post-GC live heap `last_bytes`.
    Collected { activity: VmActivity, last_bytes: usize },
    /// Mutated since `Collected`; shrinks once settled or after `MAX_DIRTY_DEFER_SWEEPS`, unless
    /// `last_bytes > MAX_ACTIVE_FULL_GC_BYTES` (deferred to `App::on_rest`).
    Dirty { last_activity: VmActivity, last_bytes: usize, dirty_sweeps: u8 },
}

#[derive(Clone, Copy, Debug)]
pub(super) enum VmGcEvent {
    Turn { activity: VmActivity },
    Observe { activity: VmActivity },
    Collected { activity: VmActivity, last_bytes: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VmGcAction {
    Skip,
    Step,
    FullCollect,
}

fn step_pending(
    last_activity: &mut VmActivity,
    dirty_sweeps: &mut u8,
    activity: VmActivity,
    turn: bool,
    oversized: bool,
) -> VmGcAction {
    let settled = activity == *last_activity;
    let next_dirty = if settled { *dirty_sweeps } else { dirty_sweeps.saturating_add(1) };
    if turn && !oversized && (settled || next_dirty >= MAX_DIRTY_DEFER_SWEEPS) {
        return VmGcAction::FullCollect;
    }
    if turn || !settled {
        *last_activity = activity;
        *dirty_sweeps = next_dirty.min(MAX_DIRTY_DEFER_SWEEPS);
    }
    VmGcAction::Step
}

pub(super) fn step_vm_gc(state: &mut VmGcState, event: VmGcEvent) -> VmGcAction {
    let (activity, turn) = match event {
        VmGcEvent::Collected { activity, last_bytes } => {
            *state = VmGcState::Collected { activity, last_bytes };
            return VmGcAction::Skip;
        }
        VmGcEvent::Turn { activity } => (activity, true),
        VmGcEvent::Observe { activity } => (activity, false),
    };
    match state {
        VmGcState::Uncollected => {
            *state = VmGcState::Warming { last_activity: activity, dirty_sweeps: 0 };
            VmGcAction::Step
        }
        VmGcState::Warming { last_activity, dirty_sweeps } => {
            step_pending(last_activity, dirty_sweeps, activity, turn, false)
        }
        VmGcState::Collected { activity: prev, .. } if *prev == activity => VmGcAction::Skip,
        VmGcState::Collected { last_bytes, .. } => {
            *state = VmGcState::Dirty { last_activity: activity, last_bytes: *last_bytes, dirty_sweeps: 0 };
            VmGcAction::Step
        }
        VmGcState::Dirty { last_activity, last_bytes, dirty_sweeps } => {
            step_pending(last_activity, dirty_sweeps, activity, turn, *last_bytes > MAX_ACTIVE_FULL_GC_BYTES)
        }
    }
}

/// Explicit per-window round-robin state machine for staggered PsychoScript JS GC during active
/// 30-second sweeps: rotates across running window halves, then yields turns to the shared
/// UI-thread app-half cursor (`APP_HALF_GC`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum GcCursor {
    /// Fresh cycle or just completed a full rest GC.
    #[default]
    Idle,
    /// Next turn visits running window-half `index`.
    WindowHalf { index: usize },
    /// Next turn visits the next process-wide app half via `APP_HALF_GC`; `taken` counts how
    /// many app-half turns this window has yielded in the current cycle.
    AppHalfTurn { taken: usize },
}

/// Per-window active GC cursor and per-VM watermark table stored in `GC_CURSOR`.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct GcSlot {
    pub(super) cursor: GcCursor,
    pub(super) vms: FxHashMap<u64, VmGcState>,
}

/// Explicit UI-thread-shared cursor over process-wide plugin app halves so multiple open windows
/// rotate cleanly across distinct app halves instead of collecting the same VM redundantly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum AppHalfCursor {
    #[default]
    Idle,
    At { index: usize },
}

impl AppHalfCursor {
    pub(super) fn index(self) -> usize {
        match self {
            Self::Idle => 0,
            Self::At { index } => index,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum AppHalfEvent {
    Stepped { visited: usize, total: usize },
    Empty,
    FullRest,
}

pub(super) fn step_app_half_cursor(state: &mut AppHalfCursor, event: AppHalfEvent) {
    *state = match event {
        AppHalfEvent::Stepped { visited, total } if total > 0 => {
            AppHalfCursor::At { index: (visited + 1) % total }
        }
        AppHalfEvent::Empty | AppHalfEvent::FullRest | AppHalfEvent::Stepped { .. } => AppHalfCursor::Idle,
    };
}

#[derive(Clone, Copy, Debug)]
pub(super) enum GcEvent {
    Sweep { window_vms: usize },
    AppHalfDone { taken: usize, app_vms: usize, window_vms: usize },
    FullRest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GcDecision {
    None,
    StepWindowHalf(usize),
    StepAppHalf { taken: usize },
}

fn next_after_window(index: usize, window_vms: usize) -> GcCursor {
    if index + 1 < window_vms {
        GcCursor::WindowHalf { index: index + 1 }
    } else {
        GcCursor::AppHalfTurn { taken: 0 }
    }
}

pub(super) fn step_gc_cursor(state: &mut GcCursor, event: GcEvent) -> GcDecision {
    match (*state, event) {
        (_, GcEvent::FullRest) | (_, GcEvent::AppHalfDone { app_vms: 0, window_vms: 0, .. }) => {
            *state = GcCursor::Idle;
            GcDecision::None
        }
        (GcCursor::Idle, GcEvent::Sweep { window_vms })
        | (_, GcEvent::AppHalfDone { app_vms: 0, window_vms, .. })
            if window_vms > 0 =>
        {
            *state = next_after_window(0, window_vms);
            GcDecision::StepWindowHalf(0)
        }
        (GcCursor::WindowHalf { index }, GcEvent::Sweep { window_vms }) if index < window_vms => {
            *state = next_after_window(index, window_vms);
            GcDecision::StepWindowHalf(index)
        }
        (GcCursor::Idle | GcCursor::WindowHalf { .. }, GcEvent::Sweep { .. }) => {
            GcDecision::StepAppHalf { taken: 0 }
        }
        (GcCursor::AppHalfTurn { taken }, GcEvent::Sweep { .. }) => GcDecision::StepAppHalf { taken },
        (_, GcEvent::AppHalfDone { taken, app_vms, window_vms }) => {
            let next_taken = taken.saturating_add(1);
            *state = if next_taken < app_vms {
                GcCursor::AppHalfTurn { taken: next_taken }
            } else if window_vms > 0 {
                GcCursor::WindowHalf { index: 0 }
            } else {
                GcCursor::AppHalfTurn { taken: 0 }
            };
            GcDecision::None
        }
    }
}
