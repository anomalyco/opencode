//! Active, maintenance, and full-rest trim helpers for `ReviewPane`, `FilesPane`, `TurnDiffs`, and
//! `session-view` TLS caches, factored out of `maintenance.rs` to stay well under file-size caps.

use std::collections::HashSet;

use rune::Tracked;

use super::maintenance::SweepMode;
use crate::review::{ReviewSweepContext, ReviewSweepMode};
use crate::{App, Route, Source};

/// Cooling window (`30 s`, matching one active sweep interval) before `SweepMode::Active` or
/// `SweepMode::FullRest` releases the active session's heavy Review diffs while Review is closed.
const CLOSED_REVIEW_COOL_SECS: f64 = 30.0;

/// Explicit state machine gating active-session heavy-diff release on closed-panel `Active` and
/// `FullRest` sweeps (`Maintenance` — and `wasm32` `HiddenRest` — release immediately whenever
/// Review is closed on a live server).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ClosedReviewState {
    #[default]
    Open,
    Cooling { since: f64, seq: (u64, u64) },
    Cooled { seq: (u64, u64) },
}

#[derive(Clone, Copy, Debug)]
enum ClosedReviewEvent {
    Visible,
    OfflineClosed,
    Sweep { now: f64, mode: SweepMode, seq: (u64, u64) },
}

fn step_closed_review(state: &mut ClosedReviewState, event: ClosedReviewEvent) -> ReviewSweepMode {
    match (*state, event) {
        (_, ClosedReviewEvent::Visible) => {
            *state = ClosedReviewState::Open;
            ReviewSweepMode::Shown
        }
        (_, ClosedReviewEvent::OfflineClosed) => {
            *state = ClosedReviewState::Open;
            ReviewSweepMode::ClosedPinned
        }
        (_, ClosedReviewEvent::Sweep { mode: SweepMode::Maintenance, seq, .. }) => {
            *state = ClosedReviewState::Cooled { seq };
            ReviewSweepMode::ClosedRelease
        }
        #[cfg(target_arch = "wasm32")]
        (_, ClosedReviewEvent::Sweep { mode: SweepMode::HiddenRest, seq, .. }) => {
            *state = ClosedReviewState::Cooled { seq };
            ReviewSweepMode::ClosedRelease
        }
        (
            ClosedReviewState::Open,
            ClosedReviewEvent::Sweep { now, mode: SweepMode::Active | SweepMode::FullRest, seq },
        ) => {
            *state = ClosedReviewState::Cooling { since: now, seq };
            ReviewSweepMode::ClosedPinned
        }
        (
            ClosedReviewState::Cooling { since, seq: prev_seq },
            ClosedReviewEvent::Sweep { now, mode: SweepMode::Active | SweepMode::FullRest, seq },
        ) => {
            if seq != prev_seq {
                *state = ClosedReviewState::Cooling { since: now, seq };
                ReviewSweepMode::ClosedPinned
            } else if now - since + 1e-6 >= CLOSED_REVIEW_COOL_SECS {
                *state = ClosedReviewState::Cooled { seq };
                ReviewSweepMode::ClosedRelease
            } else {
                ReviewSweepMode::ClosedPinned
            }
        }
        (
            ClosedReviewState::Cooled { seq: prev_seq },
            ClosedReviewEvent::Sweep { now, mode: SweepMode::Active | SweepMode::FullRest, seq },
        ) => {
            if seq != prev_seq {
                *state = ClosedReviewState::Cooling { since: now, seq };
                ReviewSweepMode::ClosedPinned
            } else {
                ReviewSweepMode::ClosedRelease
            }
        }
    }
}

/// Result of the untracked pre-check and cooling step for `prune_review`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReviewSweepPlan {
    pub(super) check: bool,
    pub(super) mode: ReviewSweepMode,
}

fn active_session_dir_server(s: &App) -> (Option<String>, Option<String>, Option<String>) {
    let active_session = match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.clone()),
        _ => None,
    };
    let active_dir = active_session.as_deref().and_then(|sid| {
        Tracked::untracked(&s.sessions)
            .iter()
            .find(|sess| sess.id == sid && !sess.directory.is_empty())
            .map(|sess| sess.directory.clone())
            .or_else(|| {
                Tracked::untracked(&s.tabs)
                    .iter()
                    .find(|t| !t.is_draft() && t.id == sid && !t.directory.is_empty())
                    .map(|t| t.directory.clone())
            })
    });
    let active_server = match Tracked::untracked(&s.source) {
        Source::Live { server, .. } => Some(server.base.clone()),
        Source::Fixture => None,
    };
    (active_session, active_dir, active_server)
}

/// Fast untracked gate and closed-panel cooling step before `collect_all_kept` / `prune_review`:
/// skips cross-server walks when closed windows are already clean (0 active heavy diffs + at most
/// 1 compact `<= 512 KiB` snapshot) and never releases active diffs when offline or in fixture mode.
pub(super) fn review_sweep_plan(s: &mut App, mode: SweepMode) -> ReviewSweepPlan {
    crate::files::split::ready_review_module(s).map_or(
        ReviewSweepPlan { check: false, mode: ReviewSweepMode::ClosedPinned },
        |m| (m.mr_review_sweep_plan)(s, mode),
    )
}

pub(crate) fn review_sweep_plan_impl(s: &mut App, mode: SweepMode) -> ReviewSweepPlan {
    let Some((true, seq)) = s
        .kernel
        .slots
        .try_untracked(&crate::review::REVIEW)
        .map(|r| (r.has_retained_state(), r.activity_seq()))
    else {
        return ReviewSweepPlan { check: false, mode: ReviewSweepMode::ClosedPinned };
    };
    let review_shown = s.review_surface_visible();
    let is_live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
    let now = *s.clock;
    let prev = s
        .kernel
        .slots
        .try_untracked(&super::SWEEP)
        .map_or(ClosedReviewState::Open, |sl| sl.closed_review.get());
    let mut next = prev;
    let ev = if review_shown {
        ClosedReviewEvent::Visible
    } else if !is_live {
        ClosedReviewEvent::OfflineClosed
    } else {
        ClosedReviewEvent::Sweep { now, mode, seq }
    };
    let review_mode = step_closed_review(&mut next, ev);
    if next != prev {
        if let Some(sl) = s.kernel.slots.try_untracked(&super::SWEEP) {
            sl.closed_review.set(next);
        } else {
            s.kernel.slots.get_or_default(&super::SWEEP).closed_review.set(next);
        }
    }
    let check = match mode {
        SweepMode::Maintenance | SweepMode::FullRest => true,
        #[cfg(target_arch = "wasm32")]
        SweepMode::HiddenRest => true,
        SweepMode::Active if !review_mode.is_shown() => {
            let (sid, dir, srv) = active_session_dir_server(s);
            let ctx = ReviewSweepContext {
                active_session: sid.as_deref(),
                active_dir: dir.as_deref(),
                active_server: srv.as_deref(),
                visible_sessions: &[],
            };
            s.kernel.slots.try_untracked(&crate::review::REVIEW).is_some_and(|r| {
                r.has_active_closed_prunable(ctx, review_mode)
            })
        }
        SweepMode::Active => false,
    };
    ReviewSweepPlan { check, mode: review_mode }
}

fn set_closed_review_state(s: &mut App, next: ClosedReviewState) {
    if let Some(sl) = s.kernel.slots.try_untracked(&super::SWEEP) {
        if sl.closed_review.get() != next {
            sl.closed_review.set(next);
        }
    } else if next != ClosedReviewState::Open {
        s.kernel.slots.get_or_default(&super::SWEEP).closed_review.set(next);
    }
}

fn is_review_open(s: &App) -> bool {
    s.kernel
        .slots
        .try_untracked(&super::SWEEP)
        .is_none_or(|sl| sl.closed_review.get() == ClosedReviewState::Open)
}

/// Updates `SWEEP.closed_review` when a side/bottom panel hides or shows Review so the cooling
/// clock starts immediately on hide and repeated visibility checks do not re-trigger cold trim.
pub(super) fn note_review_visibility(s: &mut App, review_visible: bool) {
    if let Some(m) = crate::files::split::ready_review_module(s) { (m.mr_note_review_visibility)(s, review_visible); }
}

pub(crate) fn note_review_visibility_impl(s: &mut App, review_visible: bool) {
    if review_visible {
        set_closed_review_state(s, ClosedReviewState::Open);
        return;
    }
    let Some((true, seq)) = s
        .kernel
        .slots
        .try_untracked(&crate::review::REVIEW)
        .map(|r| (r.has_retained_state(), r.activity_seq()))
    else {
        return;
    };
    if matches!(*Tracked::untracked(&s.source), Source::Live { .. }) && is_review_open(s) {
        let since = *s.clock;
        set_closed_review_state(s, ClosedReviewState::Cooling { since, seq });
    }
}

/// Immediately releases heavy Review diff buffers for `session_id` when the user explicitly closes
/// the Review tab on a live server, skipping offline/fixture sessions and any session still shown
/// in a visible plugin `ui.diffView`.
pub(super) fn release_closed_review_session(s: &mut App, session_id: &str) -> bool {
    crate::files::split::ready_review_module(s).is_some_and(|m| (m.mr_release_closed_review)(s, session_id))
}

pub(crate) fn release_closed_review_session_impl(s: &mut App, session_id: &str) -> bool {
    if !matches!(*Tracked::untracked(&s.source), Source::Live { .. }) {
        return false;
    }
    let (active_session, active_dir, active_server) = active_session_dir_server(s);
    let visible_diff_sids = crate::plugin_host::native::diff::visible_diff_session_ids(s);
    let visible_refs: Vec<&str> = visible_diff_sids.iter().map(String::as_str).collect();
    let ctx = ReviewSweepContext {
        active_session: active_session.as_deref(),
        active_dir: active_dir.as_deref(),
        active_server: active_server.as_deref(),
        visible_sessions: &visible_refs,
    };
    let Some((prunable, seq)) = s
        .kernel
        .slots
        .try_untracked(&crate::review::REVIEW)
        .filter(|r| r.has_retained_state())
        .map(|r| (r.has_closed_session_prunable(session_id, ctx), r.activity_seq()))
    else {
        return false;
    };
    if !prunable {
        if is_review_open(s) {
            let since = *s.clock;
            set_closed_review_state(s, ClosedReviewState::Cooling { since, seq });
        }
        return false;
    }
    let released = s
        .kernel
        .slots
        .get_mut(&crate::review::REVIEW)
        .release_closed_session(session_id, ctx);
    let post_seq = s
        .kernel
        .slots
        .try_untracked(&crate::review::REVIEW)
        .map_or(seq, crate::review::ReviewPane::activity_seq);
    set_closed_review_state(s, ClosedReviewState::Cooled { seq: post_seq });
    released
}

/// Removes evicted review sessions and runs `review.prune_cache` + `review.trim_maintenance` on
/// `FullRest`, stale sessions (`!review_gone.is_empty()`), `Maintenance`, or closed-panel 30 s
/// `Active` sweeps when prunable state exists (checked untracked first so clean windows skip
/// bumping `REVIEW`).
pub(super) fn prune_review(
    s: &mut App,
    review_gone: &[String],
    kept_ids: &HashSet<String>,
    keep_dirs: &HashSet<String>,
    mode: SweepMode,
    plan: ReviewSweepPlan,
) {
    if let Some(m) = crate::files::split::ready_review_module(s) { (m.mr_prune_review)(s, review_gone, kept_ids, keep_dirs, mode, plan); }
}

pub(crate) fn prune_review_impl(
    s: &mut App,
    review_gone: &[String],
    kept_ids: &HashSet<String>,
    keep_dirs: &HashSet<String>,
    mode: SweepMode,
    plan: ReviewSweepPlan,
) {
    let has_state = s
        .kernel
        .slots
        .try_untracked(&crate::review::REVIEW)
        .is_some_and(crate::review::ReviewPane::has_retained_state);
    if !has_state && review_gone.is_empty() {
        return;
    }
    let force = mode.is_full_rest() || !review_gone.is_empty();
    let review_mode = plan.mode;
    let active_closed = mode == SweepMode::Active && !review_mode.is_shown();
    if !force && mode != SweepMode::Maintenance && !active_closed {
        return;
    }
    let (active_session, active_dir, active_server) = active_session_dir_server(s);
    let visible_diff_sids: Vec<String> = if review_mode.is_shown() {
        crate::plugin_host::native::diff::visible_diff_session_ids(s)
    } else {
        Vec::new()
    };
    let visible_refs: Vec<&str> = visible_diff_sids.iter().map(String::as_str).collect();
    let ctx = ReviewSweepContext {
        active_session: active_session.as_deref(),
        active_dir: active_dir.as_deref(),
        active_server: active_server.as_deref(),
        visible_sessions: &visible_refs,
    };
    let trim_inactive = mode.is_rest_or_maintenance() || active_closed;
    let shown_refs: HashSet<&str> = kept_ids.iter().map(String::as_str).collect();
    if !force
        && !s.kernel.slots.try_untracked(&crate::review::REVIEW).is_some_and(|r| {
            r.has_prunable_cache(&shown_refs, keep_dirs)
                || (trim_inactive && r.has_prunable_maintenance(&shown_refs, ctx, review_mode))
        })
    {
        return;
    }
    let review = s.kernel.slots.get_mut(&crate::review::REVIEW);
    for id in review_gone {
        review.remove_session(id);
    }
    review.prune_cache(&shown_refs, keep_dirs);
    if trim_inactive {
        review.trim_maintenance(&shown_refs, ctx, review_mode);
    }
}

/// Sweeps hidden `FilesPane` caches using a fast untracked pre-check so clean windows never bump
/// `FILES` or allocate.
pub(super) fn prune_files(s: &mut App, mode: SweepMode) {
    if let Some(m) = crate::files::split::ready_module(s) { (m.mr_prune_files)(s, mode); }
}

pub(crate) fn prune_files_impl(s: &mut App, mode: SweepMode) {
    let files_mode = match mode {
        SweepMode::Active => crate::files::FilesSweepMode::ActiveClosed,
        SweepMode::Maintenance => crate::files::FilesSweepMode::Maintenance,
        SweepMode::FullRest => crate::files::FilesSweepMode::FullRest,
        #[cfg(target_arch = "wasm32")]
        SweepMode::HiddenRest => crate::files::FilesSweepMode::FullRest,
    };
    let should_sweep = match s.kernel.slots.try_untracked(&crate::files::FILES) {
        Some(pane) if !pane.sessions.is_empty() => {
            let files_visible = s.files_visible();
            let active_sid = match Tracked::untracked(&s.route) {
                Route::Session { id, .. } => Some(id.as_str()),
                _ => None,
            };
            let is_live = matches!(*Tracked::untracked(&s.source), Source::Live { .. });
            pane.has_prunable_files(files_mode, files_visible, active_sid, is_live)
        }
        _ => {
            if crate::files::markdown::has_trimmable_cache() {
                crate::files::markdown::rest_trim_cache();
            }
            false
        }
    };
    if should_sweep {
        let _ = crate::files::sweep_files(s, files_mode);
    }
}

/// Trims cold `TurnDiffs` entries after an untracked `has_trimmable` pre-check so clean windows
/// never bump `Tracked<TurnDiffs>`.
pub(super) fn trim_turn_diffs(s: &mut App, mode: SweepMode) {
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { trim_turn_diffs_impl(s, mode); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    { super::maintenance::split::trim_turn_diffs(s, mode); }
}

#[cfg_attr(all(target_arch = "wasm32", rune_wasm_split), inline(never))]
pub(super) fn trim_turn_diffs_impl(s: &mut App, mode: SweepMode) {
    let full_rest = mode.is_full_rest();
    let active_sid = match Tracked::untracked(&s.route) {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    };
    if Tracked::untracked(&s.turn_diffs).has_trimmable(active_sid, full_rest) {
        let active_owned = active_sid.map(str::to_owned);
        s.turn_diffs.trim_cold(active_owned.as_deref(), full_rest);
    }
}

/// Active 30-second UI-thread TLS trim: retains `session-view` timeline caches and execute-code
/// `VIEWABLE` sets against all open tabs, kept sessions, and sibling windows (preserving 0 ms tab
/// switches and keeping visible active tool diffs warm).
///
/// INVARIANT (Desktop open-tab residency): Always includes every open non-draft session tab in
/// `App::tabs` (across BOTH active and parked servers, and across every tab-group / section / pin
/// navigation mode) so `session_view::trim_caches_active` never drops timeline projections,
/// settled-row stamps, group hashes, or viewable-execute indexes for any open tab.
pub(super) fn trim_session_view_tls_active(s: &App, kept_ids: &HashSet<String>) {
    let win_id = &Tracked::untracked(&s.window).id;
    if crate::windows::any_other_window_unreported(win_id) {
        return;
    }
    // Borrow every id (sibling windows' owned list included) instead of cloning each one into a
    // `Vec<String>` and then collecting a second `Vec<&str>` view of it: one pre-sized buffer.
    let others = crate::windows::other_windows_all_shown(win_id);
    let tabs = Tracked::untracked(&s.tabs);
    let running = Tracked::untracked(&s.running);
    let mut kept_open: Vec<&str> =
        Vec::with_capacity(kept_ids.len() + tabs.len() + running.len() + others.len() + 3);
    kept_open.extend(kept_ids.iter().map(String::as_str));
    kept_open.extend(tabs.iter().filter(|t| !t.is_draft()).map(|t| t.id.as_str()));
    if let Route::Session { id, .. } = Tracked::untracked(&s.route) {
        kept_open.push(id.as_str());
    }
    if let Some(o) = Tracked::untracked(&s.opening) {
        kept_open.push(o.id.as_str());
        if let Route::Session { id, .. } = &o.from {
            kept_open.push(id.as_str());
        }
    }
    kept_open.extend(running.iter().map(String::as_str));
    kept_open.extend(others.iter().map(String::as_str));
    kept_open.sort_unstable();
    kept_open.dedup();
    session_view::trim_caches_active(&kept_open);
}

/// Runs bounded post-sweep trims for `Restore` (`Copies::deferred` + stale `boot_previews`),
/// parked `session_catalog::CATALOG` snapshots (all 0-tab parked servers on `Maintenance` /
/// `FullRest`, and cold 0-tab parked servers below `session_catalog::THRESHOLD` on 30 s
/// `SweepMode::Active`), and off-Home stale `HomeProjectSessions` (`Maintenance` / `FullRest`
/// while online) — each gated by an untracked pre-check so clean windows never bump tracked slots.
pub(super) fn trim_caches_post_sweep(s: &mut App, mode: SweepMode) {
    trim_restore(s, mode);
    crate::attachments::undo::trim(s);
    trim_catalog(s, mode);
    trim_home_project_sessions(s, mode);
    #[cfg(target_os = "windows")]
    {
        let win_id = &Tracked::untracked(&s.window).id;
        let force = mode.is_full_rest()
            && !crate::windows::any_other_window_unreported(win_id)
            && !crate::windows::any_other_live_window(win_id);
        crate::sounds::trim_decoded(force);
    }
}

fn is_server_live(s: &App, server: &opencode_kit::servers::ServerKey) -> bool {
    let connected = if server == s.checkout.active_untracked() {
        matches!(Tracked::untracked(&s.source), Source::Live { requests: Some(_), .. })
    } else {
        s.checkout.is_parked_live(server)
    };
    connected
        && Tracked::untracked(&s.services.server_links).state(server.as_str())
            == opencode_kit::servers::link::Link::Online
}

fn trim_restore(s: &mut App, mode: SweepMode) {
    let clock = *s.clock;
    let force_deferred = mode.is_full_rest();
    let allow_boot_trim = mode.is_rest_or_maintenance();
    let has_work = {
        let can_drop_boot = |srv: &opencode_kit::servers::ServerKey| is_server_live(s, srv);
        let boot_gate =
            allow_boot_trim.then_some(&can_drop_boot as &dyn Fn(&opencode_kit::servers::ServerKey) -> bool);
        s.kernel.slots.try_untracked(&crate::restore::RESTORE).is_some_and(|r| {
            let current = match Tracked::untracked(&s.route) {
                Route::Session { server, id } => Some((server, id.as_str())),
                _ => None,
            };
            r.has_trimmable(current, clock, force_deferred, boot_gate, crate::servers::runtime::same_peer_key)
        })
    };
    if has_work {
        // Snapshot online servers so the closure does not borrow `s` across `&mut App`.
        let online_boot_servers: Vec<opencode_kit::servers::ServerKey> = if allow_boot_trim {
            s.checkout.keys_untracked_ref().filter(|k| is_server_live(s, k)).cloned().collect()
        } else {
            Vec::new()
        };
        let can_drop = |srv: &opencode_kit::servers::ServerKey| online_boot_servers.contains(srv);
        let gate = allow_boot_trim.then_some(&can_drop as &dyn Fn(&opencode_kit::servers::ServerKey) -> bool);
        crate::restore::trim_restore(s, force_deferred, gate);
    }
}

fn trim_catalog(s: &App, mode: SweepMode) {
    let Some(catalog) = s.kernel.slots.try_untracked(&crate::session_catalog::CATALOG) else {
        return;
    };
    let active_cell = Tracked::id(&s.sessions);
    if !catalog.has_inactive(&[active_cell]) {
        return;
    }
    let tabs = Tracked::untracked(&s.tabs);
    let route_srv = match Tracked::untracked(&s.route) {
        Route::Session { server, .. } => Some(server),
        _ => None,
    };
    let mut keep = vec![active_cell];
    s.checkout.collect_parked_session_cell_ids(
        |key| {
            route_srv.is_some_and(|r| crate::servers::runtime::same_peer_key(r, key))
                || tabs.iter().any(|t| crate::servers::runtime::same_peer_key(&t.server, key))
        },
        &mut keep,
    );
    if !mode.is_rest_or_maintenance() {
        // On 30 s `SweepMode::Active`, retain 0-tab parked snapshots only while their session
        // count still reaches `session_catalog::THRESHOLD`; drop cold/shrunk parked snapshots
        // immediately instead of waiting for 5-minute `Maintenance`.
        s.checkout.for_each_parked(|store, _, _, _| {
            if let Some(cell_id) = store.sessions_cell_id()
                && !keep.contains(&cell_id)
                && store
                    .with_home_data(|_, sessions, _, _, _| {
                        sessions.len() >= crate::session_catalog::THRESHOLD
                    })
                    .unwrap_or(true)
            {
                keep.push(cell_id);
            }
        });
    }
    if catalog.has_inactive(&keep) {
        let _ = catalog.prune_inactive(&keep);
    }
    if catalog.has_parked_costs(active_cell) {
        let _ = catalog.trim_parked_costs(active_cell);
    }
}

fn trim_home_project_sessions(s: &mut App, mode: SweepMode) {
    if !mode.is_rest_or_maintenance()
        || matches!(Tracked::untracked(&s.route), Route::Home)
    {
        return;
    }
    let can_sweep = s
        .kernel
        .slots
        .try_untracked(&crate::home_search::HOME_SEARCH)
        .and_then(|hs| hs.project_sessions.stale_server())
        .is_some_and(|srv| is_server_live(s, srv));
    if can_sweep {
        let _ = s.kernel.slots.get_mut(&crate::home_search::HOME_SEARCH).project_sessions.sweep_off_home();
    }
}
