//! Linux/other-Unix mimalloc purge cadence and sharp-drop gate for the active sweeps.

use std::cell::Cell;
use std::time::Duration;

pub(super) use super::sweep::FAST_DROP_DELAY_SECS;
use super::sweep::{PeriodicPurgeEvent, PeriodicPurgeGate, step_periodic_purge};

const PURGE_DROP_BYTES: u64 = 8 * 1024 * 1024;
const FAST_PURGE_DROP_BYTES: u64 = 16 * 1024 * 1024;
const FAST_DROP_COOLDOWN: Duration = Duration::from_secs(30);
const FAST_DROP_ARM_TTL: Duration = Duration::from_secs(10);
const PURGE_OVERHEAD_BYTES: u64 = 64 * 1024 * 1024;
/// Quantization hysteresis for updating the intra-sweep peak on `poll`.
const PEAK_HYSTERESIS_BYTES: u64 = 1024 * 1024;
const HIGH_OVERHEAD_SWEEPS: u8 = 2;
const PERIODIC_PURGE_SWEEPS: u8 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PurgeTracker {
    #[default]
    Unprimed,
    Tracking { peak_live: u64, baseline_retained: Option<u64>, soft_sweeps: u8 },
    Uncounted { soft_sweeps: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SweepKind { Periodic, FastDrop }

#[derive(Clone, Copy, Debug)]
enum PurgeEvent {
    ObserveLive(u64),
    ActiveSweep { live: Option<u64>, os_retained: Option<u64>, kind: SweepKind },
    AfterForcePurge { live: Option<u64>, os_retained: Option<u64> },
    ExternalPurge { live: Option<u64> },
    FullRest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PurgeAction { None, Soft, Force }

impl PurgeTracker {
    fn needs_os_retained(self, live: Option<u64>, kind: SweepKind) -> bool {
        let (Some(live), SweepKind::Periodic) = (live, kind) else { return false };
        match self {
            Self::Unprimed => true,
            Self::Tracking { peak_live, baseline_retained, soft_sweeps } => {
                let elapsed = soft_sweeps.saturating_add(1);
                let dropped = peak_live.saturating_sub(live) >= PURGE_DROP_BYTES;
                !dropped && elapsed < PERIODIC_PURGE_SWEEPS
                    && (baseline_retained.is_none() || elapsed >= HIGH_OVERHEAD_SWEEPS)
            }
            Self::Uncounted { soft_sweeps } => {
                (HIGH_OVERHEAD_SWEEPS..PERIODIC_PURGE_SWEEPS).contains(&soft_sweeps.saturating_add(1))
            }
        }
    }

    fn has_sharp_drop(self, live: u64) -> bool {
        matches!(self, Self::Tracking { peak_live, .. } if peak_live.saturating_sub(live) >= FAST_PURGE_DROP_BYTES)
    }
}

fn step_purge(state: &mut PurgeTracker, event: PurgeEvent) -> PurgeAction {
    match (*state, event) {
        (_, PurgeEvent::FullRest) => { *state = PurgeTracker::Unprimed; PurgeAction::None }
        (PurgeTracker::Unprimed, PurgeEvent::ObserveLive(live)) => {
            *state = PurgeTracker::Tracking { peak_live: live, baseline_retained: None, soft_sweeps: 0 };
            PurgeAction::None
        }
        (PurgeTracker::Tracking { peak_live, baseline_retained, soft_sweeps }, PurgeEvent::ObserveLive(live)) => {
            if live >= peak_live.saturating_add(PEAK_HYSTERESIS_BYTES) {
                *state = PurgeTracker::Tracking { peak_live: live, baseline_retained, soft_sweeps };
            }
            PurgeAction::None
        }
        (PurgeTracker::Uncounted { soft_sweeps }, PurgeEvent::ObserveLive(live)) => {
            *state = PurgeTracker::Tracking { peak_live: live, baseline_retained: None, soft_sweeps };
            PurgeAction::None
        }
        (_, PurgeEvent::AfterForcePurge { live: Some(live), os_retained }) => {
            *state = PurgeTracker::Tracking { peak_live: live, baseline_retained: os_retained, soft_sweeps: 0 };
            PurgeAction::None
        }
        (_, PurgeEvent::ExternalPurge { live: Some(live) }) => {
            *state = PurgeTracker::Tracking { peak_live: live, baseline_retained: None, soft_sweeps: 0 };
            PurgeAction::None
        }
        (_, PurgeEvent::AfterForcePurge { live: None, .. } | PurgeEvent::ExternalPurge { live: None }) => {
            *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
            PurgeAction::None
        }
        (cur, PurgeEvent::ActiveSweep { live: Some(live), os_retained, kind }) => {
            let (peak_live, prev_baseline, prev_soft) = match cur {
                PurgeTracker::Unprimed => (live, None, 0),
                PurgeTracker::Tracking { peak_live, baseline_retained, soft_sweeps } => {
                    (peak_live.max(live), baseline_retained, soft_sweeps)
                }
                PurgeTracker::Uncounted { soft_sweeps } => (live, None, soft_sweeps),
            };
            let elapsed = prev_soft.saturating_add(1);
            let dropped = peak_live.saturating_sub(live) >= PURGE_DROP_BYTES;
            let high_overhead = matches!(
                (prev_baseline, os_retained),
                (Some(base), Some(os)) if os.saturating_sub(base) >= PURGE_OVERHEAD_BYTES
            );
            let due_periodic = kind == SweepKind::Periodic
                && (elapsed >= PERIODIC_PURGE_SWEEPS || (high_overhead && elapsed >= HIGH_OVERHEAD_SWEEPS));
            if dropped || due_periodic {
                *state = PurgeTracker::Tracking { peak_live: live, baseline_retained: prev_baseline, soft_sweeps: 0 };
                PurgeAction::Force
            } else {
                let baseline_retained = match (prev_baseline, os_retained) {
                    (Some(base), Some(os)) => Some(base.min(os)),
                    (None, Some(os)) => Some(os),
                    (prev, None) => prev,
                };
                // A rebounded or duplicate fast-drop sweep must not advance the 30 s counter.
                let soft_sweeps = if kind == SweepKind::Periodic { elapsed } else { prev_soft };
                *state = PurgeTracker::Tracking { peak_live, baseline_retained, soft_sweeps };
                PurgeAction::Soft
            }
        }
        (cur, PurgeEvent::ActiveSweep { live: None, kind, .. }) => {
            let prev_soft = match cur {
                PurgeTracker::Unprimed => 0,
                PurgeTracker::Tracking { soft_sweeps, .. } | PurgeTracker::Uncounted { soft_sweeps } => soft_sweeps,
            };
            let elapsed = prev_soft.saturating_add(1);
            if kind == SweepKind::Periodic && elapsed >= PERIODIC_PURGE_SWEEPS {
                *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
                PurgeAction::Force
            } else {
                *state = PurgeTracker::Uncounted { soft_sweeps: if kind == SweepKind::Periodic { elapsed } else { prev_soft } };
                PurgeAction::Soft
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum FastSweepPhase {
    Ready,
    Armed { until: rune::time::Instant },
    Cooling { until: rune::time::Instant },
}

#[derive(Clone, Copy, Debug)]
struct FastSweepGate { epoch: u64, phase: FastSweepPhase }

impl FastSweepGate {
    const fn new() -> Self { Self { epoch: 0, phase: FastSweepPhase::Ready } }
    fn try_arm(&mut self, now: rune::time::Instant) -> Option<u64> {
        let allow = match self.phase {
            FastSweepPhase::Ready => true,
            FastSweepPhase::Armed { until } | FastSweepPhase::Cooling { until } => now >= until,
        };
        if !allow { return None; }
        self.epoch = self.epoch.wrapping_add(1);
        self.phase = FastSweepPhase::Armed { until: now + FAST_DROP_ARM_TTL };
        Some(self.epoch)
    }
    fn claim(&mut self, epoch: u64, now: rune::time::Instant) -> bool {
        if self.epoch == epoch && matches!(self.phase, FastSweepPhase::Armed { .. }) {
            self.phase = FastSweepPhase::Cooling { until: now + FAST_DROP_COOLDOWN };
            true
        } else {
            false
        }
    }
    fn cancel_armed(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if matches!(self.phase, FastSweepPhase::Armed { .. }) { self.phase = FastSweepPhase::Ready; }
    }
}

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