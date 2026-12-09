//! Memory reclamation across active and parked servers: runs on `App::rest`, immediately on
//! tab close / tab switch, and on a quiet 30-second periodic sweep while active so animations
//! (such as the Thinking spinner or blinking caret) never block reclamation indefinitely.

mod keep;

use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use self::keep::{
    ServerKeep, UserRetainEvent, UserRetainState, collect_active_candidates, collect_all_kept,
    hash_transcript_key, push_surviving_hashes, retain_global_user_messages, run_user_retain,
    stale_slot_keys, step_user_retain,
};
use crate::{App, Route, files, windows};

/// Periodic quiet sweep cadence while the window is active and `App::on_rest` cannot fire.
const SWEEP_INTERVAL_SECS: f64 = 30.0;

/// Minimum live-heap drop from the tracked peak since the last forced purge that triggers
/// `mi_collect(true)` on the active 30-second sweep.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const PURGE_DROP_BYTES: u64 = 8 * 1024 * 1024;

/// Sharp live-heap drop from the tracked peak that shortens the pending 30-second sweep to
/// [`FAST_DROP_DELAY_SECS`] so freed multi-MiB bursts return to the OS promptly while active.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const FAST_PURGE_DROP_BYTES: u64 = 16 * 1024 * 1024;

/// Debounce delay (seconds) before running an accelerated post-drop sweep.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const FAST_DROP_DELAY_SECS: f64 = 5.0;

/// Minimum interval between accelerated post-drop sweeps across all windows (30 s).
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const FAST_DROP_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

/// Expiry for an armed cross-window fast-drop lease if the arming window closes before waking.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const FAST_DROP_ARM_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Growth of OS private retained bytes above the post-purge baseline that accelerates periodic
/// forced `mi_collect(true)` purges from 120 s (4 sweeps) to 60 s (2 sweeps).
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const PURGE_OVERHEAD_BYTES: u64 = 64 * 1024 * 1024;

/// Quantization hysteresis for updating the intra-sweep peak on `poll` so tiny per-frame
/// allocations do not repeatedly write `PURGE_TRACKER` while multi-MiB bursts are captured.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const PEAK_HYSTERESIS_BYTES: u64 = 1024 * 1024;

/// Forced purge interval (in 30 s sweeps) when OS growth above baseline meets
/// `PURGE_OVERHEAD_BYTES` (60 s).
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const HIGH_OVERHEAD_SWEEPS: u8 = 2;

/// Maximum consecutive 30 s active sweeps before running a periodic forced `mi_collect(true)`
/// purge even without a sharp live-heap drop (120 s).
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
const PERIODIC_PURGE_SWEEPS: u8 = 4;

/// Explicit state machine governing whether an active 30-second sweep performs a soft
/// (`mi_collect(false)`) or forced (`mi_collect(true)`) mimalloc purge.
///
/// Stored once on the UI thread in [`PURGE_TRACKER`] so multiple open windows share a single
/// purge cadence (one heap drop never triggers duplicate forced purges across windows, and a full
/// rest or tab close in one window resets the tracker for every window). Preserved across
/// `active == false` 30 s disarm ticks so intermittent interactive use without a 10 s `on_rest`
/// still hits the 60 s / 120 s forced purge cadence.
///
/// `baseline_retained` stores OS private footprint/commit sampled right after a forced purge (or
/// on the first active sweep after start/rest) so static driver/VRAM mappings do not permanently
/// pin the 60 s high-overhead branch. Windows `HeapCompact(GetProcessHeap(), 0)` stays strictly on
/// `App::on_rest` so active frames and tab closes never stall on `SegmentHeap` scavenging
/// (1.2-6.8 ms vs ~4 us no-op on the legacy NT heap; see PR #2496 and #2685).
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PurgeTracker {
    /// No active heap sample or sweep recorded since start or the last full rest.
    #[default]
    Unprimed,
    /// Counting allocator active: holds the live-heap peak since the last forced purge, the
    /// post-purge private OS baseline (when anchored), and consecutive soft sweeps elapsed.
    Tracking {
        peak_live: u64,
        baseline_retained: Option<u64>,
        soft_sweeps: u8,
    },
    /// Counting allocator unavailable: falls back to the fixed periodic forced-purge cadence.
    Uncounted { soft_sweeps: u8 },
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepKind {
    Periodic,
    FastDrop,
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug)]
enum PurgeEvent {
    /// Lightweight per-poll live-heap observation from relaxed atomics (zero syscalls).
    ObserveLive(u64),
    /// Active sweep completed eviction and incremental plugin GC.
    ActiveSweep { live: Option<u64>, os_retained: Option<u64>, kind: SweepKind },
    /// Forced `mi_collect(true)` just finished; anchor the post-purge private OS baseline.
    AfterForcePurge { live: Option<u64>, os_retained: Option<u64> },
    /// An out-of-band full purge (such as tab close) already ran `mi_collect(true)`.
    ExternalPurge { live: Option<u64> },
    /// Full `App::on_rest` completed; reset without calling `procwatch::usage()` synchronously.
    FullRest,
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PurgeAction {
    None,
    Soft,
    Force,
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
impl PurgeTracker {
    /// Returns `true` when `step_purge` needs an OS private-memory sample — either to anchor an
    /// unprimed post-rest baseline on sweep 1 or to test overhead on sweeps 2..4 (skipping drops
    /// and sweep 4 where `Force` runs unconditionally).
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

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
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
                let soft_sweeps = match kind {
                    SweepKind::Periodic => elapsed,
                    // A rebounded or duplicate fast-drop sweep must not advance the 30 s counter.
                    SweepKind::FastDrop => prev_soft,
                };
                *state = PurgeTracker::Tracking { peak_live, baseline_retained, soft_sweeps };
                PurgeAction::Soft
            }
        }
        (cur, PurgeEvent::ActiveSweep { live: None, kind, .. }) => {
            let prev_soft = match cur {
                PurgeTracker::Unprimed => 0,
                PurgeTracker::Tracking { soft_sweeps, .. }
                | PurgeTracker::Uncounted { soft_sweeps } => soft_sweeps,
            };
            let elapsed = prev_soft.saturating_add(1);
            if kind == SweepKind::Periodic && elapsed >= PERIODIC_PURGE_SWEEPS {
                *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
                PurgeAction::Force
            } else {
                let soft_sweeps = if kind == SweepKind::Periodic { elapsed } else { prev_soft };
                *state = PurgeTracker::Uncounted { soft_sweeps };
                PurgeAction::Soft
            }
        }
    }
}

/// Process-wide (UI-thread) gate deduplicating accelerated 5 s drop sweeps across windows and
/// enforcing a 30 s cooldown against sawtooth live-heap rebounds.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug)]
enum FastSweepPhase {
    Ready,
    Armed { until: rune::time::Instant },
    Cooling { until: rune::time::Instant },
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
#[derive(Clone, Copy, Debug)]
struct FastSweepGate {
    epoch: u64,
    phase: FastSweepPhase,
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
impl FastSweepGate {
    const fn new() -> Self {
        Self { epoch: 0, phase: FastSweepPhase::Ready }
    }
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
        if matches!(self.phase, FastSweepPhase::Armed { .. }) {
            self.phase = FastSweepPhase::Ready;
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
thread_local! {
    static PURGE_TRACKER: std::cell::Cell<PurgeTracker> = const { std::cell::Cell::new(PurgeTracker::Unprimed) };
    static FAST_SWEEP: std::cell::Cell<FastSweepGate> = const { std::cell::Cell::new(FastSweepGate::new()) };
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn sample_live_bytes() -> Option<u64> {
    procwatch::alloc::live_bytes().map(|b| u64::try_from(b).unwrap_or(0))
}

/// Private process memory sample: prefers macOS physical footprint, Windows private commit, then
/// Linux anonymous resident (`RssAnon`, excluding shared `.so`/font page cache), falling back to
/// total resident only when no private counter is exposed.
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn sample_os_retained() -> Option<u64> {
    let u = procwatch::usage();
    u.footprint.or(u.private_commit).or(u.anonymous_resident).or(u.resident)
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn observe_live_heap() -> bool {
    let Some(live) = sample_live_bytes() else { return false };
    PURGE_TRACKER.with(|cell| {
        let prev = cell.get();
        let mut next = prev;
        let _ = step_purge(&mut next, PurgeEvent::ObserveLive(live));
        if next != prev {
            cell.set(next);
        }
        next.has_sharp_drop(live)
    })
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn with_fast_sweep<R>(f: impl FnOnce(&mut FastSweepGate) -> R) -> R {
    FAST_SWEEP.with(|c| { let mut g = c.get(); let r = f(&mut g); c.set(g); r })
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn run_active_purge(kind: SweepKind) {
    let live = sample_live_bytes();
    let cur = PURGE_TRACKER.with(std::cell::Cell::get);
    let os_retained = cur.needs_os_retained(live, kind).then(sample_os_retained).flatten();
    let mut next = cur;
    let action = step_purge(&mut next, PurgeEvent::ActiveSweep { live, os_retained, kind });
    PURGE_TRACKER.with(|cell| cell.set(next));
    match action {
        PurgeAction::Force => {
            with_fast_sweep(FastSweepGate::cancel_armed);
            crate::collect_thread_heap();
            let post_live = sample_live_bytes();
            let post_os = post_live.and_then(|_| sample_os_retained());
            PURGE_TRACKER.with(|cell| {
                let mut cur = cell.get();
                let _ = step_purge(&mut cur, PurgeEvent::AfterForcePurge { live: post_live, os_retained: post_os });
                cell.set(cur);
            });
        }
        PurgeAction::Soft => crate::purge_free_pages_soft(),
        PurgeAction::None => {}
    }
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn note_external_purge() {
    with_fast_sweep(FastSweepGate::cancel_armed);
    let live = sample_live_bytes();
    PURGE_TRACKER.with(|cell| {
        let mut cur = cell.get();
        let _ = step_purge(&mut cur, PurgeEvent::ExternalPurge { live });
        cell.set(cur);
    });
}

#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
fn note_full_rest() {
    with_fast_sweep(FastSweepGate::cancel_armed);
    PURGE_TRACKER.with(|cell| {
        let mut cur = cell.get();
        let _ = step_purge(&mut cur, PurgeEvent::FullRest);
        cell.set(cur);
    });
}

/// Process-wide (UI-thread) gate for Windows `SegmentHeap` compaction on all-windows idle.
/// Tracking the two most recent distinct window tags yields exact `max { t : tag != resting }`
/// across any window count in O(1) space without leaks, and skips back-to-back duplicate compactions.
#[cfg(target_os = "windows")]
mod win_compact {
    use rune::time::Instant;
    use std::cell::Cell;
    use std::time::Duration;

    const QUIET: Duration = Duration::from_secs(9); // Rune REST_AFTER (10 s) minus 1 s jitter.

    #[derive(Clone, Copy, Default)]
    enum State {
        #[default]
        Compacted,
        Active { latest: (u64, Instant), prev_other: Option<(u64, Instant)> },
    }
    #[derive(Clone, Copy)]
    enum Event { Poll { tag: u64, now: Instant }, Rest { tag: u64, now: Instant } }

    fn step(state: &mut State, event: Event) -> bool {
        match (*state, event) {
            (State::Compacted, Event::Poll { tag, now }) => { *state = State::Active { latest: (tag, now), prev_other: None }; false }
            (State::Active { latest, prev_other }, Event::Poll { tag, now }) => {
                let prev_other = if latest.0 == tag { prev_other } else { Some(latest) };
                *state = State::Active { latest: (tag, now), prev_other };
                false
            }
            (State::Compacted, Event::Rest { .. }) => false,
            (State::Active { latest, prev_other }, Event::Rest { tag, now }) => {
                let other = if latest.0 == tag { prev_other } else { Some(latest) };
                let quiet = other.is_none_or(|(_, at)| now.saturating_duration_since(at) >= QUIET);
                if quiet { *state = State::Compacted; }
                quiet
            }
        }
    }

    thread_local! { static GATE: Cell<State> = const { Cell::new(State::Compacted) }; }

    pub(super) fn on_event(id: &str, rest: bool) -> bool {
        let tag = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let now = rune::time::now();
        let ev = if rest { Event::Rest { tag, now } } else { Event::Poll { tag, now } };
        GATE.with(|c| { let mut s = c.get(); let run = step(&mut s, ev); c.set(s); run })
    }
}

/// Explicit state machine for the periodic quiet memory sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum MemorySweep {
    /// Window is idle/rested; no periodic timer is armed until activity resumes.
    #[default]
    Rested,
    /// Normal 30-second periodic sweep armed.
    Scheduled { due: f64 },
    /// Accelerated post-drop sweep armed after a sharp live-heap drop (>= 16 MiB).
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    DropScheduled { due: f64, epoch: u64 },
}

enum SweepEvent {
    Poll { now: f64, active: bool },
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    SharpDrop { now: f64, epoch: u64 },
    Rested,
}

enum SweepEffect {
    None,
    Schedule(f64),
    Run { reschedule: Option<f64> },
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    RunFastDrop { epoch: u64, reschedule: Option<f64> },
}

fn finish_due(state: &mut MemorySweep, now: f64, active: bool) -> Option<f64> {
    if active {
        let next = now + SWEEP_INTERVAL_SECS;
        *state = MemorySweep::Scheduled { due: next };
        Some(next)
    } else {
        *state = MemorySweep::Rested;
        None
    }
}

fn step_sweep(state: &mut MemorySweep, event: SweepEvent) -> SweepEffect {
    match (*state, event) {
        (MemorySweep::Rested, SweepEvent::Poll { now, active: true }) => {
            let due = now + SWEEP_INTERVAL_SECS;
            *state = MemorySweep::Scheduled { due };
            SweepEffect::Schedule(due)
        }
        (MemorySweep::Rested, SweepEvent::Poll { active: false, .. }) => SweepEffect::None,
        (MemorySweep::Scheduled { due }, SweepEvent::Poll { now, active }) if now + 1e-6 >= due => {
            SweepEffect::Run { reschedule: finish_due(state, now, active) }
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (MemorySweep::DropScheduled { due, epoch }, SweepEvent::Poll { now, active }) if now + 1e-6 >= due => {
            SweepEffect::RunFastDrop { epoch, reschedule: finish_due(state, now, active) }
        }
        // Already armed on Rune's clock; do not re-push a new wake deadline on every poll.
        (MemorySweep::Scheduled { .. }, SweepEvent::Poll { .. }) => SweepEffect::None,
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (MemorySweep::DropScheduled { .. }, SweepEvent::Poll { .. }) => SweepEffect::None,
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (MemorySweep::Scheduled { due }, SweepEvent::SharpDrop { now, epoch }) if now + FAST_DROP_DELAY_SECS + 1e-6 < due => {
            let fast_due = now + FAST_DROP_DELAY_SECS;
            *state = MemorySweep::DropScheduled { due: fast_due, epoch };
            SweepEffect::Schedule(fast_due)
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        (_, SweepEvent::SharpDrop { .. }) => SweepEffect::None,
        (_, SweepEvent::Rested) => {
            *state = MemorySweep::Rested;
            SweepEffect::None
        }
    }
}

#[derive(Default)]
pub(crate) struct SweepSlot {
    phase: MemorySweep,
    user_retain: UserRetainState,
}

pub(crate) static SWEEP: opencode_kernel::Slot<SweepSlot> = opencode_kernel::Slot::new();

/// Quiet periodic sweep called from `tick::poll`: reclaims closed sessions, orphaned `USER_FILES`
/// (via two-sweep grace in single-window mode), decoded image budgets, staggered shrinking plugin
/// GC, and soft/forced `mimalloc` purging (without Windows `HeapCompact`) without forcing a redraw.
pub(crate) fn poll(s: &mut App, tx: &mut rune::Tx, changed: bool) {
    #[cfg(target_os = "windows")]
    let _ = win_compact::on_event(&Tracked::untracked(&s.window).id, false);
    let now = *s.clock;
    let active = changed || !s.running.is_empty();
    let prev = s.kernel.slots.try_untracked(&SWEEP).map_or(MemorySweep::Rested, |sl| sl.phase);
    let mut next = prev;
    let effect = step_sweep(&mut next, SweepEvent::Poll { now, active });
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    let effect = if (active || !matches!(prev, MemorySweep::Rested))
        && observe_live_heap()
        && matches!(effect, SweepEffect::None)
        && matches!(next, MemorySweep::Scheduled { due } if now + FAST_DROP_DELAY_SECS + 1e-6 < due)
        && let Some(epoch) = with_fast_sweep(|g| g.try_arm(rune::time::now()))
    {
        step_sweep(&mut next, SweepEvent::SharpDrop { now, epoch })
    } else {
        effect
    };
    if next != prev { s.kernel.slots.get_or_default(&SWEEP).phase = next; }
    match effect {
        SweepEffect::None => {}
        SweepEffect::Schedule(due) => tx.wake_at(due),
        SweepEffect::Run { reschedule } => {
            sweep_all(s, false, tx.input_waiting());
            #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
            run_active_purge(SweepKind::Periodic);
            if let Some(due) = reschedule { tx.wake_at(due); }
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        SweepEffect::RunFastDrop { epoch, reschedule } => {
            if with_fast_sweep(|g| g.claim(epoch, rune::time::now())) {
                sweep_all(s, false, tx.input_waiting());
                run_active_purge(SweepKind::FastDrop);
            }
            if let Some(due) = reschedule { tx.wake_at(due); }
        }
    }
}

/// `App::on_rest`: full rest across the active server and every parked server, plus registered
/// rest hooks and `mimalloc` purging. Disarms the periodic sweep until activity resumes.
pub(crate) fn rest_all(s: &mut App, _: &mut rune::Tx) -> bool {
    let prev = s.kernel.slots.try_untracked(&SWEEP).map_or(MemorySweep::Rested, |sl| sl.phase);
    let mut next = prev;
    let _ = step_sweep(&mut next, SweepEvent::Rested);
    if next != prev { s.kernel.slots.get_or_default(&SWEEP).phase = next; }
    sweep_all(s, true, false);
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    {
        crate::purge_free_pages();
        note_full_rest();
    }
    #[cfg(target_os = "windows")]
    if win_compact::on_event(&Tracked::untracked(&s.window).id, true) {
        crate::purge_free_pages();
    }
    crate::shell::perf::on_rest(s);
    false
}

/// Immediate cleanup when switching to another tab: closes any open full-resolution lightbox and
/// trims background decoded image pixels down to rest budgets.
pub(crate) fn on_tab_switched(s: &mut App) {
    s.composer_ext.attach.store.on_tab_switch();
}

/// Immediate cleanup when closing a session tab: unloads its transcript, page cache, review diffs,
/// open file previews, turn diffs, context window, and decoded pixels if no other tab, window,
/// opening hold, or running job still needs it.
pub(crate) fn on_tab_closed(s: &mut App, server: &ServerKey, id: &str, was_shown: bool) {
    let id = id.to_owned();
    let other_unreported = windows::any_other_window_unreported(&s.window.id);
    let mut dropped_ids = Vec::new();
    if crate::servers::runtime::with_server(s, server, |s| {
        if was_shown { s.composer_ext.attach.store.on_tab_switch(); }
        let active_server = crate::servers::runtime::active(s).clone();
        let other_shown = windows::other_windows_shown(&s.window.id, &active_server);
        let held_opening = s.opening.as_ref().and_then(|o| match &o.from {
            Route::Session { server: srv, id: rid } if *srv == active_server => Some(rid.as_str()),
            _ => None,
        });
        let kept_here = |sid: &str| {
            s.tabs.iter().any(|t| !t.is_draft() && t.server == active_server && t.id == sid)
                || matches!(&*s.route, Route::Session { server: srv, id: rid } if *srv == active_server && rid == sid)
                || held_opening == Some(sid)
                || s.running.iter().any(|r| r == sid)
                || s.queue.starts.has(sid)
                || other_shown.iter().any(|r| r == sid)
        };
        if kept_here(&id) { return; }
        let subagents: Vec<String> = s.transcripts.keys()
            .filter(|sid| *sid != &id && s.ancestors(sid).any(|a| a == id) && !s.ancestors(sid).any(&kept_here))
            .cloned()
            .collect();
        for sid in std::iter::once(id.clone()).chain(subagents) {
            crate::restore::clear_boot_preview(s, &active_server, &sid);
            if !other_unreported {
                s.pages.forget(&sid);
                s.transcript_edits.remove(&mut s.transcripts, &sid);
                s.context_windows.forget(active_server.as_str(), &sid);
                if Tracked::untracked(&s.launch).cold_transcripts.contains_key(&sid) { s.launch.cold_transcripts.remove(&sid); }
            }
            dropped_ids.push(sid);
        }
        if !was_shown { s.composer_ext.attach.store.trim_active(); }
    }).is_none()
        && !s.tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == id)
        && !matches!(&*s.route, Route::Session { server: srv, id: rid } if srv == server && *rid == id)
    {
        crate::restore::clear_boot_preview(s, server, &id);
    }
    // Drop server-agnostic per-window slots only for sessions not open under another server key.
    for sid in &dropped_ids {
        let open_elsewhere = s.tabs.iter().any(|t| !t.is_draft() && t.id == *sid)
            || matches!(&*s.route, Route::Session { id: rid, .. } if rid == sid)
            || matches!(s.opening.as_ref().map(|o| &o.from), Some(Route::Session { id: rid, .. }) if rid == sid);
        if open_elsewhere {
            continue;
        }
        s.kernel.slots.get_mut(&crate::review::REVIEW).sessions.remove(sid);
        {
            let f = s.kernel.slots.get_mut(&files::FILES);
            f.sessions.remove(sid);
            f.reads.forget_session(sid);
            files::watch::forget_session(s, sid);
        }
        s.turn_diffs.forget(sid);
        crate::panels::width::forget_session_compact(s, sid);
    }
    if !other_unreported && !dropped_ids.is_empty() {
        retain_global_user_messages(s);
        if s.kernel.slots.try_untracked(&SWEEP).is_some() {
            let dropped = dropped_ids.iter().map(|sid| hash_transcript_key(server, sid)).collect();
            let _ = step_user_retain(&mut s.kernel.slots.get_or_default(&SWEEP).user_retain, UserRetainEvent::ExternalRetained { dropped });
        }
    }
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    {
        // Windows skips tab-close compaction (`HeapCompact` runs on all-windows-idle `on_rest`);
        // macOS relies on `libmalloc` auto-scavenging. On Linux this runs `mi_collect(true)`.
        crate::collect_thread_heap();
        note_external_purge();
    }
}

struct SweepAccum {
    kept_ids: HashSet<String>,
    keep_dirs: HashSet<String>,
    transcript_hashes: Vec<u64>,
    removed_any: bool,
}

fn sweep_all(s: &mut App, full_rest: bool, input_waiting: bool) {
    let scheduler = s.kernel.scheduler.clone();
    let has_rest_hooks = scheduler.rest_names().next().is_some();
    let other_unreported = windows::any_other_window_unreported(&Tracked::untracked(&s.window).id);
    let initial_active = crate::servers::runtime::active(s).clone();
    let keys = s.checkout.keys();
    let candidates = (!full_rest).then(|| collect_active_candidates(s));
    let mut acc = SweepAccum {
        kept_ids: HashSet::new(),
        keep_dirs: HashSet::new(),
        transcript_hashes: Vec::new(),
        removed_any: false,
    };
    for key in &keys {
        let is_initial = *key == initial_active;
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            sweep_current_server(s, other_unreported, full_rest, is_initial, candidates.as_ref(), &mut acc);
        });
    }
    let (review_gone, files_gone) = stale_slot_keys(s, &acc.kept_ids);
    if !full_rest && (acc.removed_any || !review_gone.is_empty() || !files_gone.is_empty()) {
        (acc.kept_ids, acc.keep_dirs) = collect_all_kept(s, &keys, !review_gone.is_empty());
    }
    if full_rest || !review_gone.is_empty() {
        let shown_refs: HashSet<&str> = acc.kept_ids.iter().map(String::as_str).collect();
        let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
        for id in &review_gone {
            review.sessions.remove(id);
        }
        review.prune_cache(&shown_refs, &acc.keep_dirs);
    }
    if full_rest || !files_gone.is_empty() {
        s.kernel.slots.get_mut(&files::FILES).retain_reply_links(|id| acc.kept_ids.contains(id));
        for id in &files_gone {
            let f = s.kernel.slots.get_mut(&files::FILES);
            f.sessions.remove(id);
            f.reads.forget_session(id);
            files::watch::forget_session(s, id);
        }
    }
    if full_rest || acc.removed_any {
        s.turn_diffs.retain(&|id| acc.kept_ids.contains(id));
        s.timeline_fx.ends.retain_bounded(&|id| acc.kept_ids.contains(id), 50);
    }
    opencode_code_view::sweep_syntax_pool(full_rest);
    run_user_retain(s, acc.transcript_hashes, acc.removed_any, full_rest, other_unreported, input_waiting);
    // Keep `diagram.rest()` / `MATH.rest()` gated on empty tabs until Files markdown preview,
    // question dock, and plugin `ui.markdown` surfaces participate in `MATH.hold()`.
    if full_rest && s.tabs.is_empty() && !matches!(&*s.route, Route::Session { .. } | Route::Draft(_)) {
        if Tracked::untracked(&s.timeline_fx.diagram).has_restable() {
            s.timeline_fx.diagram.rest();
        }
        s.kernel.slots.get(&crate::app::MATH).rest();
    }
    if full_rest {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(mut h) = Tracked::untracked(&s.workspace_panes.browser).history.try_borrow_mut() && let Some(store) = h.as_mut() {
            store.evict_index();
        }
        if has_rest_hooks {
            scheduler.run_rest(s, &|id| acc.kept_ids.contains(id));
        }
    } else {
        let _ = crate::plugin_host::PluginHostFeature::prune_caches(s, &|id| acc.kept_ids.contains(id), false);
        let _ = crate::plugin_host::PluginHostFeature::step_active_gc(s, input_waiting);
    }
}

fn sweep_current_server(
    s: &mut App,
    other_unreported: bool,
    full_rest: bool,
    is_initial: bool,
    candidates: Option<&HashSet<String>>,
    acc: &mut SweepAccum,
) {
    let active_server = crate::servers::runtime::active(s).clone();
    let other_shown = windows::other_windows_shown(&Tracked::untracked(&s.window).id, &active_server);
    let (any_tab_here, route_here, draft_route_here, gone) = {
        let (tabs, route) = (Tracked::untracked(&s.tabs), Tracked::untracked(&s.route));
        let any_tab_here = tabs.iter().any(|t| t.server == active_server);
        let route_here = matches!(route, Route::Session { server, .. } if *server == active_server);
        let draft_route_here = is_initial && matches!(route, Route::Draft(_));
        let transcripts = Tracked::untracked(&s.transcripts);
        let keep = ServerKeep::new(
            &active_server, tabs, route, Tracked::untracked(&s.opening).as_ref(),
            Tracked::untracked(&s.running), &other_shown, Tracked::untracked(&s.queue.starts),
            &s.sessions, s.kernel.slots.try_untracked(&crate::session_catalog::CATALOG),
        );
        let gone: Vec<String> = if other_unreported {
            Vec::new()
        } else {
            transcripts.keys().filter(|id| !keep.is_kept(id)).cloned().collect()
        };
        push_surviving_hashes(&active_server, transcripts, &gone, &mut acc.transcript_hashes);
        if let Some(cands) = candidates {
            for id in cands {
                if !acc.kept_ids.contains(id) && keep.is_kept(id) {
                    acc.kept_ids.insert(id.clone());
                }
            }
        } else {
            keep.extend_all(&mut acc.kept_ids, Some(&mut acc.keep_dirs));
        }
        if full_rest || !gone.is_empty() {
            let keep_id = |id: &str| (other_unreported && transcripts.contains_key(id)) || keep.is_kept(id);
            s.pages.rest(&keep_id);
            s.context_windows.retain(active_server.as_str(), &keep_id);
        }
        (any_tab_here, route_here, draft_route_here, gone)
    };
    acc.removed_any |= !gone.is_empty();
    for id in &gone {
        s.transcript_edits.remove(&mut s.transcripts, id);
    }
    if !any_tab_here && !route_here && !draft_route_here {
        s.composer_ext.attach.store.rest_pixels();
    } else if full_rest {
        s.composer_ext.attach.store.rest();
    } else {
        s.composer_ext.attach.store.trim_active();
    }
}

/// Bounds glibc's per-thread C-library arenas at startup on Linux/glibc before worker threads
/// spawn, unless the caller explicitly configured `MALLOC_ARENA_MAX` or `GLIBC_TUNABLES`.
/// Four arenas accommodate concurrent Mesa/Vulkan shader-compile, GLib/GIO, and fontconfig
/// threads without letting 30+ app threads allocate unbounded 64 MiB glibc arenas.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub(crate) fn bound_glibc_arenas() {
    const MAX_ARENAS: libc::c_int = 4;
    if std::env::var_os("MALLOC_ARENA_MAX").is_some() {
        return;
    }
    if std::env::var_os("GLIBC_TUNABLES")
        .is_some_and(|v| v.to_string_lossy().contains("glibc.malloc.arena_max"))
    {
        return;
    }
    // SAFETY: `mallopt(M_ARENA_MAX, 4)` is a standard glibc tuning call invoked once at startup
    // before worker threads spawn; failure is harmless and ignored.
    unsafe {
        let _ = libc::mallopt(libc::M_ARENA_MAX, MAX_ARENAS);
    }
}
