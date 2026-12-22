//! Windows TLS, `procwatch`, and background-worker adapter over
//! `opencode_runtime::machines::memory_reclaim::win_optimize`.

use std::cell::Cell;
use std::sync::Mutex;

pub(super) use opencode_runtime::machines::memory_reclaim::win_optimize::{
    INPUT_QUIET_SECS, SweepKind,
};
use opencode_runtime::machines::memory_reclaim::win_optimize::{
    Effect, Event, InputQuiet, OsSample, PostBootEffect, PostBootEvent, PostBootState, State,
    VIEW_CLOSE_OPTIMIZE_COOLDOWN, step, step_post_boot,
};
use rune::time::Instant;

use crate::shell::perf::process::MaintenanceReclaimKind;

#[derive(Clone, Copy, Debug)]
struct CompactDone {
    finished_at: Instant,
    live: Option<u64>,
    os: OsSample,
}

static COMPACT_DONE: Mutex<Option<CompactDone>> = Mutex::new(None);

thread_local! {
    static GATE: Cell<State> = const { Cell::new(State::Idle) };
    static POST_BOOT: Cell<PostBootState> = const { Cell::new(PostBootState::WaitingReady) };
    static INPUT_QUIET_STATE: Cell<InputQuiet> = const { Cell::new(InputQuiet::Quiet) };
    static VIEW_CLOSE_READY_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn take_compact_done() -> Option<CompactDone> {
    let mut slot = COMPACT_DONE.lock().unwrap_or_else(|e| e.into_inner());
    slot.take()
}

fn store_compact_done(done: CompactDone) {
    let mut slot = COMPACT_DONE.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(done);
}

fn sample_live_bytes() -> Option<u64> {
    procwatch::alloc::live_bytes().and_then(|b| u64::try_from(b).ok())
}

/// Reads `anonymous_resident` (`PrivateWorkingSetSize`) and `private_commit` (`PrivateUsage`) in
/// one `K32GetProcessMemoryInfo` call with zero heap allocations.
fn sample_os_memory() -> OsSample {
    let usage = procwatch::memory_usage();
    OsSample {
        anon: usage.anonymous_resident,
        private_commit: usage.private_commit,
    }
}

fn step_gate(ev: Event) -> Effect {
    GATE.with(|c| {
        let mut s = c.get();
        let eff = step(&mut s, ev);
        c.set(s);
        eff
    })
}

fn drain_completed() {
    if let Some(done) = take_compact_done() {
        let _ = step_gate(Event::CompactFinished {
            finished_at: done.finished_at,
            live: done.live,
            os: done.os,
        });
    }
}

#[derive(Clone, Copy)]
enum CompactOutcome {
    Aborted,
    Sampled {
        live: Option<u64>,
        os: OsSample,
    },
}

struct FinishGuard(CompactOutcome);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let finished_at = rune::time::now();
        let (live, os) = match self.0 {
            CompactOutcome::Aborted => (None, OsSample::default()),
            CompactOutcome::Sampled { live, os } => (live, os),
        };
        store_compact_done(CompactDone { finished_at, live, os });
        crate::shell::perf::process::note_compact_finished(finished_at);
    }
}

fn mark_post_boot_done() {
    POST_BOOT.with(|c| {
        let mut s = c.get();
        let _ = step_post_boot(&mut s, PostBootEvent::Spawned);
        c.set(s);
    });
}

fn spawn_compact_bg(now: Instant, kind: MaintenanceReclaimKind) -> bool {
    crate::shell::perf::process::note_compact_started(now, kind);
    if !crate::compact_windows_heap_bg(move |compact_now| {
        let mut guard = FinishGuard(CompactOutcome::Aborted);
        compact_now();
        let live = sample_live_bytes();
        let os = live.map(|_| sample_os_memory()).unwrap_or_default();
        guard.0 = CompactOutcome::Sampled { live, os };
    }) {
        crate::shell::perf::process::note_compact_cancelled();
        let _ = step_gate(Event::SpawnBusy);
        return false;
    }
    true
}

pub(super) fn note_input_activity() {
    INPUT_QUIET_STATE.with(|c| {
        c.set(InputQuiet::Recent {
            at: rune::time::now(),
        })
    });
}

/// Passive poll hook driving the one-shot post-boot `SegmentHeap` optimize + default-heap compact
/// baseline 15 s after launch ready (1 ns TLS fast-path no-op once spawned).
pub(super) fn poll_post_boot(launch_ready: bool, window_input_quiet: bool) {
    if POST_BOOT.with(Cell::get) == PostBootState::Done {
        return;
    }
    drain_completed();
    let now = rune::time::now();
    let input_quiet = window_input_quiet && INPUT_QUIET_STATE.with(|c| c.get().is_quiet_at(now));
    let gate_busy = matches!(GATE.with(Cell::get), State::InFlight { .. });
    let eff = POST_BOOT.with(|c| {
        let mut s = c.get();
        let e = step_post_boot(&mut s, PostBootEvent::Poll { ready: launch_ready, now, input_quiet, gate_busy });
        c.set(s);
        e
    });
    if eff == PostBootEffect::TryCompact {
        let live = sample_live_bytes();
        let os = live.map(|_| sample_os_memory()).unwrap_or_default();
        if step_gate(Event::PostBoot { now, live, os }) == Effect::Compact
            && spawn_compact_bg(now, MaintenanceReclaimKind::WinPostBootCompact)
        {
            mark_post_boot_done();
        }
    }
}

pub(super) fn on_sweep(kind: SweepKind, window_input_quiet: bool) {
    drain_completed();
    if matches!(GATE.with(Cell::get), State::InFlight { .. }) {
        return;
    }
    let now = rune::time::now();
    let input_quiet = window_input_quiet && INPUT_QUIET_STATE.with(|c| c.get().is_quiet_at(now));
    let live = sample_live_bytes();
    let os = live.map(|_| sample_os_memory()).unwrap_or_default();
    match step_gate(Event::Sweep {
        kind,
        now,
        input_quiet,
        live,
        os,
    }) {
        Effect::None => {}
        Effect::Optimize => crate::optimize_windows_heaps_bg(),
        Effect::Compact => {
            let reclaim_kind = match kind {
                SweepKind::Maintenance => MaintenanceReclaimKind::MaintenanceSweep,
                SweepKind::Active => MaintenanceReclaimKind::WinHeapCompact,
            };
            if spawn_compact_bg(now, reclaim_kind) {
                mark_post_boot_done();
            }
        }
    }
}

/// Returns `true` when `App::on_rest` may run synchronous `purge_free_pages()` without contending
/// with an in-flight active compaction or violating the shared 90 s process-wide cooldown.
pub(super) fn can_rest_compact() -> bool {
    drain_completed();
    let now = rune::time::now();
    match GATE.with(Cell::get) {
        State::InFlight { .. } => false,
        State::Armed {
            compact_ready_at, ..
        } => now >= compact_ready_at,
        State::Idle | State::DeferredCompact { .. } => true,
    }
}

/// Schedules one guarded off-UI `HeapOptimizeResources` pass on explicit heavy view/tab close,
/// coalesced across burst closes and skipped whenever a Windows heap worker is already in flight.
pub(super) fn on_view_closed() {
    drain_completed();
    if matches!(GATE.with(Cell::get), State::InFlight { .. }) {
        return;
    }
    let now = rune::time::now();
    if !VIEW_CLOSE_READY_AT.with(|c| c.get().is_none_or(|due| now >= due)) {
        return;
    }
    if step_gate(Event::ViewClosed { now }) == Effect::Optimize {
        VIEW_CLOSE_READY_AT.with(|c| c.set(Some(now + VIEW_CLOSE_OPTIMIZE_COOLDOWN)));
        crate::optimize_windows_heaps_bg();
    }
}

pub(super) fn on_full_rest() {
    drain_completed();
    mark_post_boot_done();
    INPUT_QUIET_STATE.with(|c| c.set(InputQuiet::Quiet));
    let _ = step_gate(Event::FullRest {
        now: rune::time::now(),
        live: sample_live_bytes(),
    });
}
