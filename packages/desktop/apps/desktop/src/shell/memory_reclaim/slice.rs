//! Explicit incremental state machine slicing 5-minute `SweepMode::Maintenance` passes across
//! quiet polls so server graph builds, table pruning, user-message retention, quiet tail cleanups,
//! and PsychoScript GC never stack into one multi-millisecond UI frame.
//!
//! `App::on_rest` (`FullRest` / `HiddenRest`) cancels any in-progress incremental pass cleanly
//! before running its synchronous full-rest sweep. Immediately before each destructive phase
//! (`PruningTables` and `RetainingUsersAndMaps`), complete holds are refreshed across every active
//! and parked server (`collect_server_ancestor_holds` + `ServerKeep::extend_all`), and destructive
//! pruning defers whenever a sibling window is unreported (`other_unreported`).

use std::cell::Cell;
use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
use rune::{Tracked, WakeKey};

use super::keep::{
    ServerKeep, collect_all_kept, hash_transcript_key, push_surviving_hashes, run_user_retain,
    stale_slot_keys,
};
#[cfg(target_arch = "wasm32")]
use super::maintenance::drop_transcripts_now as drop_transcripts_sync;
use super::maintenance::{
    SweepMode, begin_maintenance_reclaim, drop_transcripts_off_ui as offload_transcripts,
    end_maintenance_reclaim, run_maintenance_gc_and_heap, run_maintenance_quiet_tail,
    sweep_media_store,
};
use super::{SWEEP, forget_files_session_all, soak, trim};
use crate::{App, Route, files, windows};

/// Gentle inter-slice spacing on quiet polls (`50 ms`) so slices never stack on back-to-back
/// 60/120 Hz frames while completing well under the 10-second `App::on_rest` window.
const SLICE_GAP_SECS: f64 = 0.050;
/// Quiet-settle retry delay (`120 ms`) when a slice pauses for `is_persist_frame_busy()` or
/// `tx.input_waiting()`.
const PAUSE_RETRY_SECS: f64 = 0.120;
/// Hard cap (`5 s`) while `!input_waiting` so continuous streaming or spinner frames cannot starve
/// an incremental maintenance pass indefinitely.
const MAX_DEFER_SECS: f64 = 5.0;
const DUE_EPS_SECS: f64 = 1e-4;
/// Replaceable, cancellable per-window wake key for incremental maintenance slices (`"maint_sl"`).
const MAINTENANCE_SLICE_WAKE_KEY: WakeKey = WakeKey::new(0x6d61_696e_745f_736c);

/// Cross-server liveness accumulator shared between synchronous sweeps (`Active` / `FullRest` /
/// `HiddenRest`) and incremental `MaintenanceSlice` passes.
#[derive(Default)]
pub(super) struct SweepAccum {
    pub(super) keep_servers: Vec<ServerKey>,
    pub(super) kept_ids: HashSet<String>,
    pub(super) kept_scoped: soak::ScopedKept,
    pub(super) keep_dirs: HashSet<String>,
    pub(super) live_flag_dirs: Vec<(ServerKey, String)>,
    pub(super) transcript_hashes: Vec<u64>,
    pub(super) removed_any: bool,
    pub(super) rest_search: bool,
}

/// Process-wide (UI-thread) RAII ownership lease for the single `MaintenanceSweep` perf bracket so
/// concurrent multi-window incremental maintenance sweeps never double-begin or prematurely end
/// another window's bracket, and cancelling or closing the owning window always releases it.
struct MaintenanceBracket(u64);

thread_local! {
    static NEXT_BRACKET_TOKEN: Cell<u64> = const { Cell::new(1) };
    static ACTIVE_BRACKET_OWNER: Cell<Option<u64>> = const { Cell::new(None) };
}

impl MaintenanceBracket {
    fn try_acquire() -> Option<Self> {
        ACTIVE_BRACKET_OWNER.with(|owner| {
            if owner.get().is_some() {
                return None;
            }
            let token = NEXT_BRACKET_TOKEN.with(|next| {
                let id = next.get();
                next.set(id.wrapping_add(1).max(1));
                id
            });
            owner.set(Some(token));
            begin_maintenance_reclaim();
            Some(Self(token))
        })
    }
}

impl Drop for MaintenanceBracket {
    fn drop(&mut self) {
        ACTIVE_BRACKET_OWNER.with(|owner| {
            if owner.get() == Some(self.0) {
                owner.set(None);
                end_maintenance_reclaim();
            }
        });
    }
}

/// Per-window incremental slice state paired with its optional process-global perf bracket lease
/// (dropped automatically on completion, `App::on_rest` cancel, or window close).
#[derive(Default)]
pub(super) struct SliceRunner {
    state: MaintenanceSlice,
    bracket: Option<MaintenanceBracket>,
}

/// Explicit pacing sub-state for an active [`MaintenanceSlice`] (no encoded `Option`/bool flags).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SlicePace {
    /// Ready to advance on the next quiet poll at or after `due`.
    Scheduled { due: f64, wake_armed: f64 },
    /// Deferred by `is_persist_frame_busy()` or `tx.input_waiting()`; preserves `earliest_due` so
    /// the 50 ms inter-slice gap is never bypassed if the window settles early, retries at
    /// `wake_armed`, and forces one bounded slice (while `!input_waiting`) once `MAX_DEFER_SECS`
    /// elapses past `first_paused`.
    Paused {
        earliest_due: f64,
        first_paused: f64,
        wake_armed: f64,
    },
}

/// Explicit state machine stepping a 5-minute `SweepMode::Maintenance` sweep one bounded slice per
/// quiet poll. `SweepAccum` is boxed so `Idle` keeps `SweepSlot` compact (`<= 64 B`).
#[derive(Default)]
pub(super) enum MaintenanceSlice {
    #[default]
    Idle,
    SweepingServers {
        keys: Vec<ServerKey>,
        idx: usize,
        acc: Box<SweepAccum>,
        pace: SlicePace,
    },
    PruningTables {
        acc: Box<SweepAccum>,
        pace: SlicePace,
    },
    RetainingUsersAndMaps {
        acc: Box<SweepAccum>,
        pace: SlicePace,
    },
    QuietTailCleanups {
        pace: SlicePace,
    },
    PluginGcAndHeap {
        pace: SlicePace,
    },
}

impl MaintenanceSlice {
    fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    fn pace_mut(&mut self) -> Option<&mut SlicePace> {
        match self {
            Self::Idle => None,
            Self::SweepingServers { pace, .. }
            | Self::PruningTables { pace, .. }
            | Self::RetainingUsersAndMaps { pace, .. }
            | Self::QuietTailCleanups { pace }
            | Self::PluginGcAndHeap { pace } => Some(pace),
        }
    }
}

enum SliceEvent {
    Start {
        now: f64,
        keys: Vec<ServerKey>,
        acc: Box<SweepAccum>,
    },
    Poll {
        now: f64,
        busy: bool,
        input_waiting: bool,
    },
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SliceEffect {
    None,
    WakeAt(f64),
    RunStep,
    Cancelled,
}

fn next_pace(now: f64) -> SlicePace {
    let due = now + SLICE_GAP_SECS;
    SlicePace::Scheduled { due, wake_armed: due }
}

fn pause_pace(pace: &mut SlicePace, now: f64, allow_cap: bool) -> SliceEffect {
    if !now.is_finite() {
        return if allow_cap { SliceEffect::RunStep } else { SliceEffect::None };
    }
    match *pace {
        SlicePace::Scheduled { due, wake_armed } => {
            let next_due = (now + PAUSE_RETRY_SECS).max(due);
            if wake_armed > now + DUE_EPS_SECS && wake_armed <= next_due + DUE_EPS_SECS {
                *pace = SlicePace::Paused { earliest_due: due, first_paused: now, wake_armed };
                SliceEffect::None
            } else {
                *pace = SlicePace::Paused { earliest_due: due, first_paused: now, wake_armed: next_due };
                SliceEffect::WakeAt(next_due)
            }
        }
        SlicePace::Paused { earliest_due, first_paused, wake_armed } => {
            let origin = first_paused.min(now);
            let hard_cap = (origin + MAX_DEFER_SECS).max(earliest_due);
            if allow_cap && now + DUE_EPS_SECS >= hard_cap {
                return SliceEffect::RunStep;
            }
            let next_due = if allow_cap {
                (now + PAUSE_RETRY_SECS).max(earliest_due).min(hard_cap)
            } else {
                (now + PAUSE_RETRY_SECS).max(earliest_due)
            };
            if wake_armed > now + DUE_EPS_SECS && wake_armed <= next_due + DUE_EPS_SECS {
                *pace = SlicePace::Paused { earliest_due, first_paused: origin, wake_armed };
                SliceEffect::None
            } else {
                *pace = SlicePace::Paused { earliest_due, first_paused: origin, wake_armed: next_due };
                SliceEffect::WakeAt(next_due)
            }
        }
    }
}

fn step_slice(state: &mut MaintenanceSlice, event: SliceEvent) -> SliceEffect {
    match event {
        SliceEvent::Start { now, keys, acc } => {
            if state.is_active() {
                return SliceEffect::None;
            }
            let pace = SlicePace::Scheduled { due: now, wake_armed: now };
            *state = if keys.is_empty() {
                MaintenanceSlice::PruningTables { acc, pace }
            } else {
                MaintenanceSlice::SweepingServers { keys, idx: 0, acc, pace }
            };
            SliceEffect::RunStep
        }
        SliceEvent::Poll { now, busy, input_waiting } => {
            let Some(pace) = state.pace_mut() else {
                return SliceEffect::None;
            };
            if input_waiting {
                return pause_pace(pace, now, false);
            }
            if busy {
                return pause_pace(pace, now, true);
            }
            match *pace {
                SlicePace::Scheduled { due, .. } if now.is_finite() && now + DUE_EPS_SECS < due => {
                    SliceEffect::None
                }
                SlicePace::Paused { earliest_due, wake_armed, .. }
                    if now.is_finite() && now + DUE_EPS_SECS < earliest_due =>
                {
                    *pace = SlicePace::Scheduled { due: earliest_due, wake_armed: earliest_due };
                    if wake_armed > earliest_due + DUE_EPS_SECS || wake_armed <= now + DUE_EPS_SECS {
                        SliceEffect::WakeAt(earliest_due)
                    } else {
                        SliceEffect::None
                    }
                }
                _ => SliceEffect::RunStep,
            }
        }
        SliceEvent::Cancel => {
            if !state.is_active() {
                return SliceEffect::None;
            }
            *state = MaintenanceSlice::Idle;
            SliceEffect::Cancelled
        }
    }
}

/// Fast untracked probe so steady-state `poll` skips slice work in O(1) when `Idle`.
pub(super) fn is_active(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWEEP).is_some_and(|sl| sl.maint_slice.borrow().state.is_active())
}

/// Cancels any in-progress incremental maintenance pass before synchronous `App::on_rest`.
pub(super) fn cancel_on_rest(s: &App, tx: &mut rune::Tx) {
    let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
        return;
    };
    let mut runner = sl.maint_slice.borrow_mut();
    if step_slice(&mut runner.state, SliceEvent::Cancel) == SliceEffect::Cancelled {
        runner.bracket = None;
        tx.cancel_wake(MAINTENANCE_SLICE_WAKE_KEY);
    }
}

/// Starts a new incremental 5-minute maintenance pass and immediately advances the first slice if
/// the current frame is quiet (or schedules a gentle retry wake if busy / input waiting).
pub(super) fn start_maintenance(s: &mut App, tx: &mut rune::Tx, now: f64, input_waiting: bool) {
    if is_active(s) {
        return;
    }
    let win_id = Tracked::untracked(&s.window).id.clone();
    let keys = s.checkout.keys();
    let mut acc = Box::new(SweepAccum {
        keep_servers: keys.clone(),
        rest_search: !crate::switcher::is_search_open(s),
        ..Default::default()
    });
    soak::seed_window_kept(s, &win_id, &mut acc.keep_servers, &mut acc.kept_ids, &mut acc.kept_scoped, &mut acc.live_flag_dirs);
    soak::seed_tab_review_dirs(s, &mut acc.keep_dirs);
    let started = {
        let slot = s.kernel.slots.get_or_default(&SWEEP);
        let mut runner = slot.maint_slice.borrow_mut();
        if step_slice(&mut runner.state, SliceEvent::Start { now, keys, acc }) == SliceEffect::RunStep {
            runner.bracket = MaintenanceBracket::try_acquire();
            true
        } else {
            false
        }
    };
    if started {
        poll_maintenance(s, tx, now, input_waiting);
    }
}

/// Advances at most one bounded slice of an active incremental maintenance pass on quiet polls,
/// pausing automatically when `is_persist_frame_busy()` or `input_waiting` is true.
pub(super) fn poll_maintenance(s: &mut App, tx: &mut rune::Tx, now: f64, input_waiting: bool) {
    let busy = crate::tick::can_throttle(s) && crate::tick::is_persist_frame_busy();
    let effect = {
        let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
            return;
        };
        let mut runner = sl.maint_slice.borrow_mut();
        step_slice(&mut runner.state, SliceEvent::Poll { now, busy, input_waiting })
    };
    match effect {
        SliceEffect::None | SliceEffect::Cancelled => {}
        SliceEffect::WakeAt(due) => tx.wake_at_key(MAINTENANCE_SLICE_WAKE_KEY, due),
        SliceEffect::RunStep => {
            let current = {
                let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
                    return;
                };
                std::mem::take(&mut sl.maint_slice.borrow_mut().state)
            };
            let (next, wake) = execute_slice(s, tx, current, now);
            let done = !next.is_active();
            if let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) {
                let mut runner = sl.maint_slice.borrow_mut();
                runner.state = next;
                if done {
                    runner.bracket = None;
                }
            }
            match wake {
                Some(due) => tx.wake_at_key(MAINTENANCE_SLICE_WAKE_KEY, due),
                None => tx.cancel_wake(MAINTENANCE_SLICE_WAKE_KEY),
            }
        }
    }
}

/// Refreshes complete liveness holds across EVERY current active and parked server (open tabs,
/// routes, opening holds, sibling windows, `collect_server_ancestor_holds` for running/pending/
/// request/inbox/unsent/subagent chains, `ServerKeep::extend_all`, and all resident transcripts)
/// immediately before each destructive pruning phase so sessions or events arriving on parked
/// servers between slices are never evicted.
fn refresh_complete_holds(
    s: &mut App,
    win_id: &str,
    acc: &mut SweepAccum,
    need_review_dirs: bool,
    push_hashes: bool,
) {
    let current_keys = s.checkout.keys();
    for key in &current_keys {
        if !acc.keep_servers.contains(key) {
            acc.keep_servers.push(key.clone());
        }
    }
    acc.kept_scoped.clear();
    soak::seed_window_kept(s, win_id, &mut acc.keep_servers, &mut acc.kept_ids, &mut acc.kept_scoped, &mut acc.live_flag_dirs);
    if need_review_dirs {
        soak::seed_tab_review_dirs(s, &mut acc.keep_dirs);
    }
    if push_hashes {
        acc.transcript_hashes.clear();
    }
    for key in &current_keys {
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            let srv = crate::servers::runtime::active(s).clone();
            let other_shown = windows::other_windows_shown(win_id, &srv);
            let extra = soak::collect_server_ancestor_holds(
                s,
                &srv,
                &other_shown,
                &mut acc.kept_ids,
                &mut acc.live_flag_dirs,
            );
            let keep = ServerKeep::new(
                &srv,
                Tracked::untracked(&s.tabs),
                Tracked::untracked(&s.route),
                Tracked::untracked(&s.opening).as_ref(),
                Tracked::untracked(&s.running),
                &other_shown,
                Tracked::untracked(&s.queue.starts),
                &s.sessions,
                s.kernel.slots.try_untracked(&crate::session_catalog::CATALOG),
                crate::session_cost::sessions_lineage_version(s),
            );
            let srv_kept = acc.kept_scoped.entry(srv.clone()).or_default();
            srv_kept.extend(extra);
            keep.extend_all(srv_kept, need_review_dirs.then_some(&mut acc.keep_dirs));
            for sid in Tracked::untracked(&s.transcripts).keys() {
                if !srv_kept.contains(sid) {
                    srv_kept.insert(sid.clone());
                }
                if push_hashes {
                    acc.transcript_hashes.push(hash_transcript_key(&srv, sid));
                }
            }
            for id in srv_kept.iter() {
                if !acc.kept_ids.contains(id) {
                    acc.kept_ids.insert(id.clone());
                }
            }
        });
    }
}

fn execute_slice(
    s: &mut App,
    tx: &mut rune::Tx,
    current: MaintenanceSlice,
    now: f64,
) -> (MaintenanceSlice, Option<f64>) {
    match current {
        MaintenanceSlice::Idle => (MaintenanceSlice::Idle, None),
        MaintenanceSlice::SweepingServers { keys, mut idx, mut acc, .. } => {
            let win_id = Tracked::untracked(&s.window).id.clone();
            let other_unreported = windows::any_other_window_unreported(&win_id);
            let active_now = crate::servers::runtime::active(s).clone();
            acc.rest_search = !crate::switcher::is_search_open(s);
            while let Some(key) = keys.get(idx).cloned() {
                idx += 1;
                let is_active = key == active_now;
                let ran = crate::servers::runtime::with_server_no_snap(s, &key, |s| {
                    sweep_current_server(s, other_unreported, SweepMode::Maintenance, is_active, None, &mut acc);
                })
                .is_some();
                if ran {
                    break;
                }
            }
            let live_keys = s.checkout.keys();
            while idx < keys.len() && !live_keys.contains(&keys[idx]) {
                idx += 1;
            }
            let pace = next_pace(now);
            let due = now + SLICE_GAP_SECS;
            if idx < keys.len() {
                (MaintenanceSlice::SweepingServers { keys, idx, acc, pace }, Some(due))
            } else {
                (MaintenanceSlice::PruningTables { acc, pace }, Some(due))
            }
        }
        MaintenanceSlice::PruningTables { mut acc, .. } => {
            let win_id = Tracked::untracked(&s.window).id.clone();
            let other_unreported = windows::any_other_window_unreported(&win_id);
            if !other_unreported {
                refresh_complete_holds(s, &win_id, &mut acc, true, false);
            }
            prune_window_tables(s, SweepMode::Maintenance, &mut acc, other_unreported);
            let due = now + SLICE_GAP_SECS;
            (MaintenanceSlice::RetainingUsersAndMaps { acc, pace: next_pace(now) }, Some(due))
        }
        MaintenanceSlice::RetainingUsersAndMaps { mut acc, .. } => {
            let win_id = Tracked::untracked(&s.window).id.clone();
            let other_unreported = windows::any_other_window_unreported(&win_id);
            let single_window = !other_unreported && !windows::any_other_live_window(&win_id);
            if !other_unreported {
                refresh_complete_holds(s, &win_id, &mut acc, false, true);
            }
            let active_now = crate::servers::runtime::active(s).clone();
            let ran_user_retain = run_user_retain(
                s,
                std::mem::take(&mut acc.transcript_hashes),
                acc.removed_any,
                SweepMode::Maintenance,
                other_unreported,
                false,
            );
            if !other_unreported {
                let _ = crate::plugin_host::PluginHostFeature::prune_caches_maintenance(
                    s,
                    &|id| acc.kept_ids.contains(id),
                );
                if Tracked::untracked(&s.timeline_fx.expanded)
                    .has_prunable_maintenance(&|id| acc.kept_ids.contains(id))
                {
                    let _ = s
                        .timeline_fx
                        .expanded
                        .prune_maintenance(&|id| acc.kept_ids.contains(id));
                }
                soak::prune_maintenance_maps(
                    s,
                    &active_now,
                    single_window,
                    &acc.keep_servers,
                    &acc.kept_ids,
                    &mut acc.live_flag_dirs,
                );
            }
            if !ran_user_retain {
                opencode_kit::model::prune_interners();
            }
            opencode_kit::model::release_tls_zstd_contexts();
            let due = now + SLICE_GAP_SECS;
            (MaintenanceSlice::QuietTailCleanups { pace: next_pace(now) }, Some(due))
        }
        MaintenanceSlice::QuietTailCleanups { .. } => {
            run_maintenance_quiet_tail(s, tx);
            let due = now + SLICE_GAP_SECS;
            (MaintenanceSlice::PluginGcAndHeap { pace: next_pace(now) }, Some(due))
        }
        MaintenanceSlice::PluginGcAndHeap { .. } => {
            run_maintenance_gc_and_heap(s, now, false);
            #[cfg(all(
                not(target_arch = "wasm32"),
                not(any(target_os = "windows", target_os = "macos"))
            ))]
            super::linux_purge::run_active_purge(super::linux_purge::SweepKind::Periodic);
            (MaintenanceSlice::Idle, None)
        }
    }
}

pub(super) fn prune_window_tables(
    s: &mut App,
    mode: SweepMode,
    acc: &mut SweepAccum,
    other_unreported: bool,
) {
    let (full_rest, full_keep) = (mode.is_full_rest(), mode.is_rest_or_maintenance());
    if !other_unreported {
        let (review_gone, files_gone) = stale_slot_keys(s, &acc.kept_ids);
        let review_plan = trim::review_sweep_plan(s, mode);
        if !full_keep
            && (acc.removed_any || !review_gone.is_empty() || !files_gone.is_empty() || review_plan.check)
        {
            let win_id = Tracked::untracked(&s.window).id.clone();
            acc.kept_scoped.clear();
            (acc.kept_ids, acc.keep_dirs) = collect_all_kept(
                s, &acc.keep_servers, !review_gone.is_empty() || review_plan.check, &mut acc.kept_scoped,
            );
            soak::seed_window_kept(s, &win_id, &mut acc.keep_servers, &mut acc.kept_ids, &mut acc.kept_scoped, &mut acc.live_flag_dirs);
            if acc.removed_any {
                for key in &acc.keep_servers {
                    let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
                        let srv = crate::servers::runtime::active(s).clone();
                        let other = windows::other_windows_shown(&win_id, &srv);
                        let extra = soak::collect_server_ancestor_holds(
                            s, &srv, &other, &mut acc.kept_ids, &mut acc.live_flag_dirs,
                        );
                        if !extra.is_empty() {
                            acc.kept_scoped.entry(srv).or_default().extend(extra);
                        }
                    });
                }
            }
        }
        if full_rest || !review_gone.is_empty() || review_plan.check {
            trim::prune_review(s, &review_gone, &acc.kept_ids, &acc.keep_dirs, mode, review_plan);
        }
        if full_keep || !files_gone.is_empty() {
            if let Some(files) = s.kernel.slots.try_untracked(&files::FILES) {
                files.retain_reply_links(|id| acc.kept_ids.contains(id));
            }
            for id in &files_gone { forget_files_session_all(s, id); }
        }
        if full_keep || acc.removed_any { soak::prune_side_tables(s, &acc.kept_ids, &acc.kept_scoped); }
    }
    trim::prune_files(s, mode);
    trim::trim_turn_diffs(s, mode);
    opencode_code_view::sweep_syntax_pool(full_rest);
}

pub(super) fn sweep_current_server(
    s: &mut App,
    other_unreported: bool,
    mode: SweepMode,
    is_initial: bool,
    candidates: Option<&HashSet<String>>,
    acc: &mut SweepAccum,
) {
    let active_server = crate::servers::runtime::active(s).clone();
    let mut other_shown = windows::other_windows_shown(&Tracked::untracked(&s.window).id, &active_server);
    crate::plugin_host::native::thread::keep(s, &mut other_shown);
    let extra_kept = if mode.is_rest_or_maintenance() {
        soak::collect_server_ancestor_holds(s, &active_server, &other_shown, &mut acc.kept_ids, &mut acc.live_flag_dirs)
    } else {
        HashSet::new()
    };
    if !extra_kept.is_empty() {
        acc.kept_scoped.entry(active_server.clone()).or_default().extend(extra_kept.iter().cloned());
    }
    let same_srv = |srv: &ServerKey| crate::servers::runtime::same_peer_key(srv, &active_server);
    let (any_tab_here, route_here, draft_route_here, gone, kept_inboxes) = {
        let (tabs, route) = (Tracked::untracked(&s.tabs), Tracked::untracked(&s.route));
        let any_tab_here = tabs.iter().any(|t| same_srv(&t.server));
        let route_here = matches!(route, Route::Session { server, .. } if same_srv(server));
        let draft_route_here = is_initial && matches!(route, Route::Draft(_));
        let transcripts = Tracked::untracked(&s.transcripts);
        let keep = ServerKeep::new(
            &active_server, tabs, route, Tracked::untracked(&s.opening).as_ref(),
            Tracked::untracked(&s.running), &other_shown, Tracked::untracked(&s.queue.starts),
            &s.sessions, s.kernel.slots.try_untracked(&crate::session_catalog::CATALOG),
            crate::session_cost::sessions_lineage_version(s),
        );
        let gone: Vec<String> = if other_unreported {
            Vec::new()
        } else {
            transcripts.keys().filter(|id| !keep.is_kept(id)).cloned().collect()
        };
        push_surviving_hashes(&active_server, transcripts, &gone, &mut acc.transcript_hashes);
        if let Some(cands) = candidates {
            for id in cands {
                if keep.is_kept(id) {
                    if !acc.kept_ids.contains(id) { acc.kept_ids.insert(id.clone()); }
                    acc.kept_scoped.entry(active_server.clone()).or_default().insert(id.clone());
                }
            }
        } else {
            let srv_kept = acc.kept_scoped.entry(active_server.clone()).or_default();
            keep.extend_all(srv_kept, Some(&mut acc.keep_dirs));
            for id in srv_kept.iter() {
                if !acc.kept_ids.contains(id) { acc.kept_ids.insert(id.clone()); }
            }
        }
        let keep_id = |id: &str| (other_unreported && transcripts.contains_key(id)) || keep.is_kept(id);
        if mode.is_rest_or_maintenance() || !gone.is_empty() {
            #[cfg(target_arch = "wasm32")]
            if mode.is_hidden_rest() { s.pages.rest_with_now(&keep_id, !is_initial); } else { s.pages.rest_with(&keep_id, !is_initial); }
            #[cfg(not(target_arch = "wasm32"))]
            s.pages.rest_with(&keep_id, !is_initial);
            s.context_windows.retain(active_server.as_str(), &keep_id);
            if mode.is_rest_or_maintenance() {
                let (requests, pending) = (Tracked::untracked(&s.requests), Tracked::untracked(&s.pending));
                let keep_read = |id: &str| keep_id(id) || extra_kept.contains(id);
                let live_req = |rid: &str| requests.iter().any(|(_, id)| id == rid) || pending.iter().any(|p| p.id() == rid);
                if Tracked::untracked(&s.request_reads).has_prunable(&keep_read, &live_req) {
                    s.request_reads.prune_maintenance(&keep_read, &live_req);
                }
            }
        } else { Tracked::untracked(&s.pages).trim_active(&keep_id, !is_initial); }
        if !is_initial || mode.is_rest_or_maintenance() {
            let mut keep_dirs: Vec<&str> = Vec::new();
            for t in tabs {
                if same_srv(&t.server) && !t.directory.is_empty() && !keep_dirs.contains(&t.directory.as_str()) {
                    keep_dirs.push(t.directory.as_str());
                }
            }
            keep.push_kept_dirs(&mut keep_dirs);
            let default_dir = Tracked::untracked(&s.default_dir).as_str();
            if !default_dir.is_empty() && !keep_dirs.contains(&default_dir) { keep_dirs.push(default_dir); }
            if is_initial
                && let Route::Session { server, id } = route
                && same_srv(server)
                && let Some(dir) = Tracked::untracked(&s.sessions)
                    .iter()
                    .find(|sess| sess.id.as_str() == id.as_str())
                    .map(|sess| sess.directory.as_str())
                    .filter(|d| !d.is_empty())
                && !keep_dirs.contains(&dir)
            {
                keep_dirs.push(dir);
            }
            let _ = s.jobs.server.picker_reads.trim_parked(&keep_dirs);
            if mode.is_rest_or_maintenance() {
                for dir in &keep_dirs { acc.live_flag_dirs.push((active_server.clone(), (*dir).to_owned())); }
            }
        }
        let kept_inboxes: Vec<String> = Tracked::untracked(&s.inboxes)
            .keys()
            .filter(|id| keep.is_kept(id) || extra_kept.contains(*id))
            .cloned()
            .collect();
        (any_tab_here, route_here, draft_route_here, gone, kept_inboxes)
    };
    if !is_initial && Tracked::untracked(&s.composer_ext.pickers.catalog).has_inactive_lru() {
        s.composer_ext.pickers.catalog.clear_inactive_lru();
    }
    acc.removed_any |= !gone.is_empty();
    let dropped_transcripts: Vec<_> = gone.iter().filter_map(|id| s.transcript_edits.remove(&mut s.transcripts, id)).collect();
    #[cfg(target_arch = "wasm32")]
    if mode.is_hidden_rest() { drop_transcripts_sync(dropped_transcripts); } else { offload_transcripts(dropped_transcripts); }
    #[cfg(not(target_arch = "wasm32"))]
    offload_transcripts(dropped_transcripts);
    soak::prune_server_inboxes(s, &active_server, other_unreported, &other_shown, |id| {
        kept_inboxes.iter().any(|k| k == id)
    });
    if !other_unreported {
        let parked_zero_tab = s.is_parked_zero_tab_server(&active_server, is_initial);
        if mode.is_rest_or_maintenance() {
            let _ = s.prune_sessions_on_reclaim(parked_zero_tab);
        } else {
            let _ = s.trim_sessions_on_active_sweep(parked_zero_tab);
        }
    }
    if mode.is_rest_or_maintenance() {
        soak::prune_server_worktree_and_branches(s, &active_server, is_initial, &acc.keep_servers);
    }
    if acc.rest_search { s.rest_session_search(); }
    sweep_media_store(s, mode, is_initial, any_tab_here || route_here || draft_route_here, &other_shown);
}