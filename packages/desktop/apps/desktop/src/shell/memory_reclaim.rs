//! Memory reclamation across active and parked servers: runs on `App::rest`, immediately on
//! tab close / tab switch, on a quiet 30-second active sweep, and on a 5-minute active maintenance
//! cadence (`maintenance`) so animations or live overlays never starve safe rest-only cleanups.

mod keep;
mod maintenance;
mod soak;
mod sweep;
mod trim;

use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use self::keep::{
    ServerKeep, UserRetainEvent, UserRetainState, collect_active_candidates, collect_all_kept,
    hash_transcript_key, push_surviving_hashes, retain_global_user_messages, run_user_retain,
    stale_slot_keys, step_user_retain,
};
#[cfg(target_arch = "wasm32")]
use self::maintenance::drop_transcripts_now as drop_transcripts_sync;
use self::maintenance::{
    MaintenanceState, SweepMode, begin_maintenance_reclaim, commit_phase,
    drop_transcripts_off_ui as offload_transcripts, end_maintenance_reclaim, reset_on_rest,
    run_tail_hooks, sweep_media_store, take_periodic_mode, take_rested_due,
    trim_media_after_tab_close,
};
use self::sweep::{
    InputActivity, InputEvent, MemorySweep, SweepEffect, SweepEvent, step_input_activity,
    step_sweep,
};
use crate::{App, Route, files, windows};

/// Process-wide (UI-thread) mimalloc purge cadence and sharp-drop gate on Linux / other Unix.
///
/// `baseline_retained` stores Linux anonymous resident memory (`RssAnon`, falling back to total
/// resident) sampled right after a forced purge (or first active sweep after start/rest) so static
/// driver/VRAM mappings do not pin the 60 s high-overhead branch. Windows uses `SegmentHeap`
/// (off-UI `HeapOptimizeResources + HeapCompact` gated in `maintenance::win_optimize`, plus
/// all-windows-idle `App::on_rest`; PR #2496, #2685, #2712) and macOS relies on `libmalloc`
/// auto-scavenging (PR #2814).
#[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
mod linux_purge;

/// Process-wide (UI-thread) gate for Windows `SegmentHeap` compaction on all-windows idle.
/// Tracking the two most recent distinct window tags yields exact `max { t : tag != resting }`
/// across any window count in O(1) space without leaks, and skips back-to-back duplicate compactions.
#[cfg(target_os = "windows")]
mod win_compact;

#[derive(Default)]
pub(crate) struct SweepSlot {
    phase: MemorySweep,
    user_retain: UserRetainState,
    maintenance: MaintenanceState,
    closed_review: std::cell::Cell<trim::ClosedReviewState>,
    last_input: std::cell::Cell<InputActivity>,
    #[cfg(target_os = "windows")]
    win_compact: std::cell::Cell<win_compact::WindowPace>,
    /// Bit 0: Files visible; Bit 1: Review visible; Bit 2: suppress same-event vis trim; Bit 3: initialized.
    heavy_surfaces: std::cell::Cell<u8>,
}

pub(crate) static SWEEP: opencode_kernel::Slot<SweepSlot> = opencode_kernel::Slot::new();

fn record_input_activity(s: &mut App, event: InputEvent) -> InputActivity {
    if let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) {
        let prev = sl.last_input.get();
        let mut next = prev;
        step_input_activity(&mut next, event);
        if next != prev { sl.last_input.set(next); }
        return next;
    }
    if matches!(event, InputEvent::Poll { input_waiting: true, .. }) {
        let mut next = InputActivity::Quiet;
        step_input_activity(&mut next, event);
        s.kernel.slots.get_or_default(&SWEEP).last_input.set(next);
        return next;
    }
    InputActivity::Quiet
}

fn run_periodic_sweep(s: &mut App, now: f64, input_waiting: bool) {
    let mode = take_periodic_mode(s, now, input_waiting);
    sweep_all(s, mode, now, input_waiting);
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    linux_purge::run_active_purge(linux_purge::SweepKind::Periodic);
}

/// `App::on_active_trim`: bounded periodic sweep wired to Rune's 30 s `SUSTAINED_TRIM_AFTER`
/// schedule (`RestEffect::TrimUnused`, zero idle wakeups). Rune only populates `Tx::input_waiting`
/// inside `poll`, so recent-input deferral reads `SweepSlot::last_input`; shared plugin
/// app-halves and Linux periodic purges deduplicate across windows (>= 25 s).
pub(crate) fn active_trim(s: &mut App, tx: &mut rune::Tx) -> bool {
    let now = tx.clock();
    let (prev, last_input) = s
        .kernel
        .slots
        .try_untracked(&SWEEP)
        .map_or((MemorySweep::Rested, InputActivity::Quiet), |sl| (sl.phase, sl.last_input.get()));
    let mut next = prev;
    let effect = step_sweep(&mut next, SweepEvent::ActiveTrim { now, last_input });
    if next != prev { commit_phase(s, prev, next, now); }
    if matches!(effect, SweepEffect::Run) {
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        if matches!(prev, MemorySweep::DropScheduled { .. }) { linux_purge::cancel_fast_sweep(); }
        run_periodic_sweep(s, now, false);
    }
    false
}

/// Quiet sweep hook called from `tick::poll`: tracks input quiescence, drains deferred trims,
/// handles passive hidden/headless fallback (zero extra wake timers on desktop and `wasm32`),
/// 5-minute maintenance checks, Linux's 5 s sharp live-heap drop release, and Windows all-window
/// idle tracking.
#[cfg(target_os = "windows")]
fn win_compact_event(s: &mut App, clock: f64, rest: bool) -> bool {
    if s.kernel.slots.try_untracked(&SWEEP).is_none() {
        let _ = s.kernel.slots.get_or_default(&SWEEP);
    }
    let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
        return false;
    };
    win_compact::on_event(&sl.win_compact, &Tracked::untracked(&s.window).id, clock, rest)
}

pub(crate) fn poll(s: &mut App, tx: &mut rune::Tx, changed: bool) {
    let now = *s.clock;
    #[cfg(target_os = "windows")]
    let _ = win_compact_event(s, now, false);
    let input_waiting = tx.input_waiting();
    // O(1) steady-state short-circuit when nothing changed, no input is waiting, and the active
    // sweep deadline has not arrived. Linux still observes sharp live-heap drops first.
    let quiet_scheduled = (!changed && !input_waiting)
        .then(|| {
            s.kernel.slots.try_untracked(&SWEEP).and_then(|sl| {
                (sl.last_input.get() == InputActivity::Quiet)
                    .then(|| sl.phase.next_due().filter(|&due| now + 1e-6 < due).map(|_| sl.phase))
                    .flatten()
            })
        })
        .flatten();
    if let Some(prev) = quiet_scheduled {
        #[cfg(target_os = "windows")]
        maintenance::poll_windows_post_boot(s, now, false);
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        if linux_purge::observe_live_heap()
            && matches!(prev, MemorySweep::Scheduled { due } if now + linux_purge::FAST_DROP_DELAY_SECS + 1e-6 < due)
            && let Some(epoch) = linux_purge::try_arm_fast_sweep()
        {
            let mut next = prev;
            let effect = step_sweep(&mut next, SweepEvent::SharpDrop { now, epoch });
            if next != prev { commit_phase(s, prev, next, now); }
            if let SweepEffect::Schedule(fast_due) = effect { tx.wake_at(fast_due); }
        }
        #[cfg(any(target_arch = "wasm32", target_os = "windows", target_os = "macos"))]
        let _ = prev;
        return;
    }
    let active = changed || !s.running.is_empty();
    #[cfg(target_os = "windows")]
    if input_waiting {
        maintenance::note_windows_input_activity();
    }
    let last_input = record_input_activity(s, InputEvent::Poll { now, input_waiting });
    #[cfg(target_os = "windows")]
    maintenance::poll_windows_post_boot(s, now, input_waiting);
    let prev = s.kernel.slots.try_untracked(&SWEEP).map_or(MemorySweep::Rested, |sl| sl.phase);
    let mut next = prev;
    let effect = step_sweep(&mut next, SweepEvent::Poll {
        now,
        active,
        last_input,
    });
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    let effect = if (active || !matches!(prev, MemorySweep::Rested))
        && linux_purge::observe_live_heap()
        && matches!(effect, SweepEffect::None)
        && matches!(next, MemorySweep::Scheduled { due } if now + linux_purge::FAST_DROP_DELAY_SECS + 1e-6 < due)
        && let Some(epoch) = linux_purge::try_arm_fast_sweep()
    {
        step_sweep(&mut next, SweepEvent::SharpDrop { now, epoch })
    } else {
        effect
    };
    if next != prev { commit_phase(s, prev, next, now); }
    match effect {
        SweepEffect::None if matches!(next, MemorySweep::Rested) && take_rested_due(s, now, tx) => {
            sweep_all(s, SweepMode::Maintenance, now, false);
        }
        SweepEffect::None => {}
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        SweepEffect::Schedule(due) => tx.wake_at(due),
        SweepEffect::Run => run_periodic_sweep(s, now, input_waiting),
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        SweepEffect::RunFastDrop { epoch } if linux_purge::claim_fast_sweep(epoch) => {
            sweep_all(s, SweepMode::Active, now, input_waiting);
            linux_purge::run_active_purge(linux_purge::SweepKind::FastDrop);
        }
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        SweepEffect::RunFastDrop { .. } => {}
    }
}

/// Whether this window is currently hidden (updated by `plugin_host.visibility` before
/// `tick::visibility` invokes `rest_all` on `wasm32`), distinguishing immediate tab-hide /
/// screen-lock reclaim from visible foreground idle rest without modifying `tick.rs`.
#[cfg(target_arch = "wasm32")]
fn is_window_hidden(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&crate::plugin_host::services::app_meta::WINDOW_VISIBILITY)
        .is_some_and(|v| !v.is_visible())
}

/// `App::on_rest`: full rest across active and parked servers, registered rest hooks, and
/// platform heap purging/compaction. Disarms periodic sweep and resets the 5-minute maintenance clock.
///
/// On `wasm32`, when the tab is hidden (`visibility(false)`), immediately hibernates idle
/// background tabs (`0` warm slots) and completed subagents, demotes all decoded thumbnail pixels
/// to `0 B`, clears `syntax_pool`, and drops evicted payloads synchronously before browser suspension;
/// visible foreground idle rest keeps `WARM_BACKGROUND_TABS = 1` and warm thumbnails untouched.
pub(crate) fn rest_all(s: &mut App, tx: &mut rune::Tx) -> bool {
    let _ = record_input_activity(s, InputEvent::Rested);
    reset_on_rest(s);
    #[cfg(target_arch = "wasm32")]
    let mode = if is_window_hidden(s) {
        crate::shell::tab_hibernate::hibernate_hidden(s);
        SweepMode::HiddenRest
    } else {
        SweepMode::FullRest
    };
    #[cfg(not(target_arch = "wasm32"))]
    let mode = SweepMode::FullRest;
    sweep_all(s, mode, tx.clock(), false);
    opencode_storage::trim_cold();
    #[cfg(target_arch = "wasm32")]
    opencode_platform::web_fetch::clear();
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    {
        crate::purge_free_pages();
        linux_purge::note_full_rest();
    }
    #[cfg(target_os = "windows")]
    if win_compact_event(s, tx.clock(), true)
        && maintenance::can_windows_rest_compact()
        && crate::purge_free_pages()
    {
        maintenance::on_windows_full_rest();
    }
    crate::shell::perf::on_rest(s, tx);
    false
}

/// `wasm32` `visibility(true)`: flips active and parked `MediaStore` / `MdStore` caches back
/// from `VisibilityMode::Hidden` to `Visible`, bumps media/markdown versions when resuming from
/// hidden, and touches `Tracked<MediaStore>` so cached regions and row memos re-decode on frame 0.
#[cfg(target_arch = "wasm32")]
pub(crate) fn resume_visible(s: &mut App, tx: &mut rune::Tx) {
    let keys = s.checkout.keys();
    let mut any_resumed = false;
    for key in &keys {
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            if Tracked::untracked(&s.composer_ext.attach.store).resume_visible() {
                Tracked::touch(&s.composer_ext.attach.store);
                any_resumed = true;
            }
        });
    }
    if any_resumed {
        tx.instant();
    }
}

/// Immediate cleanup when switching to another tab: closes any open lightbox, drains parked peer
/// pixels, dehydrates departing-tab pixels while pinning the incoming tab's warm images, and trims
/// tool inline diff TLS caches (`OPEN_DIFFS`, `CHAINED_DIFFS`, `DIFF_PREP_CACHE`). Warm UI
/// memos and parked tab subtrees stay intact for instant tab switching.
pub(crate) fn on_tab_switched(s: &mut App, incoming_session: Option<&str>) {
    maintenance::on_tab_switched(s, incoming_session);
    session_view::trim_diff_caches();
}

pub(crate) fn drop_transcripts_off_ui(transcripts: Vec<opencode_kit::model::Transcript>) {
    offload_transcripts(transcripts);
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn drop_transcripts_now(transcripts: Vec<opencode_kit::model::Transcript>) {
    drop_transcripts_sync(transcripts);
}

const HEAVY_FILES_BIT: u8 = 0b0001;
const HEAVY_REVIEW_BIT: u8 = 0b0010;
const HEAVY_SUPPRESS_NEXT_VIS_BIT: u8 = 0b0100;
const HEAVY_TRACKED_BIT: u8 = 0b1000;

fn pack_heavy_surfaces(files_vis: bool, review_vis: bool) -> u8 {
    HEAVY_TRACKED_BIT | u8::from(files_vis) | (u8::from(review_vis) << 1)
}

fn set_heavy_surfaces(s: &mut App, bits: u8) {
    if let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) {
        if sl.heavy_surfaces.get() != bits {
            sl.heavy_surfaces.set(bits);
        }
    } else if bits != 0 {
        s.kernel.slots.get_or_default(&SWEEP).heavy_surfaces.set(bits);
    }
}

fn sweep_code_view_after_close(s: &App, files_vis: bool, review_vis: bool) {
    if !files_vis && files::markdown::has_trimmable_cache() {
        files::markdown::rest_trim_cache();
    }
    let win_id = &Tracked::untracked(&s.window).id;
    let single_window = !windows::any_other_live_window(win_id)
        && !windows::any_other_window_unreported(win_id);
    let files_has_docs = s
        .kernel
        .slots
        .try_untracked(&files::FILES)
        .is_some_and(files::FilesPane::has_open_docs);
    let review_has_heavy = s
        .kernel
        .slots
        .try_untracked(&crate::review::REVIEW)
        .is_some_and(crate::review::ReviewPane::has_heavy_diffs);
    if single_window && !files_has_docs && !review_has_heavy && !files_vis && !review_vis {
        opencode_code_view::sweep_syntax_pool(true);
    } else {
        // Closed file/diff docs already cancelled and removed their exact syntax sessions; only
        // compact scratch off the UI thread so mounted docs across tabs/windows are never evicted.
        opencode_code_view::compact_syntax_pool();
    }
    opencode_code_view::prepared::rest_band_keys();
}

fn reclaim_heap_on_close() {
    #[cfg(target_os = "windows")]
    maintenance::on_windows_view_closed();
    #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
    {
        crate::collect_thread_heap();
        linux_purge::note_external_purge();
    }
}

fn reclaim_after_view_close(s: &mut App, tx: &mut rune::Tx, files_vis: bool, review_vis: bool) {
    tx.request_cold_trim();
    sweep_code_view_after_close(s, files_vis, review_vis);
    reclaim_heap_on_close();
}

/// Immediate post-close cold-cache trim when a heavy file/code view tab closes.
pub(crate) fn on_heavy_view_closed(s: &mut App, tx: &mut rune::Tx) {
    let (files_vis, review_vis) = (s.files_visible(), s.review_surface_visible());
    set_heavy_surfaces(s, pack_heavy_surfaces(files_vis, review_vis) | HEAVY_SUPPRESS_NEXT_VIS_BIT);
    reclaim_after_view_close(s, tx, files_vis, review_vis);
}

/// Immediate post-close reclaim when the Review tab closes: releases live heavy diff payloads
/// off-UI (when no other diff surface shows `session_id`) and runs cold-cache + heap trim.
pub(crate) fn on_review_closed(s: &mut App, session_id: &str, tx: &mut rune::Tx) {
    let _ = trim::release_closed_review_session(s, session_id);
    on_heavy_view_closed(s, tx);
}

/// Event-driven cold trim when hiding a side/bottom panel or switching tabs unmounts an actually
/// visible Files, Code View, or Review surface.
pub(crate) fn on_panel_visibility_changed(s: &mut App, tx: &mut rune::Tx) {
    let (files_vis, review_vis) = (s.files_visible(), s.review_surface_visible());
    let prev = s
        .kernel
        .slots
        .try_untracked(&SWEEP)
        .map_or(0, |sl| sl.heavy_surfaces.get());
    let next = pack_heavy_surfaces(files_vis, review_vis);
    set_heavy_surfaces(s, next);
    if (prev & HEAVY_SUPPRESS_NEXT_VIS_BIT) != 0 {
        return;
    }
    let (prev_files, prev_review) = if (prev & HEAVY_TRACKED_BIT) != 0 {
        ((prev & HEAVY_FILES_BIT) != 0, (prev & HEAVY_REVIEW_BIT) != 0)
    } else {
        (
            s.kernel
                .slots
                .try_untracked(&files::FILES)
                .is_some_and(files::FilesPane::has_shown_surface),
            s.kernel
                .slots
                .try_untracked(&crate::review::REVIEW)
                .is_some_and(crate::review::ReviewPane::has_heavy_diffs),
        )
    };
    trim::note_review_visibility(s, review_vis);
    if (!files_vis && prev_files) || (!review_vis && prev_review) {
        reclaim_after_view_close(s, tx, files_vis, review_vis);
    }
}

/// Immediate cleanup when closing a session tab: unloads its transcript, page cache, review diffs,
/// open file previews, turn diffs, context window, and decoded pixels if no other tab, window,
/// opening hold, or running job still needs it.
pub(crate) fn on_tab_closed(
    s: &mut App,
    server: &ServerKey,
    id: &str,
    was_shown: bool,
    tx: &mut rune::Tx,
) {
    let id = id.to_owned();
    let is_active_srv = *server == *crate::servers::runtime::active(s);
    let other_unreported = windows::any_other_window_unreported(&s.window.id);
    let mut dropped_ids = Vec::new();
    if crate::servers::runtime::with_server(s, server, |s| {
        let mut dropped_transcripts = Vec::new();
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
        if !kept_here(&id) {
            let mut subagents: Vec<String> = s.transcripts.keys()
                .chain(Tracked::untracked(&s.services.session_states).ids(active_server.as_str()))
                .filter(|sid| *sid != &id && s.ancestors(sid).any(|a| a == id) && !s.ancestors(sid).any(&kept_here))
                .cloned()
                .collect();
            subagents.sort_unstable();
            subagents.dedup();
            for sid in std::iter::once(id.clone()).chain(subagents) {
                crate::restore::clear_boot_preview(s, &active_server, &sid);
                if Tracked::untracked(&s.services.session_states).get(active_server.as_str(), &sid).is_some() {
                    s.services.session_states.forget(active_server.as_str(), &sid);
                }
                if !other_unreported {
                    s.pages.forget(&sid);
                    if let Some(t) = s.transcript_edits.remove(&mut s.transcripts, &sid) { dropped_transcripts.push(t); }
                    s.context_windows.forget(active_server.as_str(), &sid);
                    if Tracked::untracked(&s.launch).cold_transcripts.contains_key(&sid) { s.launch.cold_transcripts.remove(&sid); }
                }
                dropped_ids.push(sid);
            }
        }
        // Release closed-tab cold chunks and shared tool-part inline `Arc`s before
        // `trim_media_after_tab_close` so `prune_orphan_inline` reclaims closed inline pixels now.
        offload_transcripts(dropped_transcripts);
        trim_media_after_tab_close(s, was_shown, !dropped_ids.is_empty());
        if !other_unreported && !dropped_ids.is_empty() {
            let any_tab_here = Tracked::untracked(&s.tabs).iter().any(|t| t.server == active_server);
            let route_here =
                matches!(Tracked::untracked(&s.route), Route::Session { server, .. } if *server == active_server);
            let opening_here = Tracked::untracked(&s.opening).as_ref().is_some_and(|o| {
                matches!(&o.from, Route::Session { server, .. } if *server == active_server)
            });
            let parked_zero_tab = !is_active_srv
                && !any_tab_here
                && !route_here
                && !opening_here
                && other_shown.is_empty();
            let _ = s.prune_sessions_on_reclaim(parked_zero_tab);
        }
    }).is_none()
        && !s.tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == id)
        && !matches!(&*s.route, Route::Session { server: srv, id: rid } if srv == server && *rid == id)
    {
        crate::restore::clear_boot_preview(s, server, &id);
        if Tracked::untracked(&s.services.session_states).get(server.as_str(), &id).is_some() {
            s.services.session_states.forget(server.as_str(), &id);
        }
    }
    // Drop server-agnostic per-window slots only for sessions not open under another server key.
    let other_all_shown = if !other_unreported && !dropped_ids.is_empty() {
        windows::other_windows_all_shown(&s.window.id)
    } else {
        Vec::new()
    };
    let mut forget_tls = Vec::new();
    for sid in &dropped_ids {
        let open_elsewhere = s.tabs.iter().any(|t| !t.is_draft() && t.id == *sid)
            || matches!(&*s.route, Route::Session { id: rid, .. } if rid == sid)
            || matches!(s.opening.as_ref().map(|o| &o.from), Some(Route::Session { id: rid, .. }) if rid == sid);
        if open_elsewhere {
            continue;
        }
        s.kernel.slots.get_mut(&crate::review::REVIEW).remove_session(sid);
        forget_files_session_all(s, sid);
        s.turn_diffs.forget(sid);
        Tracked::untracked(&s.timeline_fx.ends).recall.clear_contacts(sid);
        if Tracked::untracked(&s.timeline_fx.working).has_session_state(sid) {
            s.timeline_fx.working.forget_session(sid);
        }
        if Tracked::untracked(&s.timeline_fx.expanded).has_session_scope(sid) {
            s.timeline_fx.expanded.forget_session(sid);
        }
        crate::panels::width::forget_session_compact(s, sid);
        if s.kernel
            .slots
            .try_untracked(&crate::app::CODE_WRAP)
            .is_some_and(|cw| cw.has_prunable_sessions(|id| id != sid.as_str()))
        {
            let _ = s.kernel.slots.get_mut(&crate::app::CODE_WRAP).forget_session(sid);
        }
        if s.kernel
            .slots
            .try_untracked(&crate::line_comments::LINE_COMMENTS)
            .is_some_and(|lc| lc.has_prunable_sessions(|id| id != sid.as_str()))
        {
            let _ = s.kernel.slots.get_mut(&crate::line_comments::LINE_COMMENTS).forget_session(sid);
        }
        if s.panel_session_id() != Some(sid.as_str())
            && s.kernel
                .slots
                .try_untracked(&crate::panels::SIDE)
                .is_some_and(|side| side.has_prunable_transient_session(sid))
        {
            let _ = s.kernel.slots.get_mut(&crate::panels::SIDE).forget_transient_session(sid);
        }
        if !other_unreported && !other_all_shown.iter().any(|r| r == sid) {
            forget_tls.push(sid.clone());
        }
    }
    if !forget_tls.is_empty() {
        session_view::forget_sessions(&forget_tls);
    } else if was_shown {
        session_view::trim_diff_caches();
    }
    if !other_unreported && !dropped_ids.is_empty() {
        retain_global_user_messages(s);
        if s.kernel.slots.try_untracked(&SWEEP).is_some() {
            let dropped = dropped_ids.iter().map(|sid| hash_transcript_key(server, sid)).collect();
            let _ = step_user_retain(&mut s.kernel.slots.get_or_default(&SWEEP).user_retain, UserRetainEvent::ExternalRetained { dropped });
        }
    }
    tx.request_cold_trim();
    if !dropped_ids.is_empty() {
        let (files_vis, review_vis) = (s.files_visible(), s.review_surface_visible());
        sweep_code_view_after_close(s, files_vis, review_vis);
    }
    if was_shown || !dropped_ids.is_empty() {
        // Windows schedules guarded off-UI `HeapOptimizeResources` via `maintenance::win_optimize`
        // (and all-windows-idle compaction runs on `on_rest`); macOS relies on `libmalloc`
        // auto-scavenging. On Linux this runs `mi_collect(true)` on explicit tab close.
        reclaim_heap_on_close();
    }
}

fn forget_files_session_all(s: &mut App, sid: &str) {
    let f = s.kernel.slots.get_mut(&files::FILES);
    f.remove_session(sid);
    f.reads.forget_session(sid);
    files::watch::forget_session(s, sid);
}

#[derive(Default)]
struct SweepAccum {
    kept_ids: HashSet<String>,
    keep_dirs: HashSet<String>,
    live_flag_dirs: Vec<(ServerKey, String)>,
    transcript_hashes: Vec<u64>,
    removed_any: bool,
    rest_search: bool,
}

fn sweep_all(s: &mut App, mode: SweepMode, now: f64, input_waiting: bool) {
    begin_maintenance_reclaim(mode);
    let full_rest = mode.is_full_rest();
    let full_keep = mode.is_rest_or_maintenance();
    let win_id = Tracked::untracked(&s.window).id.clone();
    let other_unreported = windows::any_other_window_unreported(&win_id);
    let single_window = !other_unreported && !windows::any_other_live_window(&win_id);
    let initial_active = crate::servers::runtime::active(s).clone();
    let keys = s.checkout.keys();
    let mut keep_servers = keys.clone();
    let candidates = (!full_keep).then(|| collect_active_candidates(s));
    let mut acc = SweepAccum {
        rest_search: mode == SweepMode::Maintenance && !crate::switcher::is_search_open(s),
        ..Default::default()
    };
    if full_keep {
        soak::seed_window_kept(s, &win_id, &mut keep_servers, &mut acc.kept_ids, &mut acc.live_flag_dirs);
    }
    for key in &keys {
        let is_initial = *key == initial_active;
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            sweep_current_server(s, other_unreported, mode, is_initial, candidates.as_ref(), &mut acc);
        });
    }
    let (review_gone, files_gone) = stale_slot_keys(s, &acc.kept_ids);
    let review_plan = trim::review_sweep_plan(s, mode);
    if !full_keep && (acc.removed_any || !review_gone.is_empty() || !files_gone.is_empty() || review_plan.check) {
        (acc.kept_ids, acc.keep_dirs) = collect_all_kept(s, &keys, !review_gone.is_empty() || review_plan.check);
        soak::seed_window_kept(s, &win_id, &mut keep_servers, &mut acc.kept_ids, &mut acc.live_flag_dirs);
    }
    if full_rest || !review_gone.is_empty() || review_plan.check {
        trim::prune_review(s, &review_gone, &acc.kept_ids, &acc.keep_dirs, mode, review_plan);
    }
    if full_rest || !files_gone.is_empty() {
        s.kernel.slots.get_mut(&files::FILES).retain_reply_links(|id| acc.kept_ids.contains(id));
        for id in &files_gone { forget_files_session_all(s, id); }
    }
    trim::prune_files(s, mode);
    if full_keep || acc.removed_any {
        soak::prune_side_tables(s, &acc.kept_ids);
    }
    trim::trim_turn_diffs(s, mode);
    opencode_code_view::sweep_syntax_pool(full_rest);
    run_user_retain(s, acc.transcript_hashes, acc.removed_any, mode, other_unreported, input_waiting);
    // Keep `diagram.rest()` / `MATH.rest()` gated on empty tabs until Files markdown preview,
    // question dock, and plugin `ui.markdown` surfaces participate in `MATH.hold()`.
    if full_rest && s.tabs.is_empty() && !matches!(&*s.route, Route::Session { .. } | Route::Draft(_)) {
        if Tracked::untracked(&s.timeline_fx.diagram).has_restable() {
            s.timeline_fx.diagram.rest();
        }
        s.kernel.slots.get(&crate::app::MATH).rest();
    }
    run_tail_hooks(s, mode, &acc.kept_ids, now, input_waiting);
    if full_keep {
        if !other_unreported
            && Tracked::untracked(&s.timeline_fx.expanded)
                .has_prunable_maintenance(&|id| acc.kept_ids.contains(id))
        {
            let _ = s
                .timeline_fx
                .expanded
                .prune_maintenance(&|id| acc.kept_ids.contains(id));
        }
        soak::prune_maintenance_maps(
            s,
            &initial_active,
            single_window,
            &keep_servers,
            &acc.kept_ids,
            &mut acc.live_flag_dirs,
        );
        opencode_kit::model::prune_interners();
        opencode_kit::model::release_tls_zstd_contexts();
    }
    end_maintenance_reclaim(mode);
}

fn sweep_current_server(
    s: &mut App,
    other_unreported: bool,
    mode: SweepMode,
    is_initial: bool,
    candidates: Option<&HashSet<String>>,
    acc: &mut SweepAccum,
) {
    let active_server = crate::servers::runtime::active(s).clone();
    let other_shown = windows::other_windows_shown(&Tracked::untracked(&s.window).id, &active_server);
    let extra_kept = if mode.is_rest_or_maintenance() {
        soak::collect_server_ancestor_holds(s, &active_server, &other_shown, &mut acc.kept_ids, &mut acc.live_flag_dirs)
    } else {
        HashSet::new()
    };
    let (any_tab_here, route_here, draft_route_here, opening_here, gone) = {
        let (tabs, route) = (Tracked::untracked(&s.tabs), Tracked::untracked(&s.route));
        let any_tab_here = tabs.iter().any(|t| t.server == active_server);
        let route_here = matches!(route, Route::Session { server, .. } if *server == active_server);
        let draft_route_here = is_initial && matches!(route, Route::Draft(_));
        let opening_here = Tracked::untracked(&s.opening).as_ref().is_some_and(|o| {
            matches!(&o.from, Route::Session { server, .. } if *server == active_server)
        });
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
                if !acc.kept_ids.contains(id) && keep.is_kept(id) {
                    acc.kept_ids.insert(id.clone());
                }
            }
        } else {
            keep.extend_all(&mut acc.kept_ids, Some(&mut acc.keep_dirs));
        }
        let keep_id = |id: &str| (other_unreported && transcripts.contains_key(id)) || keep.is_kept(id);
        if mode.is_rest_or_maintenance() || !gone.is_empty() {
            #[cfg(target_arch = "wasm32")]
            if mode.is_hidden_rest() {
                s.pages.rest_with_now(&keep_id, !is_initial);
            } else {
                s.pages.rest_with(&keep_id, !is_initial);
            }
            #[cfg(not(target_arch = "wasm32"))]
            s.pages.rest_with(&keep_id, !is_initial);
            s.context_windows.retain(active_server.as_str(), &keep_id);
            if mode.is_rest_or_maintenance() {
                let requests = Tracked::untracked(&s.requests);
                let pending = Tracked::untracked(&s.pending);
                let keep_read = |id: &str| keep_id(id) || extra_kept.contains(id);
                let live_req = |rid: &str| {
                    requests.iter().any(|(_, id)| id == rid) || pending.iter().any(|p| p.id() == rid)
                };
                if Tracked::untracked(&s.request_reads).has_prunable(&keep_read, &live_req) {
                    s.request_reads.prune_maintenance(&keep_read, &live_req);
                }
            }
        } else { Tracked::untracked(&s.pages).trim_active(&keep_id, !is_initial); }
        if !is_initial || mode.is_rest_or_maintenance() {
            let mut keep_dirs: Vec<&str> = Vec::new();
            for t in tabs {
                if t.server == active_server && !t.directory.is_empty() && !keep_dirs.contains(&t.directory.as_str()) {
                    keep_dirs.push(t.directory.as_str());
                }
            }
            keep.push_kept_dirs(&mut keep_dirs);
            let default_dir = Tracked::untracked(&s.default_dir).as_str();
            if !default_dir.is_empty() && !keep_dirs.contains(&default_dir) {
                keep_dirs.push(default_dir);
            }
            if is_initial
                && let Route::Session { server, id } = route
                && *server == active_server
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
                for dir in &keep_dirs {
                    acc.live_flag_dirs.push((active_server.clone(), (*dir).to_owned()));
                }
            }
        }
        (any_tab_here, route_here, draft_route_here, opening_here, gone)
    };
    if !is_initial && Tracked::untracked(&s.composer_ext.pickers.catalog).has_inactive_lru() {
        s.composer_ext.pickers.catalog.clear_inactive_lru();
    }
    acc.removed_any |= !gone.is_empty();
    let dropped_transcripts: Vec<_> = gone.iter().filter_map(|id| s.transcript_edits.remove(&mut s.transcripts, id)).collect();
    #[cfg(target_arch = "wasm32")]
    if mode.is_hidden_rest() {
        drop_transcripts_sync(dropped_transcripts);
    } else {
        offload_transcripts(dropped_transcripts);
    }
    #[cfg(not(target_arch = "wasm32"))]
    offload_transcripts(dropped_transcripts);
    if mode.is_rest_or_maintenance() && !other_unreported {
        let parked_zero_tab =
            !is_initial && !any_tab_here && !route_here && !opening_here && other_shown.is_empty();
        let _ = s.prune_sessions_on_reclaim(parked_zero_tab);
    }
    if acc.rest_search { s.rest_session_search(); }
    sweep_media_store(s, mode, is_initial, any_tab_here || route_here || draft_route_here, &other_shown);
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
