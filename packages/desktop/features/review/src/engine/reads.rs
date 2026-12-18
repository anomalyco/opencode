//! Request and land session diffs and directory VCS metadata.

use std::collections::HashMap;
use std::sync::Arc;

use opencode_code_view::data::review::{
    FetchedDiffs, FetchedVcs, PreparedReview, ReviewFetchScope, ReviewFetchSpec, build_change_tree,
    collapsed_folders, fetch_live_diff_only, fetch_live_summary_only, fetch_live_vcs,
    insert_folder_nodes, load_fixture_diffs,
};
use opencode_kit::client::Server;
use opencode_kit::wire_error::WireKind;
use rune::time::Instant;
use serde_json::Value;

use crate::{
    Anchor, CachedReview, CachedVcs, ChangeMode, DiffFetch, Load, RefreshEvent, ReviewCacheKey,
    ReviewHost, ReviewPane, RefState, RefsAnswer, SessionReview, dir_key, expand_folder,
};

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
    review.vcs_fetch.request((key, dir), move |((base, dkey), dir)| async move { (base, dkey, fetch_live_vcs(&srv, &dir).await) });
}

/// Prefetches the session root's reference catalog without blocking diff loads (Asa Q3): the
/// shared [`opencode_kit::references::ReferenceCatalog`] owns the roots, state and revision;
/// this asks once per `(server_base, dir_key)` and feeds the answer back through
/// [`apply_fetched_refs`].
pub fn prefetch_references(host: &mut dyn ReviewHost, directory: &str) {
    if directory.is_empty() {
        return;
    }
    let Some(srv) = host.live_server().cloned() else { return };
    let key = (srv.base.clone(), dir_key(directory));
    if host.review().refs_asked.as_ref() == Some(&key) {
        return;
    }
    // The panel rebound to another `(server_base, dir_key)`: its catalog restarts.
    if host.review().refs_key.as_ref() != Some(&key) {
        let review = host.review_mut();
        review.refs_key = Some(key.clone());
        review.refs = opencode_kit::references::ReferenceCatalog::default();
    }
    if !host.review().refs.is_idle() {
        return;
    }
    let dir = directory.to_owned();
    let review = host.review_mut();
    review.refs_asked = Some(key.clone());
    review.refs.mark_loading();
    review.refs_fetch.request((key, dir), move |(key, dir)| async move {
        RefsAnswer { key, result: opencode_kit::references::list(&srv, &dir).await }
    });
}

/// Lands a reference-catalog answer: only the key still asked for applies (a rebound panel's
/// stale answer is dropped); the catalog owns the state and revision either way.
pub(crate) fn apply_fetched_refs(host: &mut dyn ReviewHost, answer: RefsAnswer) -> bool {
    if host.review().refs_asked.as_ref() != Some(&answer.key) {
        return false;
    }
    host.review_mut().refs_asked = None;
    match answer.result {
        Ok(infos) => host.review_mut().refs.load(&infos),
        Err(_) => host.review_mut().refs.mark_failed(),
    }
    // A landed catalog changes which roots the shown review asks: bump the revision and
    // refresh so the next ensure refetches the diffs with them merged in.
    {
        let review = host.review_mut();
        review.revision += 1;
        review.refresh.step(RefreshEvent::Immediate);
    }
    true
}

/// `reference.updated` arrived (Asa Q3): the catalog invalidates — `rev` bumps, a re-ask is
/// wanted now unless a fetch is still in flight — and the shown panel refetches on its next
/// pass. Returns whether the caller should treat this as a change.
pub fn note_references_updated(host: &mut dyn ReviewHost) -> bool {
    let refetch = host.review_mut().refs.invalidate();
    if refetch {
        host.review_mut().refs_asked = None;
    }
    refetch && host.should_refresh_on_poll()
}

/// Invalidates cached VCS metadata for `directory` when `vcs.branch.updated` arrives and refreshes
/// any shown review in that directory.
pub fn note_branch_updated(host: &mut dyn ReviewHost, directory: &str, branch: Option<String>) {
    let Some(base) = host.live_server().map(|s| s.base.clone()) else { return };
    let dkey = dir_key(directory);
    let vcs_key = (base.clone(), dkey.clone());
    let active_refresh = host.route_matches_server() && host.should_refresh_on_poll();
    let (has_vcs, has_asked, needs_rev_bump) = {
        let r = host.review_untracked();
        let has_vcs = r.vcs_cache.contains_key(&vcs_key);
        let has_asked = r.vcs_asked.as_ref() == Some(&vcs_key);
        let needs_rev_bump = active_refresh
            || (!base.is_empty()
                && r.sessions.values().any(|sr| {
                    sr.server_base == base
                        && sr.load.loaded_revision().is_some_and(|(_, lr)| lr >= r.revision)
                }));
        (has_vcs, has_asked, needs_rev_bump)
    };
    if has_vcs || has_asked || needs_rev_bump {
        let review = host.review_mut();
        if has_vcs {
            review.vcs_cache.remove(&vcs_key);
        }
        if has_asked {
            clear_vcs_asked(review, &base, &dkey);
        }
        if needs_rev_bump {
            review.revision += 1;
        }
    }
    update_dir_sessions(host, &base, &dkey, |sr| {
        if sr.branch_current == branch {
            return false;
        }
        sr.branch_current.clone_from(&branch);
        true
    });
    if active_refresh {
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
    let server_base = live_server.as_ref().map_or("", |s| s.base.as_str());
    // Desktop's `waiting` (`packages/gui-plugins/src/review/machine.ts:22-28, 50, 92`): a session
    // the server hasn't listed yet has no folder to ask about; `poll` asks once listed.
    if live_server.is_some() && directory.is_empty() {
        let (rebound, cleared_fetch) = {
            let review = host.review_mut();
            review.refresh.step(RefreshEvent::Clear);
            let rebound = review.sessions.entry(session_id.to_owned()).or_default().bind_server(server_base);
            let mut cleared_fetch = false;
            if rebound {
                review.clear_asked_for(session_id);
                cleared_fetch = review.file_fetch_session.as_deref() == Some(session_id);
                review.clear_file_fetch_for(session_id);
            }
            review.waiting.insert(session_id.to_owned());
            (rebound, cleared_fetch)
        };
        if rebound { host.on_review_changed(session_id); }
        if cleared_fetch { super::drain_deferred_file_texts(host); }
        return;
    }
    if host.review_mut().waiting.remove(session_id)
        && let Some(mode) = host.saved_mode(session_id)
        && host.review().sessions.get(session_id).is_some_and(|sr| sr.mode != mode)
    {
        return set_session_mode(host, session_id, mode);
    }
    let active = host.active_session_id().map(str::to_owned);
    let (diff_mode, expand_mode, rev, mode, already_loaded, hydrated, cleared_fetch) = {
        let review = host.review_mut();
        let (diff_mode, expand_mode, rev, mode, already_loaded, hydrated, rebound) = {
            let ReviewPane { sessions, cache, vcs_cache, refresh, waiting, diff_mode, expand_mode, revision, session_seq, .. } = review;
            refresh.step(RefreshEvent::Clear);
            waiting.remove(session_id);
            let (preferred_mode, expand_mode, rev) = (*diff_mode, *expand_mode, *revision);
            let sr = touch_session(sessions, session_seq, session_id);
            let rebound = sr.bind_server(server_base);
            let keep_multi = !rebound && is_multi_file(sr);
            let (diff_mode, expand_mode) = if !rebound && sr.payloads.is_full() {
                (sr.diffs.mode(), sr.diffs.expand_mode())
            } else {
                (sr.effective_diff_mode(preferred_mode), expand_mode)
            };
            let mode = sr.mode;
            let already_loaded = sr.satisfies_read(mode, rev, scope);
            let mut hydrated = false;
            if !already_loaded
                && ((scope == ReviewFetchScope::Full && !sr.payloads.is_full()) || !sr.load.ready())
            {
                let vcs_cached = cached_vcs(vcs_cache, server_base, &directory);
                if let Some(cached) = cached_review(cache, server_base, &directory, session_id, mode) {
                    match scope {
                        ReviewFetchScope::Full => {
                            sr.hydrate_from_cache(cached, vcs_cached, diff_mode, expand_mode, wrap);
                            if keep_multi { restore_multi_file(sr); }
                        }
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
            (diff_mode, expand_mode, rev, mode, already_loaded, hydrated, rebound)
        };
        let had_fetch = review.file_fetch_session.is_some();
        if rebound {
            review.clear_asked_for(session_id);
            review.clear_file_fetch_for(session_id);
        }
        review.evict_inactive_sessions(session_id, active.as_deref());
        let cleared_fetch = had_fetch && review.file_fetch_session.is_none();
        (diff_mode, expand_mode, rev, mode, already_loaded, hydrated || rebound, cleared_fetch)
    };
    if hydrated { host.on_review_changed(session_id); }
    if cleared_fetch { super::drain_deferred_file_texts(host); }
    if already_loaded { return; }

    let Some(srv) = live_server else {
        let empty = Value::Null;
        let fixture = host.fixture_root().unwrap_or(&empty);
        let (files, meta, listed, cur_b, def_b, texts) = load_fixture_diffs(fixture, session_id, mode);
        {
            let sr = host.review_mut().sessions.entry(session_id.to_owned()).or_default();
            let keep_multi = is_multi_file(sr);
            sr.branch_current = cur_b;
            sr.branch_default = def_b;
            sr.root_count = meta.len();
            let meta: Vec<Arc<_>> = meta.into_iter().map(Arc::new).collect();
            sr.land(files, meta, listed, diff_mode, expand_mode, wrap, false);
            if keep_multi { restore_multi_file(sr); }
            for (path, text) in texts { sr.diffs.attach_file_text(&path, &text); }
            let _ = sr.load.landed(mode, rev, false);
        }
        host.on_review_changed(session_id);
        return;
    };

    // Fetch `/api/vcs` concurrently on its own channel so `/api/vcs/diff` never waits on it.
    prefetch_vcs(host, &directory);
    prefetch_references(host, &directory);
    if host.review().asked_covers(session_id, mode, rev, scope) { return; }
    let (spec, ref_dirs) = {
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
        // Turn diffs are per session, not per directory: no reference roots there (Asa Q2).
        let ref_dirs = if mode == ChangeMode::Turn { Vec::new() } else { review_refs(&review.refs, &directory) };
        (
            ReviewFetchSpec {
                session_id: session_id.to_owned(), directory, mode, revision: rev, diff_mode,
                expand_mode, collapsed, active_path, find_query, narrow_open,
            },
            ref_dirs,
        )
    };
    host.trace_review_asked(session_id, rev);
    host.review_mut().diff_fetch.request((spec, ref_dirs), move |(spec, ref_dirs)| async move {
        fetch_with_refs(&srv, spec, scope, ref_dirs).await
    });
}

/// Forces a fresh read for session `session_id` (e.g. pressing Retry).
pub fn refresh(host: &mut dyn ReviewHost, session_id: &str) {
    host.review_mut().revision += 1;
    ensure_session(host, session_id);
}

/// Applies a completed `/api/vcs` read progressively: updates branch options immediately even
/// while diffs are still loading, and reconciles `NoVcs` on empty diff lists.
pub(super) fn apply_fetched_vcs(host: &mut dyn ReviewHost, server_base: String, dkey: String, fetched: Option<FetchedVcs>) -> bool {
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
    update_dir_sessions(host, &server_base, &dkey, |sr| {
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
/// The reference roots a non-Turn review fetch asks, in order: the main root's directory
/// first, then the catalog's roots minus any nested inside an earlier one (Asa Q2: the
/// enclosing root's worktree diff already covers a reference inside it).
fn review_refs(catalog: &opencode_kit::references::ReferenceCatalog, directory: &str) -> Vec<(String, String)> {
    if directory.is_empty() {
        return Vec::new();
    }
    let mut taken = vec![dir_key(directory)];
    let mut out = Vec::new();
    for (name, root) in opencode_kit::references::display_names(catalog.roots()) {
        let key = dir_key(&root.path);
        let nested = taken.iter().any(|parent| {
            key == *parent || key.strip_prefix(parent.as_str()).is_some_and(|rest| rest.starts_with('/'))
        });
        if nested {
            continue;
        }
        taken.push(key);
        out.push((name, root.path.clone()));
    }
    out
}

/// Fetches the main root's review and each reference root's summary, merging the references'
/// metas (paths prefixed `@alias/` via the kit format) into the tree and list the panel reads.
/// A failed or non-git reference records its own [`RefState`] and never fails the main root.
async fn fetch_with_refs(
    srv: &Server,
    spec: ReviewFetchSpec,
    scope: ReviewFetchScope,
    ref_dirs: Vec<(String, String)>,
) -> DiffFetch {
    let collapsed = spec.collapsed.clone();
    let ref_specs: Vec<(String, ReviewFetchSpec)> = ref_dirs
        .into_iter()
        .map(|(alias, dir)| {
            let ref_spec = ReviewFetchSpec {
                session_id: spec.session_id.clone(),
                directory: dir,
                mode: spec.mode,
                revision: spec.revision,
                diff_mode: spec.diff_mode,
                expand_mode: spec.expand_mode,
                collapsed: spec.collapsed.clone(),
                active_path: None,
                find_query: None,
                narrow_open: Vec::new(),
            };
            (alias, ref_spec)
        })
        .collect();
    let mut fetched = match scope {
        ReviewFetchScope::SummaryOnly => fetch_live_summary_only(srv, spec).await,
        ReviewFetchScope::Full => fetch_live_diff_only(srv, spec).await,
    };
    let mut states = Vec::with_capacity(ref_specs.len());
    let mut merged = false;
    for (alias, ref_spec) in ref_specs {
        let out = fetch_live_summary_only(srv, ref_spec).await;
        if out.no_git {
            states.push((alias, RefState::NoVcs));
            continue;
        }
        match out.changes {
            Ok(ref_prepared) => {
                let count = ref_prepared.count;
                if let Ok(prepared) = &mut fetched.changes {
                    merge_ref_summary(prepared, &alias, ref_prepared);
                    merged = true;
                }
                states.push((alias, RefState::Ready { count }));
            }
            Err(error) => {
                let why = error.message().unwrap_or("failed").to_owned();
                states.push((alias, RefState::Failed { why }));
            }
        }
    }
    if merged && let Ok(prepared) = &mut fetched.changes {
        // Same build sequence as the fetch's own prepare, now over the merged meta.
        let mut tree = build_change_tree(&prepared.meta, &collapsed);
        insert_folder_nodes(&mut tree, prepared.folders.iter().map(String::as_str));
        if let Some(path) = prepared.active_path.as_ref().filter(|p| tree.get(p).is_some_and(|n| !n.dir)) {
            tree.select(path);
        }
        prepared.tree = tree;
    }
    DiffFetch { fetched, refs: states }
}

/// Appends reference root `alias`'s summary metas, listed paths and folder placeholders to
/// `prepared`, prefixed `@alias/` and ordered after the main root's own entries.
fn merge_ref_summary(prepared: &mut PreparedReview, alias: &str, ref_prepared: PreparedReview) {
    use opencode_kit::references::format_reference_path;
    let base = prepared.meta.len();
    for (index, meta) in ref_prepared.meta.iter().enumerate() {
        let mut entry = (**meta).clone();
        entry.path = format_reference_path(alias, &meta.path);
        entry.listed = base + index;
        prepared.meta.push(Arc::new(entry));
    }
    prepared.listed.extend(ref_prepared.listed.iter().map(|path| format_reference_path(alias, path)));
    prepared.folders.extend(ref_prepared.folders.iter().map(|folder| format_reference_path(alias, folder)));
    prepared.count += ref_prepared.count;
}

pub(super) fn apply_fetched_diffs(host: &mut dyn ReviewHost, fetched: FetchedDiffs, refs: Vec<(String, RefState)>) -> (bool, Option<(String, Option<Anchor>)>) {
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
    let review = host.review();
    let (diff_mode, expand_mode) = review
        .sessions
        .get(&fetched.session_id)
        .filter(|sr| {
            sr.payloads.is_full()
                && (sr.server_base.is_empty() || sr.server_base == fetched.server_base)
        })
        .map_or_else(
            || (review.effective_diff_mode(&fetched.session_id), review.expand_mode),
            |sr| (sr.diffs.mode(), sr.diffs.expand_mode()),
        );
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
                if !fetched.server_base.is_empty() {
                    sr.bind_server(&fetched.server_base);
                }
                if sr.mode == fetched.mode {
                    if sr.load.loaded_revision() != Some((fetched.mode, fetched.revision)) {
                        sr.file_text_failures.clear_failures();
                    }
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
            if !fetched.server_base.is_empty() {
                sr.bind_server(&fetched.server_base);
            }
            if sr.mode != fetched.mode {
                opencode_code_view::prepared::drop_off_ui(prepared);
                return (false, None);
            }
            sr.ref_states = refs.into_iter().collect();
            let keep_multi =
                is_multi_file(sr) && super::matches_server(sr, &fetched.server_base);
            let existing = cache_key.as_ref().and_then(|k| cache.get(k));
            let applied = sr.apply_prepared(prepared, (fetched.mode, fetched.revision, no_git, cache_key.is_some(), skip_unchanged_cache), (branch_current, branch_default), (diff_mode, expand_mode, wrap), existing);
            if keep_multi && applied.changed && applied.focus.is_none() {
                restore_multi_file(sr);
            }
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

pub(super) fn set_session_mode_with_scope(host: &mut dyn ReviewHost, sid: &str, mode: ChangeMode, scope: ReviewFetchScope) {
    let directory = host.session_directory(sid).unwrap_or_default().to_owned();
    let server_base = host.live_server().map(|s| s.base.clone()).unwrap_or_default();
    let wrap = host.wrap_lines();
    let (changed, cleared_fetch) = {
        let review = host.review_mut();
        let changed = {
            let ReviewPane { sessions, cache, vcs_cache, diff_mode, expand_mode, .. } = review;
            let (preferred_mode, expand_mode) = (*diff_mode, *expand_mode);
            let sr = sessions.entry(sid.to_owned()).or_default();
            let rebound = sr.bind_server(&server_base);
            let keep_multi = !rebound && is_multi_file(sr);
            let diff_mode = sr.effective_diff_mode(preferred_mode);
            if sr.mode != mode {
                sr.mode = mode;
                if let Some(cached) = cached_review(cache, &server_base, &directory, sid, mode) {
                    let vcs = cached_vcs(vcs_cache, &server_base, &directory);
                    match scope {
                        ReviewFetchScope::Full => {
                            sr.hydrate_from_cache(cached, vcs, diff_mode, expand_mode, wrap);
                            if keep_multi { restore_multi_file(sr); }
                        }
                        ReviewFetchScope::SummaryOnly => sr.hydrate_summary_from_cache(cached, vcs),
                    }
                } else if !rebound {
                    sr.clear_for_mode_switch();
                }
                true
            } else {
                rebound
            }
        };
        let mut cleared_fetch = false;
        if changed {
            review.clear_asked_for(sid);
            cleared_fetch = review.file_fetch_session.as_deref() == Some(sid);
            review.clear_file_fetch_for(sid);
        }
        (changed, cleared_fetch)
    };
    if changed { host.on_review_changed(sid); }
    ensure_session_with_scope(host, sid, scope);
    if cleared_fetch { super::drain_deferred_file_texts(host); }
}

fn is_multi_file(sr: &SessionReview) -> bool {
    sr.payloads.is_full() && sr.diffs.only().is_none() && !sr.diffs.files().is_empty()
}

fn restore_multi_file(sr: &mut SessionReview) {
    if sr.payloads.is_full() {
        sr.show_all();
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

fn update_dir_sessions(host: &mut dyn ReviewHost, server_base: &str, dkey: &str, mut f: impl FnMut(&mut SessionReview) -> bool) -> bool {
    let matching: Vec<String> = host
        .review_untracked()
        .sessions
        .iter()
        .filter(|(sid, sr)| {
            sr.server_base == server_base
                && host.session_directory(sid).is_some_and(|d| dir_key(d) == dkey)
        })
        .map(|(sid, _)| sid.clone())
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

/// Selects the lexicographically smallest deferred session ready to fetch on `srv_base`,
/// clearing stale deferred markers along the way without mutating `ReviewPane` when none apply.
pub(super) fn take_next_deferred_file_text(
    host: &mut dyn ReviewHost,
    srv_base: &str,
    skip_a: Option<&str>,
    skip_b: Option<&str>,
) -> Option<(String, String, String)> {
    let mut chosen: Option<(String, String, String)> = None;
    let mut stale = Vec::new();
    for (sid, sr) in &host.review().sessions {
        let id = sid.as_str();
        if !sr.file_text_failures.is_deferred() || skip_a == Some(id) || skip_b == Some(id) {
            continue;
        }
        let Some(dir) = host.session_directory(id).filter(|d| !d.is_empty()) else {
            stale.push(sid.clone());
            continue;
        };
        let Some(path) = super::first_missing_file_text(sr, srv_base) else {
            stale.push(sid.clone());
            continue;
        };
        if chosen.as_ref().is_none_or(|(b, ..)| id < b.as_str()) {
            chosen = Some((sid.clone(), dir.to_owned(), path.to_owned()));
        }
    }
    if !stale.is_empty() || chosen.is_some() {
        let review = host.review_mut();
        for id in stale {
            if let Some(sr) = review.sessions.get_mut(&id) {
                sr.file_text_failures.clear_deferred();
            }
        }
        if let Some((id, _, _)) = &chosen
            && let Some(sr) = review.sessions.get_mut(id)
        {
            sr.file_text_failures.clear_deferred();
        }
    }
    chosen
}
