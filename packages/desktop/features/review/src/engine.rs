//! Non-generic changes engine entrypoints operating over `&mut dyn ReviewHost`: polling in-flight
//! diff/file fetches, debounced event invalidation, mode/style/expand switches, and job execution.

mod reads;

use opencode_code_view::data::review::{ChangeList, ReviewFetchScope, fetch_live_file_text};
use opencode_code_view::ExpandMode;
use opencode_kit::client::Server;
use rune::Tx;
use rune::time::Instant;
use rune_kit::diff::{DiffMode, FileStatus, Side};
use serde_json::Value;

use crate::focus::{Anchor, focus_change};
use crate::folders;
use crate::{
    CachedReview, ChangeMode, DiffFetch, DiffWidthEffect, DiffWidthEvent, FetchedFileText, Load,
    Refresh, RefreshEffect, RefreshEvent, ReviewCacheKey, ReviewHost, ReviewJob, ReviewPane,
    ReviewReply, SessionReview,
};

pub use reads::{
    ensure_session, ensure_session_summary, note_branch_updated, note_references_updated,
    prefetch_vcs, refresh, refresh_on_open, set_mode, set_session_mode,
};
use reads::{
    apply_fetched_diffs, apply_fetched_refs, apply_fetched_vcs, set_session_mode_with_scope,
    take_next_deferred_file_text,
};

/// Executes a [`ReviewJob`] off the UI thread against the live [`Server`].
pub async fn execute_job(server: &Server, job: ReviewJob) -> ReviewReply {
    match job {
        ReviewJob::ReadFolder { session_id, server_base, path, mode, generation, url } => {
            // Matches `REVIEW_DIFF_TIMEOUT_MS = 30_000` (`packages/gui-plugins/src/review/model.ts`).
            let server_base = if server_base.is_empty() { server.base.clone() } else { server_base };
            let result = server
                .get_json_within_with(&url, std::time::Duration::from_secs(30), ChangeList::read_json_bytes)
                .await
                .map_err(|e| e.to_string());
            ReviewReply::FolderLoaded { session_id, server_base, path, mode, generation, result }
        }
    }
}

/// Applies a completed [`ReviewReply`] back onto `host` on the UI thread.
pub fn apply_reply(host: &mut dyn ReviewHost, reply: ReviewReply, tx: &mut Tx) {
    match reply {
        ReviewReply::FolderLoaded { session_id, server_base, path, mode, generation, result } => {
            folders::apply_loaded(host, &session_id, &server_base, &path, mode, generation, result, tx);
        }
    }
}

/// Lands the reads in flight; reads again after file events while the changes show.
pub fn poll(host: &mut dyn ReviewHost, tx: &mut Tx) -> bool {
    // Relaxed atomic check short-circuits the plugin `reads` walk when idle.
    let mut changed = if opencode_code_view::any_pending_docs() && host.review_surface_visible() {
        crate::mobile::poll_syntax(host, tx)
    } else {
        false
    };
    if let Some((server_base, dkey, vcs)) = host.review().vcs_fetch.take()
        && apply_fetched_vcs(host, server_base, dkey, vcs)
    {
        tx.instant();
        changed = true;
    }
    if let Some(answer) = host.review().refs_fetch.take()
        && apply_fetched_refs(host, answer)
    {
        tx.instant();
        changed = true;
    }
    let mut pending_diff_action = None;
    if let Some(DiffFetch { fetched, refs }) = host.review().diff_fetch.take() {
        let sid = fetched.session_id.clone();
        let (did_change, focus) = apply_fetched_diffs(host, fetched, refs);
        let r = host.review();
        if !r.diff_fetch.is_busy() && r.asked.is_some() {
            host.review_mut().asked = None;
        }
        if did_change || focus.is_some() {
            tx.instant();
            changed = true;
            // Defer focus/expand file-text fetches until `file_fetch.take()` drains below so
            // `Latest::request` cannot discard a pending or completed-but-untaken reply.
            pending_diff_action = Some((sid, focus));
        }
    }
    let mut drained_file_sid = None;
    let mut drained_file_checked = false;
    if let Some(fetched) = host.review().file_fetch.take() {
        let same_server = host.live_server().is_some_and(|s| s.base == fetched.server_base);
        let clear_session =
            host.review().file_fetch_session.as_deref() == Some(fetched.session_id.as_str());
        let matches_session = host
            .review()
            .sessions
            .get(&fetched.session_id)
            .is_some_and(|sr| matches_server(sr, &fetched.server_base));
        if clear_session || matches_session {
            let same_dir = same_server
                && host
                    .session_directory(&fetched.session_id)
                    .is_some_and(|d| crate::dir_key(d) == fetched.dir_key);
            let just_refreshed = pending_diff_action.as_ref().is_some_and(|(sid, _)| sid == &fetched.session_id);
            // Only attach text while server and directory still match; otherwise fail waiting
            // folds on the matching session so switching back does not leave them stuck.
            let content = fetched.content.filter(|_| same_dir);
            let review = host.review_mut();
            if clear_session {
                review.file_fetch_session = None;
            }
            let mut attached = false;
            let updated = review.sessions.get_mut(&fetched.session_id).is_some_and(|sr| {
                if !matches_server(sr, &fetched.server_base) {
                    return false;
                }
                tx.instant();
                sr.file_text_failures.clear_deferred();
                let has_missing_path = |sr: &SessionReview| {
                    sr.diffs.files().iter().enumerate().any(|(f, fd)| fd.path() == fetched.path.as_str() && needs_file_text(sr, f))
                        || sr.diffs.file_index(&fetched.path).is_some_and(|f| needs_file_text(sr, f))
                };
                let was_missing = has_missing_path(sr);
                let before = (sr.diffs.only().is_none()
                    && sr.diffs.expand_mode() == ExpandMode::Expand)
                    .then(|| count_missing_file_texts(sr));
                // The ranges waiting on this file's text open as asked, or fold again without it.
                let mut did_attach = false;
                match &content {
                    Some(text) => {
                        if sr.diffs.attach_file_text(&fetched.path, text) {
                            did_attach = true;
                            attached = before.is_none_or(|n| count_missing_file_texts(sr) < n);
                        }
                        if let Some(nd) = sr.narrow.diff_mut(&fetched.path) {
                            nd.attach_file_text(&fetched.path, text);
                        }
                    }
                    None => {
                        sr.diffs.text_failed(&fetched.path);
                        if let Some(nd) = sr.narrow.diff_mut(&fetched.path) {
                            nd.text_failed(&fetched.path);
                        }
                    }
                }
                let still_missing = has_missing_path(sr);
                if !was_missing && same_dir && before.is_none_or(|n| count_missing_file_texts(sr) <= n) && !still_missing {
                    attached = true;
                }
                if same_dir && !attached && !just_refreshed && sr.diffs.expand_mode() == ExpandMode::Expand && (did_attach || still_missing) {
                    if did_attach {
                        // An attach evicted another file under budget; stop chaining for this view.
                        sr.file_text_failures.mark_budget_exhausted();
                        drained_file_checked = true;
                    } else {
                        // Skip the failed file and advance to the next file.
                        sr.record_failed_file_text(&fetched.path);
                        attached = true;
                    }
                }
                sr.stamp += 1;
                true
            });
            if updated {
                host.on_review_changed(&fetched.session_id);
                changed = true;
            }
            if attached {
                request_missing_file_texts(host, &fetched.session_id);
                drained_file_checked = true;
            }
        }
        drained_file_sid = Some(fetched.session_id);
    }
    if let Some((sid, focus)) = pending_diff_action {
        if let Some((path, anchor)) = focus {
            focus_change(host, &sid, &path, anchor.as_ref(), tx);
        } else if !host.review().file_fetch.is_busy()
            || host.review().file_fetch_session.as_deref() != Some(sid.as_str())
        {
            request_missing_file_texts(host, &sid);
        }
    }
    drain_idle_file_text_fetches(host, drained_file_sid.as_deref(), drained_file_checked);
    if !host.review().waiting.is_empty() {
        ask_known(host);
    }
    let now = Instant::now();
    let effect = match host.review().refresh {
        Refresh::Idle => {
            host.review().wake_due.set(None);
            RefreshEffect::None
        }
        Refresh::Waiting(_) if !host.review_surface_visible() => {
            host.review().wake_due.set(None);
            host.review_mut().refresh.step(RefreshEvent::Clear)
        }
        Refresh::Waiting(due) if now < due => {
            let (delay, clock) = (due - now, host.clock());
            let already = matches!(
                host.review().wake_due.get(),
                Some((d, c)) if d == due && c > clock + 1e-3 && c - clock <= delay.as_secs_f64() + 0.5
            );
            if already {
                RefreshEffect::None
            } else {
                host.review().wake_due.set(Some((due, clock + delay.as_secs_f64())));
                RefreshEffect::WakeAfter(delay)
            }
        }
        Refresh::Due | Refresh::Waiting(_) => {
            host.review().wake_due.set(None);
            host.review_mut().refresh.step(RefreshEvent::Poll(now))
        }
    };
    match effect {
        RefreshEffect::WakeAfter(delay) => tx.wake_after(delay),
        RefreshEffect::Run => {
            if let Some(sid) = host.active_session_id().map(str::to_owned)
                && host.should_refresh_on_poll()
            {
                let live = host.is_live();
                if host.review_surface_visible() { ensure_session(host, &sid); } else { ensure_session_summary(host, &sid); }
                if !live { changed = true; }
            }
        }
        RefreshEffect::None | RefreshEffect::WakeNow => {}
    }
    if folders::reopen_expanded(host) {
        tx.instant();
        changed = true;
    }
    changed
}

/// Ends the wait of the sessions whose folder the server has listed since (Desktop's
/// `context.changed` from `waiting` to `ready`, `machine.ts:196-216`). The routed session's
/// changes are asked for at once; another session's are asked for when it next shows them, so it
/// can't take the one request in flight from the page on screen.
fn ask_known(host: &mut dyn ReviewHost) {
    let known: Vec<String> = host
        .review()
        .waiting
        .iter()
        .filter(|sid| host.session_directory(sid).is_some_and(|d| !d.is_empty()))
        .cloned()
        .collect();
    let mut cleared_fetch = false;
    for sid in known {
        if host.active_session_id() == Some(sid.as_str()) {
            if host.review_surface_visible() { ensure_session(host, &sid); } else { ensure_session_summary(host, &sid); }
        } else {
            // Read again, with its saved source, when a page next shows it.
            let review = host.review_mut();
            cleared_fetch |= review.file_fetch_session.as_deref() == Some(sid.as_str());
            review.remove_session(&sid);
        }
    }
    if cleared_fetch {
        drain_deferred_file_texts(host);
    }
}

/// Opens the review tab, and the side region with it (Desktop's `show`): added to the strip
/// when it isn't there, selected, focused, and its changes read.
pub fn show(host: &mut dyn ReviewHost, sid: &str, tx: &mut Tx) {
    host.show_review_tab(sid, true, tx);
    ensure_session(host, sid);
}

/// Records an incoming server event that may invalidate session diffs and schedules a debounced
/// refresh when a Review diff surface is visible, or an immediate lightweight summary refresh on
/// step/execution/revert events while the side pane or a Review surface is shown.
pub fn note_event(host: &mut dyn ReviewHost, ty: &str, data: &Value) -> bool {
    if !matches!(ty, "filesystem.changed" | "session.execution.succeeded" | "session.step.ended" | "session.revert.committed") {
        return false;
    }
    if !host.route_matches_server() {
        invalidate_server(host);
        return false;
    }
    if host.is_live() && !event_matches_active(host, data) {
        return false;
    }
    let fs_live = ty == "filesystem.changed" && host.is_live();
    let visible = if fs_live { host.review_surface_visible() } else { host.review_shown() };
    if !visible {
        if needs_revision_bump(host.review_untracked()) {
            host.review_mut().revision += 1;
        }
        return false;
    }
    let review = host.review_mut();
    review.revision += 1;
    if fs_live {
        review.refresh.step(RefreshEvent::Debounced(Instant::now()));
        false
    } else {
        review.refresh.step(RefreshEvent::Immediate) == RefreshEffect::WakeNow
    }
}

/// Marks sessions (and any matching in-flight diff read) bound to the currently checked-out
/// non-routed server stale without bumping the shared [`ReviewPane::revision`], so live sessions
/// on other servers stay valid.
fn invalidate_server(host: &mut dyn ReviewHost) {
    let Some(base) = host.live_server().map(|s| s.base.as_str()).filter(|b| !b.is_empty()) else {
        return;
    };
    let r = host.review_untracked();
    let rev = r.revision;
    let on_server = |sr: &SessionReview| sr.server_base == base;
    let stale_asked = r.asked.as_ref().is_some_and(|(sid, _, asked_rev, _)| {
        *asked_rev >= rev && r.sessions.get(sid.as_str()).is_some_and(on_server)
    });
    let stale_sessions = r.sessions.values().any(|sr| {
        on_server(sr) && sr.load.loaded_revision().is_some_and(|(_, lr)| lr >= rev)
    });
    if !stale_asked && !stale_sessions {
        return;
    }
    let base = base.to_owned();
    let review = host.review_mut();
    let rev = review.revision;
    if stale_asked {
        review.clear_asked();
    }
    if stale_sessions {
        for sr in review.sessions.values_mut() {
            if sr.server_base == base
                && let Load::Ready { revision, .. }
                | Load::NoVcs { revision, .. }
                | Load::Failed { revision, .. } = &mut sr.load
                && *revision >= rev
            {
                *revision = 0;
                sr.file_text_failures.clear_failures();
            }
        }
    }
}

fn needs_revision_bump(r: &ReviewPane) -> bool {
    let rev = r.revision;
    r.asked.as_ref().is_some_and(|(_, _, asked_rev, _)| *asked_rev >= rev)
        || r.sessions.values().any(|sr| sr.load.loaded_revision().is_some_and(|(_, lr)| lr >= rev))
}

fn event_matches_active(host: &dyn ReviewHost, data: &Value) -> bool {
    let Some(active_sid) = host.active_session_id() else { return false };
    fn non_empty(v: &Value) -> Option<&str> { v.as_str().filter(|s| !s.is_empty()) }
    let event_sid = non_empty(&data["sessionID"]);
    if event_sid == Some(active_sid) {
        return true;
    }
    let Some(cur_dir) = host.session_directory(active_sid).filter(|d| !d.is_empty()) else { return event_sid.is_none() };
    let event_dir = non_empty(&data["eventLocation"]["directory"])
        .or_else(|| non_empty(&data["directory"]))
        .or_else(|| event_sid.and_then(|sid| host.session_directory(sid)).filter(|d| !d.is_empty()));
    event_dir.is_none_or(|ed| {
        related_directory(ed, cur_dir)
            || host
                .session_project_root(active_sid)
                .is_some_and(|root| !root.is_empty() && related_directory(ed, &root))
    })
}

/// Sets the user's preferred diff layout style (`DiffMode::Unified` or `DiffMode::Split`)
/// across every session, applying each session's [`SessionReview::effective_diff_mode`].
pub fn set_diff_mode(host: &mut dyn ReviewHost, mode: DiffMode) {
    if host.review().diff_mode == mode {
        return;
    }
    host.review_mut().diff_mode = mode;
    stamp_all_sessions(host, |sr| {
        let effective = sr.effective_diff_mode(mode);
        sr.diffs.set_mode(effective);
    });
}

/// Records the rendered review diff pane width (in logical points) for session `sid` and switches
/// only that session's diff between [`DiffMode::Unified`] (`< 680 pt`) and the user's saved
/// [`ReviewPane::diff_mode`] (`>= 682 pt`) without mutating `ReviewPane::diff_mode` or
/// interfering with other sessions' panes. While `flight_active` is `true`, holds the current
/// [`DiffWidthMode`] and stashes `width` in [`SessionReview::deferred_pane_width`] (without
/// dirtying `ReviewPane`) so it resolves cleanly once settled. Returns `true` when rendered diffs
/// changed mode and need a redraw.
pub fn set_pane_width(
    host: &mut dyn ReviewHost,
    sid: &str,
    width: f32,
    flight_active: bool,
) -> bool {
    let live_base = host.live_server().map(|s| s.base.as_str());
    let review = host.review();
    let Some(sr) = review.session_for(sid, live_base) else {
        return false;
    };
    if flight_active && width.is_finite() && width > 0.0 {
        sr.deferred_pane_width.set(Some(width));
    } else if !flight_active {
        sr.deferred_pane_width.set(None);
    }
    let mut next_width = sr.diff_width;
    if next_width.step(DiffWidthEvent::Measured { width, flight_active })
        == DiffWidthEffect::Unchanged
    {
        return false;
    }
    let preferred = review.diff_mode;
    let prev_effective = sr.effective_diff_mode(preferred);
    let next_effective = next_width.effective(preferred);
    let live_base = live_base.map(str::to_owned);
    let Some(sr_mut) = host.review_mut().session_for_mut(sid, live_base.as_deref()) else {
        return false;
    };
    sr_mut.diff_width = next_width;
    if prev_effective == next_effective {
        return false;
    }
    sr_mut.diffs.set_mode(next_effective);
    sr_mut.stamp += 1;
    true
}

/// Pre-seeds session `sid`'s [`DiffWidthMode`] from an estimated settled panel width when no
/// deferred measured layout width is pending and the estimate changed since the last seed or
/// authoritative measurement (never clobbering a pending or conflicting real measurement).
pub fn seed_pane_width(host: &mut dyn ReviewHost, sid: &str, width: f32) -> bool {
    if !width.is_finite() || width <= 0.0 {
        return false;
    }
    let Some(sr) = host.review().session_for(sid, host.live_server().map(|s| s.base.as_str())) else {
        return false;
    };
    if sr.deferred_pane_width.get().is_some() {
        return false;
    }
    let bits = Some(width.to_bits());
    if sr.seeded_pane_width.get() == bits {
        return false;
    }
    sr.seeded_pane_width.set(bits);
    set_pane_width(host, sid, width, false)
}

/// Flushes any [`SessionReview::deferred_pane_width`] measurements recorded during an active
/// horizontal layout flight or divider drag once settled. Returns `true` when any session's
/// rendered diff changed mode and needs a redraw.
pub fn flush_deferred_pane_widths(host: &mut dyn ReviewHost) -> bool {
    let expected = host.live_server().map_or("", |s| s.base.as_str());
    let pending: Vec<(String, f32)> = host
        .review()
        .sessions
        .iter()
        .filter(|(_, sr)| sr.server_base == expected)
        .filter_map(|(sid, sr)| sr.deferred_pane_width.take().map(|w| (sid.clone(), w)))
        .collect();
    let mut changed = false;
    for (sid, width) in pending {
        changed |= set_pane_width(host, &sid, width, false);
    }
    changed
}

/// Steps the unchanged-context expand mode across every session, requesting full file text when
/// unfolding if needed.
pub fn set_expand_mode(host: &mut dyn ReviewHost, mode: ExpandMode) {
    if host.review().expand_mode == mode {
        return;
    }
    host.review_mut().expand_mode = mode;
    let clear_failures = mode == ExpandMode::Expand;
    stamp_all_sessions(host, |sr| {
        sr.diffs.set_expand_mode(mode);
        sr.narrow.set_expand_mode(mode);
        if clear_failures {
            sr.file_text_failures.clear();
        } else {
            sr.file_text_failures.clear_deferred();
        }
    });
    if mode == ExpandMode::Expand
        && let Some(sid) = host.active_session_id().map(str::to_owned)
    {
        request_missing_file_texts(host, &sid);
    }
}

fn spawn_file_text_fetch(
    host: &mut dyn ReviewHost,
    srv: Server,
    sid: String,
    directory: String,
    path: String,
) {
    let server_base = srv.base.clone();
    let dir_key = crate::dir_key(&directory);
    let review = host.review_mut();
    review.file_fetch_session = Some(sid.clone());
    review.file_fetch.request(
        (sid, server_base, dir_key, directory, path),
        move |(session_id, server_base, dir_key, dir, path)| async move {
            let content = fetch_live_file_text(&srv, &dir, &path).await;
            FetchedFileText { session_id, server_base, dir_key, path, content }
        },
    );
}

/// Re-hydrates a reclaimed, summary-only, or stale-revision session (when no full diff fetch is
/// in flight and not waiting on server listing) once Review, narrow Changes, or a mounted
/// `ui.diffView` is visible for `sid`.
pub fn rehydrate_if_reclaimed(host: &mut dyn ReviewHost, sid: &str, tx: &mut Tx) -> bool {
    let needs = {
        let r = host.review();
        let full_in_flight = r.diff_fetch.is_pending()
            && r.asked.as_ref().is_some_and(|(_, _, _, scope)| *scope == ReviewFetchScope::Full);
        let idle_refresh = matches!(r.refresh, Refresh::Idle);
        let rev = r.revision;
        !full_in_flight
            && !r.waiting.contains(sid)
            && r.sessions.get(sid).is_some_and(|sr| {
                sr.needs_full_hydration()
                    || (idle_refresh && !sr.satisfies_read(sr.mode, rev, ReviewFetchScope::Full))
            })
    };
    if !needs || (host.is_live() && host.session_directory(sid).is_none_or(str::is_empty)) {
        return false;
    }
    ensure_session(host, sid);
    tx.instant();
    true
}

fn missing_file_range(sr: &SessionReview) -> std::ops::Range<usize> {
    let len = sr.diffs.files().len();
    sr.diffs.only().map_or(0..len, |f| f..f.saturating_add(1).min(len))
}

fn needs_file_text(sr: &SessionReview, f: usize) -> bool {
    let fd = &sr.diffs.files()[f];
    !sr.diffs.can_expand(f)
        && fd.status != FileStatus::Deleted
        && !fd.binary
        && !fd.hunks.is_empty()
        && (0..=fd.hunks.len()).any(|g| {
            let hidden = sr.diffs.hidden(f, g);
            hidden.is_some_and(|n| n > 0) || (hidden.is_none() && fd.status != FileStatus::Added)
        })
}

fn count_missing_file_texts(sr: &SessionReview) -> usize {
    missing_file_range(sr).filter(|&f| needs_file_text(sr, f)).count()
}

fn matches_server(sr: &SessionReview, server_base: &str) -> bool {
    sr.server_base.is_empty() || sr.server_base == server_base
}

fn next_unblocked_file(sr: &SessionReview) -> Option<&str> {
    if sr.file_text_failures.is_budget_exhausted() {
        return None;
    }
    let files = sr.diffs.files();
    missing_file_range(sr)
        .find(|&f| needs_file_text(sr, f) && !sr.file_text_failures.is_blocked(f))
        .map(|f| files[f].path())
}

fn first_missing_file_text<'a>(sr: &'a SessionReview, server_base: &str) -> Option<&'a str> {
    (sr.diffs.expand_mode() == ExpandMode::Expand && matches_server(sr, server_base))
        .then(|| next_unblocked_file(sr))
        .flatten()
}

fn has_deferred_file_texts(review: &ReviewPane) -> bool {
    review.sessions.values().any(|sr| sr.file_text_failures.is_deferred())
}

fn request_next_deferred_file_text(
    host: &mut dyn ReviewHost,
    skip_a: Option<&str>,
    skip_b: Option<&str>,
) {
    if !has_deferred_file_texts(host.review()) {
        return;
    }
    let Some(srv) = host.live_server() else {
        for sr in host.review_mut().sessions.values_mut() {
            sr.file_text_failures.clear_deferred();
        }
        return;
    };
    if host.review().file_fetch.is_busy() {
        return;
    }
    let srv = srv.clone();
    if let Some((sid, dir, path)) = take_next_deferred_file_text(host, &srv.base, skip_a, skip_b) {
        spawn_file_text_fetch(host, srv, sid, dir, path);
    }
}

fn drain_deferred_file_texts(host: &mut dyn ReviewHost) {
    drain_idle_file_text_fetches(host, None, false);
}

fn drain_idle_file_text_fetches(
    host: &mut dyn ReviewHost,
    drained_file_sid: Option<&str>,
    drained_file_checked: bool,
) {
    let review = host.review();
    if (drained_file_sid.is_none() && !has_deferred_file_texts(review))
        || review.file_fetch.is_busy()
    {
        return;
    }
    let skip_drained = drained_file_sid.filter(|_| drained_file_checked);
    let check_visible = drained_file_sid.is_some() && host.review_surface_visible();
    let active = host
        .active_session_id()
        .filter(|&id| {
            skip_drained != Some(id)
                && (check_visible
                    || review
                        .sessions
                        .get(id)
                        .is_some_and(|sr| sr.file_text_failures.is_deferred()))
        })
        .map(str::to_owned);
    if let Some(active) = active.as_deref() {
        request_missing_file_texts(host, active);
    }
    if !host.review().file_fetch.is_busy() {
        request_next_deferred_file_text(host, skip_drained, active.as_deref());
    }
}

/// When `ExpandMode::Expand` is active on `session_id` and a shown file lacks whole-file text,
/// fetches it from the matching live server (skipping files that already failed in this view) or
/// defers `session_id` until another session's in-flight file fetch drains.
pub fn request_missing_file_texts(host: &mut dyn ReviewHost, session_id: &str) {
    let Some(srv) = host.live_server() else { return };
    let review = host.review();
    let Some(sr) = review.sessions.get(session_id) else { return };
    let was_deferred = sr.file_text_failures.is_deferred();
    let missing = host
        .session_directory(session_id)
        .filter(|d| !d.is_empty())
        .and_then(|dir| first_missing_file_text(sr, &srv.base).map(|path| (dir, path)));
    let Some((dir, path)) = missing else {
        if was_deferred && let Some(sr) = host.review_mut().sessions.get_mut(session_id) {
            sr.file_text_failures.clear_deferred();
        }
        return;
    };
    if review.file_fetch.is_busy() && review.file_fetch_session.as_deref() != Some(session_id) {
        if !was_deferred && let Some(sr) = host.review_mut().sessions.get_mut(session_id) {
            sr.defer_file_text();
        }
        return;
    }
    let (srv, dir, path) = (srv.clone(), dir.to_owned(), path.to_owned());
    if was_deferred && let Some(sr) = host.review_mut().sessions.get_mut(session_id) {
        sr.file_text_failures.clear_deferred();
    }
    spawn_file_text_fetch(host, srv, session_id.to_owned(), dir, path);
}

/// Loads the whole text of file `f` of the active session's review, which a fold waits on
/// (`FoldEffect::FetchText`); without a matching server and session directory to ask, the fold
/// gives up at once.
pub fn request_file_text(host: &mut dyn ReviewHost, f: usize) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    let Some((path, target)) = host.review().sessions.get(&sid).and_then(|sr| {
        let path = sr.diffs.files().get(f)?.path().to_owned();
        let target = host
            .live_server()
            .filter(|srv| matches_server(sr, &srv.base))
            .and_then(|srv| {
                host.session_directory(&sid)
                    .filter(|d| !d.is_empty())
                    .map(|dir| (srv.clone(), dir.to_owned()))
            });
        Some((path, target))
    }) else {
        return;
    };
    let Some((srv, dir)) = target else {
        if let Some(sr) = host.review_mut().sessions.get_mut(&sid) {
            sr.diffs.text_failed(&path);
            if let Some(nd) = sr.narrow.diff_mut(&path) {
                nd.text_failed(&path);
            }
        }
        return;
    };
    let prev_to_defer = {
        let review = host.review();
        review
            .file_fetch_session
            .as_deref()
            .filter(|&id| {
                review.file_fetch.is_busy()
                    && id != sid.as_str()
                    && review.sessions.get(id).is_some_and(|sr| {
                        sr.diffs.expand_mode() == ExpandMode::Expand && matches_server(sr, &srv.base)
                    })
                    && host.session_directory(id).is_some_and(|d| !d.is_empty())
            })
            .map(str::to_owned)
    };
    {
        let review = host.review_mut();
        if let Some(prev_id) = prev_to_defer
            && let Some(sr) = review.sessions.get_mut(&prev_id)
        {
            sr.defer_file_text();
        }
        if let Some(sr) = review.sessions.get_mut(&sid) {
            sr.file_text_failures.clear_file(f);
        }
    }
    spawn_file_text_fetch(host, srv, sid, dir, path);
}

/// Opens the review of `sid` (the MCP `open_diff` tool, a tool step's change), in `mode` and
/// `view` when given, at `path` near `line`, preserving existing composer/side focus.
pub fn open_for_session(
    host: &mut dyn ReviewHost,
    sid: &str,
    mode: Option<ChangeMode>,
    view: Option<DiffMode>,
    path: Option<&str>,
    line: Option<u32>,
    tx: &mut Tx,
) {
    if let Some(v) = view {
        set_diff_mode(host, v);
    }
    host.show_review_tab(sid, false, tx);
    if let Some(m) = mode {
        set_session_mode_with_scope(host, sid, m, ReviewFetchScope::Full);
    } else {
        refresh_on_open(host, sid);
    }
    let Some(p) = path else { return };
    let anchor = line.map(|n| Anchor { side: Side::New, text: String::new(), near: Some(n.max(1)) });
    let rev = host.review().revision;
    let defer = host.review_mut().sessions.get_mut(sid).is_some_and(|sr| sr.defer_focus(p, anchor.as_ref(), Some(rev)));
    if !defer {
        focus_change(host, sid, p, anchor.as_ref(), tx);
    }
}

/// Applies `host.wrap_lines()` to every open narrow diff, mutating `review_mut()` only when one differs.
pub fn sync_narrow_wrap(host: &mut dyn ReviewHost) {
    let wrap = host.wrap_lines();
    if host.review().sessions.values().any(|sr| sr.narrow.wraps_otherwise(wrap)) {
        host.review_mut().sessions.values_mut().for_each(|sr| sr.narrow.set_wrap(wrap));
    }
}

fn stamp_all_sessions(host: &mut dyn ReviewHost, mut f: impl FnMut(&mut SessionReview)) {
    for sr in host.review_mut().sessions.values_mut() {
        f(sr);
        sr.stamp += 1;
    }
}

fn related_directory(a: &str, b: &str) -> bool {
    opencode_kit::path::contains(a, b) || opencode_kit::path::contains(b, a)
}

impl ReviewPane {
    /// Approximate heap bytes retained by open session diffs, change trees, file metadata, narrow
    /// diffs, untracked folder maps, cached review snapshots, and VCS metadata (deduplicating
    /// shared `Rc`/`Arc` allocations via `seen`).
    pub fn estimated_bytes(&self) -> usize {
        let mut seen = std::collections::HashSet::new();
        let sessions_base = self.sessions.capacity().saturating_mul(
            std::mem::size_of::<String>() + std::mem::size_of::<SessionReview>() + 1,
        );
        let sessions = self.sessions.iter().fold(sessions_base, |a, (sid, sr)| {
            a.saturating_add(crate::reclaim::session_extra_bytes(sid.capacity(), sr, &mut seen))
        });
        let cache_base = self.cache.capacity().saturating_mul(
            std::mem::size_of::<ReviewCacheKey>() + std::mem::size_of::<CachedReview>() + 1,
        );
        let cache = self.cache.iter().fold(cache_base, |a, (k, c)| {
            a.saturating_add(crate::reclaim::cache_entry_bytes(k, c, &mut seen))
        });
        sessions
            .saturating_add(cache)
            .saturating_add(crate::reclaim::vcs_cache_bytes(&self.vcs_cache))
    }
}
