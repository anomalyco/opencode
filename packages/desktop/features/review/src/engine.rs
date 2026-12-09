//! Non-generic changes engine entrypoints operating over `&mut dyn ReviewHost`: polling in-flight
//! diff/file fetches, debounced event invalidation, mode/style/expand switches, and job execution.

use opencode_code_view::data::review::{
    FetchedDiffs, FetchedVcs, ReviewFetchSpec, collapsed_folders, fetch_live_diff_only, fetch_live_file_text,
    fetch_live_vcs, load_fixture_diffs,
};
use opencode_code_view::{ExpandMode, FoldEvent};
use opencode_kit::client::Server;
use opencode_kit::wire_error::WireKind;
use rune::Tx;
use rune::time::Instant;
use rune_kit::diff::{DiffMode, Side};
use serde_json::Value;

use crate::focus::{Anchor, focus_change};
use crate::folders::{self, expand_folder};
use crate::{
    CachedVcs, ChangeMode, Load, Refresh, RefreshEffect, RefreshEvent, ReviewCacheKey,
    ReviewHost, ReviewJob, ReviewPane, ReviewReply, dir_key,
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
        let updated = if let Some(sr) = review.sessions.get_mut(&session_id) {
            tx.instant();
            // The ranges waiting on this file's text open as asked, or fold again without it.
            match content {
                Some(text) => {
                    sr.diffs.attach_file_text(&path, &text);
                }
                None => sr.diffs.text_failed(&path),
            }
            sr.stamp += 1;
            true
        } else {
            false
        };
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
            let delay = due - now;
            let clock = host.clock();
            let already = matches!(
                host.review().wake_due.get(),
                Some((armed_due, due_clock))
                    if armed_due == due
                        && due_clock > clock + 1e-3
                        && due_clock - clock <= delay.as_secs_f64() + 0.5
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
                ensure_session(host, &sid);
                if !live {
                    changed = true;
                }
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
            ensure_session(host, &sid);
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
    if !matches!(
        ty,
        "filesystem.changed"
            | "session.execution.succeeded"
            | "session.step.ended"
            | "session.revert.committed"
    ) {
        return false;
    }
    host.review_mut().revision += 1;
    if !host.review_shown() {
        return false;
    }
    if host.is_live() && !event_matches_active(host, data) {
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
    let event_sid = data["sessionID"].as_str().filter(|s| !s.is_empty());
    if event_sid == Some(active_sid) {
        return true;
    }
    let Some(cur_dir) = host.session_directory(active_sid).filter(|d| !d.is_empty()) else { return true };
    let event_dir = data["eventLocation"]["directory"]
        .as_str()
        .filter(|d| !d.is_empty())
        .or_else(|| data["directory"].as_str().filter(|d| !d.is_empty()))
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
    {
        let review = host.review();
        if review.vcs_cache.contains_key(&key) || review.vcs_asked.as_ref() == Some(&key) {
            return;
        }
    }
    let dir = directory.to_owned();
    host.review_mut().vcs_asked = Some(key.clone());
    host.review_mut().vcs_fetch.request((key, dir), move |((base, dkey), dir)| {
        let fetched = fetch_live_vcs(&srv, &dir);
        (base, dkey, fetched)
    });
}

/// Invalidates cached VCS metadata for `directory` when `vcs.branch.updated` arrives and refreshes
/// any shown review in that directory.
pub fn note_branch_updated(host: &mut dyn ReviewHost, directory: &str, branch: Option<String>) {
    let Some(srv) = host.live_server() else { return };
    let base = srv.base.clone();
    let dkey = dir_key(directory);
    let sids: Vec<String> = {
        let review = host.review_mut();
        review.vcs_cache.remove(&(base.clone(), dkey.clone()));
        if review.vcs_asked.as_ref().is_some_and(|k| k.0 == base && k.1 == dkey) {
            review.vcs_asked = None;
        }
        review.revision += 1;
        review.sessions.keys().cloned().collect()
    };
    let mut notify: Vec<String> = Vec::new();
    for sid in sids {
        if host.session_directory(&sid).is_some_and(|d| dir_key(d) == dkey)
            && let Some(sr) = host.review_mut().sessions.get_mut(&sid)
            && sr.branch_current != branch
        {
            sr.branch_current = branch.clone();
            sr.stamp += 1;
            notify.push(sid);
        }
    }
    for sid in notify {
        host.on_review_changed(&sid);
    }
    if host.review_shown() {
        prefetch_vcs(host, directory);
        host.review_mut().refresh.step(RefreshEvent::Immediate);
    }
}

/// Refreshes `sid` when the Review panel opens or reopens: already-loaded diffs stay painted
/// immediately while a background refresh runs (`packages/gui-plugins/src/review/model.ts:427-443`,
/// `machine.ts:116-117, 228`).
pub fn refresh_on_open(host: &mut dyn ReviewHost, sid: &str) {
    let needs_bump = {
        let review = host.review();
        review
            .sessions
            .get(sid)
            .is_some_and(|sr| sr.load.loaded_revision() == Some((sr.mode, review.revision)))
    };
    if needs_bump {
        host.review_mut().revision += 1;
    }
    ensure_session(host, sid);
}

/// Ensures session `session_id`'s diffs are loaded for its current mode and revision.
pub fn ensure_session(host: &mut dyn ReviewHost, session_id: &str) {
    let directory = host.session_directory(session_id).unwrap_or_default().to_owned();
    let wrap = host.wrap_lines();
    let live_server = host.live_server().cloned();
    // Desktop's `waiting` (`packages/gui-plugins/src/review/machine.ts:22-28, 50, 92`): a session
    // the server hasn't listed yet (a subagent's page at launch) has no folder to ask about, and
    // the server answers a request without one for its own folder. It stays loading; `poll`
    // asks once its folder is known.
    if live_server.is_some() && directory.is_empty() {
        let review = host.review_mut();
        review.refresh.step(RefreshEvent::Clear);
        review.sessions.entry(session_id.to_owned()).or_default();
        review.waiting.insert(session_id.to_owned());
        return;
    }
    // Listed since it began to wait. The source it last chose is kept under its folder, so what
    // was read before found none: it's read now, before anything is asked (Desktop asks for
    // nothing until the stored state is in, `packages/gui-plugins/src/review/model.ts`).
    if host.review_mut().waiting.remove(session_id)
        && let Some(mode) = host.saved_mode(session_id)
        && host.review().sessions.get(session_id).is_some_and(|sr| sr.mode != mode)
    {
        return set_session_mode(host, session_id, mode);
    }
    let active = host.active_session_id().map(str::to_owned);
    let (diff_mode, expand_mode, rev, mode, already_loaded, hydrated) = {
        let review = host.review_mut();
        review.session_seq = review.session_seq.wrapping_add(1);
        let use_seq = review.session_seq;
        let ReviewPane { sessions, cache, vcs_cache, refresh, waiting, diff_mode, expand_mode, revision, .. } = review;
        refresh.step(RefreshEvent::Clear);
        waiting.remove(session_id);
        let (diff_mode, expand_mode, rev) = (*diff_mode, *expand_mode, *revision);
        let sr = sessions.entry(session_id.to_owned()).or_default();
        sr.last_used = use_seq;
        let mode = sr.mode;
        let already_loaded = sr.load.loaded_revision() == Some((mode, rev));
        let mut hydrated = false;
        if already_loaded {
            sr.diffs.set_mode(diff_mode);
            sr.diffs.set_expand_mode(expand_mode);
        } else if !sr.load.ready() {
            let server_base = live_server.as_ref().map_or("", |s| s.base.as_str());
            let dkey = dir_key(&directory);
            let vcs_cached = (!server_base.is_empty() && !dkey.is_empty())
                .then(|| vcs_cache.get(&(server_base.to_owned(), dkey)))
                .flatten();
            let cached_entry = (!server_base.is_empty())
                .then(|| cache.get(&ReviewCacheKey::for_target(server_base, &directory, session_id, mode)))
                .flatten();
            if let Some(cached) = cached_entry {
                sr.hydrate_from_cache(cached, vcs_cached, diff_mode, expand_mode, wrap);
                hydrated = true;
            } else if let Some(vcs) = vcs_cached
                && (sr.branch_current != vcs.branch_current || sr.branch_default != vcs.branch_default)
            {
                sr.branch_current = vcs.branch_current.clone();
                sr.branch_default = vcs.branch_default.clone();
                sr.stamp += 1;
                hydrated = true;
            }
        }
        review.evict_inactive_sessions(session_id, active.as_deref());
        (diff_mode, expand_mode, rev, mode, already_loaded, hydrated)
    };
    if hydrated {
        host.on_review_changed(session_id);
    }
    if already_loaded {
        return;
    }

    let Some(srv) = live_server else {
        let empty = Value::Null;
        let fixture = host.fixture_root().unwrap_or(&empty);
        let (files, meta, listed, cur_b, def_b, texts) = load_fixture_diffs(fixture, session_id, mode);
        {
            let sr = host.review_mut().sessions.entry(session_id.to_owned()).or_default();
            sr.branch_current = cur_b;
            sr.branch_default = def_b;
            sr.root_count = meta.len();
            sr.land(files, meta, listed, diff_mode, expand_mode, wrap);
            for (path, text) in texts {
                sr.diffs.attach_file_text(&path, &text);
            }
            let _ = sr.load.landed(mode, rev, false);
        }
        host.on_review_changed(session_id);
        return;
    };

    // Fetch `/api/vcs` concurrently on its own channel so `/api/vcs/diff` never waits on it.
    prefetch_vcs(host, &directory);

    let ask = (session_id.to_owned(), mode, rev);
    if host.review().asked.as_ref() == Some(&ask) {
        return;
    }
    let spec = {
        let review = host.review_mut();
        review.asked = Some(ask);
        let (collapsed, active_path, find_query, narrow_open) = review
            .sessions
            .get(session_id)
            .map(|sr| {
                (
                    collapsed_folders(&sr.tree),
                    sr.active_path.clone(),
                    sr.diffs.find_query(),
                    sr.narrow.open_paths(),
                )
            })
            .unwrap_or_default();
        ReviewFetchSpec {
            session_id: session_id.to_owned(),
            directory,
            mode,
            revision: rev,
            diff_mode,
            expand_mode,
            collapsed,
            active_path,
            find_query,
            narrow_open,
        }
    };
    host.trace_review_asked(session_id, rev);
    host.review_mut()
        .diff_fetch
        .request(spec, move |spec| fetch_live_diff_only(&srv, spec));
}

/// Forces a fresh read for session `session_id` (e.g. pressing Retry).
pub fn refresh(host: &mut dyn ReviewHost, session_id: &str) {
    host.review_mut().revision += 1;
    ensure_session(host, session_id);
}

/// Applies a completed `/api/vcs` read progressively: updates branch options immediately even
/// while diffs are still loading, and reconciles `NoVcs` on empty diff lists.
fn apply_fetched_vcs(host: &mut dyn ReviewHost, server_base: String, dkey: String, fetched: Option<FetchedVcs>) -> bool {
    {
        let review = host.review_mut();
        if review.vcs_asked.as_ref().is_some_and(|k| k.0 == server_base && k.1 == dkey) {
            review.vcs_asked = None;
        }
    }
    let Some(vcs) = fetched else { return false };
    let cached = CachedVcs {
        branch_current: vcs.branch_current,
        branch_default: vcs.branch_default,
        lacks_provider: vcs.lacks_provider,
    };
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
                entry.branch_current = cached.branch_current.clone();
                entry.branch_default = cached.branch_default.clone();
                entry.no_git = cached.lacks_provider && entry.count == 0;
            }
        }
    }
    if host.live_server().is_none_or(|s| s.base != server_base) {
        return false;
    }
    let matching: Vec<String> = host
        .review()
        .sessions
        .keys()
        .filter(|sid| host.session_directory(sid).is_some_and(|d| dir_key(d) == dkey))
        .cloned()
        .collect();
    let mut notify: Vec<String> = Vec::new();
    for sid in matching {
        let mut dirty = false;
        if let Some(sr) = host.review_mut().sessions.get_mut(&sid) {
            if sr.branch_current != cached.branch_current || sr.branch_default != cached.branch_default {
                sr.branch_current = cached.branch_current.clone();
                sr.branch_default = cached.branch_default.clone();
                dirty = true;
            }
            let want_no_git = cached.lacks_provider && sr.root_count == 0;
            if let Load::Ready { mode, revision } = sr.load
                && want_no_git
            {
                sr.load = Load::NoVcs { mode, revision };
                dirty = true;
            } else if let Load::NoVcs { mode, revision } = sr.load
                && !want_no_git
            {
                sr.load = Load::Ready { mode, revision };
                dirty = true;
            }
            if dirty {
                sr.stamp += 1;
            }
        }
        if dirty {
            notify.push(sid);
        }
    }
    let any = !notify.is_empty();
    for sid in notify {
        host.on_review_changed(&sid);
    }
    any
}

/// Lands a read; returns whether visible review state changed and any deferred focus target.
fn apply_fetched_diffs(host: &mut dyn ReviewHost, fetched: FetchedDiffs) -> (bool, Option<(String, Option<Anchor>)>) {
    let swap = Instant::now();
    let stale_server = !fetched.server_base.is_empty() && host.live_server().is_none_or(|s| s.base != fetched.server_base);
    if stale_server {
        if let Ok(prepared) = fetched.changes {
            opencode_code_view::prepared::drop_off_ui(prepared);
        }
        return (false, None);
    }
    // Desktop drops the answer of a target it no longer waits for (`machine.ts:137, 212`): a
    // folder's changes aren't the session's once the session is in another folder, or unlisted.
    let other_folder = fetched.mode != ChangeMode::Turn
        && host.session_directory(&fetched.session_id).is_none_or(|d| dir_key(d) != dir_key(&fetched.directory));
    if other_folder {
        if let Ok(prepared) = fetched.changes {
            opencode_code_view::prepared::drop_off_ui(prepared);
        }
        let review = host.review_mut();
        if review.asked.as_ref().is_some_and(|(sid, ..)| *sid == fetched.session_id) {
            review.asked = None;
        }
        review.refresh.step(RefreshEvent::Immediate);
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
                let review = host.review_mut();
                review.session_seq = review.session_seq.wrapping_add(1);
                let use_seq = review.session_seq;
                let sr = review.sessions.entry(fetched.session_id.clone()).or_default();
                sr.last_used = use_seq;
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
        let vcs = (!fetched.server_base.is_empty() && !fetched.directory.is_empty())
            .then(|| review.vcs_cache.get(&(fetched.server_base.clone(), dir_key(&fetched.directory))).cloned())
            .flatten();
        let branch_current = fetched.branch_current.or_else(|| vcs.as_ref().and_then(|v| v.branch_current.clone()));
        let branch_default = fetched.branch_default.or_else(|| vcs.as_ref().and_then(|v| v.branch_default.clone()));
        let no_git = fetched.no_git || (vcs.as_ref().is_some_and(|v| v.lacks_provider) && prepared.count == 0);
        let cache_key = (!fetched.server_base.is_empty()).then(|| ReviewCacheKey::for_target(&fetched.server_base, &fetched.directory, &fetched.session_id, fetched.mode));
        // Only skip replacing an unchanged cache entry for per-session `Turn` keys; shared `Vcs`
        // keys always update the shared `Rc` entry so another session's stale diff is never kept.
        let skip_unchanged_cache = matches!(&cache_key, Some(k @ ReviewCacheKey::Turn { .. }) if review.cache.contains_key(k));
        review.session_seq = review.session_seq.wrapping_add(1);
        let (applied, file_count) = {
            let ReviewPane { sessions, cache, session_seq, .. } = review;
            let sr = sessions.entry(fetched.session_id.clone()).or_default();
            sr.last_used = *session_seq;
            if sr.mode != fetched.mode {
                opencode_code_view::prepared::drop_off_ui(prepared);
                return (false, None);
            }
            let existing = cache_key.as_ref().and_then(|k| cache.get(k));
            let applied = sr.apply_prepared(prepared, (fetched.mode, fetched.revision, no_git, cache_key.is_some(), skip_unchanged_cache), (branch_current, branch_default), (diff_mode, expand_mode, wrap), existing);
            (applied, sr.diffs.files().len())
        };
        if let Some(key) = cache_key {
            if let Some(entry) = applied.cache { review.store_cache(key, entry); }
            else if !applied.within_budget { if let Some(old) = review.cache.remove(&key) { old.drop_heavy_off_ui(); } }
            else if skip_unchanged_cache { review.touch_cache(&key); }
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
    let directory = host.session_directory(sid).unwrap_or_default().to_owned();
    let server_base = host.live_server().map(|s| s.base.clone()).unwrap_or_default();
    let wrap = host.wrap_lines();
    let changed = {
        let ReviewPane { sessions, cache, vcs_cache, asked, diff_mode, expand_mode, .. } = host.review_mut();
        let (diff_mode, expand_mode) = (*diff_mode, *expand_mode);
        let sr = sessions.entry(sid.to_owned()).or_default();
        if sr.mode != mode {
            sr.mode = mode;
            let cached_entry = (!server_base.is_empty())
                .then(|| cache.get(&ReviewCacheKey::for_target(&server_base, &directory, sid, mode)))
                .flatten();
            if let Some(cached) = cached_entry {
                let dkey = dir_key(&directory);
                let vcs_cached = (!dkey.is_empty()).then(|| vcs_cache.get(&(server_base, dkey))).flatten();
                sr.hydrate_from_cache(cached, vcs_cached, diff_mode, expand_mode, wrap);
            } else {
                sr.clear_for_mode_switch();
            }
            *asked = None;
            true
        } else {
            false
        }
    };
    if changed {
        host.on_review_changed(sid);
    }
    ensure_session(host, sid);
}

/// Sets the diff layout style (`DiffMode::Unified` or `DiffMode::Split`) across every session.
pub fn set_diff_mode(host: &mut dyn ReviewHost, mode: DiffMode) {
    if host.review().diff_mode == mode {
        return;
    }
    let review = host.review_mut();
    review.diff_mode = mode;
    for sr in review.sessions.values_mut() {
        sr.diffs.set_mode(mode);
        sr.stamp += 1;
    }
}

/// Steps the unchanged-context expand mode across every session, requesting full file text when
/// unfolding if needed.
pub fn set_expand_mode(host: &mut dyn ReviewHost, mode: ExpandMode) {
    let (next, event) = host.review().expand_mode.step(mode);
    let Some(event) = event else { return };
    host.review_mut().expand_mode = next;
    if event == FoldEvent::Unfold
        && let Some(sid) = host.active_session_id().map(str::to_owned)
    {
        request_missing_file_texts(host, &sid);
    }
    for sr in host.review_mut().sessions.values_mut() {
        sr.diffs.set_expand_mode(next);
        sr.stamp += 1;
    }
}

fn request_missing_file_texts(host: &mut dyn ReviewHost, session_id: &str) {
    let Some(srv) = host.live_server().cloned() else { return };
    let directory = host.session_directory(session_id).unwrap_or_default().to_owned();
    let missing = {
        let Some(sr) = host.review().sessions.get(session_id) else { return };
        let shown = sr
            .diffs
            .only()
            .map_or_else(|| (0..sr.diffs.files().len()).collect::<Vec<_>>(), |f| vec![f]);
        shown
            .into_iter()
            .find(|&f| !sr.diffs.has_full_text(f))
            .map(|f| sr.diffs.files()[f].path().to_owned())
    };
    if let Some(path) = missing {
        let sid = session_id.to_owned();
        let review = host.review_mut();
        review.file_fetch_session = Some(sid.clone());
        review.file_fetch.request((sid, directory, path), move |(sid, dir, path)| {
            let content = fetch_live_file_text(&srv, &dir, &path);
            (sid, path, content)
        });
    }
}

/// Loads the whole text of file `f` of the active session's review, which a fold waits on
/// (`FoldEffect::FetchText`); without a server to ask, the fold gives up at once.
pub fn request_file_text(host: &mut dyn ReviewHost, f: usize) {
    let Some(sid) = host.active_session_id().map(str::to_owned) else { return };
    let Some(path) = host
        .review()
        .sessions
        .get(&sid)
        .and_then(|sr| sr.diffs.files().get(f))
        .map(|fd| fd.path().to_owned())
    else {
        return;
    };
    let Some(srv) = host.live_server().cloned() else {
        if let Some(sr) = host.review_mut().sessions.get_mut(&sid) {
            sr.diffs.text_failed(&path);
        }
        return;
    };
    let directory = host.session_directory(&sid).unwrap_or_default().to_owned();
    let review = host.review_mut();
    review.file_fetch_session = Some(sid.clone());
    review.file_fetch.request((sid, directory, path), move |(sid, dir, path)| {
        let content = fetch_live_file_text(&srv, &dir, &path);
        (sid, path, content)
    });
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
        set_session_mode(host, sid, m);
    } else {
        refresh_on_open(host, sid);
    }
    if let Some(p) = path {
        let anchor = line.map(|n| Anchor { side: Side::New, text: String::new(), near: Some(n.max(1)) });
        let defer = {
            let rev = host.review().revision;
            if let Some(sr) = host.review_mut().sessions.get_mut(sid) {
                match &mut sr.load {
                    Load::Loading { focus } => {
                        *focus = Some((p.to_owned(), anchor.clone()));
                        true
                    }
                    Load::Ready { revision, .. } if *revision != rev && !sr.listed.iter().any(|l| l == p) => {
                        sr.pending_focus = Some((p.to_owned(), anchor.clone()));
                        true
                    }
                    _ => false,
                }
            } else {
                false
            }
        };
        if !defer {
            focus_change(host, sid, p, anchor.as_ref(), tx);
        }
    }
}

/// Applies `host.wrap_lines()` to every open narrow diff, mutating `review_mut()` only when one differs.
pub fn sync_narrow_wrap(host: &mut dyn ReviewHost) {
    let wrap = host.wrap_lines();
    if host.review().sessions.values().any(|sr| sr.narrow.wraps_otherwise(wrap)) {
        for sr in host.review_mut().sessions.values_mut() {
            sr.narrow.set_wrap(wrap);
        }
    }
}

fn related_directory(a: &str, b: &str) -> bool {
    opencode_kit::path::contains(a, b) || opencode_kit::path::contains(b, a)
}

impl ReviewPane {
    /// Approximate heap bytes retained by open session diffs and cached review snapshots.
    pub fn estimated_bytes(&self) -> usize {
        let mut seen = std::collections::HashSet::new();
        let sessions = self.sessions.values().fold(0usize, |a, sr| {
            let listed = sr.listed.iter().fold(sr.listed.capacity().saturating_mul(std::mem::size_of::<String>()), |b, s| b.saturating_add(s.capacity()));
            a.saturating_add(sr.diffs.estimated_bytes_dedup(&mut seen)).saturating_add(listed)
        });
        self.cache.values().fold(sessions, |a, c| {
            let uniq = if !c.files.is_empty() && seen.insert(std::rc::Rc::as_ptr(&c.files) as usize) { c.bytes } else { 0 };
            a.saturating_add(uniq)
        })
    }
}
