//! The app process's memory for `Diagnostics:Memory`: what the OS counts and what the app's
//! counting allocator holds.

use serde_json::{Value, json};

/// The report as JSON: `footprint`, `footprintPeak`, `resident` and `heap`.
pub fn report() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let usage = procwatch::usage();
        let heap = procwatch::alloc::heap().map_or(Value::Null, |h| {
            let tags: serde_json::Map<String, Value> = h.tags.iter().map(|(name, bytes)| ((*name).to_owned(), json!(bytes))).collect();
            json!({ "live": h.live, "peak": h.peak, "allocations": h.allocations, "largest": h.largest, "tags": tags })
        });
        json!({
            "footprint": usage.footprint,
            "footprintPeak": usage.footprint_peak,
            "resident": usage.resident,
            "heap": heap,
        })
        .to_string()
    }
    #[cfg(target_arch = "wasm32")]
    {
        json!({
            "footprint": Value::Null,
            "footprintPeak": Value::Null,
            "resident": Value::Null,
            "heap": Value::Null,
        })
        .to_string()
    }
}

/// What each plugin's JS VMs hold, as of the last poll, for a measuring build's heap dumps.
#[cfg(feature = "alloc-sites")]
static VMS: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());

/// Maximum running plugin VMs that execute a full chunk-shrinking `Script::collect_garbage()`
/// (`GcShrinkMode::Full`, `ARENA_SHRINK_FLOOR = 4k` slots) during one active 30-second sweep.
const MAX_FULL_COLLECT_PER_SWEEP: usize = 2;

/// Shared wall-clock budget per active 30-second sweep across both full collections (beyond the
/// first eligible VM) and background incremental `Session::gc_step()` passes.
const FULL_COLLECT_BUDGET: std::time::Duration = std::time::Duration::from_millis(3);

/// Post-GC live heap ceiling (`8 MiB`) above which a VM defers active full collection to
/// `App::on_rest` and runs only bounded incremental `Session::gc_step()` so large plugins never
/// stall a UI frame.
const MAX_ACTIVE_FULL_GC_BYTES: usize = 8 * 1024 * 1024;

/// Consecutive active sweeps a continuously mutating VM may defer before running a shrinking
/// `Script::collect_garbage()` anyway (draining stranded `8k–64k`-slot bursts during streaming).
const MAX_DIRTY_DEFER_SWEEPS: u8 = 2;

/// Minimum elapsed time between sampling the same shared process-wide `app.js` half across open
/// windows so `N` windows polling asynchronously do not shorten its settle window.
const APP_HALF_MIN_SAMPLE_GAP: std::time::Duration = std::time::Duration::from_secs(25);

/// Lightweight, allocation-free execution watermark for one running PsychoScript VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VmActivity {
    vm_calls: u64,
    renders: u64,
    rows: u64,
    version: u64,
    epoch: u64,
}

impl VmActivity {
    fn sample(script: &rune_psychoscript::Script, half: &super::plugin::Half) -> Self {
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
enum VmGcState {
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
enum VmGcEvent {
    Turn { activity: VmActivity },
    Observe { activity: VmActivity },
    Collected { activity: VmActivity, last_bytes: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VmGcAction {
    Skip,
    Step,
    FullCollect,
}

fn step_vm_gc(state: &mut VmGcState, event: VmGcEvent) -> VmGcAction {
    match (*state, event) {
        (_, VmGcEvent::Collected { activity, last_bytes }) => {
            *state = VmGcState::Collected { activity, last_bytes };
            VmGcAction::Skip
        }
        (VmGcState::Uncollected, VmGcEvent::Turn { activity } | VmGcEvent::Observe { activity }) => {
            *state = VmGcState::Warming { last_activity: activity, dirty_sweeps: 0 };
            VmGcAction::Step
        }
        (VmGcState::Warming { last_activity, dirty_sweeps }, VmGcEvent::Turn { activity }) => {
            let settled = activity == last_activity;
            let next_dirty = if settled { dirty_sweeps } else { dirty_sweeps.saturating_add(1) };
            if settled || next_dirty >= MAX_DIRTY_DEFER_SWEEPS {
                VmGcAction::FullCollect
            } else {
                *state = VmGcState::Warming {
                    last_activity: activity,
                    dirty_sweeps: next_dirty.min(MAX_DIRTY_DEFER_SWEEPS),
                };
                VmGcAction::Step
            }
        }
        (VmGcState::Warming { last_activity, dirty_sweeps }, VmGcEvent::Observe { activity }) => {
            if activity != last_activity {
                *state = VmGcState::Warming {
                    last_activity: activity,
                    dirty_sweeps: dirty_sweeps.saturating_add(1).min(MAX_DIRTY_DEFER_SWEEPS),
                };
            }
            VmGcAction::Step
        }
        (VmGcState::Collected { activity: prev, .. }, VmGcEvent::Turn { activity } | VmGcEvent::Observe { activity })
            if activity == prev =>
        {
            VmGcAction::Skip
        }
        (VmGcState::Collected { last_bytes, .. }, VmGcEvent::Turn { activity } | VmGcEvent::Observe { activity }) => {
            *state = VmGcState::Dirty { last_activity: activity, last_bytes, dirty_sweeps: 0 };
            VmGcAction::Step
        }
        (VmGcState::Dirty { last_activity, last_bytes, dirty_sweeps }, VmGcEvent::Turn { activity }) => {
            let settled = activity == last_activity;
            let oversized = last_bytes > MAX_ACTIVE_FULL_GC_BYTES;
            let next_dirty = if settled { dirty_sweeps } else { dirty_sweeps.saturating_add(1) };
            if !oversized && (settled || next_dirty >= MAX_DIRTY_DEFER_SWEEPS) {
                VmGcAction::FullCollect
            } else {
                *state = VmGcState::Dirty {
                    last_activity: activity,
                    last_bytes,
                    dirty_sweeps: next_dirty.min(MAX_DIRTY_DEFER_SWEEPS),
                };
                VmGcAction::Step
            }
        }
        (VmGcState::Dirty { last_activity, last_bytes, dirty_sweeps }, VmGcEvent::Observe { activity }) => {
            if activity != last_activity {
                *state = VmGcState::Dirty {
                    last_activity: activity,
                    last_bytes,
                    dirty_sweeps: dirty_sweeps.saturating_add(1).min(MAX_DIRTY_DEFER_SWEEPS),
                };
            }
            VmGcAction::Step
        }
    }
}

/// Explicit per-window round-robin state machine for staggered PsychoScript JS GC during active
/// 30-second sweeps: rotates across running window halves, then yields turns to the shared
/// UI-thread app-half cursor ([`APP_HALF_GC`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GcCursor {
    /// Fresh cycle or just completed a full rest GC.
    #[default]
    Idle,
    /// Next turn visits running window-half `index`.
    WindowHalf { index: usize },
    /// Next turn visits the next process-wide app half via [`APP_HALF_GC`]; `taken` counts how
    /// many app-half turns this window has yielded in the current cycle.
    AppHalfTurn { taken: usize },
}

/// Per-window active GC cursor and per-VM watermark table stored in [`GC_CURSOR`].
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct GcSlot {
    cursor: GcCursor,
    vms: std::collections::HashMap<u64, VmGcState>,
}

/// Explicit UI-thread-shared cursor over process-wide plugin app halves so multiple open windows
/// rotate cleanly across distinct app halves instead of collecting the same VM redundantly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AppHalfCursor {
    #[default]
    Idle,
    At { index: usize },
}

impl AppHalfCursor {
    fn index(self) -> usize {
        match self {
            Self::Idle => 0,
            Self::At { index } => index,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum AppHalfEvent {
    Stepped { visited: usize, total: usize },
    Empty,
    FullRest,
}

fn step_app_half_cursor(state: &mut AppHalfCursor, event: AppHalfEvent) {
    *state = match event {
        AppHalfEvent::Empty | AppHalfEvent::FullRest => AppHalfCursor::Idle,
        AppHalfEvent::Stepped { visited, total } if total > 0 => {
            AppHalfCursor::At { index: (visited + 1) % total }
        }
        AppHalfEvent::Stepped { .. } => AppHalfCursor::Idle,
    };
}

#[derive(Clone, Copy, Debug)]
struct AppHalfEntry {
    state: VmGcState,
    last_sampled: rune::time::Instant,
}

#[derive(Default)]
struct AppHalfGcState {
    cursor: AppHalfCursor,
    vms: std::collections::HashMap<u64, AppHalfEntry>,
}

thread_local! {
    static APP_HALF_GC: std::cell::RefCell<AppHalfGcState> = std::cell::RefCell::new(AppHalfGcState::default());
}

#[derive(Clone, Copy, Debug)]
enum GcEvent {
    Sweep { window_vms: usize },
    AppHalfDone { taken: usize, app_vms: usize, window_vms: usize },
    FullRest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GcDecision {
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

fn step_gc_cursor(state: &mut GcCursor, event: GcEvent) -> GcDecision {
    match (*state, event) {
        (_, GcEvent::FullRest) => {
            *state = GcCursor::Idle;
            GcDecision::None
        }
        (GcCursor::Idle, GcEvent::Sweep { window_vms }) => {
            if window_vms > 0 {
                *state = next_after_window(0, window_vms);
                GcDecision::StepWindowHalf(0)
            } else {
                GcDecision::StepAppHalf { taken: 0 }
            }
        }
        (GcCursor::WindowHalf { index }, GcEvent::Sweep { window_vms }) => {
            if index < window_vms {
                *state = next_after_window(index, window_vms);
                GcDecision::StepWindowHalf(index)
            } else {
                GcDecision::StepAppHalf { taken: 0 }
            }
        }
        (GcCursor::AppHalfTurn { taken }, GcEvent::Sweep { .. }) => {
            GcDecision::StepAppHalf { taken }
        }
        (_, GcEvent::AppHalfDone { app_vms: 0, window_vms: 0, .. }) => {
            *state = GcCursor::Idle;
            GcDecision::None
        }
        (_, GcEvent::AppHalfDone { app_vms: 0, window_vms, .. }) => {
            *state = next_after_window(0, window_vms);
            GcDecision::StepWindowHalf(0)
        }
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

/// Runs one `VmGcAction` on `script` without holding any external state-map borrow across JS GC.
/// Returns `(ran_any, ran_full, updated_state)`.
fn execute_vm_action(
    script: &rune_psychoscript::Script,
    half: &super::plugin::Half,
    prev: VmGcState,
    turn: bool,
) -> (bool, bool, VmGcState) {
    if script.is_entered() {
        return (false, false, prev);
    }
    let activity = VmActivity::sample(script, half);
    let mut next = prev;
    let ev = if turn { VmGcEvent::Turn { activity } } else { VmGcEvent::Observe { activity } };
    match step_vm_gc(&mut next, ev) {
        VmGcAction::Skip => (false, false, next),
        VmGcAction::Step => (script.with_session(|s| s.gc_step()).is_some(), false, next),
        VmGcAction::FullCollect => {
            script.collect_garbage();
            let last_bytes = script.memory();
            let _ = step_vm_gc(&mut next, VmGcEvent::Collected { activity, last_bytes });
            (true, true, next)
        }
    }
}

fn turn_window_half(
    plugins: &crate::plugin_host::PluginHost,
    idx: usize,
    vms: &mut std::collections::HashMap<u64, VmGcState>,
    visited: &mut Vec<u64>,
) -> (bool, bool, bool) {
    let Some((script, half, vm_id)) = plugins
        .list
        .iter()
        .filter_map(|p| p.script().and_then(|s| s.vm_id().map(|id| (s, &*p.half, id))))
        .nth(idx)
    else {
        return (false, false, false);
    };
    if visited.contains(&vm_id) {
        return (false, false, true);
    }
    visited.push(vm_id);
    let prev = vms.get(&vm_id).copied().unwrap_or_default();
    let (ran, full, next) = execute_vm_action(script, half, prev, true);
    vms.insert(vm_id, next);
    (ran, full, false)
}

fn run_app_half_vm(
    a: &super::app_half::AppHalf,
    vm_id: u64,
    now: rune::time::Instant,
    turn: bool,
) -> (bool, bool) {
    let existing = APP_HALF_GC.with(|c| c.borrow().vms.get(&vm_id).copied());
    if let Some(entry) = existing
        && now.saturating_duration_since(entry.last_sampled) < APP_HALF_MIN_SAMPLE_GAP
    {
        return (false, false);
    }
    let prev = existing.map_or(VmGcState::Uncollected, |e| e.state);
    let (ran, full, next) = execute_vm_action(&a.script, &a.half, prev, turn);
    APP_HALF_GC.with(|c| {
        c.borrow_mut().vms.insert(vm_id, AppHalfEntry { state: next, last_sampled: now });
    });
    (ran, full)
}

fn turn_one_app_half(visited: &mut Vec<u64>, now: rune::time::Instant) -> (bool, bool, usize, bool) {
    let target = APP_HALF_GC.with(|c| c.borrow().cursor.index());
    let mut total = 0usize;
    let mut picked: Option<(bool, bool, bool)> = None;
    let mut run_at = |a: &super::app_half::AppHalf, vm_id: u64| {
        if visited.contains(&vm_id) {
            picked = Some((false, false, true));
            return;
        }
        visited.push(vm_id);
        let (ran, full) = run_app_half_vm(a, vm_id, now, true);
        picked = Some((ran, full, false));
    };
    let _ = super::app_half::each(|a| {
        let vm_id = a.script.vm_id()?;
        if total == target {
            run_at(a, vm_id);
        }
        total += 1;
        None::<()>
    });
    if total == 0 {
        APP_HALF_GC.with(|c| step_app_half_cursor(&mut c.borrow_mut().cursor, AppHalfEvent::Empty));
        return (false, false, 0, false);
    }
    let at = if target < total {
        target
    } else {
        // Live app-half list shrank past `target`; wrap to index 0 on this turn.
        let mut seen = 0usize;
        let _ = super::app_half::each(|a| {
            let vm_id = a.script.vm_id()?;
            if seen == 0 {
                run_at(a, vm_id);
            }
            seen += 1;
            None::<()>
        });
        0
    };
    APP_HALF_GC.with(|c| {
        step_app_half_cursor(&mut c.borrow_mut().cursor, AppHalfEvent::Stepped { visited: at, total });
    });
    let (ran, full, dup) = picked.unwrap_or((false, false, false));
    (ran, full, total, dup)
}

pub(crate) static GC_CURSOR: opencode_kernel::Slot<GcSlot> = opencode_kernel::Slot::new();

/// Active 30-second sweep: skips completely when `input_waiting` is true; otherwise shrinks up to
/// [`MAX_FULL_COLLECT_PER_SWEEP`] warmed, settled (or continuously dirty) running plugin VMs via
/// `Script::collect_garbage()` (`GcShrinkMode::Full`, `4k`-slot floor, supplementing `gc_live_exit`
/// `Idle` `8k`-slot floor) within the shared [`FULL_COLLECT_BUDGET`] (`3 ms`), and advances
/// remaining uncollected/dirty VMs with bounded `Session::gc_step()` while budget remains.
/// Writes `GC_CURSOR` only when the cursor or a VM state actually changed.
pub fn collect_garbage_active(app: &mut crate::App, input_waiting: bool) -> bool {
    if input_waiting {
        return false;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let live_win: Vec<u64> = plugins
        .list
        .iter()
        .filter_map(|p| p.script().and_then(rune_psychoscript::Script::vm_id))
        .collect();
    let live_app: Vec<u64> = super::app_half::each(|a| a.script.vm_id());
    let (window_vms, app_vms) = (live_win.len(), live_app.len());
    let total_vms = window_vms + app_vms;
    APP_HALF_GC.with(|c| c.borrow_mut().vms.retain(|id, _| live_app.contains(id)));

    let prev_slot = app.kernel.slots.try_untracked(&GC_CURSOR).cloned().unwrap_or_default();
    let mut next_slot = prev_slot.clone();
    if total_vms == 0 {
        let _ = step_gc_cursor(&mut next_slot.cursor, GcEvent::FullRest);
        next_slot.vms.clear();
        if next_slot != prev_slot {
            *app.kernel.slots.get_or_default(&GC_CURSOR) = next_slot;
        }
        return false;
    }
    next_slot.vms.retain(|id, _| live_win.contains(id));

    let started = rune::time::Instant::now();
    let mut visited = Vec::with_capacity(total_vms);
    let mut full_collected = 0usize;
    let mut ran_any = false;

    for _ in 0..total_vms {
        if full_collected >= MAX_FULL_COLLECT_PER_SWEEP
            || (ran_any && started.elapsed() >= FULL_COLLECT_BUDGET)
        {
            break;
        }
        let (ran, full, dup) = match step_gc_cursor(&mut next_slot.cursor, GcEvent::Sweep { window_vms }) {
            GcDecision::None => break,
            GcDecision::StepWindowHalf(idx) => turn_window_half(plugins, idx, &mut next_slot.vms, &mut visited),
            GcDecision::StepAppHalf { taken } => {
                let (ran, full, actual_app, dup) = turn_one_app_half(&mut visited, started);
                match step_gc_cursor(&mut next_slot.cursor, GcEvent::AppHalfDone { taken, app_vms: actual_app, window_vms }) {
                    GcDecision::StepWindowHalf(idx) => turn_window_half(plugins, idx, &mut next_slot.vms, &mut visited),
                    GcDecision::None | GcDecision::StepAppHalf { .. } => (ran, full, dup),
                }
            }
        };
        ran_any |= ran;
        if full {
            full_collected += 1;
        }
        if dup {
            break;
        }
    }

    // Observe remaining running VMs within the shared wall-clock budget.
    for p in &plugins.list {
        if started.elapsed() >= FULL_COLLECT_BUDGET {
            break;
        }
        let Some(script) = p.script() else { continue };
        let Some(vm_id) = script.vm_id() else { continue };
        if visited.contains(&vm_id) {
            continue;
        }
        let prev = next_slot.vms.get(&vm_id).copied().unwrap_or_default();
        let (ran, _, next) = execute_vm_action(script, &p.half, prev, false);
        next_slot.vms.insert(vm_id, next);
        ran_any |= ran;
    }
    if started.elapsed() < FULL_COLLECT_BUDGET {
        let _ = super::app_half::each(|a| {
            if started.elapsed() >= FULL_COLLECT_BUDGET {
                return None::<()>;
            }
            if let Some(vm_id) = a.script.vm_id()
                && !visited.contains(&vm_id)
            {
                let (ran, _) = run_app_half_vm(a, vm_id, started, false);
                ran_any |= ran;
            }
            None::<()>
        });
    }

    if next_slot != prev_slot {
        *app.kernel.slots.get_or_default(&GC_CURSOR) = next_slot;
    }
    ran_any
}

/// Resets the per-window and shared app-half GC cursors right after [`collect_garbage`] ran on
/// `App::on_rest`, recording each live VM's post-GC watermark so idle VMs are skipped until active.
pub fn reset_gc_cursor(app: &mut crate::App) {
    let now = rune::time::Instant::now();
    let plugins = rune::Tracked::untracked(&app.plugins);
    let prev_slot = app.kernel.slots.try_untracked(&GC_CURSOR).cloned().unwrap_or_default();
    let mut next_slot = GcSlot::default();
    let _ = step_gc_cursor(&mut next_slot.cursor, GcEvent::FullRest);
    for p in &plugins.list {
        if let Some(script) = p.script()
            && !script.is_entered()
            && let Some(vm_id) = script.vm_id()
        {
            let activity = VmActivity::sample(script, &p.half);
            let mut st = VmGcState::Uncollected;
            let _ = step_vm_gc(&mut st, VmGcEvent::Collected { activity, last_bytes: script.memory() });
            next_slot.vms.insert(vm_id, st);
        }
    }
    if next_slot != prev_slot {
        *app.kernel.slots.get_or_default(&GC_CURSOR) = next_slot;
    }
    let mut app_vms = std::collections::HashMap::new();
    let _ = super::app_half::each(|a| {
        if !a.script.is_entered()
            && let Some(vm_id) = a.script.vm_id()
        {
            let activity = VmActivity::sample(&a.script, &a.half);
            let mut st = VmGcState::Uncollected;
            let _ = step_vm_gc(&mut st, VmGcEvent::Collected { activity, last_bytes: a.script.memory() });
            app_vms.insert(vm_id, AppHalfEntry { state: st, last_sampled: now });
        }
        None::<()>
    });
    APP_HALF_GC.with(|c| {
        let mut guard = c.borrow_mut();
        step_app_half_cursor(&mut guard.cursor, AppHalfEvent::FullRest);
        guard.vms = app_vms;
    });
}

/// `App::rest`: every running VM (window halves and app halves) collects its garbage in full,
/// and dynamic icon cache backing tables / per-thread handle caches are trimmed.
pub fn collect_garbage(app: &crate::App) {
    for p in app.plugins.list.iter() { if let Some(s) = p.script() { s.collect_garbage(); } }
    super::app_half::each(|a| { a.script.collect_garbage(); None::<()> });
    crate::plugin_host::icons::trim();
}

/// Notes each running VM's JS heap (window halves and app halves), for [`register_reports`].
#[cfg(feature = "alloc-sites")]
pub fn publish_vms(app: &crate::App) {
    let mut vms: Vec<(String, usize)> = app.plugins.list.iter().filter_map(|p| p.script().map(|s| (p.half.id.to_string(), s.memory()))).collect();
    vms.extend(super::app_half::each(|a| Some((format!("{}@app", a.half.id), a.script.memory()))));
    if let Ok(mut v) = VMS.lock() {
        *v = vms;
    }
}

/// A measuring build's heap dumps (procwatch `alloc-sites`) also list each plugin VM's JS heap
/// and SQLite's own heap, which the allocator sites can't name by plugin or see at all.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
pub fn register_reports() {
    opencode_storage::count_sqlite_memory();
    procwatch::alloc::sites::contribute("plugin-vms", || VMS.lock().map(|v| v.iter().map(|(id, bytes)| format!("vm {bytes} {id}\n")).collect()).unwrap_or_default());
    procwatch::alloc::sites::contribute("sqlite", || {
        let (used, high) = opencode_storage::sqlite_memory();
        format!("sqlite {used} {high}\n")
    });
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    procwatch::alloc::sites::contribute("mimalloc-pages", mimalloc_pages);
}

/// mimalloc's pages by block size: `size <block> <pages> <committed> <live bytes> <OS-committed>`, the slack
/// (committed less live) largest first, then `total` and the same for abandoned pages (a thread
/// that ended; seen only with `MIMALLOC_VISIT_ABANDONED=1`). Read from the dump thread while
/// others allocate, so a measure, not an exact count.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[allow(unsafe_code)]
fn mimalloc_pages() -> String {
    #[repr(C)]
    struct Area { blocks: *mut std::ffi::c_void, reserved: usize, committed: usize, used: usize, block_size: usize, full_block_size: usize, reserved1: *mut std::ffi::c_void }
    type Visit = unsafe extern "C" fn(*const std::ffi::c_void, *const Area, *mut std::ffi::c_void, usize, *mut std::ffi::c_void) -> bool;
    unsafe extern "C" {
        fn mi_heap_main() -> *mut std::ffi::c_void;
        fn mi_heap_visit_blocks(heap: *mut std::ffi::c_void, visit_blocks: bool, visitor: Visit, arg: *mut std::ffi::c_void) -> bool;
        fn mi_heap_visit_abandoned_blocks(heap: *mut std::ffi::c_void, visit_blocks: bool, visitor: Visit, arg: *mut std::ffi::c_void) -> bool;
    }
    unsafe extern "C" fn visit(_: *const std::ffi::c_void, area: *const Area, block: *mut std::ffi::c_void, _: usize, arg: *mut std::ffi::c_void) -> bool {
        // SAFETY: mimalloc passes a live area, and `arg` is the map below, for this call only.
        let (area, by) = unsafe { (&*area, &mut *arg.cast::<std::collections::BTreeMap<usize, [usize; 4]>>()) };
        if block.is_null() {
            let e = by.entry(area.block_size).or_default();
            e[0] += 1;
            e[1] += area.committed;
            e[2] += area.used * area.block_size;
            e[3] += os_committed(area.blocks.addr(), area.reserved);
        }
        true
    }
    let mut out = String::new();
    for (name, abandoned) in [("live", false), ("abandoned", true)] {
        let mut by = std::collections::BTreeMap::<usize, [usize; 4]>::new();
        let arg = (&raw mut by).cast();
        // SAFETY: plain calls into the linked mimalloc; the visitor writes only `by`.
        unsafe { if abandoned { mi_heap_visit_abandoned_blocks(mi_heap_main(), false, visit, arg); } else { mi_heap_visit_blocks(mi_heap_main(), false, visit, arg); } }
        let mut rows: Vec<_> = by.into_iter().collect();
        rows.sort_by_key(|(_, [_, _, u, os])| std::cmp::Reverse(os.saturating_sub(*u)));
        let total = rows.iter().fold([0usize; 4], |t, (_, r)| [t[0] + r[0], t[1] + r[1], t[2] + r[2], t[3] + r[3]]);
        out.push_str(&format!("{name} total {} {} {} {}\n", total[0], total[1], total[2], total[3]));
        for (size, [pages, committed, used, os]) in rows.iter().take(30) {
            out.push_str(&format!("{name} size {size} {pages} {committed} {used} {os}\n"));
        }
    }
    unsafe extern "C" {
        fn mi_stats_print_out(out: unsafe extern "C" fn(*const std::ffi::c_char, *mut std::ffi::c_void), arg: *mut std::ffi::c_void);
    }
    unsafe extern "C" fn line(msg: *const std::ffi::c_char, arg: *mut std::ffi::c_void) {
        if msg.is_null() || arg.is_null() {
            return;
        }
        // SAFETY: mimalloc passes a NUL-terminated message, and `arg` is the string below.
        let (msg, out) = unsafe { (std::ffi::CStr::from_ptr(msg), &mut *arg.cast::<String>()) };
        for l in msg.to_string_lossy().lines() { out.push_str("stats "); out.push_str(l); out.push('\n'); }
    }
    // SAFETY: a plain call into the linked mimalloc; the callback writes only `out`.
    unsafe { mi_stats_print_out(line, (&raw mut out).cast()) };
    out.push_str(&arena_slices());
    out
}

/// Bytes the OS has committed in `[start, start + len)` (0 on Linux where `mimalloc_pages` runs).
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn os_committed(_start: usize, _len: usize) -> usize {
    0
}

/// mimalloc's arenas slice by slice (`mi_arenas_print`, one character per 64 KiB slice), counted
/// by kind: `arena-slices <kind> <slices>`, then the map itself as `arena-map` lines. Kinds: p/f/s
/// pages in use (P/F/S not abandoned), i arena info, m metadata, ~ free and purgeable (committed,
/// purge scheduled), _ free and committed, . free and reserved only.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[allow(unsafe_code)]
fn arena_slices() -> String {
    static MI_OUT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    unsafe extern "C" {
        fn mi_register_output(out: Option<unsafe extern "C" fn(*const std::ffi::c_char, *mut std::ffi::c_void)>, arg: *mut std::ffi::c_void);
        fn mi_arenas_print();
    }
    struct MiOutputReset;
    impl Drop for MiOutputReset {
        fn drop(&mut self) {
            // SAFETY: clears the process-global mimalloc output hook before stack-local `raw` drops.
            unsafe { mi_register_output(None, std::ptr::null_mut()) };
        }
    }
    unsafe extern "C" fn take(msg: *const std::ffi::c_char, arg: *mut std::ffi::c_void) {
        if msg.is_null() || arg.is_null() {
            return;
        }
        // SAFETY: mimalloc passes a NUL-terminated message, and `arg` is `raw` below while `_reset` lives.
        let (msg, out) = unsafe { (std::ffi::CStr::from_ptr(msg), &mut *arg.cast::<String>()) };
        out.push_str(&msg.to_string_lossy());
    }
    let mut raw = String::new();
    {
        let _serial = MI_OUT_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _reset = MiOutputReset;
        // SAFETY: serialized by `MI_OUT_LOCK`; `_reset` clears the process-global output hook on
        // normal exit or unwind before `_serial` unlocks or stack-local `raw` drops.
        unsafe {
            mi_register_output(Some(take), (&raw mut raw).cast());
            mi_arenas_print();
        }
    }
    // Drop the colour escapes (ESC [ ... m).
    let mut plain = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\x1B' { for c in chars.by_ref() { if c == 'm' { break; } } continue; }
        plain.push(c);
    }
    let mut counts = std::collections::BTreeMap::<char, usize>::new();
    let mut out = String::new();
    for line in plain.lines() {
        let body = line.trim_start();
        // Chunk rows start with the chunk's index; their slice characters follow it.
        if body.split_whitespace().next().is_some_and(|w| w.chars().all(|c| c.is_ascii_digit())) {
            for c in body.chars().skip_while(|c| c.is_ascii_digit() || *c == ' ') {
                if "pfsPFSim~_.".contains(c) { *counts.entry(c).or_default() += 1; }
            }
        }
        out.push_str("arena-map ");
        out.push_str(line);
        out.push('\n');
    }
    let mut head: String = counts.iter().map(|(k, n)| format!("arena-slices {k} {n}\n")).collect();
    head.push_str(&out);
    head
}
