//! Memory reclamation across active and parked servers: runs on `App::rest`, immediately on
//! tab close / tab switch, and on a quiet 30-second periodic sweep while active so animations
//! (such as the Thinking spinner or blinking caret) never block reclamation indefinitely.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tracked;

use crate::{App, Route, files, windows};

/// Periodic quiet sweep cadence while the window is active and `App::on_rest` cannot fire.
const SWEEP_INTERVAL_SECS: f64 = 30.0;

/// Minimum live-heap drop from the tracked peak since the last forced purge that triggers
/// `mi_collect(true)` on the active 30-second sweep.
#[cfg(not(target_arch = "wasm32"))]
const PURGE_DROP_BYTES: u64 = 8 * 1024 * 1024;

/// Sharp live-heap drop from the tracked peak that shortens the pending 30-second sweep to
/// [`FAST_DROP_DELAY_SECS`] so freed multi-MiB bursts return to the OS promptly while active.
#[cfg(not(target_arch = "wasm32"))]
const FAST_PURGE_DROP_BYTES: u64 = 16 * 1024 * 1024;

/// Debounce delay (seconds) before running an accelerated post-drop sweep.
#[cfg(not(target_arch = "wasm32"))]
const FAST_DROP_DELAY_SECS: f64 = 5.0;

/// Minimum interval between accelerated post-drop sweeps across all windows (30 s).
#[cfg(not(target_arch = "wasm32"))]
const FAST_DROP_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

/// Expiry for an armed cross-window fast-drop lease if the arming window closes before waking.
#[cfg(not(target_arch = "wasm32"))]
const FAST_DROP_ARM_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// Growth of OS private retained bytes above the post-purge baseline that accelerates periodic
/// forced `mi_collect(true)` purges from 120 s (4 sweeps) to 60 s (2 sweeps).
#[cfg(not(target_arch = "wasm32"))]
const PURGE_OVERHEAD_BYTES: u64 = 64 * 1024 * 1024;

/// Quantization hysteresis for updating the intra-sweep peak on `poll` so tiny per-frame
/// allocations do not repeatedly write `PURGE_TRACKER` while multi-MiB bursts are captured.
#[cfg(not(target_arch = "wasm32"))]
const PEAK_HYSTERESIS_BYTES: u64 = 1024 * 1024;

/// Forced purge interval (in 30 s sweeps) when OS growth above baseline meets
/// `PURGE_OVERHEAD_BYTES` (60 s).
#[cfg(not(target_arch = "wasm32"))]
const HIGH_OVERHEAD_SWEEPS: u8 = 2;

/// Maximum consecutive 30 s active sweeps before running a periodic forced `mi_collect(true)`
/// purge even without a sharp live-heap drop (120 s).
#[cfg(not(target_arch = "wasm32"))]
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
/// `App::on_rest` and tab close so active frames never lock the process heap (see PR #2496).
#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SweepKind {
    Periodic,
    FastDrop,
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PurgeAction {
    None,
    Soft,
    Force,
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum FastSweepPhase {
    Ready,
    Armed { until: rune::time::Instant },
    Cooling { until: rune::time::Instant },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
struct FastSweepGate {
    epoch: u64,
    phase: FastSweepPhase,
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static PURGE_TRACKER: std::cell::Cell<PurgeTracker> = const { std::cell::Cell::new(PurgeTracker::Unprimed) };
    static FAST_SWEEP: std::cell::Cell<FastSweepGate> = const { std::cell::Cell::new(FastSweepGate::new()) };
}

#[cfg(not(target_arch = "wasm32"))]
fn sample_live_bytes() -> Option<u64> {
    procwatch::alloc::live_bytes().map(|b| u64::try_from(b).unwrap_or(0))
}

/// Private process memory sample: prefers macOS physical footprint, then Windows private commit,
/// falling back to resident only when neither private counter is exposed (avoiding inflation from
/// shared DLL working sets).
#[cfg(not(target_arch = "wasm32"))]
fn sample_os_retained() -> Option<u64> {
    let u = procwatch::usage();
    u.footprint.or(u.private_commit).or(u.resident)
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
fn with_fast_sweep<R>(f: impl FnOnce(&mut FastSweepGate) -> R) -> R {
    FAST_SWEEP.with(|c| { let mut g = c.get(); let r = f(&mut g); c.set(g); r })
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
fn note_external_purge() {
    with_fast_sweep(FastSweepGate::cancel_armed);
    let live = sample_live_bytes();
    PURGE_TRACKER.with(|cell| {
        let mut cur = cell.get();
        let _ = step_purge(&mut cur, PurgeEvent::ExternalPurge { live });
        cell.set(cur);
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn note_full_rest() {
    with_fast_sweep(FastSweepGate::cancel_armed);
    PURGE_TRACKER.with(|cell| {
        let mut cur = cell.get();
        let _ = step_purge(&mut cur, PurgeEvent::FullRest);
        cell.set(cur);
    });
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
    #[cfg(not(target_arch = "wasm32"))]
    DropScheduled { due: f64, epoch: u64 },
}

enum SweepEvent {
    Poll { now: f64, active: bool },
    #[cfg(not(target_arch = "wasm32"))]
    SharpDrop { now: f64, epoch: u64 },
    Rested,
}

enum SweepEffect {
    None,
    Schedule(f64),
    Run { reschedule: Option<f64> },
    #[cfg(not(target_arch = "wasm32"))]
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
        #[cfg(not(target_arch = "wasm32"))]
        (MemorySweep::DropScheduled { due, epoch }, SweepEvent::Poll { now, active }) if now + 1e-6 >= due => {
            SweepEffect::RunFastDrop { epoch, reschedule: finish_due(state, now, active) }
        }
        // Already armed on Rune's clock; do not re-push a new wake deadline on every poll.
        (MemorySweep::Scheduled { .. }, SweepEvent::Poll { .. }) => SweepEffect::None,
        #[cfg(not(target_arch = "wasm32"))]
        (MemorySweep::DropScheduled { .. }, SweepEvent::Poll { .. }) => SweepEffect::None,
        #[cfg(not(target_arch = "wasm32"))]
        (MemorySweep::Scheduled { due }, SweepEvent::SharpDrop { now, epoch }) if now + FAST_DROP_DELAY_SECS + 1e-6 < due => {
            let fast_due = now + FAST_DROP_DELAY_SECS;
            *state = MemorySweep::DropScheduled { due: fast_due, epoch };
            SweepEffect::Schedule(fast_due)
        }
        #[cfg(not(target_arch = "wasm32"))]
        (_, SweepEvent::SharpDrop { .. }) => SweepEffect::None,
        (_, SweepEvent::Rested) => {
            *state = MemorySweep::Rested;
            SweepEffect::None
        }
    }
}

pub(crate) static SWEEP: opencode_kernel::Slot<MemorySweep> = opencode_kernel::Slot::new();

/// Quiet periodic sweep called from `tick::poll`: reclaims closed sessions, enforces decoded
/// image budgets, runs one bounded incremental plugin GC step, and executes soft or forced
/// `mimalloc` purging (without Windows `HeapCompact`) while active without forcing a redraw or
/// re-arming periodic wakes once rested.
pub(crate) fn poll(s: &mut App, tx: &mut rune::Tx, changed: bool) {
    let now = *s.clock;
    let active = changed || !s.running.is_empty();
    let prev = s.kernel.slots.try_untracked(&SWEEP).copied().unwrap_or_default();
    let mut next = prev;
    let effect = step_sweep(&mut next, SweepEvent::Poll { now, active });
    #[cfg(not(target_arch = "wasm32"))]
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
    if next != prev {
        *s.kernel.slots.get_or_default(&SWEEP) = next;
    }
    match effect {
        SweepEffect::None => {}
        SweepEffect::Schedule(due) => tx.wake_at(due),
        SweepEffect::Run { reschedule } => {
            sweep_all(s, false);
            #[cfg(not(target_arch = "wasm32"))]
            run_active_purge(SweepKind::Periodic);
            if let Some(due) = reschedule { tx.wake_at(due); }
        }
        #[cfg(not(target_arch = "wasm32"))]
        SweepEffect::RunFastDrop { epoch, reschedule } => {
            if with_fast_sweep(|g| g.claim(epoch, rune::time::now())) {
                sweep_all(s, false);
                run_active_purge(SweepKind::FastDrop);
            }
            if let Some(due) = reschedule { tx.wake_at(due); }
        }
    }
}

/// `App::on_rest`: full rest across the active server and every parked server, plus registered
/// rest hooks and `mimalloc` purging. Disarms the periodic sweep until activity resumes.
pub(crate) fn rest_all(s: &mut App, _: &mut rune::Tx) -> bool {
    let prev = s.kernel.slots.try_untracked(&SWEEP).copied().unwrap_or_default();
    let mut next = prev;
    let _ = step_sweep(&mut next, SweepEvent::Rested);
    if next != prev {
        *s.kernel.slots.get_or_default(&SWEEP) = next;
    }
    sweep_all(s, true);
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::purge_free_pages();
        note_full_rest();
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
    let _ = crate::servers::runtime::with_server(s, server, |s| {
        if was_shown {
            s.composer_ext.attach.store.on_tab_switch();
        }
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
        if kept_here(&id) {
            return;
        }
        let subagents: Vec<String> = s
            .transcripts
            .keys()
            .filter(|sid| *sid != &id && s.ancestors(sid).any(|a| a == id) && !s.ancestors(sid).any(&kept_here))
            .cloned()
            .collect();
        for sid in std::iter::once(id.clone()).chain(subagents) {
            if !other_unreported {
                s.pages.forget(&sid);
                s.transcript_edits.remove(&mut s.transcripts, &sid);
                s.context_windows.forget(active_server.as_str(), &sid);
            }
            dropped_ids.push(sid);
        }
        if !was_shown {
            s.composer_ext.attach.store.trim_active();
        }
    });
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
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::purge_free_pages();
        note_external_purge();
    }
}

/// Borrowed per-server liveness predicate that avoids rebuilding `Catalog` or cloning
/// unreferenced subagent session IDs during periodic 30 s sweeps.
struct ServerKeep<'a> {
    shown: HashSet<&'a str>,
    starts: &'a crate::new_session::Starts,
    sessions_tracked: &'a Tracked<Vec<SessionInfo>>,
    sessions: &'a [SessionInfo],
    catalog: Option<&'a crate::session_catalog::Catalog>,
    parents: OnceCell<HashMap<&'a str, Option<&'a str>>>,
}

impl<'a> ServerKeep<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        srv: &ServerKey, tabs: &'a [crate::tabs::Tab], route: &'a Route,
        opening: Option<&'a crate::session_pages::Opening>, running: &'a HashSet<String>,
        other_shown: &'a [String], starts: &'a crate::new_session::Starts,
        sessions_tracked: &'a Tracked<Vec<SessionInfo>>, catalog: Option<&'a crate::session_catalog::Catalog>,
    ) -> Self {
        let route_id = match route { Route::Session { server, id } if server == srv => Some(id.as_str()), _ => None };
        let open_id = opening.and_then(|o| match &o.from { Route::Session { server, id } if server == srv => Some(id.as_str()), _ => None });
        let shown = tabs.iter().filter(|t| !t.is_draft() && t.server == *srv).map(|t| t.id.as_str())
            .chain(route_id).chain(open_id)
            .chain(running.iter().map(String::as_str))
            .chain(other_shown.iter().map(String::as_str))
            .collect();
        Self { shown, starts, sessions_tracked, sessions: Tracked::untracked(sessions_tracked), catalog, parents: OnceCell::new() }
    }

    fn parent_of(&self, id: &str) -> Option<&'a str> {
        if self.sessions.len() < crate::session_catalog::THRESHOLD {
            return self.sessions.iter().find(|s| s.id == id)?.parent.as_deref();
        }
        if let Some(hit) = self.catalog.and_then(|c| c.lookup_cached_index(self.sessions_tracked, id)) {
            return hit.and_then(|i| self.sessions[i].parent.as_deref());
        }
        let map = self.parents.get_or_init(|| {
            let mut m = HashMap::with_capacity(self.sessions.len());
            for s in self.sessions { m.entry(s.id.as_str()).or_insert(s.parent.as_deref()); }
            m
        });
        map.get(id).copied().flatten()
    }

    fn has_shown_ancestor<'s>(&self, mut cur: &'s str, max_steps: usize) -> bool where 'a: 's {
        for _ in 0..max_steps {
            if self.shown.contains(cur) { return true; }
            let Some(parent) = self.parent_of(cur) else { return false };
            cur = parent;
        }
        false
    }

    fn is_kept(&self, id: &str) -> bool {
        self.starts.has(id) || (!self.shown.is_empty() && self.has_shown_ancestor(id, 33))
    }

    fn is_session_kept(&self, sess: &SessionInfo) -> bool {
        self.starts.has(&sess.id) || (!self.shown.is_empty() && (
            self.shown.contains(sess.id.as_str())
                || sess.parent.as_deref().is_some_and(|p| self.has_shown_ancestor(p, 32))
        ))
    }

    fn extend_all(&self, kept_ids: &mut HashSet<String>, mut keep_dirs: Option<&mut HashSet<String>>) {
        if self.shown.is_empty() && self.starts.is_empty() { return; }
        for &id in &self.shown {
            if !kept_ids.contains(id) { kept_ids.insert(id.to_owned()); }
        }
        let mut seen_raw_dirs: HashSet<&str> = HashSet::new();
        for sess in self.sessions {
            if !self.is_session_kept(sess) { continue; }
            if !kept_ids.contains(sess.id.as_str()) { kept_ids.insert(sess.id.clone()); }
            if let Some(dirs) = keep_dirs.as_deref_mut() && seen_raw_dirs.insert(sess.directory.as_str()) {
                let d = crate::review::dir_key(&sess.directory);
                if !d.is_empty() { dirs.insert(d); }
            }
        }
    }
}

fn collect_active_candidates(s: &App) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Some(r) = s.kernel.slots.try_untracked(&crate::review::REVIEW) { out.extend(r.sessions.keys().cloned()); }
    if let Some(f) = s.kernel.slots.try_untracked(&files::FILES) {
        for id in f.sessions.keys() { if !out.contains(id) { out.insert(id.clone()); } }
    }
    crate::plugin_host::PluginHostFeature::collect_cache_session_ids(s, &mut out);
    out
}

fn collect_all_kept(s: &mut App, keys: &[ServerKey], need_dirs: bool) -> (HashSet<String>, HashSet<String>) {
    let (mut kept_ids, mut keep_dirs) = (HashSet::new(), HashSet::new());
    for key in keys {
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            let srv = crate::servers::runtime::active(s).clone();
            let other = windows::other_windows_shown(&Tracked::untracked(&s.window).id, &srv);
            let keep = ServerKeep::new(
                &srv, Tracked::untracked(&s.tabs), Tracked::untracked(&s.route),
                Tracked::untracked(&s.opening).as_ref(), Tracked::untracked(&s.running), &other,
                Tracked::untracked(&s.queue.starts), &s.sessions,
                s.kernel.slots.try_untracked(&crate::session_catalog::CATALOG),
            );
            keep.extend_all(&mut kept_ids, need_dirs.then_some(&mut keep_dirs));
        });
    }
    (kept_ids, keep_dirs)
}

fn stale_slot_keys(s: &App, kept: &HashSet<String>) -> (Vec<String>, Vec<String>) {
    let review_gone = s.kernel.slots.try_untracked(&crate::review::REVIEW)
        .map_or_else(Vec::new, |r| r.sessions.keys().filter(|id| !kept.contains(*id)).cloned().collect());
    let files_gone = s.kernel.slots.try_untracked(&files::FILES)
        .map_or_else(Vec::new, |f| f.sessions.keys().filter(|id| !kept.contains(*id)).cloned().collect());
    (review_gone, files_gone)
}

fn sweep_all(s: &mut App, full_rest: bool) {
    let scheduler = s.kernel.scheduler.clone();
    let has_rest_hooks = scheduler.rest_names().next().is_some();
    let other_unreported = windows::any_other_window_unreported(&Tracked::untracked(&s.window).id);
    let initial_active = crate::servers::runtime::active(s).clone();
    let keys = s.checkout.keys();
    let candidates = (!full_rest).then(|| collect_active_candidates(s));
    let mut all_kept_ids: HashSet<String> = HashSet::new();
    let mut all_keep_dirs: HashSet<String> = HashSet::new();
    let mut removed_any = false;
    for key in &keys {
        let is_initial = *key == initial_active;
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            removed_any |= sweep_current_server(
                s, other_unreported, full_rest, is_initial,
                candidates.as_ref(), &mut all_kept_ids, &mut all_keep_dirs,
            );
        });
    }
    let (review_gone, files_gone) = stale_slot_keys(s, &all_kept_ids);
    if !full_rest && (removed_any || !review_gone.is_empty() || !files_gone.is_empty()) {
        (all_kept_ids, all_keep_dirs) = collect_all_kept(s, &keys, !review_gone.is_empty());
    }
    if full_rest || !review_gone.is_empty() {
        let shown_refs: HashSet<&str> = all_kept_ids.iter().map(String::as_str).collect();
        let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
        for id in &review_gone { review.sessions.remove(id); }
        review.prune_cache(&shown_refs, &all_keep_dirs);
    }
    if full_rest || !files_gone.is_empty() {
        s.kernel.slots.get_mut(&files::FILES).retain_reply_links(|id| all_kept_ids.contains(id));
        for id in &files_gone {
            let f = s.kernel.slots.get_mut(&files::FILES);
            f.sessions.remove(id);
            f.reads.forget_session(id);
            files::watch::forget_session(s, id);
        }
    }
    if full_rest || removed_any {
        s.turn_diffs.retain(&|id| all_kept_ids.contains(id));
        s.timeline_fx.ends.retain_bounded(&|id| all_kept_ids.contains(id), 50);
    }
    if !other_unreported && (full_rest || removed_any) {
        retain_global_user_messages(s);
    }
    if full_rest && s.tabs.is_empty() && !matches!(&*s.route, Route::Session { .. } | Route::Draft(_)) {
        s.timeline_fx.diagram.rest();
        s.kernel.slots.get(&crate::app::MATH).rest();
    }
    if full_rest {
        if has_rest_hooks { scheduler.run_rest(s, &|id| all_kept_ids.contains(id)); }
    } else {
        let _ = crate::plugin_host::PluginHostFeature::prune_caches(s, &|id| all_kept_ids.contains(id), false);
        let _ = crate::plugin_host::PluginHostFeature::step_active_gc(s);
    }
}

#[allow(clippy::too_many_arguments)]
fn sweep_current_server(
    s: &mut App,
    other_unreported: bool,
    full_rest: bool,
    is_initial: bool,
    candidates: Option<&HashSet<String>>,
    all_kept_ids: &mut HashSet<String>,
    all_keep_dirs: &mut HashSet<String>,
) -> bool {
    let active_server = crate::servers::runtime::active(s).clone();
    let other_shown = windows::other_windows_shown(&Tracked::untracked(&s.window).id, &active_server);
    let (any_tab_here, route_here, draft_route_here, gone) = {
        let tabs = Tracked::untracked(&s.tabs);
        let route = Tracked::untracked(&s.route);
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
        if let Some(cands) = candidates {
            for id in cands {
                if !all_kept_ids.contains(id) && keep.is_kept(id) {
                    all_kept_ids.insert(id.clone());
                }
            }
        } else {
            keep.extend_all(all_kept_ids, Some(all_keep_dirs));
        }
        if full_rest || !gone.is_empty() {
            let keep_id = |id: &str| (other_unreported && transcripts.contains_key(id)) || keep.is_kept(id);
            s.pages.rest(&keep_id);
            s.context_windows.retain(active_server.as_str(), &keep_id);
        }
        (any_tab_here, route_here, draft_route_here, gone)
    };
    let removed = !gone.is_empty();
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
    removed
}

fn retain_global_user_messages(s: &App) {
    let active_server = crate::servers::runtime::active(s).clone();
    let cached = s.pages.user_message_ids();
    let parked = crate::servers::runtime::parked_user_message_ids(s);
    let other_cached = windows::other_windows_cached_user_messages(&s.window.id);
    let other_peer_msgs = crate::servers::runtime::other_peer_user_message_ids(&active_server);
    let inbox_ids: Vec<&str> = s.inboxes.values().flat_map(|i| i.items.iter().map(|it| it.id.as_str())).collect();
    let messages: HashSet<&str> = s
        .transcripts
        .values()
        .flat_map(|t| t.messages.iter())
        .filter_map(|m| match m {
            opencode_kit::model::Message::User { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .chain(cached.iter().map(String::as_str))
        .chain(parked.iter().map(String::as_str))
        .chain(other_cached.iter().map(String::as_str))
        .chain(other_peer_msgs.iter().map(String::as_str))
        .chain(inbox_ids)
        .collect();
    opencode_kit::model::retain_user_messages(&|id| messages.contains(id));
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
