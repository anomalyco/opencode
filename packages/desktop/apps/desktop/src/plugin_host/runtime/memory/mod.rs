//! The app process's memory for `Diagnostics:Memory`: what the OS counts and what the app's
//! counting allocator holds.

mod gc_state;

use rustc_hash::FxHashMap;
use serde_json::{Value, json};

pub(crate) use gc_state::GcSlot;
use gc_state::{
    AppHalfCursor, AppHalfEvent, GcDecision, GcEvent, OversizedCursorEvent, OversizedGcEvent,
    OversizedGcGate, VmActivity, VmGcAction, VmGcEvent, VmGcState, step_app_half_cursor,
    step_gc_cursor, step_oversized_cursor, step_oversized_gate, step_vm_gc,
};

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
const ACTIVE_MAX_FULL_COLLECT_PER_SWEEP: usize = 1;

/// Maximum running plugin VMs that execute a full chunk-shrinking `Script::collect_garbage()`
/// during one 5-minute maintenance sweep.
const MAINTENANCE_MAX_FULL_COLLECT_PER_SWEEP: usize = 2;

/// Shared wall-clock budget per active 30-second sweep across full collection and incremental
/// `Session::gc_step()` passes.
const ACTIVE_COLLECT_BUDGET: std::time::Duration = std::time::Duration::from_micros(500);

/// Shared wall-clock budget per 5-minute maintenance sweep across full collections (beyond the
/// first eligible VM) and incremental `Session::gc_step()` passes.
const MAINTENANCE_COLLECT_BUDGET: std::time::Duration = std::time::Duration::from_millis(2);

/// Minimum elapsed time since the most recent UI input dispatch before an active 30-second sweep
/// may trigger a stop-the-world `FullCollect` (falling back to bounded `Session::gc_step()` while
/// busy, scrolling/dragging, or within this quiescence window).
const ACTIVE_FULL_GC_INPUT_QUIET: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GcSweepMode {
    Active,
    Maintenance,
}

fn is_active_gc_interactive(app: &crate::App) -> bool {
    crate::tick::can_throttle(app)
        && (crate::tick::is_persist_frame_busy()
            || crate::tick::is_scroll_or_drag_active()
            || rune::last_input().is_some_and(|at| at.elapsed() < ACTIVE_FULL_GC_INPUT_QUIET))
}

/// Minimum elapsed time between sampling the same shared process-wide `app.js` half across open
/// windows so `N` windows polling asynchronously do not shorten its settle window.
const APP_HALF_MIN_SAMPLE_GAP: std::time::Duration = std::time::Duration::from_secs(25);

#[derive(Clone, Copy, Debug)]
struct AppHalfEntry {
    state: VmGcState,
    last_sampled: rune::time::Instant,
}

#[derive(Default)]
struct AppHalfGcState {
    cursor: AppHalfCursor,
    vms: FxHashMap<u64, AppHalfEntry>,
}

thread_local! {
    static APP_HALF_GC: std::cell::RefCell<AppHalfGcState> = std::cell::RefCell::new(AppHalfGcState::default());
}

#[derive(Clone, Copy, Debug)]
struct ActionOutcome {
    ran: bool,
    full: bool,
    oversized_full: bool,
    next: VmGcState,
}

/// Runs one `VmGcAction` on `script` without holding any external state-map borrow across JS GC.
fn execute_vm_action(
    script: &dyn opencode_plugin_runtime::machines::LiveVm,
    half: &super::plugin::Half,
    prev: VmGcState,
    turn: Option<OversizedGcGate>,
) -> ActionOutcome {
    let Some(raw) = super::engine::as_script(script) else {
        return ActionOutcome { ran: false, full: false, oversized_full: false, next: prev };
    };
    if script.is_entered() {
        return ActionOutcome { ran: false, full: false, oversized_full: false, next: prev };
    }
    let activity = VmActivity::sample(script, half);
    let mut next = prev;
    let ev = match turn {
        Some(oversized) => VmGcEvent::Turn { activity, oversized },
        None => VmGcEvent::Observe { activity },
    };
    match step_vm_gc(&mut next, ev) {
        VmGcAction::Skip => ActionOutcome { ran: false, full: false, oversized_full: false, next },
        VmGcAction::Step => ActionOutcome {
            ran: raw.with_session(|s| s.gc_step()).is_some(),
            full: false,
            oversized_full: false,
            next,
        },
        VmGcAction::FullCollect { oversized } => {
            raw.collect_garbage();
            let last_bytes = script.memory();
            step_vm_gc(&mut next, VmGcEvent::Collected { activity, last_bytes });
            ActionOutcome { ran: true, full: true, oversized_full: oversized, next }
        }
    }
}

fn turn_window_half(
    plugins: &crate::plugin_host::PluginHost,
    idx: usize,
    vms: &mut FxHashMap<u64, VmGcState>,
    cursor_visited: &mut Vec<u64>,
    pre_visited: &[u64],
    oversized_gate: &mut OversizedGcGate,
) -> (bool, bool, bool) {
    let Some((script, half, vm_id)) = plugins
        .list
        .iter()
        .filter_map(|p| p.script().and_then(|s| s.vm_id().map(|id| (s, &*p.half, id))))
        .nth(idx)
    else {
        return (false, false, false);
    };
    if cursor_visited.contains(&vm_id) {
        return (false, false, true);
    }
    cursor_visited.push(vm_id);
    if pre_visited.contains(&vm_id) {
        return (false, false, false);
    }
    let slot = vms.entry(vm_id).or_default();
    let out = execute_vm_action(script, half, *slot, Some(*oversized_gate));
    *slot = out.next;
    if out.oversized_full {
        step_oversized_gate(oversized_gate, OversizedGcEvent::Consumed);
    }
    (out.ran, out.full, false)
}

fn run_app_half_vm(
    a: &super::app_half::AppHalf,
    vm_id: u64,
    now: rune::time::Instant,
    turn: Option<OversizedGcGate>,
) -> (bool, bool, bool) {
    let existing = APP_HALF_GC.with(|c| c.borrow().vms.get(&vm_id).copied());
    if let Some(entry) = existing
        && !(turn == Some(OversizedGcGate::Available)
            && entry.state.is_oversized_dirty()
            && entry.state.has_deferred_budget())
        && now.saturating_duration_since(entry.last_sampled) < APP_HALF_MIN_SAMPLE_GAP
    {
        return (false, false, false);
    }
    let prev = existing.map_or(VmGcState::Uncollected, |e| e.state);
    let out = execute_vm_action(&*a.script, &a.half, prev, turn);
    APP_HALF_GC.with(|c| {
        c.borrow_mut().vms.insert(vm_id, AppHalfEntry { state: out.next, last_sampled: now });
    });
    (out.ran, out.full, out.oversized_full)
}

fn visit_app_half_at(target: usize, mut f: impl FnMut(&super::app_half::AppHalf, u64)) -> usize {
    let mut total = 0usize;
    super::app_half::each(|a| {
        let vm_id = a.script.vm_id()?;
        if total == target {
            f(a, vm_id);
        }
        total += 1;
        None::<()>
    });
    total
}

fn turn_one_app_half(
    cursor_visited: &mut Vec<u64>,
    pre_visited: &[u64],
    now: rune::time::Instant,
    oversized_gate: &mut OversizedGcGate,
) -> (bool, bool, usize, bool) {
    let target = APP_HALF_GC.with(|c| c.borrow().cursor.index());
    let mut picked: Option<(bool, bool, bool, bool)> = None;
    let gate = *oversized_gate;
    let mut run_at = |a: &super::app_half::AppHalf, vm_id: u64| {
        if cursor_visited.contains(&vm_id) {
            picked = Some((false, false, false, true));
            return;
        }
        cursor_visited.push(vm_id);
        if pre_visited.contains(&vm_id) {
            picked = Some((false, false, false, false));
            return;
        }
        let (ran, full, oversized_full) = run_app_half_vm(a, vm_id, now, Some(gate));
        picked = Some((ran, full, oversized_full, false));
    };
    let total = visit_app_half_at(target, &mut run_at);
    if total == 0 {
        APP_HALF_GC.with(|c| step_app_half_cursor(&mut c.borrow_mut().cursor, AppHalfEvent::Empty));
        return (false, false, 0, false);
    }
    // Live app-half list shrank past `target`; wrap to index 0 on this turn.
    let at = if target < total {
        target
    } else {
        visit_app_half_at(0, &mut run_at);
        0
    };
    APP_HALF_GC.with(|c| {
        step_app_half_cursor(&mut c.borrow_mut().cursor, AppHalfEvent::Stepped { visited: at, total });
    });
    let (ran, full, oversized_full, dup) = picked.unwrap_or((false, false, false, false));
    if oversized_full {
        step_oversized_gate(oversized_gate, OversizedGcEvent::Consumed);
    }
    (ran, full, total, dup)
}

/// 5-minute maintenance escape hatch: rotates fairly across `[window_halves..., app_halves...]`
/// via `GcSlot::oversized_cursor` so at most one settled (or `>= MAX_DIRTY_DEFER_SWEEPS`)
/// oversized `Dirty` VM (`last_bytes > 2 MiB`) runs `FullCollect` per maintenance pass without
/// 30-second active-cursor resonance or starvation behind smaller dirty VMs.
#[allow(clippy::too_many_arguments)]
fn run_oversized_escape_hatch(
    plugins: &crate::plugin_host::PluginHost,
    window_vms: usize,
    total_vms: usize,
    next_slot: &mut GcSlot,
    pre_visited: &mut Vec<u64>,
    oversized_gate: &mut OversizedGcGate,
    started: rune::time::Instant,
    budget: std::time::Duration,
) -> (bool, usize) {
    if *oversized_gate != OversizedGcGate::Available || total_vms == 0 {
        return (false, 0);
    }
    let start_idx = next_slot.oversized_cursor.index();
    let mut ran_any = false;
    for offset in 0..total_vms {
        let pos = (start_idx + offset) % total_vms;
        if pos < window_vms {
            let Some((script, half, vm_id)) = plugins
                .list
                .iter()
                .filter_map(|p| p.script().and_then(|s| s.vm_id().map(|id| (s, &*p.half, id))))
                .nth(pos)
            else {
                continue;
            };
            let prev = next_slot.vms.get(&vm_id).copied().unwrap_or_default();
            if !prev.is_oversized_dirty() || pre_visited.contains(&vm_id) {
                continue;
            }
            pre_visited.push(vm_id);
            let out = execute_vm_action(script, half, prev, Some(*oversized_gate));
            next_slot.vms.insert(vm_id, out.next);
            ran_any |= out.ran;
            if out.full {
                step_oversized_gate(oversized_gate, OversizedGcEvent::Consumed);
                step_oversized_cursor(
                    &mut next_slot.oversized_cursor,
                    OversizedCursorEvent::Stepped { visited: pos, total: total_vms },
                );
                return (ran_any, 1);
            }
        } else {
            let app_idx = pos - window_vms;
            let mut full = false;
            let gate = *oversized_gate;
            let _ = visit_app_half_at(app_idx, |a, vm_id| {
                if pre_visited.contains(&vm_id) {
                    return;
                }
                let is_candidate = APP_HALF_GC.with(|c| {
                    c.borrow().vms.get(&vm_id).is_some_and(|e| e.state.is_oversized_dirty())
                });
                if !is_candidate {
                    return;
                }
                pre_visited.push(vm_id);
                let (ran, ran_full, _) = run_app_half_vm(a, vm_id, started, Some(gate));
                ran_any |= ran;
                full = ran_full;
            });
            if full {
                step_oversized_gate(oversized_gate, OversizedGcEvent::Consumed);
                step_oversized_cursor(
                    &mut next_slot.oversized_cursor,
                    OversizedCursorEvent::Stepped { visited: pos, total: total_vms },
                );
                return (ran_any, 1);
            }
        }
        if ran_any && started.elapsed() >= budget {
            break;
        }
    }
    (ran_any, 0)
}

fn store_gc_slot(app: &mut crate::App, prev: &GcSlot, next: GcSlot) {
    if next != *prev {
        *app.kernel.slots.get_or_default(&GC_CURSOR) = next;
    }
}

fn collected_vm_state(
    script: &dyn opencode_plugin_runtime::machines::LiveVm,
    half: &super::plugin::Half,
) -> Option<(u64, VmGcState)> {
    if script.is_entered() {
        return None;
    }
    let vm_id = script.vm_id()?;
    let mut st = VmGcState::Uncollected;
    step_vm_gc(
        &mut st,
        VmGcEvent::Collected { activity: VmActivity::sample(script, half), last_bytes: script.memory() },
    );
    Some((vm_id, st))
}

pub(crate) static GC_CURSOR: opencode_kernel::Slot<GcSlot> = opencode_kernel::Slot::new();

/// Active 30-second sweep: skips completely when `input_waiting` is true; when quiet (not busy,
/// scrolling/dragging, or within [`ACTIVE_FULL_GC_INPUT_QUIET`]), shrinks at most
/// [`ACTIVE_MAX_FULL_COLLECT_PER_SWEEP`] (`1`) warmed, settled (or continuously dirty) plugin VM
/// (`<= 2 MiB`) via `Script::collect_garbage()` (`GcShrinkMode::Full`, `4k`-slot floor,
/// supplementing `gc_live_exit` `Idle` `8k`-slot floor) within [`ACTIVE_COLLECT_BUDGET`]
/// (`500 µs`), and advances remaining uncollected/dirty VMs with bounded `Session::gc_step()`
/// while budget remains (falling back to incremental `Session::gc_step()` only during interactive
/// frames). Writes `GC_CURSOR` only when the cursor or a VM state actually changed.
pub fn collect_garbage_active(app: &mut crate::App, input_waiting: bool) -> bool {
    super::engine::ready(app).is_some_and(|e| (e.collect_garbage_sweep)(app, input_waiting, false))
}

/// 5-minute `SweepMode::Maintenance` PsychoScript GC pass: permits up to
/// [`MAINTENANCE_MAX_FULL_COLLECT_PER_SWEEP`] (`2`) full collections within
/// [`MAINTENANCE_COLLECT_BUDGET`] (`2 ms`), including at most **one** settled (or
/// `>= MAX_DIRTY_DEFER_SWEEPS`) oversized `Dirty` VM (`last_bytes > 2 MiB`), so large plugin VMs
/// drain stranded `8k–64k`-slot arena chunks without requiring a 10-second `App::on_rest`.
pub fn collect_garbage_maintenance(app: &mut crate::App, input_waiting: bool) -> bool {
    super::engine::ready(app).is_some_and(|e| (e.collect_garbage_sweep)(app, input_waiting, true))
}

pub(super) fn collect_garbage_sweep_impl(app: &mut crate::App, input_waiting: bool, maintenance: bool) -> bool {
    let mode = if maintenance { GcSweepMode::Maintenance } else { GcSweepMode::Active };
    collect_garbage_sweep(app, input_waiting, mode)
}

fn collect_garbage_sweep(
    app: &mut crate::App,
    input_waiting: bool,
    mode: GcSweepMode,
) -> bool {
    if input_waiting {
        return false;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let live_win: Vec<u64> = plugins
        .list
        .iter()
        .filter_map(|p| p.script().and_then(opencode_plugin_runtime::machines::LiveVm::vm_id))
        .collect();
    let live_app: Vec<u64> = super::app_half::each(|a| a.script.vm_id());
    let (window_vms, app_vms) = (live_win.len(), live_app.len());
    let total_vms = window_vms + app_vms;
    APP_HALF_GC.with(|c| c.borrow_mut().vms.retain(|id, _| live_app.contains(id)));

    let prev_slot = app.kernel.slots.try_untracked(&GC_CURSOR).cloned().unwrap_or_default();
    let mut next_slot = prev_slot.clone();
    if total_vms == 0 {
        step_gc_cursor(&mut next_slot.cursor, GcEvent::FullRest);
        step_oversized_cursor(&mut next_slot.oversized_cursor, OversizedCursorEvent::FullRest);
        next_slot.vms.clear();
        store_gc_slot(app, &prev_slot, next_slot);
        return false;
    }
    next_slot.vms.retain(|id, _| live_win.contains(id));
    trim_pty_handles(app, mode == GcSweepMode::Maintenance, false);
    step_oversized_cursor(
        &mut next_slot.oversized_cursor,
        OversizedCursorEvent::Clamp { total: total_vms },
    );

    let (mut oversized_gate, max_full_collect, budget) = match mode {
        GcSweepMode::Maintenance => (
            OversizedGcGate::Available,
            MAINTENANCE_MAX_FULL_COLLECT_PER_SWEEP,
            MAINTENANCE_COLLECT_BUDGET,
        ),
        GcSweepMode::Active => {
            let max_full = if is_active_gc_interactive(app) {
                0
            } else {
                ACTIVE_MAX_FULL_COLLECT_PER_SWEEP
            };
            (OversizedGcGate::Blocked, max_full, ACTIVE_COLLECT_BUDGET)
        }
    };
    let started = rune::time::Instant::now();
    let mut pre_visited = Vec::new();
    let (mut ran_any, mut full_collected) = run_oversized_escape_hatch(
        plugins,
        window_vms,
        total_vms,
        &mut next_slot,
        &mut pre_visited,
        &mut oversized_gate,
        started,
        budget,
    );
    let mut cursor_visited =
        if max_full_collect > 0 { Vec::with_capacity(total_vms) } else { Vec::new() };

    for _ in 0..total_vms {
        if full_collected >= max_full_collect {
            break;
        }
        let budget_exhausted = match mode {
            GcSweepMode::Active => started.elapsed() >= budget,
            GcSweepMode::Maintenance => ran_any && started.elapsed() >= budget,
        };
        if budget_exhausted {
            break;
        }
        let (ran, full, dup) =
            match step_gc_cursor(&mut next_slot.cursor, GcEvent::Sweep { window_vms }) {
                GcDecision::None => break,
                GcDecision::StepWindowHalf(idx) => turn_window_half(
                    plugins,
                    idx,
                    &mut next_slot.vms,
                    &mut cursor_visited,
                    &pre_visited,
                    &mut oversized_gate,
                ),
                GcDecision::StepAppHalf { taken } => {
                    let (ran, full, actual_app, dup) = turn_one_app_half(
                        &mut cursor_visited,
                        &pre_visited,
                        started,
                        &mut oversized_gate,
                    );
                    match step_gc_cursor(
                        &mut next_slot.cursor,
                        GcEvent::AppHalfDone { taken, app_vms: actual_app, window_vms },
                    ) {
                        GcDecision::StepWindowHalf(idx) => turn_window_half(
                            plugins,
                            idx,
                            &mut next_slot.vms,
                            &mut cursor_visited,
                            &pre_visited,
                            &mut oversized_gate,
                        ),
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
        if started.elapsed() >= budget {
            break;
        }
        let Some(script) = p.script() else { continue };
        let Some(vm_id) = script.vm_id() else { continue };
        if pre_visited.contains(&vm_id) || cursor_visited.contains(&vm_id) {
            continue;
        }
        let slot = next_slot.vms.entry(vm_id).or_default();
        let out = execute_vm_action(script, &p.half, *slot, None);
        *slot = out.next;
        ran_any |= out.ran;
    }
    if started.elapsed() < budget {
        super::app_half::each(|a| {
            if started.elapsed() < budget
                && let Some(vm_id) = a.script.vm_id()
                && !pre_visited.contains(&vm_id)
                && !cursor_visited.contains(&vm_id)
            {
                let (ran, _, _) = run_app_half_vm(a, vm_id, started, None);
                ran_any |= ran;
            }
            None::<()>
        });
    }

    store_gc_slot(app, &prev_slot, next_slot);
    ran_any
}

/// Resets the per-window and shared app-half GC cursors right after [`collect_garbage`] ran on
/// `App::on_rest`, recording each live VM's post-GC watermark so idle VMs are skipped until active.
pub fn reset_gc_cursor(app: &mut crate::App) {
    if let Some(eng) = super::engine::ready(app) { (eng.reset_gc_cursor)(app); }
}

pub(super) fn reset_gc_cursor_impl(app: &mut crate::App) {
    let now = rune::time::Instant::now();
    let plugins = rune::Tracked::untracked(&app.plugins);
    let prev_slot = app.kernel.slots.try_untracked(&GC_CURSOR).cloned().unwrap_or_default();
    let mut next_slot = GcSlot::default();
    step_gc_cursor(&mut next_slot.cursor, GcEvent::FullRest);
    step_oversized_cursor(&mut next_slot.oversized_cursor, OversizedCursorEvent::FullRest);
    for p in &plugins.list {
        if let Some((vm_id, st)) = p.script().and_then(|s| collected_vm_state(s, &p.half)) {
            next_slot.vms.insert(vm_id, st);
        }
    }
    store_gc_slot(app, &prev_slot, next_slot);
    let mut app_vms = FxHashMap::default();
    super::app_half::each(|a| {
        if let Some((vm_id, st)) = collected_vm_state(&*a.script, &a.half) {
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
    if let Some(eng) = super::engine::ready(app) { (eng.collect_garbage)(app); }
}

fn trim_pty_handles(app: &crate::App, clear_app_halves: bool, full_rest: bool) {
    if !crate::plugin_host::native::terminal::has_cached_handles() {
        return;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    for p in plugins.list.iter() {
        if let Some(vm) = p.script()
            && !vm.is_entered()
            && let Some(s) = super::engine::as_script(vm)
        {
            s.with_session(|sess| {
                crate::plugin_host::native::terminal::trim_session(sess, Some(app), full_rest);
            });
        }
    }
    if clear_app_halves {
        super::app_half::each(|a| {
            if !a.script.is_entered()
                && let Some(s) = super::engine::as_script(&*a.script)
            {
                s.with_session(|sess| {
                    crate::plugin_host::native::terminal::trim_session(sess, None, full_rest);
                });
            }
            None::<()>
        });
    }
}

pub(super) fn collect_garbage_impl(app: &crate::App) {
    trim_pty_handles(app, true, true);
    for p in app.plugins.list.iter() { if let Some(s) = p.script().and_then(super::engine::as_script) { s.collect_garbage(); } }
    super::app_half::each(|a| { if let Some(s) = super::engine::as_script(&*a.script) { s.collect_garbage(); } None::<()> });
    crate::plugin_host::icons::trim();
}

/// Notes each running VM's JS heap (window halves and app halves), for [`register_reports`].
#[cfg(feature = "alloc-sites")]
pub fn publish_vms(app: &crate::App) {
    let mut vms: Vec<(String, usize)> = app.plugins.list.iter().filter_map(|p| p.script().map(|s| (p.half.id.to_string(), s.memory()))).collect();
    vms.extend(super::app_half::each(|a| Some((format!("{}@app", a.half.id), a.script.memory()))));
    let guard = VMS.lock();
    if let Ok(mut v) = guard {
        *v = vms;
    }
}

/// A measuring build's heap dumps (procwatch `alloc-sites`) also list each plugin VM's JS heap
/// and SQLite's own heap, which the allocator sites can't name by plugin or see at all.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
pub fn register_reports() {
    opencode_storage::count_sqlite_memory();
    procwatch::alloc::sites::contribute("plugin-vms", || {
        let guard = VMS.lock();
        guard.map(|v| v.iter().map(|(id, bytes)| format!("vm {bytes} {id}\n")).collect()).unwrap_or_default()
    });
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
    use std::fmt::Write as _;
    let mut out = String::new();
    for (name, abandoned) in [("live", false), ("abandoned", true)] {
        let mut by = std::collections::BTreeMap::<usize, [usize; 4]>::new();
        let arg = (&raw mut by).cast();
        // SAFETY: plain calls into the linked mimalloc; the visitor writes only `by`.
        unsafe { if abandoned { mi_heap_visit_abandoned_blocks(mi_heap_main(), false, visit, arg); } else { mi_heap_visit_blocks(mi_heap_main(), false, visit, arg); } }
        let mut rows: Vec<_> = by.into_iter().collect();
        rows.sort_unstable_by_key(|(size, [_, _, u, os])| (std::cmp::Reverse(os.saturating_sub(*u)), *size));
        let total = rows.iter().fold([0usize; 4], |t, (_, r)| [t[0] + r[0], t[1] + r[1], t[2] + r[2], t[3] + r[3]]);
        writeln!(out, "{name} total {} {} {} {}", total[0], total[1], total[2], total[3]).ok();
        for (size, [pages, committed, used, os]) in rows.iter().take(30) {
            writeln!(out, "{name} size {size} {pages} {committed} {used} {os}").ok();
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
