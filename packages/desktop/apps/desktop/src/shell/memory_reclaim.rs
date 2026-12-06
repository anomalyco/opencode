//! Memory reclamation across active and parked servers: runs on `App::rest`, immediately on
//! tab close / tab switch, and on a quiet 30-second periodic sweep while active so animations
//! (such as the Thinking spinner or blinking caret) never block reclamation indefinitely.

use std::collections::HashSet;

use opencode_kit::servers::ServerKey;

use crate::{App, Route, files, windows};

/// Periodic quiet sweep cadence while the window is active and `App::on_rest` cannot fire.
const SWEEP_INTERVAL_SECS: f64 = 30.0;

/// Minimum live-heap drop from the tracked peak since the last forced purge that triggers
/// `mi_collect(true)` on the active 30-second sweep.
#[cfg(not(target_arch = "wasm32"))]
const PURGE_DROP_BYTES: u64 = 8 * 1024 * 1024;

/// Growth of OS private retained bytes above the post-purge baseline that accelerates periodic
/// forced `mi_collect(true)` purges from 120 s (4 sweeps) to 60 s (2 sweeps).
#[cfg(not(target_arch = "wasm32"))]
const PURGE_OVERHEAD_BYTES: u64 = 128 * 1024 * 1024;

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
/// on the first overhead check after start/rest) so static driver/VRAM mappings do not permanently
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
#[derive(Clone, Copy, Debug)]
enum PurgeEvent {
    /// Lightweight per-poll live-heap observation from relaxed atomics (zero syscalls).
    ObserveLive(u64),
    /// Active 30-second sweep completed eviction and incremental plugin GC.
    ActiveSweep { live: Option<u64>, os_retained: Option<u64> },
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
    /// Returns `true` only when `step_purge` needs an OS private-memory sample to decide between
    /// `Soft` and `Force`, avoiding `procwatch::usage()` syscalls on sweeps 1, 4, or drops.
    fn needs_os_retained(self, live: Option<u64>) -> bool {
        let Some(live) = live else { return false };
        match self {
            Self::Unprimed => false,
            Self::Tracking { peak_live, soft_sweeps, .. } => {
                let elapsed = soft_sweeps.saturating_add(1);
                let dropped = peak_live.saturating_sub(live) >= PURGE_DROP_BYTES;
                !dropped && elapsed >= HIGH_OVERHEAD_SWEEPS && elapsed < PERIODIC_PURGE_SWEEPS
            }
            Self::Uncounted { soft_sweeps } => {
                let elapsed = soft_sweeps.saturating_add(1);
                elapsed >= HIGH_OVERHEAD_SWEEPS && elapsed < PERIODIC_PURGE_SWEEPS
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn step_purge(state: &mut PurgeTracker, event: PurgeEvent) -> PurgeAction {
    match (*state, event) {
        (_, PurgeEvent::FullRest) => {
            *state = PurgeTracker::Unprimed;
            PurgeAction::None
        }
        (PurgeTracker::Unprimed, PurgeEvent::ObserveLive(live)) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: None,
                soft_sweeps: 0,
            };
            PurgeAction::None
        }
        (
            PurgeTracker::Tracking {
                peak_live,
                baseline_retained,
                soft_sweeps,
            },
            PurgeEvent::ObserveLive(live),
        ) => {
            if live >= peak_live.saturating_add(PEAK_HYSTERESIS_BYTES) {
                *state = PurgeTracker::Tracking {
                    peak_live: live,
                    baseline_retained,
                    soft_sweeps,
                };
            }
            PurgeAction::None
        }
        (PurgeTracker::Uncounted { soft_sweeps }, PurgeEvent::ObserveLive(live)) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: None,
                soft_sweeps,
            };
            PurgeAction::None
        }
        (_, PurgeEvent::AfterForcePurge { live: Some(live), os_retained }) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: os_retained,
                soft_sweeps: 0,
            };
            PurgeAction::None
        }
        (_, PurgeEvent::AfterForcePurge { live: None, .. }) => {
            *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
            PurgeAction::None
        }
        (_, PurgeEvent::ExternalPurge { live: Some(live) }) => {
            *state = PurgeTracker::Tracking {
                peak_live: live,
                baseline_retained: None,
                soft_sweeps: 0,
            };
            PurgeAction::None
        }
        (_, PurgeEvent::ExternalPurge { live: None }) => {
            *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
            PurgeAction::None
        }
        (cur, PurgeEvent::ActiveSweep { live: Some(live), os_retained }) => {
            let (peak_live, prev_baseline, prev_soft) = match cur {
                PurgeTracker::Unprimed => (live, None, 0),
                PurgeTracker::Tracking {
                    peak_live,
                    baseline_retained,
                    soft_sweeps,
                } => (peak_live.max(live), baseline_retained, soft_sweeps),
                PurgeTracker::Uncounted { soft_sweeps } => (live, None, soft_sweeps),
            };
            let elapsed = prev_soft.saturating_add(1);
            let dropped = peak_live.saturating_sub(live) >= PURGE_DROP_BYTES;
            let high_overhead = match (prev_baseline, os_retained) {
                (Some(base), Some(os)) => os.saturating_sub(base) >= PURGE_OVERHEAD_BYTES,
                _ => false,
            };
            let due_periodic = elapsed >= PERIODIC_PURGE_SWEEPS
                || (high_overhead && elapsed >= HIGH_OVERHEAD_SWEEPS);
            if dropped || due_periodic {
                *state = PurgeTracker::Tracking {
                    peak_live: live,
                    baseline_retained: prev_baseline,
                    soft_sweeps: 0,
                };
                PurgeAction::Force
            } else {
                let baseline_retained = match (prev_baseline, os_retained) {
                    (Some(base), Some(os)) => Some(base.min(os)),
                    (None, Some(os)) => Some(os),
                    (prev, None) => prev,
                };
                *state = PurgeTracker::Tracking {
                    peak_live,
                    baseline_retained,
                    soft_sweeps: elapsed,
                };
                PurgeAction::Soft
            }
        }
        (cur, PurgeEvent::ActiveSweep { live: None, .. }) => {
            let prev_soft = match cur {
                PurgeTracker::Unprimed => 0,
                PurgeTracker::Tracking { soft_sweeps, .. }
                | PurgeTracker::Uncounted { soft_sweeps } => soft_sweeps,
            };
            let elapsed = prev_soft.saturating_add(1);
            if elapsed >= PERIODIC_PURGE_SWEEPS {
                *state = PurgeTracker::Uncounted { soft_sweeps: 0 };
                PurgeAction::Force
            } else {
                *state = PurgeTracker::Uncounted { soft_sweeps: elapsed };
                PurgeAction::Soft
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static PURGE_TRACKER: std::cell::Cell<PurgeTracker> = const { std::cell::Cell::new(PurgeTracker::Unprimed) };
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
fn observe_live_heap() {
    if let Some(live) = sample_live_bytes() {
        PURGE_TRACKER.with(|cell| {
            let prev = cell.get();
            let mut next = prev;
            let _ = step_purge(&mut next, PurgeEvent::ObserveLive(live));
            if next != prev {
                cell.set(next);
            }
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_active_purge() {
    let live = sample_live_bytes();
    let cur = PURGE_TRACKER.with(std::cell::Cell::get);
    let os_retained = if cur.needs_os_retained(live) {
        sample_os_retained()
    } else {
        None
    };
    let mut next = cur;
    let action = step_purge(&mut next, PurgeEvent::ActiveSweep { live, os_retained });
    PURGE_TRACKER.with(|cell| cell.set(next));
    match action {
        PurgeAction::Force => {
            crate::collect_thread_heap();
            let post_live = sample_live_bytes();
            let post_os = post_live.and_then(|_| sample_os_retained());
            PURGE_TRACKER.with(|cell| {
                let mut cur = cell.get();
                let _ = step_purge(
                    &mut cur,
                    PurgeEvent::AfterForcePurge {
                        live: post_live,
                        os_retained: post_os,
                    },
                );
                cell.set(cur);
            });
        }
        PurgeAction::Soft => crate::purge_free_pages_soft(),
        PurgeAction::None => {}
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn note_external_purge() {
    let live = sample_live_bytes();
    PURGE_TRACKER.with(|cell| {
        let mut cur = cell.get();
        let _ = step_purge(&mut cur, PurgeEvent::ExternalPurge { live });
        cell.set(cur);
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn note_full_rest() {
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
    Scheduled { due: f64 },
}

enum SweepEvent {
    Poll { now: f64, active: bool },
    Rested,
}

enum SweepEffect {
    None,
    Schedule(f64),
    Run { reschedule: Option<f64> },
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
            if active {
                let next = now + SWEEP_INTERVAL_SECS;
                *state = MemorySweep::Scheduled { due: next };
                SweepEffect::Run { reschedule: Some(next) }
            } else {
                *state = MemorySweep::Rested;
                SweepEffect::Run { reschedule: None }
            }
        }
        // Already armed on Rune's clock; do not re-push a new wake deadline on every poll.
        (MemorySweep::Scheduled { .. }, SweepEvent::Poll { .. }) => SweepEffect::None,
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
    if next != prev {
        *s.kernel.slots.get_or_default(&SWEEP) = next;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if active || !matches!(prev, MemorySweep::Rested) {
        observe_live_heap();
    }
    match effect {
        SweepEffect::None => {}
        SweepEffect::Schedule(due) => tx.wake_at(due),
        SweepEffect::Run { reschedule } => {
            sweep_all(s, false);
            #[cfg(not(target_arch = "wasm32"))]
            run_active_purge();
            if let Some(due) = reschedule {
                tx.wake_at(due);
            }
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

fn sweep_all(s: &mut App, full_rest: bool) {
    let scheduler = s.kernel.scheduler.clone();
    let has_rest_hooks = scheduler.rest_names().next().is_some();
    let other_unreported = windows::any_other_window_unreported(&s.window.id);

    // Sweep every server half this window holds (active + parked) using per-server tab visibility.
    let initial_active = crate::servers::runtime::active(s).clone();
    let keys = s.checkout.keys();
    let mut all_kept_ids: HashSet<String> = HashSet::new();
    let mut all_keep_dirs: HashSet<String> = HashSet::new();
    let mut removed_any = false;
    for key in &keys {
        let is_initial = *key == initial_active;
        let _ = crate::servers::runtime::with_server(s, key, |s| {
            let (kept_ids, keep_dirs, removed) = sweep_current_server(s, other_unreported, full_rest, is_initial);
            all_kept_ids.extend(kept_ids);
            all_keep_dirs.extend(keep_dirs);
            removed_any |= removed;
        });
    }

    // Prune per-window caches only when there are actually stale entries (avoids dirtying Tracked
    // cells during quiet 30 s sweeps).
    let review_gone: Vec<String> = s
        .kernel
        .slots
        .get(&crate::review::REVIEW)
        .sessions
        .keys()
        .filter(|id| !all_kept_ids.contains(*id))
        .cloned()
        .collect();
    if full_rest || !review_gone.is_empty() {
        let shown_refs: HashSet<&str> = all_kept_ids.iter().map(String::as_str).collect();
        let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
        for id in &review_gone {
            review.sessions.remove(id);
        }
        review.prune_cache(&shown_refs, &all_keep_dirs);
    }
    let files_gone: Vec<String> = s
        .kernel
        .slots
        .get(&files::FILES)
        .sessions
        .keys()
        .filter(|id| !all_kept_ids.contains(*id))
        .cloned()
        .collect();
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
        if has_rest_hooks {
            scheduler.run_rest(s, &|id| all_kept_ids.contains(id));
        }
    } else {
        let _ = crate::plugin_host::PluginHostFeature::prune_caches(s, &|id| all_kept_ids.contains(id), false);
        let _ = crate::plugin_host::PluginHostFeature::step_active_gc(s);
    }
}

fn sweep_current_server(s: &mut App, other_unreported: bool, full_rest: bool, is_initial: bool) -> (HashSet<String>, HashSet<String>, bool) {
    let active_server = crate::servers::runtime::active(s).clone();
    let other_shown = windows::other_windows_shown(&s.window.id, &active_server);
    let route_session = match &*s.route {
        Route::Session { server, id } if *server == active_server => Some(id.as_str()),
        _ => None,
    };
    let held_opening = s.opening.as_ref().and_then(|o| match &o.from {
        Route::Session { server, id } if *server == active_server => Some(id.as_str()),
        _ => None,
    });
    let any_tab_here = s.tabs.iter().any(|t| t.server == active_server);
    let draft_route_here = is_initial && matches!(&*s.route, Route::Draft(_));
    let session_tabs_here: Vec<&str> = s
        .tabs
        .iter()
        .filter(|t| !t.is_draft() && t.server == active_server)
        .map(|t| t.id.as_str())
        .collect();
    let shown: HashSet<&str> = session_tabs_here
        .iter()
        .copied()
        .chain(route_session)
        .chain(held_opening)
        .chain(s.running.iter().map(String::as_str))
        .chain(other_shown.iter().map(String::as_str))
        .collect();
    let kept = |id: &str| s.queue.starts.has(id) || s.ancestors(id).any(|a| shown.contains(a));
    let gone: Vec<String> = if other_unreported {
        Vec::new()
    } else {
        s.transcripts.keys().filter(|id| !kept(id)).cloned().collect()
    };
    let kept_ids: HashSet<String> = shown
        .iter()
        .map(|id| (*id).to_owned())
        .chain(s.sessions.iter().filter(|sess| kept(&sess.id)).map(|sess| sess.id.clone()))
        .collect();
    let removed = !gone.is_empty();
    if full_rest || removed {
        let keep_pages: HashSet<String> = kept_ids
            .iter()
            .cloned()
            .chain(s.transcripts.keys().filter(|id| other_unreported || kept(id)).cloned())
            .collect();
        let keep_id = |id: &str| keep_pages.contains(id);
        s.pages.rest(&keep_id);
        s.context_windows.retain(active_server.as_str(), &keep_id);
    }
    if removed {
        for id in &gone {
            s.transcript_edits.remove(&mut s.transcripts, id);
        }
    }
    let keep_dirs: HashSet<String> = s
        .sessions
        .iter()
        .filter(|sess| kept_ids.contains(&sess.id))
        .map(|sess| crate::review::dir_key(&sess.directory))
        .filter(|d| !d.is_empty())
        .collect();

    // Servers with no open tabs or route drop all decoded pixels; active servers trim to rest
    // budgets on idle full rest or keep active viewport budgets during quiet periodic sweeps.
    if !any_tab_here && route_session.is_none() && !draft_route_here {
        s.composer_ext.attach.store.rest_pixels();
    } else if full_rest {
        s.composer_ext.attach.store.rest();
    } else {
        s.composer_ext.attach.store.trim_active();
    }
    (kept_ids, keep_dirs, removed)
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
