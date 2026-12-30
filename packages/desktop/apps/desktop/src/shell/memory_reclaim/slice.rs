//! Explicit incremental state machine slicing 30-second `SweepMode::Active` and 5-minute
//! `SweepMode::Maintenance` passes across quiet polls so server graph builds, table pruning,
//! user-message retention, tail hooks, and PsychoScript GC never stack into one multi-millisecond
//! UI frame.
//!
//! `App::on_rest` (`FullRest` / `HiddenRest`) cancels any in-progress incremental pass cleanly
//! before running its synchronous full-rest sweep. Immediately before each destructive phase
//! (`PruningTables` and `RetainingUsersAndMaps`), complete holds are refreshed across every active
//! and parked server (`collect_server_ancestor_holds` + `ServerKeep::extend_all`) whenever the
//! hold-affecting version tuple changed, reusing one `ParentScratch` buffer across servers, and
//! destructive pruning defers whenever a sibling window is unreported (`other_unreported`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
use opencode_runtime::machines::memory_reclaim::slice::{
    SLICE_GAP_SECS, SliceEffect, SliceEvent, next_pace, step_slice,
};
use rune::{Tracked, WakeKey};

use super::keep::{
    HoldsCoverage, HoldsStamp, ParentScratch, ServerKeep, capture_holds_key,
    collect_active_candidates, hash_transcript_key, push_surviving_hashes, push_unique_str,
    run_user_retain, stale_slot_keys,
};
#[cfg(target_arch = "wasm32")]
use super::maintenance::drop_transcripts_now as drop_transcripts_sync;
use super::maintenance::{
    SweepMode, begin_maintenance_reclaim, drop_transcripts_off_ui as offload_transcripts,
    end_maintenance_reclaim, run_active_gc_and_heap, run_active_tail_hooks,
    run_maintenance_gc_and_heap, run_maintenance_quiet_tail, sweep_media_store,
};
use super::{SWEEP, forget_files_session_all, soak, trim};
use crate::{App, Route, windows};

/// Replaceable, cancellable per-window wake key for incremental reclaim slices (`"maint_sl"`).
const MAINTENANCE_SLICE_WAKE_KEY: WakeKey = WakeKey::new(0x6d61_696e_745f_736c);

/// Cross-server liveness accumulator shared between synchronous sweeps (`FullRest` /
/// `HiddenRest`) and incremental `MaintenanceSlice` passes (`Active` / `Maintenance`).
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
    candidates: Option<HashSet<String>>,
    parent_scratch: RefCell<ParentScratch>,
    holds_stamp: HoldsStamp,
}

impl SweepAccum {
    pub(super) fn new(keep_servers: Vec<ServerKey>) -> Self {
        Self { keep_servers, ..Default::default() }
    }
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

type MaintenanceSlice =
    opencode_runtime::machines::memory_reclaim::slice::MaintenanceSlice<ServerKey, SweepAccum>;

/// Identifies whether an incremental slice run is a 30-second active sweep (or Linux fast-drop
/// sweep) or a 5-minute maintenance sweep. Only `Maintenance` acquires the process-wide perf
/// bracket lease and runs maintenance-only cleanups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SliceKind {
    Active,
    #[cfg(all(
        not(target_arch = "wasm32"),
        not(any(target_os = "windows", target_os = "macos"))
    ))]
    ActiveFastDrop,
    Maintenance,
}

impl SliceKind {
    fn is_maintenance(self) -> bool {
        self == Self::Maintenance
    }

    fn sweep_mode(self) -> SweepMode {
        if self.is_maintenance() { SweepMode::Maintenance } else { SweepMode::Active }
    }
}

/// Per-window incremental slice state paired with its sweep kind and optional process-global perf
/// bracket lease (held only by `Maintenance`, dropped automatically on completion, `App::on_rest`
/// cancel, or window close).
#[derive(Default)]
pub(super) enum SliceRunner {
    #[default]
    Idle,
    Running {
        state: MaintenanceSlice,
        kind: SliceKind,
        bracket: Option<MaintenanceBracket>,
    },
}

impl SliceRunner {
    fn is_active(&self) -> bool {
        matches!(self, Self::Running { state, .. } if state.is_active())
    }
}

/// Fast untracked probe so steady-state `poll` skips slice work in O(1) when `Idle`.
pub(super) fn is_active(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SWEEP).is_some_and(|sl| sl.maint_slice.borrow().is_active())
}

/// Cancels any in-progress incremental reclaim pass before synchronous `App::on_rest`.
pub(super) fn cancel_on_rest(s: &App, tx: &mut rune::Tx) {
    let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
        return;
    };
    let mut runner = sl.maint_slice.borrow_mut();
    if let SliceRunner::Running { state, .. } = &mut *runner
        && step_slice(state, SliceEvent::Cancel) == SliceEffect::Cancelled
    {
        *runner = SliceRunner::Idle;
        tx.cancel_wake(MAINTENANCE_SLICE_WAKE_KEY);
    }
}

/// Starts a new incremental active or maintenance pass and immediately advances the first slice if
/// the current frame is quiet (or schedules a gentle retry wake if busy / scrolling / input waiting).
pub(super) fn start(
    s: &mut App,
    tx: &mut rune::Tx,
    now: f64,
    input_waiting: bool,
    kind: SliceKind,
) {
    if is_active(s) {
        return;
    }
    let keys = s.checkout.keys();
    let mut acc = Box::new(SweepAccum {
        keep_servers: keys.clone(),
        rest_search: kind.is_maintenance() && !crate::switcher::is_search_open(s),
        ..Default::default()
    });
    if kind.is_maintenance() {
        let win_id = Tracked::untracked(&s.window).id.clone();
        soak::seed_window_kept(
            s,
            &win_id,
            &mut acc.keep_servers,
            &mut acc.kept_ids,
            &mut acc.kept_scoped,
            &mut acc.live_flag_dirs,
        );
        soak::seed_tab_review_dirs(s, &mut acc.keep_dirs);
    }
    let mut state = MaintenanceSlice::Idle;
    if step_slice(&mut state, SliceEvent::Start { now, keys, acc }) == SliceEffect::RunStep {
        let bracket = kind.is_maintenance().then(MaintenanceBracket::try_acquire).flatten();
        let next_runner = SliceRunner::Running { state, kind, bracket };
        if let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) {
            *sl.maint_slice.borrow_mut() = next_runner;
        } else {
            *s.kernel.slots.get_or_default(&SWEEP).maint_slice.borrow_mut() = next_runner;
        }
        poll(s, tx, now, input_waiting);
    }
}

/// Advances at most one bounded slice of an active incremental reclaim pass on quiet polls,
/// pausing automatically when `is_persist_frame_busy()`, `is_scroll_or_drag_active()`, or
/// `input_waiting` is true.
pub(super) fn poll(s: &mut App, tx: &mut rune::Tx, now: f64, input_waiting: bool) {
    let busy = crate::tick::can_throttle(s)
        && (crate::tick::is_persist_frame_busy() || crate::tick::is_scroll_or_drag_active());
    let effect = {
        let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
            return;
        };
        let mut runner = sl.maint_slice.borrow_mut();
        let SliceRunner::Running { state, .. } = &mut *runner else {
            return;
        };
        step_slice(state, SliceEvent::Poll { now, busy, input_waiting })
    };
    match effect {
        SliceEffect::None | SliceEffect::Cancelled => {}
        SliceEffect::WakeAt(due) => tx.wake_at_key(MAINTENANCE_SLICE_WAKE_KEY, due),
        SliceEffect::RunStep => {
            let taken = {
                let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
                    return;
                };
                std::mem::take(&mut *sl.maint_slice.borrow_mut())
            };
            let SliceRunner::Running { state, kind, bracket } = taken else {
                return;
            };
            let (next, wake) = execute_slice(s, tx, state, kind, now);
            let done = !next.is_active();
            if let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) {
                *sl.maint_slice.borrow_mut() = if done {
                    SliceRunner::Idle
                } else {
                    SliceRunner::Running { state: next, kind, bracket }
                };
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
    let required = HoldsCoverage::from_flags(need_review_dirs, push_hashes);
    let key = capture_holds_key(s, win_id, &current_keys);
    if acc.holds_stamp.matches(&key, required) {
        return;
    }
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
            let mut other_shown = windows::other_windows_shown(win_id, &srv);
            crate::view::splits::keep(s, &srv, &mut other_shown);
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
                &acc.parent_scratch,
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
    let post_key = if rune::tracked::current_mutation_epoch() == key.tracked_epoch
        && s.checkout.version() == key.checkout_ver
    {
        key
    } else {
        capture_holds_key(s, win_id, &current_keys)
    };
    acc.holds_stamp = HoldsStamp::Valid { key: post_key, coverage: required };
}

fn ensure_active_tail_holds(s: &mut App, win_id: &str, acc: &mut SweepAccum) {
    let current_keys = s.checkout.keys();
    let cur_key = capture_holds_key(s, win_id, &current_keys);
    if acc.holds_stamp.matches(&cur_key, HoldsCoverage::Base) {
        return;
    }
    soak::seed_window_kept(
        s,
        win_id,
        &mut acc.keep_servers,
        &mut acc.kept_ids,
        &mut acc.kept_scoped,
        &mut acc.live_flag_dirs,
    );
    for id in Tracked::untracked(&s.running) {
        if !acc.kept_ids.contains(id) {
            acc.kept_ids.insert(id.clone());
        }
    }
    let mut cache_ids = HashSet::new();
    crate::plugin_host::PluginHostFeature::collect_cache_session_ids(s, &mut cache_ids);
    if cache_ids.iter().any(|id| !acc.kept_ids.contains(id)) {
        refresh_complete_holds(s, win_id, acc, false, false);
    }
}

fn execute_slice(
    s: &mut App,
    tx: &mut rune::Tx,
    current: MaintenanceSlice,
    kind: SliceKind,
    now: f64,
) -> (MaintenanceSlice, Option<f64>) {
    match current {
        MaintenanceSlice::Idle => (MaintenanceSlice::Idle, None),
        MaintenanceSlice::SweepingServers { keys, mut idx, mut acc, .. } => {
            let mode = kind.sweep_mode();
            let win_id = Tracked::untracked(&s.window).id.clone();
            let other_unreported = windows::any_other_window_unreported(&win_id);
            let active_now = crate::servers::runtime::active(s).clone();
            if kind.is_maintenance() {
                acc.rest_search = !crate::switcher::is_search_open(s);
            } else if acc.candidates.is_none() {
                acc.candidates = Some(collect_active_candidates(s));
            }
            let candidates = acc.candidates.take();
            while let Some(key) = keys.get(idx).cloned() {
                idx += 1;
                let is_active = key == active_now;
                let ran = crate::servers::runtime::with_server_no_snap(s, &key, |s| {
                    sweep_current_server(
                        s,
                        other_unreported,
                        mode,
                        is_active,
                        candidates.as_ref(),
                        &mut acc,
                    );
                })
                .is_some();
                if ran {
                    break;
                }
            }
            acc.candidates = candidates;
            let live_keys = s.checkout.keys();
            while idx < keys.len() && !live_keys.contains(&keys[idx]) {
                idx += 1;
            }
            let pace = next_pace(now);
            let due = now + SLICE_GAP_SECS;
            if idx < keys.len() {
                (MaintenanceSlice::SweepingServers { keys, idx, acc, pace }, Some(due))
            } else {
                acc.candidates = None;
                (MaintenanceSlice::PruningTables { acc, pace }, Some(due))
            }
        }
        MaintenanceSlice::PruningTables { mut acc, .. } => {
            let win_id = Tracked::untracked(&s.window).id.clone();
            let other_unreported = windows::any_other_window_unreported(&win_id);
            if kind.is_maintenance() && !other_unreported {
                refresh_complete_holds(s, &win_id, &mut acc, true, true);
            }
            prune_window_tables(s, kind.sweep_mode(), &mut acc, other_unreported);
            let due = now + SLICE_GAP_SECS;
            (MaintenanceSlice::RetainingUsersAndMaps { acc, pace: next_pace(now) }, Some(due))
        }
        MaintenanceSlice::RetainingUsersAndMaps { mut acc, .. } => {
            let win_id = Tracked::untracked(&s.window).id.clone();
            let other_unreported = windows::any_other_window_unreported(&win_id);
            let due = now + SLICE_GAP_SECS;
            if !kind.is_maintenance() {
                let epoch_before = rune::tracked::current_mutation_epoch();
                let _ = run_user_retain(
                    s,
                    std::mem::take(&mut acc.transcript_hashes),
                    acc.removed_any,
                    SweepMode::Active,
                    other_unreported,
                    false,
                );
                acc.holds_stamp.drop_hashes();
                acc.holds_stamp.advance_local_epoch_after_prune(s, epoch_before);
                return (MaintenanceSlice::ActiveTailHooks { acc, pace: next_pace(now) }, Some(due));
            }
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
            acc.holds_stamp.drop_hashes();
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
            (MaintenanceSlice::QuietTailCleanups { pace: next_pace(now) }, Some(due))
        }
        MaintenanceSlice::ActiveTailHooks { mut acc, .. } => {
            let win_id = Tracked::untracked(&s.window).id.clone();
            ensure_active_tail_holds(s, &win_id, &mut acc);
            run_active_tail_hooks(s, &acc.kept_ids, now);
            let due = now + SLICE_GAP_SECS;
            (MaintenanceSlice::PluginGcAndHeap { pace: next_pace(now) }, Some(due))
        }
        MaintenanceSlice::QuietTailCleanups { .. } => {
            run_maintenance_quiet_tail(s, tx);
            let due = now + SLICE_GAP_SECS;
            (MaintenanceSlice::PluginGcAndHeap { pace: next_pace(now) }, Some(due))
        }
        MaintenanceSlice::PluginGcAndHeap { .. } => {
            match kind {
                SliceKind::Maintenance => {
                    run_maintenance_gc_and_heap(s, now, false);
                    #[cfg(all(
                        not(target_arch = "wasm32"),
                        not(any(target_os = "windows", target_os = "macos"))
                    ))]
                    super::linux_purge::run_active_purge(super::linux_purge::SweepKind::Periodic);
                }
                SliceKind::Active => {
                    run_active_gc_and_heap(s, now, false);
                    #[cfg(all(
                        not(target_arch = "wasm32"),
                        not(any(target_os = "windows", target_os = "macos"))
                    ))]
                    super::linux_purge::run_active_purge(super::linux_purge::SweepKind::Periodic);
                }
                #[cfg(all(
                    not(target_arch = "wasm32"),
                    not(any(target_os = "windows", target_os = "macos"))
                ))]
                SliceKind::ActiveFastDrop => {
                    run_active_gc_and_heap(s, now, false);
                    super::linux_purge::run_active_purge(super::linux_purge::SweepKind::FastDrop);
                }
            }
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
    let mut epoch_before = rune::tracked::current_mutation_epoch();
    if !other_unreported {
        let (mut review_gone, mut files_gone) = stale_slot_keys(s, &acc.kept_ids);
        let review_plan = trim::review_sweep_plan(s, mode);
        if !full_keep
            && (acc.removed_any
                || !review_gone.is_empty()
                || !files_gone.is_empty()
                || review_plan.check)
        {
            let win_id = Tracked::untracked(&s.window).id.clone();
            let need_dirs = !review_gone.is_empty() || review_plan.check;
            refresh_complete_holds(s, &win_id, acc, need_dirs, true);
            review_gone.retain(|id| !acc.kept_ids.contains(id));
            files_gone.retain(|id| !acc.kept_ids.contains(id));
            epoch_before = rune::tracked::current_mutation_epoch();
        }
        if full_rest || !review_gone.is_empty() || review_plan.check {
            trim::prune_review(s, &review_gone, &acc.kept_ids, &acc.keep_dirs, mode, review_plan);
        }
        if full_keep || !files_gone.is_empty() {
            if let Some(m) = crate::files::split::ready_module(s) { (m.mr_retain_reply_links)(s, &acc.kept_ids); }
            for id in &files_gone { forget_files_session_all(s, id); }
        }
        if full_keep || acc.removed_any { soak::prune_side_tables(s, &acc.kept_ids, &acc.kept_scoped); }
    }
    trim::prune_files(s, mode);
    trim::trim_turn_diffs(s, mode);
    if let Some(m) = crate::files::split::ready_module(s) { (m.mr_sweep_syntax_pool)(full_rest); }
    acc.holds_stamp.advance_local_epoch_after_prune(s, epoch_before);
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
    crate::view::splits::keep(s, &active_server, &mut other_shown);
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
            &acc.parent_scratch,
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
            let mut seen_dirs: Option<HashSet<&str>> = None;
            for (idx, t) in tabs.iter().enumerate() {
                let d = t.directory.as_str();
                if same_srv(&t.server) && !d.is_empty() {
                    push_unique_str(&mut keep_dirs, &mut seen_dirs, d, tabs.len() - idx > 2);
                }
            }
            drop(seen_dirs);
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
