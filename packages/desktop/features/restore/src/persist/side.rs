//! The `side` and `side.rest` rows: which sessions' panel state is hot, the bounded cold set, and
//! the sync of both rows.

use std::collections::{HashMap, HashSet};
use std::cmp::Reverse;
use std::hash::{DefaultHasher, Hash, Hasher};

use serde_json::Value;

use super::save_window_if_changed;
use crate::{RestoreHost, RestoreRoute, RestoreTab, RestoreVersions};

fn hot_side_ids<'a>(tabs: &'a [RestoreTab], route: &'a RestoreRoute) -> Vec<&'a str> {
    let mut ids: Vec<&str> = tabs.iter().map(|t| t.id.as_str()).collect();
    if let RestoreRoute::Session { id, .. } = route { ids.push(id.as_str()); }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn hash_hot_ids(ids: &[&str]) -> u64 {
    let mut h = DefaultHasher::new();
    ids.hash(&mut h);
    h.finish()
}

/// Order-independent hash of the session/tab IDs classified as `hot` (stored in `side` instead
/// of `side.rest`): switching between two already-open tabs leaves this unchanged.
pub(crate) fn hot_side_hash(tabs: &[RestoreTab], route: &RestoreRoute) -> u64 {
    hash_hot_ids(&hot_side_ids(tabs, route))
}

/// Maximum number of non-hot (closed/historical) session entries persisted in `side.rest`.
/// Open tabs and the active routed session live in `side` and never count against this cap.
/// At ~330 B/entry (3,600 sessions made `side.rest` 1.2 MB), 150 keeps the row under ~60 KiB
/// while retaining recently closed, drafted, pinned, and recently updated sessions.
pub const SIDE_REST_MAX_SESSIONS: usize = 150;

/// Extended host boundary for zero-`Value` native `SideState` stamping, top-`N` selection,
/// off-UI `SideSnapshot` JSON serialization, and liveness-cached preview polling, keeping
/// `opencode-feature-restore` free of any cross-feature dependency on `opencode-feature-panels`.
pub trait RestoreSideHost: RestoreHost {
    fn as_restore_host(&self) -> &dyn RestoreHost;
    fn as_restore_host_mut(&mut self) -> &mut dyn RestoreHost;

    /// Persists the hot `"side"` row for session keys matching `is_hot`.
    /// When `sync == false`, stamps `&SideState` directly (0 allocations when unchanged) and
    /// serializes a cloned `SideSnapshot` off the UI thread when dirty.
    /// When `sync == true`, serializes and writes synchronously for close/quit durability.
    /// Returns `true` when a write was dispatched or committed.
    fn persist_hot_side(&mut self, is_hot: &dyn Fn(&str) -> bool, sync: bool) -> bool;

    /// Persists the bounded cold `"side.rest"` row (`<= SIDE_REST_MAX_SESSIONS`) for keys
    /// matching `is_rest`. Returns `(verified_stamp, wrote)`.
    fn persist_rest_side(
        &mut self,
        is_rest: &dyn Fn(&str) -> bool,
        sync: bool,
    ) -> (Option<(u64, u64)>, bool);

    /// Clears cached native `"side.rest"` stamp when the window is not yet hydrated.
    fn clear_side_persist_rest_cache(&self) {}

    /// Whether an async off-UI `"side"` or `"side.rest"` write is still in flight or uncommitted.
    fn has_pending_side_writes(&self) -> bool { false }

    /// Whether the latest async off-UI `"side"` or `"side.rest"` write was dropped/aborted before
    /// committing (e.g. worker spawn failure or panic) and must be retried.
    fn has_aborted_side_writes(&self) -> bool { false }

    /// Monotonic liveness version tuple covering `is_session_busy`, `is_cold_transcript`, and
    /// `has_pages_gap` inputs so `compute_preview_poll_stamp` skips `is_session_busy(id)`
    /// whenever route, checkout, transcript, and liveness versions are unchanged.
    fn preview_liveness_ver(&self) -> Option<[u64; 9]> { None }

    /// Last verified `preview_liveness_ver` paired with `Restore::preview_poll_stamp`.
    fn cached_preview_liveness_ver(&self) -> Option<[u64; 9]> { None }

    /// Updates the verified `preview_liveness_ver` paired with `Restore::preview_poll_stamp`.
    fn set_cached_preview_liveness_ver(&self, _ver: Option<[u64; 9]>) {}
}

fn entry_closed_ms(entry: &Value) -> Option<i64> {
    entry["closed"].as_array()?.iter().filter_map(|c| c["closedMs"].as_i64()).max()
}

/// Bounds `side.rest`'s `sessions` map to the [`SIDE_REST_MAX_SESSIONS`] highest-priority /
/// most-recent cold entries while preserving canonical ascending key order.
fn bound_side_rest(host: &dyn RestoreHost, mut value: Value) -> Value {
    let Some(sessions) = value.get_mut("sessions").and_then(Value::as_object_mut).filter(|s| s.len() > SIDE_REST_MAX_SESSIONS) else {
        return value;
    };
    // `closed_tabs_doc` is oldest-first; reverse so rank 0 is the most recently closed tab.
    let mut closed_rank = HashMap::new();
    for (rank, entry) in host.closed_tabs_doc().into_iter().rev().enumerate() {
        for id in [Some(entry.tab.session_id), entry.tab.route_session_id, entry.tab.route_parent_id].into_iter().flatten() {
            closed_rank.entry(id).or_insert(rank);
        }
    }
    let mut closed_draft_at: HashMap<String, i64> = HashMap::new();
    for item in host.closed_drafts_json().as_array().into_iter().flatten() {
        if let (Some(id), Some(at)) = (item["draftID"].as_str(), item["closedAt"].as_i64()) {
            closed_draft_at.entry(id.to_owned()).and_modify(|cur| *cur = (*cur).max(at)).or_insert(at);
        }
    }
    let pinned: HashSet<String> = host.sidebar_recent_json()["pins"].as_array().into_iter().flatten()
        .filter_map(|p| p.as_str()?.split_once('\0').and_then(|(_, id)| (!id.is_empty()).then(|| id.to_owned())))
        .collect();
    let routed_child = host.routed_child().map(|(_, sid)| sid);
    let r = host.restore();
    // Every map key is unique, so the rank tuple forms a strict total order and the selected
    // prefix of length `SIDE_REST_MAX_SESSIONS` is unique under `select_nth_unstable`.
    let mut ranked: Vec<_> = sessions.iter().enumerate()
        .map(|(idx, (k, entry))| {
            let key = k.as_str();
            let draft_at = closed_draft_at.get(key).copied();
            let tier = if routed_child.as_deref() == Some(key)
                || r.shown.as_deref() == Some(key)
                || r.drafts.contains_key(key)
                || r.parked.contains_key(key)
                || host.is_session_busy(key)
            {
                (0u8, 0usize)
            } else if let Some(&rank) = closed_rank.get(key) { (1, rank) }
            else if draft_at.is_some() { (2, 0) }
            else if pinned.contains(key) || host.has_transcript(key) { (3, 0) }
            else { (4, 0) };
            let recency = [host.session_updated(key), entry_closed_ms(entry), draft_at].into_iter().flatten().max();
            (tier, Reverse(recency), key, idx)
        })
        .collect();
    ranked.select_nth_unstable(SIDE_REST_MAX_SESSIONS);
    let mut keep = vec![false; sessions.len()];
    for &(_, _, _, idx) in &ranked[..SIDE_REST_MAX_SESSIONS] { keep[idx] = true; }
    drop(ranked);
    let mut keep = keep.into_iter();
    sessions.retain(|_, _| keep.next().unwrap_or(false));
    value
}

pub(super) fn side_rest_json(host: &dyn RestoreHost, is_rest: &dyn Fn(&str) -> bool) -> Value {
    bound_side_rest(host, host.side_json_where(is_rest))
}

pub(super) fn clear_side_rest_cache(r: &crate::Restore) {
    r.side_rest_stamp.set(None);
    r.side_rest_ver.set(None);
    r.side_rest_dirty.set(false);
}

/// Latches `side_rest_dirty` whenever `tabs` mutates or `route` leaves the last persisted hot set
/// between debounced flushes, so a session entering and leaving the hot set before
/// `PersistDebounce` flushes can never skip `side_stamp_where(&is_rest)`.
pub(super) fn note_hot_versions(host: &dyn RestoreHost, v: RestoreVersions) {
    let r = host.restore();
    let cur = (v.tabs, v.route);
    let Some((prev_tabs, prev_route)) = r.last_seen_hot_ver.replace(Some(cur)) else { return };
    if prev_tabs != v.tabs {
        r.side_rest_dirty.set(true);
    } else if prev_route != v.route && !r.side_rest_dirty.get() {
        let (tabs, route) = (host.tabs(), host.route());
        if r.hot_side_hash.get() != Some(hot_side_hash(&tabs, &route)) {
            r.side_rest_dirty.set(true);
        }
    }
}

pub(super) fn sync_side_restore(host: &mut dyn RestoreHost, prev: Option<RestoreVersions>, v: RestoreVersions, deferred: bool, now: bool) {
    let side_or_hydration = prev.is_none_or(|p| p.side != v.side || p.hydrated != v.hydrated);
    let hot_inputs_changed = prev.is_none_or(|p| p.tabs != v.tabs || p.route != v.route);
    let rest_dirty = host.restore().side_rest_dirty.get();
    if !deferred && !side_or_hydration && !hot_inputs_changed && !rest_dirty { return; }
    if !now && host.side_resizing() {
        let r = host.restore();
        r.side_deferred.set(true);
        if !v.hydrated || prev.is_none_or(|p| !p.hydrated) { clear_side_rest_cache(r); }
        return;
    }
    let (tabs, route) = (host.tabs(), host.route());
    let ids = hot_side_ids(&tabs, &route);
    let hash = hash_hot_ids(&ids);
    let hot_changed = host.restore().hot_side_hash.get() != Some(hash);
    if deferred || side_or_hydration || hot_changed || rest_dirty {
        let is_hot = |k: &str| ids.binary_search(&k).is_ok();
        let side = host.side_json_where(&is_hot);
        save_window_if_changed(host, "side", side);
        if v.hydrated {
            let is_rest = |k: &str| !is_hot(k);
            let newly_hydrated = prev.is_none_or(|p| !p.hydrated);
            let snap = host.take_side_resize_only(&is_hot);
            let r = host.restore();
            // Skip cold-row hashing only when `SIDE` did not mutate at all or every mutation
            // since the last verified `side.rest` baseline was a proven hot-only resize write
            // (a `shared_open` or non-resize mutation advances `cv` without advancing `cb`).
            let hot_only_resize = snap.zip(r.side_rest_ver.get()).is_some_and(
                |((cv, cb, all_hot), (bv, bb))| all_hot && cv.wrapping_sub(bv) == cb.wrapping_sub(bb),
            );
            let side_unchanged = prev.is_some_and(|p| p.side == v.side);
            let skip_rest = !now
                && !newly_hydrated
                && !hot_changed
                && !r.side_rest_dirty.get()
                && r.side_rest_stamp.get().is_some()
                && (side_unchanged || hot_only_resize);
            let ver = snap.map(|(cv, cb, _)| (cv, cb));
            if skip_rest {
                if ver.is_some() { r.side_rest_ver.set(ver); }
            } else {
                // `side_stamp_where(&is_rest)` filters `sessions` by `!is_hot(k)`, so any session
                // with persisted panel state moving into or out of `hot` alters the kept count and
                // digest; sessions absent from `sessions` do not affect `to_json_where(&is_rest)`.
                let rest_stamp = host.side_stamp_where(&is_rest);
                if newly_hydrated || rest_stamp.is_none() || host.restore().side_rest_stamp.get() != rest_stamp {
                    let side_rest = side_rest_json(host, &is_rest);
                    save_window_if_changed(host, "side.rest", side_rest);
                    host.restore().side_rest_stamp.set(rest_stamp);
                }
                let r = host.restore();
                r.side_rest_ver.set(rest_stamp.and(ver));
                r.side_rest_dirty.set(false);
            }
        } else {
            clear_side_rest_cache(host.restore());
        }
        host.restore().hot_side_hash.set(Some(hash));
    }
    host.restore().side_deferred.set(false);
}

/// Native `SideState` counterpart of [`sync_side_restore`]: checks structural stamps directly
/// over `&SideState`, selects top [`SIDE_REST_MAX_SESSIONS`] cold keys without building
/// `serde_json::Value` DOMs, and offloads JSON serialization of dirty snapshots to a worker thread.
pub(super) fn sync_side_restore_native(
    host: &mut dyn RestoreSideHost,
    prev: Option<RestoreVersions>,
    v: RestoreVersions,
    deferred: bool,
    now: bool,
) {
    let side_or_hydration = prev.is_none_or(|p| p.side != v.side || p.hydrated != v.hydrated);
    let hot_inputs_changed = prev.is_none_or(|p| p.tabs != v.tabs || p.route != v.route);
    let rest_dirty = host.restore().side_rest_dirty.get();
    let aborted = host.has_aborted_side_writes();
    let force_side = deferred || aborted || (now && host.has_pending_side_writes());
    if !force_side && !side_or_hydration && !hot_inputs_changed && !rest_dirty { return; }
    if !now && host.side_resizing() {
        let r = host.restore();
        r.side_deferred.set(true);
        if !v.hydrated || prev.is_none_or(|p| !p.hydrated) {
            clear_side_rest_cache(r);
            host.clear_side_persist_rest_cache();
        }
        return;
    }
    let (tabs, route) = (host.tabs(), host.route());
    let ids = hot_side_ids(&tabs, &route);
    let hash = hash_hot_ids(&ids);
    let hot_changed = host.restore().hot_side_hash.get() != Some(hash);
    if force_side || side_or_hydration || hot_changed || rest_dirty {
        let is_hot = |k: &str| ids.binary_search(&k).is_ok();
        if host.persist_hot_side(&is_hot, now) {
            host.restore().written.borrow_mut().keys.remove("side");
        }
        if v.hydrated {
            let is_rest = |k: &str| !is_hot(k);
            let newly_hydrated = prev.is_none_or(|p| !p.hydrated);
            let snap = host.take_side_resize_only(&is_hot);
            let r = host.restore();
            // Skip cold-row hashing only when `SIDE` did not mutate at all or every mutation
            // since the last verified `side.rest` baseline was a proven hot-only resize write
            // (a `shared_open` or non-resize mutation advances `cv` without advancing `cb`).
            let hot_only_resize = snap.zip(r.side_rest_ver.get()).is_some_and(
                |((cv, cb, all_hot), (bv, bb))| all_hot && cv.wrapping_sub(bv) == cb.wrapping_sub(bb),
            );
            let side_unchanged = prev.is_some_and(|p| p.side == v.side);
            let skip_rest = !now
                && !aborted
                && !newly_hydrated
                && !hot_changed
                && !r.side_rest_dirty.get()
                && r.side_rest_stamp.get().is_some()
                && (side_unchanged || hot_only_resize);
            let ver = snap.map(|(cv, cb, _)| (cv, cb));
            if skip_rest {
                if ver.is_some() { r.side_rest_ver.set(ver); }
            } else {
                let (rest_stamp, wrote) = host.persist_rest_side(&is_rest, now);
                let r = host.restore();
                if wrote {
                    r.written.borrow_mut().keys.remove("side.rest");
                }
                r.side_rest_stamp.set(rest_stamp);
                r.side_rest_ver.set(rest_stamp.and(ver));
                r.side_rest_dirty.set(false);
            }
        } else {
            clear_side_rest_cache(host.restore());
            host.clear_side_persist_rest_cache();
        }
        host.restore().hot_side_hash.set(Some(hash));
    }
    host.restore().side_deferred.set(false);
}

/// Syncs hot (`browser.tabs`) and, once hydrated, cold (`browser.tabs.rest`) browser tabs plus
/// lazy favicons (`browser.tabs.icons`), skipping JSON serialization whenever structural content
/// stamps match. Never writes cold rows before hydration completes.
pub(super) fn sync_browser_tabs_restore(
    host: &mut dyn RestoreHost,
    prev: Option<RestoreVersions>,
    v: RestoreVersions,
    now: bool,
) {
    let inputs_changed = prev.is_none_or(|p| {
        p.browser != v.browser
            || p.side != v.side
            || p.tabs != v.tabs
            || p.route != v.route
            || p.hydrated != v.hydrated
    });
    if !now && !inputs_changed {
        return;
    }
    let (tabs, route) = (host.tabs(), host.route());
    let ids = hot_side_ids(&tabs, &route);
    let is_hot = |k: &str| ids.binary_search(&k).is_ok();
    let hot_stamp = host.browser_tabs_stamp_where(&is_hot);
    if now || hot_stamp.is_none() || host.restore().browser_hot_stamp.get() != hot_stamp {
        let val = host.browser_tabs_json_where(&is_hot);
        save_window_if_changed(host, "browser.tabs", val);
        host.restore().browser_hot_stamp.set(hot_stamp);
    }
    if v.hydrated {
        let newly_hydrated = prev.is_none_or(|p| !p.hydrated);
        let is_rest = |k: &str| !is_hot(k);
        let rest_stamp = host.browser_tabs_stamp_where(&is_rest);
        if now || newly_hydrated || rest_stamp.is_none() || host.restore().browser_rest_stamp.get() != rest_stamp {
            let val = host.browser_tabs_json_where(&is_rest);
            save_window_if_changed(host, "browser.tabs.rest", val);
            host.restore().browser_rest_stamp.set(rest_stamp);
        }
        let icons_stamp = host.browser_tabs_icons_stamp();
        if now || newly_hydrated || icons_stamp.is_none() || host.restore().browser_icons_stamp.get() != icons_stamp {
            let val = host.browser_tabs_icons_json();
            save_window_if_changed(host, "browser.tabs.icons", val);
            host.restore().browser_icons_stamp.set(icons_stamp);
        }
    } else {
        let r = host.restore();
        r.browser_rest_stamp.set(None);
        r.browser_icons_stamp.set(None);
    }
}
