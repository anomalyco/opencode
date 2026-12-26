//! Memory reclamation across active and parked servers: runs on `App::rest`, immediately on
//! tab close / tab switch, on a quiet 30-second active sweep, and on a 5-minute active maintenance
//! cadence (`maintenance`) so animations or live overlays never starve safe rest-only cleanups.

pub(crate) mod keep;
mod maintenance;
mod slice;
pub(crate) use maintenance::SweepMode;
mod soak;
mod sweep;
pub(crate) mod trim;

use std::collections::HashSet;

use opencode_kit::servers::ServerKey;
use rune::Tracked;

use self::keep::{
    UserRetainEvent, UserRetainState, collect_active_candidates, hash_transcript_key,
    retain_global_user_messages, run_user_retain, step_user_retain,
};
#[cfg(target_arch = "wasm32")]
use self::maintenance::drop_transcripts_now as drop_transcripts_sync;
use self::maintenance::{
    MaintenanceState, commit_phase, drop_transcripts_off_ui as offload_transcripts,
    reset_on_rest, run_tail_hooks, take_periodic_mode, take_rested_due, trim_media_after_tab_close,
};
use self::slice::{SliceRunner, SweepAccum, prune_window_tables, sweep_current_server};
pub(crate) use self::soak::{prune_empty_inbox, prune_settled_inbox, trim_inboxes_map};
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
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) use self::linux_purge::bound_glibc_arenas;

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
    maint_slice: std::cell::RefCell<SliceRunner>,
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

fn run_periodic_sweep(s: &mut App, tx: &mut rune::Tx, now: f64, input_waiting: bool) {
    if slice::is_active(s) {
        return;
    }
    let kind = match take_periodic_mode(s, now, input_waiting) {
        SweepMode::Maintenance => slice::SliceKind::Maintenance,
        _ => slice::SliceKind::Active,
    };
    slice::start(s, tx, now, input_waiting, kind);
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
        run_periodic_sweep(s, tx, now, false);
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

/// Earliest clock deadline before [`poll`] needs to run when `!changed && !input_waiting`, or
/// `None` when an incremental slice, deferred trim, unscheduled run, or due sweep is active.
#[inline]
pub(crate) fn fast_exit_next_due(s: &App, now: f64) -> Option<f64> {
    if slice::is_active(s) {
        return None;
    }
    let Some(sl) = s.kernel.slots.try_untracked(&SWEEP) else {
        return Tracked::untracked(&s.running)
            .is_empty()
            .then_some(f64::INFINITY);
    };
    let due = match sl.phase {
        MemorySweep::Rested => {
            if !Tracked::untracked(&s.running).is_empty() {
                return None;
            }
            match sl.maintenance {
                MaintenanceState::Rested => f64::INFINITY,
                MaintenanceState::Armed { due } => due - 1e-6,
                MaintenanceState::Deferred => return None,
            }
        }
        MemorySweep::Scheduled { due } | MemorySweep::DropScheduled { due, .. } => due - 1e-6,
        MemorySweep::DeferredTrim => return None,
    };
    (due > now + 1e-4).then_some(due)
}

pub(crate) fn poll(s: &mut App, tx: &mut rune::Tx, changed: bool) {
    let now = *s.clock;
    #[cfg(target_os = "windows")]
    let _ = win_compact_event(s, now, false);
    let input_waiting = tx.input_waiting();
    if input_waiting || (tx.window_visible() && (changed || !s.running.is_empty())) {
        crate::rune_mcp::on_active(s);
    }
    let slice_active = slice::is_active(s);
    // O(1) steady-state short-circuit when nothing changed, no input is waiting, no incremental
    // reclaim slice is in flight, and the active sweep deadline has not arrived.
    let quiet_scheduled = (!changed && !input_waiting && !slice_active)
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
    if slice_active {
        slice::poll(s, tx, now, input_waiting);
    }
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
        SweepEffect::None
            if matches!(next, MemorySweep::Rested)
                && !slice_active
                && take_rested_due(s, now, tx) =>
        {
            slice::start(s, tx, now, false, slice::SliceKind::Maintenance);
        }
        SweepEffect::None => {}
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        SweepEffect::Schedule(due) => tx.wake_at(due),
        SweepEffect::Run => run_periodic_sweep(s, tx, now, input_waiting),
        #[cfg(all(not(target_arch = "wasm32"), not(any(target_os = "windows", target_os = "macos"))))]
        SweepEffect::RunFastDrop { epoch }
            if !slice::is_active(s) && linux_purge::claim_fast_sweep(epoch) =>
        {
            slice::start(s, tx, now, input_waiting, slice::SliceKind::ActiveFastDrop);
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
    slice::cancel_on_rest(s, tx);
    crate::rune_mcp::on_rest(s, tx);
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
    trim_view_tls_and_web_fetch(s);
    opencode_kit::servers::fs::clear_cache();
    opencode_storage::trim_cold();
    clear_server_etag_caches(s);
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
/// pixels, and dehydrates departing-tab pixels while pinning the incoming tab's warm images.
/// Tool inline diff TLS caches (`OPEN_DIFFS`, `CHAINED_DIFFS`, `DIFF_PREP_CACHE`) stay warm
/// across tab switches (trimmed on tab close, rest, and maintenance sweeps) so returning tabs do
/// not re-parse and re-highlight inline diffs on every switch.
pub(crate) fn on_tab_switched(s: &mut App, incoming_session: Option<&str>) {
    maintenance::on_tab_switched(s, incoming_session);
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
    if let Some(m) = crate::files::split::ready_module(s) { (m.mr_sweep_after_close)(s, files_vis, review_vis); }
}

pub(crate) fn sweep_code_view_after_close_impl(s: &App, files_vis: bool, review_vis: bool) {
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

fn review_selected_in_mounted_side(s: &App) -> bool {
    use crate::panels::{SIDE, SessionPane, SessionTabs};
    if s.narrow() || s.settings_open() || !s.side_mounted() {
        return false;
    }
    let Some(reg) = s.resolve_side_region() else {
        return false;
    };
    let sid = reg.session_id.as_str();
    let stored = if let Some(st) =
        s.kernel.slots.try_untracked(&SIDE).and_then(|side| side.sessions.get(sid))
    {
        &st.tab_state.tabs
    } else {
        SessionTabs::empty()
    };
    [SessionPane::Side, SessionPane::Split].into_iter().any(|pane| {
        reg.pane_active(pane, stored).is_some_and(|key| {
            key == crate::review::REVIEW_KEY && s.shown_new_tab(sid, pane, Some(&key)).is_none()
        })
    })
}

/// Event-driven cold trim when hiding a side/bottom panel or switching tabs hides an actually
/// visible Files, Code View, or Review surface. Skips immediate reclaim only when Review remains
/// the selected tab of a mounted `Side`/`Split` pane (where `trim::note_review_visibility` starts
/// its 30 s cooling window); Files/Code View and closed `Bottom` panes still reclaim immediately.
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
        crate::files::split::ready_module(s).map_or((false, false), |m| (m.mr_heavy_flags)(s))
    };
    let files_hid = !files_vis && prev_files;
    let review_hid = !review_vis && prev_review;
    trim::note_review_visibility(s, review_vis);
    if files_hid || review_hid {
        let review_retained = !review_vis && review_selected_in_mounted_side(s);
        if files_hid || (review_hid && !review_retained) {
            reclaim_after_view_close(s, tx, files_vis, review_vis || review_retained);
        }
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
    if !Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && crate::servers::runtime::same_peer_key(&t.server, server) && t.id.as_str() == id)
        && !matches!(Tracked::untracked(&s.route), Route::Session { server: srv, id: rid } if crate::servers::runtime::same_peer_key(srv, server) && rid.as_str() == id)
    { crate::view::forget_editor_scroll_for(s, server, id); }
    let id = id.to_owned();
    let is_active_srv = *server == *crate::servers::runtime::active(s);
    let other_unreported = windows::any_other_window_unreported(&s.window.id);
    let mut dropped_ids = Vec::new();
    if crate::servers::runtime::with_server(s, server, |s| {
        let mut dropped_transcripts = Vec::new();
        let active_server = crate::servers::runtime::active(s).clone();
        let other_shown = windows::other_windows_shown(&s.window.id, &active_server);
        let to_drop = {
            let same_srv = |srv: &ServerKey| crate::servers::runtime::same_peer_key(srv, &active_server);
            let held_opening = s.opening.as_ref().and_then(|o| match &o.from {
                Route::Session { server: srv, id: rid } if same_srv(srv) => Some(rid.as_str()),
                _ => None,
            });
            let tabs = &*s.tabs;
            let open_tabs: Option<HashSet<&str>> = (tabs.len() > 16).then(|| {
                tabs.iter()
                    .filter(|t| !t.is_draft() && same_srv(&t.server))
                    .map(|t| t.id.as_str())
                    .collect()
            });
            let other_shown_set: Option<HashSet<&str>> = (other_shown.len() > 16)
                .then(|| other_shown.iter().map(String::as_str).collect());
            let kept_here = |sid: &str| {
                open_tabs.as_ref().map_or_else(
                    || tabs.iter().any(|t| !t.is_draft() && same_srv(&t.server) && t.id == sid),
                    |set| set.contains(sid),
                ) || matches!(&*s.route, Route::Session { server: srv, id: rid } if same_srv(srv) && rid == sid)
                    || held_opening == Some(sid)
                    || s.running.contains(sid)
                    || s.queue.starts.has(sid)
                    || other_shown_set.as_ref().map_or_else(
                        || other_shown.iter().any(|r| r == sid),
                        |set| set.contains(sid),
                    )
            };
            (!kept_here(&id)).then(|| {
                let mut subagents: Vec<String> = s.transcripts.keys()
                    .chain(Tracked::untracked(&s.services.session_states).ids(active_server.as_str()))
                    .filter(|sid| *sid != &id && s.ancestors(sid).any(|a| a == id) && !s.ancestors(sid).any(&kept_here))
                    .cloned()
                    .collect();
                subagents.sort_unstable();
                subagents.dedup();
                subagents
            })
        };
        if let Some(subagents) = to_drop {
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
                soak::on_tab_closed_session(s, &active_server, &sid, !other_unreported);
                dropped_ids.push(sid);
            }
        }
        // Release closed-tab cold chunks and shared tool-part inline `Arc`s before
        // `trim_media_after_tab_close` so `prune_orphan_inline` reclaims closed inline pixels now.
        offload_transcripts(dropped_transcripts);
        trim_media_after_tab_close(s, was_shown, !dropped_ids.is_empty());
        if !other_unreported && !dropped_ids.is_empty() {
            let parked_zero_tab = s.is_parked_zero_tab_server(&active_server, is_active_srv);
            let _ = s.prune_sessions_on_reclaim(parked_zero_tab);
        }
    }).is_none()
        && !s.tabs.iter().any(|t| !t.is_draft() && crate::servers::runtime::same_peer_key(&t.server, server) && t.id == id)
        && !matches!(&*s.route, Route::Session { server: srv, id: rid } if crate::servers::runtime::same_peer_key(srv, server) && *rid == id)
    {
        crate::restore::clear_boot_preview(s, server, &id);
        if let Some(ops) = s.kernel.slots.try_untracked(&crate::queue::QUEUE_OPS) {
            ops.forget_reveals_session(server, &id);
        }
        if Tracked::untracked(&s.services.session_states).get(server.as_str(), &id).is_some() {
            s.services.session_states.forget(server.as_str(), &id);
        }
        let same = crate::servers::runtime::same_peer_key;
        if s.kernel
            .slots
            .try_untracked(&crate::line_comments::LINE_COMMENTS)
            .is_some_and(|lc| lc.has_prunable_session(server, &id, same))
        {
            let _ = s.kernel.slots.get_mut(&crate::line_comments::LINE_COMMENTS).forget_session(server, &id, same);
        }
    }
    // Drop server-agnostic per-window slots only for sessions not open under another server key.
    let other_all_shown = if !other_unreported && !dropped_ids.is_empty() {
        windows::other_windows_all_shown(&s.window.id)
    } else {
        Vec::new()
    };
    let open_tabs: Option<HashSet<String>> = (dropped_ids.len() > 2 && Tracked::untracked(&s.tabs).len() > 16).then(|| {
        Tracked::untracked(&s.tabs)
            .iter()
            .filter(|t| !t.is_draft())
            .map(|t| t.id.clone())
            .collect()
    });
    let other_shown_set: Option<HashSet<&str>> = (dropped_ids.len() > 2 && other_all_shown.len() > 16)
        .then(|| other_all_shown.iter().map(String::as_str).collect());
    let mut forget_tls = Vec::new();
    for sid in &dropped_ids {
        let same = crate::servers::runtime::same_peer_key;
        if s.kernel
            .slots
            .try_untracked(&crate::line_comments::LINE_COMMENTS)
            .is_some_and(|lc| lc.has_prunable_session(server, sid, same))
        {
            let _ = s.kernel.slots.get_mut(&crate::line_comments::LINE_COMMENTS).forget_session(server, sid, same);
        }
        let in_tabs = match &open_tabs {
            Some(set) => set.contains(sid.as_str()),
            None => s.tabs.iter().any(|t| !t.is_draft() && t.id == *sid),
        };
        let open_elsewhere = in_tabs
            || matches!(&*s.route, Route::Session { id: rid, .. } if rid == sid)
            || matches!(s.opening.as_ref().map(|o| &o.from), Some(Route::Session { id: rid, .. }) if rid == sid);
        if open_elsewhere {
            continue;
        }
        if let Some(m) = crate::files::split::ready_module(s) { (m.mr_forget_closed_session)(s, sid); }
        s.turn_diffs.forget(sid);
        Tracked::untracked(&s.timeline_fx.ends).recall.clear_contacts(sid);
        if Tracked::untracked(&s.timeline_fx.working).has_session_data(sid) {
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
            .try_untracked(&crate::view::TABLE_VIEW)
            .is_some_and(|tv| tv.has_prunable_sessions(|id| id != sid.as_str()))
        {
            let _ = s.kernel.slots.get_mut(&crate::view::TABLE_VIEW).forget_session(sid);
        }
        let parent_open = s.ancestors(sid).skip(1).any(|anc| {
            let anc_in_tabs = match &open_tabs {
                Some(set) => set.contains(anc),
                None => s.tabs.iter().any(|t| !t.is_draft() && t.id == anc),
            };
            anc_in_tabs || matches!(&*s.route, Route::Session { id: rid, .. } if rid == anc)
        });
        if !parent_open
            && s.kernel
                .slots
                .try_untracked(&crate::agent_rows::AGENT_ROWS)
                .is_some_and(|ar| ar.has_session_data(sid))
        {
            s.kernel.slots.get_mut(&crate::agent_rows::AGENT_ROWS).forget_session(sid);
        }
        if s.panel_session_id() != Some(sid.as_str())
            && s.kernel
                .slots
                .try_untracked(&crate::panels::SIDE)
                .is_some_and(|side| side.has_prunable_transient_session(sid))
        {
            let _ = s.kernel.slots.get_mut(&crate::panels::SIDE).forget_transient_session(sid);
        }
        if !other_unreported
            && !other_shown_set
                .as_ref()
                .map_or_else(|| other_all_shown.iter().any(|r| r == sid), |set| set.contains(sid.as_str()))
        {
            forget_tls.push(sid.clone());
        }
    }
    if !forget_tls.is_empty() {
        session_view::forget_sessions(&forget_tls);
    } else if was_shown {
        session_view::trim_diff_caches();
    }
    if !other_unreported && !dropped_ids.is_empty() {
        if keep::any_page_work_in_flight(s) {
            let _ = step_user_retain(
                &mut s.kernel.slots.get_or_default(&SWEEP).user_retain,
                UserRetainEvent::ExternalDeferred,
            );
        } else {
            retain_global_user_messages(s);
            if s.kernel.slots.try_untracked(&SWEEP).is_some() {
                let dropped = dropped_ids.iter().map(|sid| hash_transcript_key(server, sid)).collect();
                let _ = step_user_retain(&mut s.kernel.slots.get_or_default(&SWEEP).user_retain, UserRetainEvent::ExternalRetained { dropped });
            }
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

fn clear_server_etag_caches(s: &App) {
    crate::servers::runtime::with_runtime_listed(|listed, own| {
        for item in listed {
            item.server.clear_etag_cache();
        }
        if let Some(own) = own {
            own.clear_etag_cache();
        }
    });
    if let crate::Source::Live { server, .. } = Tracked::untracked(&s.source) {
        server.clear_etag_cache();
    }
}

/// Trims `web_fetch::CACHE` (warm-bounded on native, cleared on `wasm32`) and, when no sibling
/// window is unreported or live, evicts closed-session / stale-surface / stale-window entries
/// from shared UI-thread shell view TLS caches while keeping active tabs and the current sidebar
/// surface warm.
pub(super) fn trim_view_tls_and_web_fetch(s: &App) {
    opencode_platform::web_fetch::trim_expired_or_rest();
    let win_id = &Tracked::untracked(&s.window).id;
    if windows::any_other_window_unreported(win_id) || windows::any_other_live_window(win_id) {
        return;
    }
    let mut keep_ids: Vec<&str> = Vec::new();
    let route = Tracked::untracked(&s.route);
    if let Route::Session { id, .. } = route {
        keep_ids.push(id.as_str());
    }
    #[cfg(not(target_arch = "wasm32"))]
    for tab in Tracked::untracked(&s.tabs) {
        if !tab.is_draft() && !keep_ids.contains(&tab.id.as_str()) {
            keep_ids.push(tab.id.as_str());
        }
    }
    crate::view::stamps::rest_trim(&keep_ids);
    let active_lineage_cell = crate::session_cost::sessions_lineage_version(s).0;
    crate::view::sidebar::list_stamp::rest_trim(active_lineage_cell);
    crate::view::tab_strip::cache::rest_trim(Tracked::id(&s.tabs));
}

pub(crate) fn heavy_flags_impl(s: &App) -> (bool, bool) {
    (
        s.kernel.slots.try_untracked(&files::FILES).is_some_and(files::FilesPane::has_shown_surface),
        s.kernel.slots.try_untracked(&crate::review::REVIEW).is_some_and(crate::review::ReviewPane::has_heavy_diffs),
    )
}

pub(super) fn forget_files_session_all(s: &mut App, sid: &str) {
    if let Some(m) = crate::files::split::ready_module(s) { (m.mr_forget_files_session)(s, sid); }
}

pub(crate) fn forget_files_session_all_impl(s: &mut App, sid: &str) {
    let f = s.kernel.slots.get_mut(&files::FILES);
    f.remove_session(sid);
    f.reads.forget_session(sid);
    files::watch::forget_session(s, sid);
}

fn sweep_all(s: &mut App, mode: SweepMode, now: f64, input_waiting: bool) {
    let (full_rest, full_keep) = (mode.is_full_rest(), mode.is_rest_or_maintenance());
    let win_id = Tracked::untracked(&s.window).id.clone();
    let other_unreported = windows::any_other_window_unreported(&win_id);
    let single_window = !other_unreported && !windows::any_other_live_window(&win_id);
    let initial_active = crate::servers::runtime::active(s).clone();
    let keys = s.checkout.keys();
    let candidates = (!full_keep).then(|| collect_active_candidates(s));
    let mut acc = SweepAccum::new(keys.clone());
    if full_keep {
        soak::seed_window_kept(s, &win_id, &mut acc.keep_servers, &mut acc.kept_ids, &mut acc.kept_scoped, &mut acc.live_flag_dirs);
    }
    for key in &keys {
        let is_initial = *key == initial_active;
        let _ = crate::servers::runtime::with_server_no_snap(s, key, |s| {
            sweep_current_server(s, other_unreported, mode, is_initial, candidates.as_ref(), &mut acc);
        });
    }
    prune_window_tables(s, mode, &mut acc, other_unreported);
    let ran_user_retain = run_user_retain(s, acc.transcript_hashes, acc.removed_any, mode, other_unreported, input_waiting);
    // Keep `diagram.rest()` / `MATH.rest()` gated on empty tabs until question dock
    // and plugin `ui.markdown` surfaces participate in `MATH.hold()`.
    if full_rest && s.tabs.is_empty() && !matches!(&*s.route, Route::Session { .. } | Route::Draft(_)) {
        if Tracked::untracked(&s.timeline_fx.diagram).has_restable() { s.timeline_fx.diagram.rest(); }
        s.kernel.slots.get(&crate::app::MATH).rest();
    }
    run_tail_hooks(s, mode, &acc.kept_ids, now, input_waiting);
    if full_keep {
        if !other_unreported && Tracked::untracked(&s.timeline_fx.expanded).has_prunable_maintenance(&|id| acc.kept_ids.contains(id)) {
            let _ = s.timeline_fx.expanded.prune_maintenance(&|id| acc.kept_ids.contains(id));
        }
        soak::prune_maintenance_maps(s, &initial_active, single_window, &acc.keep_servers, &acc.kept_ids, &mut acc.live_flag_dirs);
        if !ran_user_retain { opencode_kit::model::prune_interners(); }
        opencode_kit::model::release_tls_zstd_contexts();
    }
}
