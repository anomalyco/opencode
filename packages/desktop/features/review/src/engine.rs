//! Non-generic changes engine entrypoints operating over `&mut dyn ReviewHost`: polling in-flight
//! diff/file fetches, debounced event invalidation, mode/style/expand switches, and job execution.

use std::collections::HashMap;
use std::sync::Arc;

use opencode_code_view::data::review::{
    FetchedDiffs, FetchedVcs, ReviewFetchScope, ReviewFetchSpec, collapsed_folders, fetch_live_diff_only,
    fetch_live_file_text, fetch_live_summary_only, fetch_live_vcs, load_fixture_diffs,
};
use opencode_code_view::ExpandMode;
use opencode_kit::client::Server;
use opencode_kit::wire_error::WireKind;
use rune::Tx;
use rune::time::Instant;
use rune_kit::diff::{DiffMode, FileStatus, Side};
use serde_json::Value;

use crate::focus::{Anchor, focus_change};
use crate::folders::{self, expand_folder};
use crate::{
    CachedReview, CachedVcs, ChangeMode, Load, Refresh, RefreshEffect, RefreshEvent, ReviewCacheKey,
    ReviewHost, ReviewJob, ReviewPane, ReviewReply, SessionReview, dir_key,
};

/// Executes a [`ReviewJob`] off the UI thread against the live [`Server`].
pub fn execute_job(server: &Server, job: ReviewJob) -> ReviewReply {
    match job {
        ReviewJob::ReadFolder { session_id, path, mode, generation, url } => {
            // Matches `REVIEW_DIFF_TIMEOUT_MS = 30_000` (`packages/gui-plugins/src/review/model.ts`).
            let result = server.get_within(&url, std::time::Duration::from_secs(30)).map_err(|e| e.to_string());
            ReviewReply::FolderLoaded { session_id, path, mode, generation, result }
        }
    }
}

/// Applies a completed [`ReviewReply`] back onto `host` on the UI thread.
pub fn apply_reply(host: &mut dyn ReviewHost, reply: ReviewReply, tx: &mut Tx) {
    match reply {
        ReviewReply::FolderLoaded { session_id, path, mode, generation, result } => {
            folders::apply_loaded(host, &session_id, &path, mode, generation, result, tx);
        }
    }
}

/// Lands the reads in flight; reads again after file events while the changes show.
pub fn poll(host: &mut dyn ReviewHost, tx: &mut Tx) -> bool {
    let mut changed = if opencode_code_view::any_pending_docs() { crate::mobile::poll_syntax(host, tx) } else { false };
    if let Some((server_base, dkey, vcs)) = host.review().vcs_fetch.take()
        && apply_fetched_vcs(host, server_base, dkey, vcs)
    {
        tx.instant();
        changed = true;
    }
    if let Some(fetched) = host.review().diff_fetch.take() {
        let sid = fetched.session_id.clone();
        let (did_change, focus) = apply_fetched_diffs(host, fetched);
        if did_change || focus.is_some() {
            tx.instant();
            changed = true;
        }
        if let Some((path, anchor)) = focus {
            focus_change(host, &sid, &path, anchor.as_ref(), tx);
        }
    }
    if let Some((session_id, path, content)) = host.review().file_fetch.take() {
        let review = host.review_mut();
        if review.file_fetch_session.as_deref() == Some(session_id.as_str()) { review.file_fetch_session = None; }
        let updated = review.sessions.get_mut(&session_id).is_some_and(|sr| {
            tx.instant();
            // The ranges waiting on this file's text open as asked, or fold again without it.
            match content {
                Some(text) => { sr.diffs.attach_file_text(&path, &text); }
                None => sr.diffs.text_failed(&path),
            }
            sr.stamp += 1;
            true
        });
        if updated {
            host.on_review_changed(&session_id);
            changed = true;
        }
    }
    if !host.review().waiting.is_empty() {
        ask_known(host);
    }
    let now = Instant::now();
    let effect = match host.review().refresh {
        Refresh::Idle => {
            host.review().wake_due.set(None);
            RefreshEffect::None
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
    for sid in known {
        if host.active_session_id() == Some(sid.as_str()) {
            if host.review_surface_visible() { ensure_session(host, &sid); } else { ensure_session_summary(host, &sid); }
        } else {
            // Read again, with its saved source, when a page next shows it.
            let review = host.review_mut();
            review.waiting.remove(&sid);
            if let Some(old) = review.sessions.remove(&sid) { old.drop_heavy_off_ui(); }
        }
    }
}

/// Opens the review tab, and the side region with it (Desktop's `show`): added to the strip
/// when it isn't there, selected, focused, and its changes read.
pub fn show(host: &mut dyn ReviewHost, sid: &str, tx: &mut Tx) {
    host.show_review_tab(sid, true, tx);
    ensure_session(host, sid);
}

/// Records an incoming server event that may invalidate session diffs and schedules a debounced
/// or immediate refresh when the changes surface is visible.
pub fn note_event(host: &mut dyn ReviewHost, ty: &str, data: &Value) -> bool {
    if !matches!(ty, "filesystem.changed" | "session.execution.succeeded" | "session.step.ended" | "session.revert.committed") {
        return false;
    }
    host.review_mut().revision += 1;
    if !host.review_shown() || (host.is_live() && !event_matches_active(host, data)) {
        return false;
    }
    if ty == "filesystem.changed" && host.is_live() {
        host.review_mut().refresh.step(RefreshEvent::Debounced(Instant::now()));
        return false;
    }
    host.review_mut().refresh.step(RefreshEvent::Immediate) == RefreshEffect::WakeNow
}

fn event_matches_active(host: &dyn ReviewHost, data: &Value) -> bool {
    let Some(active_sid) = host.active_session_id() else { return false };
    fn non_empty(v: &Value) -> Option<&str> { v.as_str().filter(|s| !s.is_empty()) }
    let event_sid = non_empty(&data["sessionID"]);
    if event_sid == Some(active_sid) {
        return true;
    }
    let Some(cur_dir) = host.session_directory(active_sid).filter(|d| !d.is_empty()) else { return true };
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

/// Prefetches `/api/vcs` for `directory` without blocking diff loads, matching Desktop's
/// `location.vcs.sync({ directory })` (`packages/app/src/session/timeline/message-timeline.tsx:194`,
/// `packages/client/src/solid/data.ts:1596`).
pub fn prefetch_vcs(host: &mut dyn ReviewHost, directory: &str) {
    if directory.is_empty() {
        return;
    }
    let Some(srv) = host.live_server().cloned() else { return };
    let key = (srv.base.clone(), dir_key(directory));
    if host.review().vcs_cache.contains_key(&key) || host.review().vcs_asked.as_ref() == Some(&key) {
        return;
    }
    let dir = directory.to_owned();
    let review = host.review_mut();
    review.vcs_asked = Some(key.clone());
    review.vcs_fetch.request((key, dir), move |((base, dkey), dir)| (base, dkey, fetch_live_vcs(&srv, &dir)));
}

/// Invalidates cached VCS metadata for `directory` when `vcs.branch.updated` arrives and refreshes
/// any shown review in that directory.
pub fn note_branch_updated(host: &mut dyn ReviewHost, directory: &str, branch: Option<String>) {
    let Some(srv) = host.live_server() else { return };
    let base = srv.base.clone();
    let dkey = dir_key(directory);
    {
        let review = host.review_mut();
        review.vcs_cache.remove(&(base.clone(), dkey.clone()));
        clear_vcs_asked(review, &base, &dkey);
        review.revision += 1;
    }
    update_dir_sessions(host, &dkey, |sr| {
        if sr.branch_current == branch {
            return false;
        }
        sr.branch_current.clone_from(&branch);
        true
    });
    if host.review_shown() {
        prefetch_vcs(host, directory);
        host.review_mut().refresh.step(RefreshEvent::Immediate);
    }
}

/// Refreshes `sid` when the Review panel opens or reopens: already-loaded diffs stay painted
/// immediately while a background refresh runs (`packages/gui-plugins/src/review/model.ts:427-443`,
/// `machine.ts:116-117, 228`).
pub fn refresh_on_open(host: &mut dyn ReviewHost, sid: &str) {
    let rev = host.review().revision;
    if host.review().sessions.get(sid).is_some_and(|sr| sr.satisfies_read(sr.mode, rev, ReviewFetchScope::Full)) {
        host.review_mut().revision += 1;
    }
    ensure_session(host, sid);
}

/// Ensures session `session_id`'s full diffs are loaded for its current mode and revision.
pub fn ensure_session(host: &mut dyn ReviewHost, session_id: &str) {
    ensure_session_with_scope(host, session_id, ReviewFetchScope::Full);
}

/// Ensures lightweight summary metadata (`meta`, `listed`, `tree`, `folders`, `count`) is loaded
/// for `session_id` without decoding patches or allocating `FileDiff`/`DiffDocState`.
pub fn ensure_session_summary(host: &mut dyn ReviewHost, session_id: &str) {
    ensure_session_with_scope(host, session_id, ReviewFetchScope::SummaryOnly);
}

fn ensure_session_with_scope(host: &mut dyn ReviewHost, session_id: &str, scope: ReviewFetchScope) {
    let directory = host.session_directory(session_id).unwrap_or_default().to_owned();
    let wrap = host.wrap_lines();
    let live_server = host.live_server().cloned();
    // Desktop's `waiting` (`packages/gui-plugins/src/review/machine.ts:22-28, 50, 92`): a session
    // the server hasn't listed yet has no folder to ask about; `poll` asks once listed.
    if live_server.is_some() && directory.is_empty() {
        let review = host.review_mut();
        review.refresh.step(RefreshEvent::Clear);
        review.sessions.entry(session_id.to_owned()).or_default();
        review.waiting.insert(session_id.to_owned());
        return;
    }
    if host.review_mut().waiting.remove(session_id)
        && let Some(mode) = host.saved_mode(session_id)
        && host.review().sessions.get(session_id).is_some_and(|sr| sr.mode != mode)
    {
        return set_session_mode(host, session_id, mode);
    }
    let active = host.active_session_id().map(str::to_owned);
    let (diff_mode, expand_mode, rev, mode, already_loaded, hydrated) = {
        let review = host.review_mut();
        let ReviewPane { sessions, cache, vcs_cache, refresh, waiting, diff_mode, expand_mode, revision, session_seq, .. } = review;
        refresh.step(RefreshEvent::Clear);
        waiting.remove(session_id);
        let (diff_mode, expand_mode, rev) = (*diff_mode, *expand_mode, *revision);
        let sr = touch_session(sessions, session_seq, session_id);
        let mode = sr.mode;
        let already_loaded = sr.satisfies_read(mode, rev, scope);
        let mut hydrated = false;
        if already_loaded {
            if scope == ReviewFetchScope::Full {
                sr.diffs.set_mode(diff_mode);
                sr.diffs.set_expand_mode(expand_mode);
            }
        } else if (scope == ReviewFetchScope::Full && !sr.payloads.is_full()) || !sr.load.ready() {
            let server_base = live_server.as_ref().map_or("", |s| s.base.as_str());
            let vcs_cached = cached_vcs(vcs_cache, server_base, &directory);
            if let Some(cached) = cached_review(cache, server_base, &directory, session_id, mode) {
                match scope {
                    ReviewFetchScope::Full => sr.hydrate_from_cache(cached, vcs_cached, diff_mode, expand_mode, wrap),
                    ReviewFetchScope::SummaryOnly => sr.hydrate_summary_from_cache(cached, vcs_cached),
                }
                hydrated = true;
            } else if let Some(vcs) = vcs_cached
                && (sr.branch_current != vcs.branch_current || sr.branch_default != vcs.branch_default)
            {
                sr.branch_current.clone_from(&vcs.branch_current);
                sr.branch_default.clone_from(&vcs.branch_default);
                sr.stamp += 1;
                hydrated = true;
            }
        }
        review.evict_inactive_sessions(session_id, active.as_deref());
        (diff_mode, expand_mode, rev, mode, already_loaded, hydrated)
    };
    if hydrated { host.on_review_changed(session_id); }
    if already_loaded { return; }

    let Some(srv) = live_server else {
        let empty = Value::Null;
        let fixture = host.fixture_root().unwrap_or(&empty);
        let (files, meta, listed, cur_b, def_b, texts) = load_fixture_diffs(fixture, session_id, mode);
        {
            let sr = host.review_mut().sessions.entry(session_id.to_owned()).or_default();
            sr.branch_current = cur_b;
            sr.branch_default = def_b;
            sr.root_count = meta.len();
            let meta: Vec<Arc<_>> = meta.into_iter().map(Arc::new).collect();
            sr.land(files, meta, listed, diff_mode, expand_mode, wrap);
            for (path, text) in texts { sr.diffs.attach_file_text(&path, &text); }
            let _ = sr.load.landed(mode, rev, false);
        }
        host.on_review_changed(session_id);
        return;
    };

    // Fetch `/api/vcs` concurrently on its own channel so `/api/vcs/diff` never waits on it.
    prefetch_vcs(host, &directory);
    if host.review().asked_covers(session_id, mode, rev, scope) { return; }
    let spec = {
        let review = host.review_mut();
        review.asked = Some((session_id.to_owned(), mode, rev, scope));
        let (collapsed, active_path, find_query, narrow_open) = review
            .sessions
            .get(session_id)
            .map(|sr| match scope {
                ReviewFetchScope::SummaryOnly => (collapsed_folders(&sr.tree), sr.active_path.clone(), None, Vec::new()),
                ReviewFetchScope::Full => (collapsed_folders(&sr.tree), sr.active_path.clone(), sr.diffs.find_query(), sr.narrow.open_paths()),
            })
            .unwrap_or_default();
        ReviewFetchSpec {
            session_id: session_id.to_owned(), directory, mode, revision: rev, diff_mode,
            expand_mode, collapsed, active_path, find_query, narrow_open,
        }
    };
    host.trace_review_asked(session_id, rev);
    host.review_mut().diff_fetch.request(spec, move |spec| match scope {
        ReviewFetchScope::SummaryOnly => fetch_live_summary_only(&srv, spec),
        ReviewFetchScope::Full => fetch_live_diff_only(&srv, spec),
    });
}

/// Forces a fresh read for session `session_id` (e.g. pressing Retry).
pub fn refresh(host: &mut dyn ReviewHost, session_id: &str) {
    host.review_mut().revision += 1;
    ensure_session(host, session_id);
}

/// Applies a completed `/api/vcs` read progressively: updates branch options immediately even
/// while diffs are still loading, and reconciles `NoVcs` on empty diff lists.
fn apply_fetched_vcs(host: &mut dyn ReviewHost, server_base: String, dkey: String, fetched: Option<FetchedVcs>) -> bool {
    clear_vcs_asked(host.review_mut(), &server_base, &dkey);
    let Some(vcs) = fetched else { return false };
    let cached = CachedVcs { branch_current: vcs.branch_current, branch_default: vcs.branch_default, lacks_provider: vcs.lacks_provider };
    {
        let review = host.review_mut();
        let vcs_key = (server_base.clone(), dkey.clone());
        if review.vcs_cache.len() >= crate::VCS_CACHE_CAP
            && !review.vcs_cache.contains_key(&vcs_key)
            && let Some(evict) = review.vcs_cache.keys().next().cloned()
        {
            review.vcs_cache.remove(&evict);
        }
        review.vcs_cache.insert(vcs_key, cached.clone());
        for (k, entry) in &mut review.cache {
            if let ReviewCacheKey::Vcs { server_base: b, directory: d, .. } = k
                && b == &server_base
                && d == &dkey
            {
                entry.branch_current.clone_from(&cached.branch_current);
                entry.branch_default.clone_from(&cached.branch_default);
                entry.no_git = cached.lacks_provider && entry.count == 0;
            }
        }
    }
    if host.live_server().is_none_or(|s| s.base != server_base) {
        return false;
    }
    update_dir_sessions(host, &dkey, |sr| {
        let mut dirty = false;
        if sr.branch_current != cached.branch_current || sr.branch_default != cached.branch_default {
            sr.branch_current.clone_from(&cached.branch_current);
            sr.branch_default.clone_from(&cached.branch_default);
            dirty = true;
        }
        let want_no_git = cached.lacks_provider && sr.root_count == 0;
        match sr.load {
            Load::Ready { mode, revision } if want_no_git => {
                sr.load = Load::NoVcs { mode, revision };
                dirty = true;
            }
            Load::NoVcs { mode, revision } if !want_no_git => {
                sr.load = Load::Ready { mode, revision };
                dirty = true;
            }
            _ => {}
        }
        dirty
    })
}

/// Lands a read; returns whether visible review state changed and any deferred focus target.
fn apply_fetched_diffs(host: &mut dyn ReviewHost, fetched: FetchedDiffs) -> (bool, Option<(String, Option<Anchor>)>) {
    let swap = Instant::now();
    let stale_server = !fetched.server_base.is_empty() && host.live_server().is_none_or(|s| s.base != fetched.server_base);
    // Desktop drops the answer of a target it no longer waits for (`machine.ts:137, 212`): a
    // folder's changes aren't the session's once the session is in another folder, or unlisted.
    let other_folder = !stale_server
        && fetched.mode != ChangeMode::Turn
        && host.session_directory(&fetched.session_id).is_none_or(|d| dir_key(d) != dir_key(&fetched.directory));
    if stale_server || other_folder {
        if let Ok(prepared) = fetched.changes {
            opencode_code_view::prepared::drop_off_ui(prepared);
        }
        if other_folder {
            let review = host.review_mut();
            if review.asked.as_ref().is_some_and(|(sid, ..)| *sid == fetched.session_id) {
                review.asked = None;
            }
            review.refresh.step(RefreshEvent::Immediate);
        }
        return (false, None);
    }
    let (diff_mode, expand_mode) = (host.review().diff_mode, host.review().expand_mode);
    let wrap = host.wrap_lines();
    let prepared = match fetched.changes {
        Ok(prepared) => prepared,
        Err(e) => {
            let what = opencode_i18n::t!("rune.review.readFailed").to_owned();
            let offline = matches!(e.kind, WireKind::Unreachable(_) | WireKind::TimedOut);
            let why = host.format_wire_error(&what, &e);
            let changed = {
                let ReviewPane { sessions, session_seq, .. } = host.review_mut();
                let sr = touch_session(sessions, session_seq, &fetched.session_id);
                if sr.mode == fetched.mode {
                    sr.load.failed_with(fetched.mode, fetched.revision, why, offline);
                    sr.stamp += 1;
                    true
                } else {
                    false
                }
            };
            if changed {
                host.on_review_changed(&fetched.session_id);
            }
            return (changed, None);
        }
    };
    let active = host.active_session_id().map(str::to_owned);
    let (changed, reopen, file_count, focus) = {
        let review = host.review_mut();
        let vcs = cached_vcs(&review.vcs_cache, &fetched.server_base, &fetched.directory).cloned();
        let branch_current = fetched.branch_current.or_else(|| vcs.as_ref().and_then(|v| v.branch_current.clone()));
        let branch_default = fetched.branch_default.or_else(|| vcs.as_ref().and_then(|v| v.branch_default.clone()));
        let no_git = fetched.no_git || (vcs.as_ref().is_some_and(|v| v.lacks_provider) && prepared.count == 0);
        let cache_key = (!fetched.server_base.is_empty()).then(|| ReviewCacheKey::for_target(&fetched.server_base, &fetched.directory, &fetched.session_id, fetched.mode));
        // Only skip replacing an unchanged cache entry for per-session `Turn` keys; shared `Vcs`
        // keys always update the shared `Rc` entry so another session's stale diff is never kept.
        let skip_unchanged_cache = matches!(&cache_key, Some(k @ ReviewCacheKey::Turn { .. }) if review.cache.contains_key(k));
        let (applied, file_count) = {
            let ReviewPane { sessions, cache, session_seq, .. } = review;
            let sr = touch_session(sessions, session_seq, &fetched.session_id);
            if sr.mode != fetched.mode {
                opencode_code_view::prepared::drop_off_ui(prepared);
                return (false, None);
            }
            let existing = cache_key.as_ref().and_then(|k| cache.get(k));
            let applied = sr.apply_prepared(prepared, (fetched.mode, fetched.revision, no_git, cache_key.is_some(), skip_unchanged_cache), (branch_current, branch_default), (diff_mode, expand_mode, wrap), existing);
            (applied, sr.meta.len())
        };
        if let Some(key) = cache_key {
            if let Some(entry) = applied.cache { review.store_cache(key, entry); }
            else if !applied.within_budget { if let Some(old) = review.cache.remove(&key) { old.drop_heavy_off_ui(); } }
            else if skip_unchanged_cache && !applied.changed { review.touch_cache(&key); }
        }
        review.evict_inactive_sessions(&fetched.session_id, active.as_deref());
        (applied.changed, applied.reopen, file_count, applied.focus)
    };
    for folder in reopen {
        expand_folder(host, &fetched.session_id, &folder, true);
    }
    host.trace_review_landed(&fetched.session_id, fetched.revision, swap, file_count);
    if changed {
        host.on_review_changed(&fetched.session_id);
    }
    (changed, focus)
}

/// Compares `mode` in the routed session's review.
pub fn set_mode(host: &mut dyn ReviewHost, mode: ChangeMode) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    set_session_mode(host, &sid, mode);
}

/// Switches session `sid`'s change source (`git`, `branch`, or `turn`) and ensures its diffs load.
pub fn set_session_mode(host: &mut dyn ReviewHost, sid: &str, mode: ChangeMode) {
    let scope = if host.review_surface_visible() { ReviewFetchScope::Full } else { ReviewFetchScope::SummaryOnly };
    set_session_mode_with_scope(host, sid, mode, scope);
}

fn set_session_mode_with_scope(host: &mut dyn ReviewHost, sid: &str, mode: ChangeMode, scope: ReviewFetchScope) {
    let directory = host.session_directory(sid).unwrap_or_default().to_owned();
    let server_base = host.live_server().map(|s| s.base.clone()).unwrap_or_default();
    let wrap = host.wrap_lines();
    let changed = {
        let ReviewPane { sessions, cache, vcs_cache, asked, diff_mode, expand_mode, .. } = host.review_mut();
        let (diff_mode, expand_mode) = (*diff_mode, *expand_mode);
        let sr = sessions.entry(sid.to_owned()).or_default();
        if sr.mode != mode {
            sr.mode = mode;
            if let Some(cached) = cached_review(cache, &server_base, &directory, sid, mode) {
                let vcs = cached_vcs(vcs_cache, &server_base, &directory);
                match scope {
                    ReviewFetchScope::Full => sr.hydrate_from_cache(cached, vcs, diff_mode, expand_mode, wrap),
                    ReviewFetchScope::SummaryOnly => sr.hydrate_summary_from_cache(cached, vcs),
                }
            } else {
                sr.clear_for_mode_switch();
            }
            *asked = None;
            true
        } else {
            false
        }
    };
    if changed { host.on_review_changed(sid); }
    ensure_session_with_scope(host, sid, scope);
}

/// Sets the diff layout style (`DiffMode::Unified` or `DiffMode::Split`) across every session.
pub fn set_diff_mode(host: &mut dyn ReviewHost, mode: DiffMode) {
    if host.review().diff_mode == mode {
        return;
    }
    host.review_mut().diff_mode = mode;
    stamp_all_sessions(host, |sr| sr.diffs.set_mode(mode));
}

/// Steps the unchanged-context expand mode across every session, requesting full file text when
/// unfolding if needed.
pub fn set_expand_mode(host: &mut dyn ReviewHost, mode: ExpandMode) {
    if host.review().expand_mode == mode {
        return;
    }
    host.review_mut().expand_mode = mode;
    if mode == ExpandMode::Expand
        && let Some(sid) = host.active_session_id().map(str::to_owned)
    {
        request_missing_file_texts(host, &sid);
    }
    stamp_all_sessions(host, |sr| sr.diffs.set_expand_mode(mode));
}

fn spawn_file_text_fetch(host: &mut dyn ReviewHost, srv: Server, sid: String, path: String) {
    let directory = host.session_directory(&sid).unwrap_or_default().to_owned();
    let review = host.review_mut();
    review.file_fetch_session = Some(sid.clone());
    review.file_fetch.request((sid, directory, path), move |(sid, dir, path)| {
        let content = fetch_live_file_text(&srv, &dir, &path);
        (sid, path, content)
    });
}

/// Re-hydrates a reclaimed or summary-only session (`Load::Loading`, or `Load::Ready` with
/// `DiffPayloads::SummaryOnly`, when no full diff fetch is in flight and not waiting on server
/// listing) once Review, narrow Changes, or a mounted `ui.diffView` is visible for `sid`.
pub fn rehydrate_if_reclaimed(host: &mut dyn ReviewHost, sid: &str, tx: &mut Tx) -> bool {
    let needs = {
        let r = host.review();
        let full_in_flight = r.diff_fetch.is_pending()
            && r.asked.as_ref().is_some_and(|(_, _, _, scope)| *scope == ReviewFetchScope::Full);
        !full_in_flight && !r.waiting.contains(sid) && r.sessions.get(sid).is_some_and(SessionReview::needs_full_hydration)
    };
    if !needs || (host.is_live() && host.session_directory(sid).is_none_or(str::is_empty)) {
        return false;
    }
    ensure_session(host, sid);
    tx.instant();
    true
}

/// When `ExpandMode::Expand` is active and the currently shown file lacks whole-file text
/// (and has expandable non-deleted, non-binary hunks with hidden/unknown context gaps), fetches it
/// on demand.
pub fn request_missing_file_texts(host: &mut dyn ReviewHost, session_id: &str) {
    if host.review().expand_mode != ExpandMode::Expand {
        return;
    }
    let Some(srv) = host.live_server().cloned() else { return };
    let missing = host.review().sessions.get(session_id).and_then(|sr| {
        let files = sr.diffs.files();
        sr.diffs
            .only()
            .map_or(0..files.len(), |f| f..f + 1)
            .find(|&f| {
                let fd = &files[f];
                !sr.diffs.can_expand(f)
                    && fd.status != FileStatus::Deleted
                    && !fd.binary
                    && !fd.hunks.is_empty()
                    && (0..=fd.hunks.len()).any(|g| {
                        let hidden = sr.diffs.hidden(f, g);
                        hidden.is_some_and(|n| n > 0)
                            || (hidden.is_none() && fd.status != FileStatus::Added)
                    })
            })
            .map(|f| files[f].path().to_owned())
    });
    if let Some(path) = missing {
        spawn_file_text_fetch(host, srv, session_id.to_owned(), path);
    }
}

/// Loads the whole text of file `f` of the active session's review, which a fold waits on
/// (`FoldEffect::FetchText`); without a server to ask, the fold gives up at once.
pub fn request_file_text(host: &mut dyn ReviewHost, f: usize) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    let Some(path) = host.review().sessions.get(&sid).and_then(|sr| sr.diffs.files().get(f)).map(|fd| fd.path().to_owned()) else { return };
    let Some(srv) = host.live_server().cloned() else {
        if let Some(sr) = host.review_mut().sessions.get_mut(&sid) {
            sr.diffs.text_failed(&path);
        }
        return;
    };
    spawn_file_text_fetch(host, srv, sid, path);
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

fn touch_session<'a>(sessions: &'a mut HashMap<String, SessionReview>, seq: &mut u64, sid: &str) -> &'a mut SessionReview {
    *seq = seq.wrapping_add(1);
    let sr = sessions.entry(sid.to_owned()).or_default();
    sr.last_used = *seq;
    sr
}

fn cached_vcs<'a>(vcs_cache: &'a HashMap<(String, String), CachedVcs>, server_base: &str, directory: &str) -> Option<&'a CachedVcs> {
    let dkey = dir_key(directory);
    (!server_base.is_empty() && !dkey.is_empty()).then(|| vcs_cache.get(&(server_base.to_owned(), dkey))).flatten()
}

fn cached_review<'a>(cache: &'a HashMap<ReviewCacheKey, CachedReview>, server_base: &str, directory: &str, sid: &str, mode: ChangeMode) -> Option<&'a CachedReview> {
    (!server_base.is_empty()).then(|| cache.get(&ReviewCacheKey::for_target(server_base, directory, sid, mode))).flatten()
}

fn clear_vcs_asked(review: &mut ReviewPane, server_base: &str, dkey: &str) {
    if review.vcs_asked.as_ref().is_some_and(|k| k.0 == server_base && k.1 == dkey) {
        review.vcs_asked = None;
    }
}

fn stamp_all_sessions(host: &mut dyn ReviewHost, mut f: impl FnMut(&mut SessionReview)) {
    for sr in host.review_mut().sessions.values_mut() {
        f(sr);
        sr.stamp += 1;
    }
}

fn update_dir_sessions(host: &mut dyn ReviewHost, dkey: &str, mut f: impl FnMut(&mut SessionReview) -> bool) -> bool {
    let matching: Vec<String> = host
        .review()
        .sessions
        .keys()
        .filter(|sid| host.session_directory(sid).is_some_and(|d| dir_key(d) == dkey))
        .cloned()
        .collect();
    let mut notify = Vec::new();
    for sid in matching {
        if let Some(sr) = host.review_mut().sessions.get_mut(&sid)
            && f(sr)
        {
            sr.stamp += 1;
            notify.push(sid);
        }
    }
    for sid in &notify {
        host.on_review_changed(sid);
    }
    !notify.is_empty()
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
