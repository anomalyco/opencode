//! Linux/other-Unix `procwatch` and glibc adapter over
//! `opencode_runtime::machines::memory_reclaim::linux_purge`.

use std::cell::Cell;

pub(super) use opencode_runtime::machines::memory_reclaim::linux_purge::SweepKind;
use opencode_runtime::machines::memory_reclaim::linux_purge::{
    FastSweepGate, PurgeAction, PurgeEvent, PurgeTracker, step_purge,
};
pub(super) use opencode_runtime::machines::memory_reclaim::sweep::FAST_DROP_DELAY_SECS;
use opencode_runtime::machines::memory_reclaim::sweep::{
    PeriodicPurgeEvent, PeriodicPurgeGate, step_periodic_purge,
};

thread_local! {
    static PURGE_TRACKER: Cell<PurgeTracker> = const { Cell::new(PurgeTracker::Unprimed) };
    static FAST_SWEEP: Cell<FastSweepGate> = const { Cell::new(FastSweepGate::new()) };
    static PERIODIC_PURGE: Cell<PeriodicPurgeGate> = const { Cell::new(PeriodicPurgeGate::Ready) };
}

fn sample_live_bytes() -> Option<u64> { procwatch::alloc::live_bytes().map(|b| u64::try_from(b).unwrap_or(0)) }
fn sample_os_retained() -> Option<u64> { let u = procwatch::usage(); u.anonymous_resident.or(u.resident) }
fn with_fast_sweep<R>(f: impl FnOnce(&mut FastSweepGate) -> R) -> R {
    FAST_SWEEP.with(|c| { let mut g = c.get(); let r = f(&mut g); c.set(g); r })
}
fn with_periodic_purge(event: PeriodicPurgeEvent) -> bool {
    PERIODIC_PURGE.with(|c| { let mut g = c.get(); let r = step_periodic_purge(&mut g, event); c.set(g); r })
}
fn step_purge_tls(event: PurgeEvent) -> PurgeAction {
    PURGE_TRACKER.with(|c| { let mut cur = c.get(); let a = step_purge(&mut cur, event); c.set(cur); a })
}

pub(super) fn cancel_fast_sweep() { with_fast_sweep(FastSweepGate::cancel_armed); }
pub(super) fn try_arm_fast_sweep() -> Option<u64> { with_fast_sweep(|g| g.try_arm(rune::time::now())) }
pub(super) fn claim_fast_sweep(epoch: u64) -> bool { with_fast_sweep(|g| g.claim(epoch, rune::time::now())) }

pub(super) fn observe_live_heap() -> bool {
    let Some(live) = sample_live_bytes() else { return false };
    PURGE_TRACKER.with(|cell| {
        let prev = cell.get();
        let mut next = prev;
        let _ = step_purge(&mut next, PurgeEvent::ObserveLive(live));
        if next != prev { cell.set(next); }
        next.has_sharp_drop(live)
    })
}

pub(super) fn run_active_purge(kind: SweepKind) {
    if kind == SweepKind::Periodic && !with_periodic_purge(PeriodicPurgeEvent::Claim { now: rune::time::now() }) {
        return;
    }
    let live = sample_live_bytes();
    let os_retained = PURGE_TRACKER.with(Cell::get).needs_os_retained(live, kind).then(sample_os_retained).flatten();
    match step_purge_tls(PurgeEvent::ActiveSweep { live, os_retained, kind }) {
        PurgeAction::Force => {
            cancel_fast_sweep();
            crate::collect_thread_heap();
            if kind == SweepKind::FastDrop {
                let _ = with_periodic_purge(PeriodicPurgeEvent::ExternalPurge { now: rune::time::now() });
            }
            let post_live = sample_live_bytes();
            let post_os = post_live.and_then(|_| sample_os_retained());
            let _ = step_purge_tls(PurgeEvent::AfterForcePurge { live: post_live, os_retained: post_os });
        }
        PurgeAction::Soft => crate::purge_free_pages_soft(),
        PurgeAction::None => {}
    }
}

pub(super) fn note_external_purge() {
    cancel_fast_sweep();
    let _ = with_periodic_purge(PeriodicPurgeEvent::ExternalPurge { now: rune::time::now() });
    let _ = step_purge_tls(PurgeEvent::ExternalPurge { live: sample_live_bytes() });
}

pub(super) fn note_full_rest() {
    cancel_fast_sweep();
    let _ = with_periodic_purge(PeriodicPurgeEvent::FullRest);
    let _ = step_purge_tls(PurgeEvent::FullRest);
}

/// Bounds glibc's per-thread C-library arenas at startup on Linux/glibc before worker threads
/// spawn, unless the caller explicitly configured `MALLOC_ARENA_MAX` or `GLIBC_TUNABLES`.
/// Four arenas accommodate concurrent Mesa/Vulkan shader-compile, GLib/GIO, and fontconfig
/// threads without letting 30+ app threads allocate unbounded 64 MiB glibc arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub(crate) fn bound_glibc_arenas() {
    const MAX_ARENAS: libc::c_int = 4;
    if std::env::var_os("MALLOC_ARENA_MAX").is_some()
        || std::env::var_os("GLIBC_TUNABLES")
            .is_some_and(|v| v.to_string_lossy().contains("glibc.malloc.arena_max"))
    {
        return;
    }
    // SAFETY: `mallopt(M_ARENA_MAX, 4)` is a standard glibc tuning call invoked once at startup
    // before worker threads spawn; failure is harmless and ignored.
    unsafe { let _ = libc::mallopt(libc::M_ARENA_MAX, MAX_ARENAS); }
}
