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
const SIDE_REST_MAX_SESSIONS: usize = 150;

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
            // Mutating an already-hot session's side panel cannot change `side.rest`; only
            // forced flushes, hydration, hot-set membership changes (including between debounces),
            // or an invalidated baseline can alter it.
            let skip_rest = !now
                && !newly_hydrated
                && !hot_changed
                && !r.side_rest_dirty.get()
                && r.side_rest_stamp.get().is_some();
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
