//! Live persistence and incremental row diffing for restored window and shared global state.
//!
//! Every poll checks a cheap hash stamp ([`restore_stamp`]) and, only when something changed,
//! writes solely the window rows (`opencode.window.<id>.dat`), shared global keys
//! (`opencode.global.dat`), and per-tab draft documents that actually differ from what was last
//! persisted.

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::TabKey;
use opencode_kit::servers::key::Route as Page;
use opencode_runtime::composer_mode::Mode;
use opencode_servers::tabs::ClosedTab;
use serde_json::{Value, json};

use crate::draft_stamp::drafts_stamp;
use crate::state::{
    Digest, PersistDebounce, PersistDebounceEffect, PersistDebounceEvent, RouteDraftDebounce,
    RouteDraftDebounceEffect, RouteDraftDebounceEvent, digest_str, digest_value, organize_expanded_sorted,
};
use crate::{GLOBAL, RestoreHost, RestoreRoute, RestoreTab, RestoreVersions, doc, draft_doc, hydrated, parked, undo};

/// The page as Desktop's last active URL keeps it (`route-storage.ts`): Settings, while open, is
/// the page (`/settings?tab=`), whatever it was opened over.
fn page_href(host: &dyn RestoreHost) -> String {
    if host.settings_open() { return Page::Settings(Some(host.settings_page_id().to_owned())).href(); }
    match host.route() {
        RestoreRoute::Home => Page::Home,
        RestoreRoute::Draft(id) => Page::Draft(id),
        RestoreRoute::Session { server, id } => Page::Session { server, session_id: id },
    }
    .href()
}

fn tabs_recent_json(host: &dyn RestoreHost) -> Value {
    let routed = host.routed_child();
    let key = routed.as_ref().map(|(uid, _)| uid.clone())
        .or_else(|| host.current_tab_uid())
        .or_else(|| host.home_return_tab().map(str::to_owned))
        .and_then(|uid| host.tab_key_by_uid(&uid))
        .map(|k| k.encode());
    let target = host.last_project().map(|(server, directory)| json!({ "server": server, "directory": directory }));
    let mut recent = json!({ "key": key, "target": target });
    // A subagent's page: the session routed in that tab, as Desktop keeps it on the tab itself
    // (`routeSessionId`, `packages/app/src/shell/tabs/tabs.tsx`). Without it `key` may be the tab
    // Home returns to, which says nothing of the page: a launch takes a page's tab from here only.
    if let (Some((_, session)), true) = (routed, key.is_some()) { recent["routeSessionId"] = json!(session); }
    recent
}

fn tabs_closed_json(host: &dyn RestoreHost) -> Value {
    closed_json(&host.closed_tabs_doc(), &host.restore().unread_closed)
}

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

fn side_rest_json(host: &dyn RestoreHost, is_rest: &dyn Fn(&str) -> bool) -> Value {
    bound_side_rest(host, host.side_json_where(is_rest))
}

#[derive(Clone, Copy)]
struct WindowEntry(&'static str, fn(&dyn RestoreHost) -> Value);

#[derive(Clone, Copy)]
struct GlobalEntry {
    key: &'static str,
    changed: fn(RestoreVersions, RestoreVersions) -> bool,
    build: fn(&dyn RestoreHost) -> Value,
}

/// Every window's shared rows (Desktop's global `layout` sidebar & `tabsSidebarWidth`,
/// `sidebar.inbox`, `sidebar.organize`, `sidebar.view`, `sidebar.recent`).
fn global_entries() -> [GlobalEntry; 6] {
    [
        GlobalEntry { key: "layout.sidebar", changed: |p, v| p.sidebar_open != v.sidebar_open, build: |h| json!({ "opened": h.sidebar_open() }) },
        GlobalEntry { key: "layout.tabsSidebarWidth", changed: |p, v| p.sidebar_w != v.sidebar_w, build: |h| json!(h.sidebar_width()) },
        GlobalEntry {
            key: "sidebar.inbox",
            changed: |p, v| p.restore != v.restore,
            build: |h| { let r = h.restore(); r.inbox.to_json_with_cutoffs(r.inbox_server_cutoffs.as_ref()) },
        },
        GlobalEntry { key: "sidebar.organize", changed: |p, v| p.project_state != v.project_state, build: organize_json_of },
        GlobalEntry { key: "sidebar.view", changed: |p, v| p.project_state != v.project_state, build: |h| h.sidebar_view_json() },
        GlobalEntry { key: "sidebar.recent", changed: |p, v| p.project_state != v.project_state, build: |h| h.sidebar_recent_json() },
    ]
}

/// The window's own rows (Desktop's `opencode.window.<id>.dat` keys) as they stand. The side
/// panels of sessions with a tab open here are `side` (in the boot record, the first frame
/// draws them); up to [`SIDE_REST_MAX_SESSIONS`] other sessions' are `side.rest`, read after
/// it, so neither row grows without bound (3,600 sessions made `side.rest` 1.2 MB).
fn window_keys(host: &dyn RestoreHost) -> [(&'static str, Value); 6] {
    let tabs = host.tabs();
    let route = host.route();
    let hot = |k: &str| tabs.iter().any(|t| t.id == k) || matches!(&route, RestoreRoute::Session { id, .. } if id == k);
    [
        ("lastActiveUrl", json!(page_href(host))),
        ("tabs.recent", tabs_recent_json(host)),
        ("side", host.side_json_where(&hot)),
        ("side.rest", side_rest_json(host, &|k| !hot(k))),
        ("tabs.closed", tabs_closed_json(host)),
        ("rune.closedDrafts", host.closed_drafts_json()),
    ]
}

fn global_keys(host: &dyn RestoreHost) -> [(&'static str, Value); 6] {
    global_entries().map(|e| (e.key, (e.build)(host)))
}

fn encode_shown_draft(host: &dyn RestoreHost, k: &str) -> Option<String> {
    let r = host.restore();
    let pending = r.blobs.pending_for(k);
    if let Some((stash, context, mode)) = host.active_queue_edit_stash(k) {
        let parts = parked::stash_parts(&stash, &context);
        draft_doc::encode(&stash.entry.text, mode == Mode::Shell, parts, &r.blobs, pending)
    } else {
        let parts = parked::composer_parts(host);
        draft_doc::encode(&host.composer().text, host.composer_mode() == Mode::Shell, parts, &r.blobs, pending)
    }
}

/// Each draft's document under its tab's key (`draft:<id>`, or the session's server and
/// route): its text, its mode when it is shell, and the rest of it (`draft_doc`), so a draft
/// comes back as it was left, empty or not. A draft with nothing in it has none.
fn drafts_now(host: &dyn RestoreHost) -> HashMap<String, String> {
    let r = host.restore();
    let mut drafts: HashMap<String, (String, Mode)> = r.drafts.iter().map(|(k, t)| (k.clone(), (t.clone(), Mode::Normal))).collect();
    for k in r.parked.keys().chain(r.blobs_pending()) {
        drafts.entry(k.clone()).or_insert_with(|| (String::new(), Mode::Normal));
    }
    for (k, mode) in host.parked_composer_modes() {
        drafts.entry(k).or_insert_with(|| (String::new(), Mode::Normal)).1 = mode;
    }
    let shown = r.shown.as_deref();
    let mut out: HashMap<String, String> = drafts.into_iter()
        .filter(|(k, _)| shown != Some(k.as_str()))
        .filter_map(|(k, (text, mode))| {
            let parts = r.parked.get(&k).map(draft_doc::Parts::of);
            let v = draft_doc::encode(&text, mode == Mode::Shell, parts, &r.blobs, r.blobs.pending_for(&k))?;
            Some((draft_tab_key(host, &k).encode(), v))
        })
        .collect();
    if let Some(k) = shown && let Some(v) = encode_shown_draft(host, k) {
        out.insert(draft_tab_key(host, k).encode(), v);
    }
    out
}

/// Every draft's document as it stands, by tab key: what a closed window keeps (`windows::reopen`).
pub fn draft_documents(host: &dyn RestoreHost) -> HashMap<String, String> { drafts_now(host) }

/// Records content digests of what stands now as written: the rows read at launch.
pub(crate) fn note_written(host: &dyn RestoreHost) {
    let keys: HashMap<&'static str, Digest> = window_keys(host)
        .into_iter()
        .chain(global_keys(host))
        .map(|(k, v)| (k, digest_value(&v)))
        .collect();
    let drafts: HashMap<String, Digest> = drafts_now(host).into_iter().map(|(k, v)| (k, digest_str(&v))).collect();
    let r = host.restore();
    {
        let mut written = r.written.borrow_mut();
        written.keys = keys;
        written.drafts.extend(drafts);
    }
    clear_side_rest_cache(r);
    r.side_deferred.set(false);
    r.drafts_stamp.set(None);
}

/// The document draft `key`'s words are kept in (none in a window without an id, which keeps
/// no drafts): the outbox clears it in the same transaction as the prompt's first row.
pub fn draft_document_of(host: &dyn RestoreHost, key: &str) -> Option<String> {
    let id = host.window_id();
    (!id.is_empty()).then(|| opencode_storage::draft_document(id, &draft_tab_key(host, key).encode()))
}

/// The tab key draft `key` is kept under: a draft tab's, or its session's on its server.
pub fn draft_tab_key(host: &dyn RestoreHost, key: &str) -> TabKey {
    if let Some(tab_key) = host.tab_key_by_id(key) { return tab_key; }
    if key.starts_with("draft_") { return TabKey::draft(key); }
    let server = match host.route() {
        RestoreRoute::Session { server, id } if id == key => server,
        _ => host.current_server(),
    };
    TabKey::session(server, key)
}

pub(crate) fn restore_stamp(host: &dyn RestoreHost) -> u64 {
    let mut h = DefaultHasher::new();
    let r = host.restore();
    let composer = host.composer();
    let shown_stash = r.shown.as_deref().and_then(|k| host.active_queue_edit_stash(k));
    let (shown_text, shown_mode) = match &shown_stash {
        Some((stash, _, mode)) => (stash.entry.text.as_str(), *mode),
        None => (composer.text.as_str(), host.composer_mode()),
    };
    host.last_project().hash(&mut h);
    (
        host.route(), host.sidebar_open(), host.sidebar_width().to_bits(), shown_text, shown_mode,
        shown_stash.is_some(), host.closed_tabs_stamp(), r.inbox, &r.inbox_server_cutoffs,
        r.drafts.len(), r.shown.as_deref(),
    ).hash(&mut h);
    // The rest of the shown draft and what the parked ones hold (`draft_doc`).
    (
        composer.range(), host.attach_files().len(), host.attach_paths().len(), host.attach_context().len(),
        host.quote_revision(), r.parked.len(), r.blobs.revision,
        host.settings_open().then(|| host.settings_page_id()),
        host.side_stamp(), host.organize_collapsed(),
        host.sidebar_recent_pins_stamp(), host.sidebar_view_stamp(),
    ).hash(&mut h);
    if let Some(expanded) = host.organize_expanded() { organize_expanded_sorted(expanded).hash(&mut h); }
    if let Some(order) = host.organize_order() { order.hash(&mut h); }
    h.finish()
}

fn save_window_if_changed(host: &mut dyn RestoreHost, key: &'static str, value: Value) {
    let digest = digest_value(&value);
    if host.restore().written.borrow().keys.get(key) != Some(&digest) {
        doc::save_window_key(host, key, &value);
        host.restore().written.borrow_mut().keys.insert(key, digest);
    }
}

fn save_window_entries(host: &mut dyn RestoreHost, entries: &[WindowEntry]) {
    for &WindowEntry(key, build) in entries {
        let val = build(host);
        save_window_if_changed(host, key, val);
    }
}

fn save_global_if_changed(host: &mut dyn RestoreHost, key: &'static str, value: Value) {
    let digest = digest_value(&value);
    if host.restore().written.borrow().keys.get(key) == Some(&digest) { return; }
    match key.split_once('.') {
        Some(("layout", "sidebar")) => {
            // Keep legacy `layout.sidebar.width` untouched; vertical tabs width lives in `tabsSidebarWidth`.
            let opened = value["opened"].as_bool().unwrap_or(false);
            host.storage_update_json(GLOBAL, "layout", &mut |m| {
                let entry = m.entry("sidebar").or_insert_with(|| json!({}));
                if let Some(obj) = entry.as_object_mut() { obj.insert("opened".to_owned(), json!(opened)); }
                else { *entry = json!({ "opened": opened }); }
            });
        }
        Some(("layout", sub)) => {
            let mut slot = Some((sub.to_owned(), value));
            host.storage_update_json(GLOBAL, "layout", &mut |m| {
                if let Some((k, v)) = slot.take() { m.insert(k, v); }
            });
        }
        _ => host.storage_set_json(GLOBAL, key, &value),
    }
    host.restore().written.borrow_mut().keys.insert(key, digest);
}

fn clear_persisted_draft(host: &mut dyn RestoreHost, tab: &TabKey) {
    doc::save_window_draft(host, tab, None);
    undo::forget_undo(host, tab);
}

fn sync_all_drafts(host: &mut dyn RestoreHost) {
    let drafts = drafts_now(host);
    let gone: Vec<String> = host.restore().written.borrow().drafts.keys().filter(|k| !drafts.contains_key(*k)).cloned().collect();
    for key in gone {
        host.restore().written.borrow_mut().drafts.remove(&key);
        if let Some(tab) = TabKey::parse(&key) { clear_persisted_draft(host, &tab); }
    }
    for (key, draft) in drafts {
        let digest = digest_str(&draft);
        if host.restore().written.borrow().drafts.get(&key) != Some(&digest) {
            if let Some(tab) = TabKey::parse(&key) { doc::save_window_draft(host, &tab, Some(draft)); }
            host.restore().written.borrow_mut().drafts.insert(key, digest);
        }
    }
}

fn sync_active_draft(host: &mut dyn RestoreHost) {
    let Some(k) = host.restore().shown.clone() else { return };
    let tab = draft_tab_key(host, &k);
    let encoded_key = tab.encode();
    match encode_shown_draft(host, &k) {
        Some(draft) => {
            let digest = digest_str(&draft);
            if host.restore().written.borrow().drafts.get(&encoded_key) != Some(&digest) {
                doc::save_window_draft(host, &tab, Some(draft));
                let r = host.restore();
                r.written.borrow_mut().drafts.insert(encoded_key, digest);
                r.drafts_stamp.set(None);
            }
        }
        None if host.restore().written.borrow().drafts.contains_key(&encoded_key) => {
            let r = host.restore();
            r.written.borrow_mut().drafts.remove(&encoded_key);
            r.drafts_stamp.set(None);
            clear_persisted_draft(host, &tab);
        }
        _ => {}
    }
}

fn sync_exit_route_if_changed(host: &mut dyn RestoreHost, route_ver: u64) {
    if host.restore().exit_route_ver.get() != Some(route_ver) {
        let active = host.active_session_id().map(str::to_owned);
        host.set_active_exit_session(active.as_deref());
        host.restore().exit_route_ver.set(Some(route_ver));
    }
}

fn step_cell<T: Copy, E, F>(cell: &Cell<T>, event: E, step: fn(&mut T, E) -> F) -> F {
    let mut state = cell.get();
    let effect = step(&mut state, event);
    cell.set(state);
    effect
}

fn mark_debounce_flushed(r: &crate::Restore) {
    RouteDraftDebounce::reset(&r.route_draft_debounce);
    step_cell(&r.debounce, PersistDebounceEvent::Flushed, PersistDebounce::step);
}

fn clear_side_rest_cache(r: &crate::Restore) {
    r.side_rest_stamp.set(None);
    r.side_rest_ver.set(None);
}

fn route_recent_key(v: RestoreVersions) -> [u64; 9] {
    [v.route, v.tabs, v.home_return, v.home_state, v.settings_screen, v.settings_pages, v.sessions, v.checkout, v.launch]
}

fn composer_key(v: RestoreVersions) -> (u64, u64, u64, u64) {
    (v.composer, v.attach, v.quote, v.add_menu)
}

fn full_drafts_key(v: RestoreVersions) -> (u64, u64, u64, u64, bool) {
    (v.restore, v.tabs, v.route, v.checkout, v.hydrated)
}

fn full_drafts_changed(a: RestoreVersions, b: RestoreVersions) -> bool {
    (a.restore, a.tabs, a.route, a.checkout) != (b.restore, b.tabs, b.route, b.checkout)
}

fn sync_all_drafts_stamped(host: &mut dyn RestoreHost, force: bool) {
    let stamp = drafts_stamp(host);
    if force || stamp.is_none() || host.restore().drafts_stamp.get() != stamp {
        sync_all_drafts(host);
        host.restore().drafts_stamp.set(stamp);
    }
}

fn sync_side_restore(host: &mut dyn RestoreHost, prev: Option<RestoreVersions>, v: RestoreVersions, deferred: bool, now: bool) {
    let side_or_hydration = prev.is_none_or(|p| p.side != v.side || p.hydrated != v.hydrated);
    let hot_inputs_changed = prev.is_none_or(|p| p.tabs != v.tabs || p.route != v.route);
    if !deferred && !side_or_hydration && !hot_inputs_changed { return; }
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
    if deferred || side_or_hydration || hot_changed {
        let is_hot = |k: &str| ids.binary_search(&k).is_ok();
        let side = host.side_json_where(&is_hot);
        save_window_if_changed(host, "side", side);
        if v.hydrated {
            let is_rest = |k: &str| !is_hot(k);
            let newly_hydrated = prev.is_none_or(|p| !p.hydrated);
            let snap = host.take_side_resize_only(&is_hot);
            let r = host.restore();
            let resize_only_ok = !newly_hydrated && !hot_changed && r.side_rest_stamp.get().is_some()
                && snap.zip(r.side_rest_ver.get()).is_some_and(|((cv, cb, all_hot), (pv, pb))| {
                    all_hot && cv.checked_sub(pv).is_some_and(|dv| cb.checked_sub(pb) == Some(dv))
                });
            let ver = snap.map(|(cv, cb, _)| (cv, cb));
            if resize_only_ok {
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
                host.restore().side_rest_ver.set(rest_stamp.and(ver));
            }
        } else {
            clear_side_rest_cache(host.restore());
        }
        host.restore().hot_side_hash.set(Some(hash));
    }
    host.restore().side_deferred.set(false);
}

fn poll_restore_versioned(host: &mut dyn RestoreHost, v: RestoreVersions, now: bool) {
    let prev = host.restore().versions.get();
    let deferred = host.restore().side_deferred.get();
    if prev == Some(v) && (!deferred || (!now && host.side_resizing())) { return; }
    sync_exit_route_if_changed(host, v.route);
    if !host.persists() {
        host.restore().versions.set(Some(v));
        return;
    }
    if prev.is_none_or(|p| route_recent_key(p) != route_recent_key(v)) {
        save_window_entries(host, &[WindowEntry("lastActiveUrl", |h| json!(page_href(h))), WindowEntry("tabs.recent", tabs_recent_json)]);
    }
    sync_side_restore(host, prev, v, deferred, now);
    // `unread_closed` only changes during `restore_ui` / `hydrate_restore`, both of which
    // invalidate `versions` to `None`.
    if v.hydrated && prev.is_none_or(|p| !p.hydrated || p.closed != v.closed) {
        save_window_entries(host, &[WindowEntry("tabs.closed", tabs_closed_json), WindowEntry("rune.closedDrafts", |h| h.closed_drafts_json())]);
    }
    for entry in global_entries() {
        if prev.is_none_or(|p| (entry.changed)(p, v)) {
            let val = (entry.build)(host);
            save_global_if_changed(host, entry.key, val);
        }
    }
    // Force a full sync on hydration transitions (`Loading -> Done` calls `take_drafts` without
    // calling `invalidate_stamp`, overwriting `written.drafts` for skipped in-memory keys).
    let hydrated_changed = prev.is_none_or(|p| p.hydrated != v.hydrated);
    if hydrated_changed || prev.is_none_or(|p| full_drafts_changed(p, v)) {
        sync_all_drafts_stamped(host, hydrated_changed);
    } else if prev.is_some_and(|p| composer_key(p) != composer_key(v)) {
        sync_active_draft(host);
    }
    // Re-read after our own `written` writes so recording the stamp via `Cell` settles next poll.
    let after = host.restore_versions();
    let r = host.restore();
    r.versions.set(after);
    r.full_drafts_ver.set(after.map(full_drafts_key));
    r.last_seen_route.set(after.map(|a| a.route));
    RouteDraftDebounce::reset(&r.route_draft_debounce);
}

/// Journals typed composer draft edits and deletions immediately while layout/tab/side rows wait
/// for [`PersistDebounce`], and coalesces route-switch-driven draft stamps over 250 ms.
fn flush_drafts_immediate(
    host: &mut dyn RestoreHost,
    v: &mut RestoreVersions,
    persisted: &mut Option<RestoreVersions>,
    now: f64,
    tx: &mut rune::Tx,
) {
    let prev_seen_route = host.restore().last_seen_route.replace(Some(v.route));
    let Some(mut prev) = *persisted else { return };
    if prev.hydrated != v.hydrated { return; }
    let full_dirty = full_drafts_changed(prev, *v) && host.restore().full_drafts_ver.get() != Some(full_drafts_key(*v));
    let active_dirty = composer_key(prev) != composer_key(*v);
    if !full_dirty && !active_dirty {
        return RouteDraftDebounce::reset(&host.restore().route_draft_debounce);
    }
    let route_moved = prev_seen_route.is_some_and(|r| r != v.route);
    let route_pending = host.restore().route_draft_debounce.get().is_pending();
    if full_dirty && (route_moved || route_pending) {
        let event = RouteDraftDebounceEvent::RouteDirty { route: v.route, composer: composer_key(*v), now };
        match step_cell(&host.restore().route_draft_debounce, event, RouteDraftDebounce::step) {
            RouteDraftDebounceEffect::Skip => return,
            RouteDraftDebounceEffect::WakeAt(at) => { tx.wake_at(at); return; }
            RouteDraftDebounceEffect::FlushNow => {}
        }
    } else {
        RouteDraftDebounce::reset(&host.restore().route_draft_debounce);
    }
    let restore_was_clean = prev.restore == v.restore;
    if full_dirty { sync_all_drafts_stamped(host, false); } else { sync_active_draft(host); }
    *v = host.restore_versions().unwrap_or(*v);
    (prev.composer, prev.attach, prev.quote, prev.add_menu) = composer_key(*v);
    if restore_was_clean { prev.restore = v.restore; }
    let r = host.restore();
    r.full_drafts_ver.set(Some(full_drafts_key(*v)));
    r.versions.set(Some(prev));
    *persisted = Some(prev);
}

/// Scheduled per-frame persistence tick: debounces expensive layout/tab/`side`/`side.rest`
/// serialization via `PersistDebounce` (1 s settle, 2 s max wait) while journaling typed composer
/// draft edits and deletions, crash-recovery route tracking, and draft blob uploads immediately.
/// Window hide, close (`save_on_close`), and quit (`save_on_quit`) call [`poll_restore_now`].
pub fn poll_restore_debounced(host: &mut dyn RestoreHost, now: f64, tx: &mut rune::Tx) {
    let persists = host.persists();
    let mut polled_blobs = false;
    if persists && host.restore().blobs.has_arrived() {
        draft_doc::poll_draft_files(host);
        polled_blobs = true;
    }
    let Some(mut v) = host.restore_versions() else { return poll_restore(host); };
    sync_exit_route_if_changed(host, v.route);
    if !persists {
        let r = host.restore();
        r.versions.set(Some(v));
        r.last_seen_route.set(Some(v.route));
        return mark_debounce_flushed(r);
    }
    let mut persisted = host.restore().versions.get();
    if !polled_blobs && persisted.is_none_or(|p| p.attach != v.attach || p.restore != v.restore) {
        draft_doc::poll_draft_files(host);
        v = host.restore_versions().unwrap_or(v);
    }
    flush_drafts_immediate(host, &mut v, &mut persisted, now, tx);
    let deferred_ready = host.restore().side_deferred.get() && !host.side_resizing();
    let event = PersistDebounceEvent::Poll { current: v, persisted, deferred_ready, now };
    match step_cell(&host.restore().debounce, event, PersistDebounce::step) {
        PersistDebounceEffect::Skip => {}
        PersistDebounceEffect::WakeAt(at) => tx.wake_at(at),
        PersistDebounceEffect::FlushNow => poll_restore_versioned(host, v, false),
    }
}

/// Immediate persistence check respecting active panel resize drags. Callers outside the
/// scheduled tick (`save_on_close`, `save_on_quit`, visibility hide) use [`poll_restore_now`]
/// after running `show_draft` and `hydrate_restore`.
pub fn poll_restore(host: &mut dyn RestoreHost) { poll_restore_mode(host, false); }

/// Like [`poll_restore`], but flushes `side` / `side.rest` unconditionally even while a panel
/// resize drag is active (used on visibility hide, window close, and app quit).
pub fn poll_restore_now(host: &mut dyn RestoreHost) { poll_restore_mode(host, true); }

fn poll_restore_mode(host: &mut dyn RestoreHost, now: bool) {
    mark_debounce_flushed(host.restore());
    if host.persists() { draft_doc::poll_draft_files(host); }
    if let Some(v) = host.restore_versions() { return poll_restore_versioned(host, v, now); }
    let route = host.route();
    host.set_active_exit_session(route.session_id());
    let stamp = restore_stamp(host);
    if host.restore().stamp.get() == Some(stamp) { return; }
    host.restore().stamp.set(Some(stamp));
    if !host.persists() { return; }
    let is_hydrated = hydrated(host);
    for (key, value) in window_keys(host) {
        // The closed tabs and the other sessions' panels on disk aren't in memory until the
        // window is hydrated.
        if is_hydrated || !matches!(key, "tabs.closed" | "rune.closedDrafts" | "side.rest") {
            save_window_if_changed(host, key, value);
        }
    }
    for (key, value) in global_keys(host) {
        save_global_if_changed(host, key, value);
    }
    sync_all_drafts(host);
}

/// `tabs.closed`, as the window keeps it, with the entries this build can't read after its own.
pub(crate) fn closed_json(closed: &[ClosedTab], unread: &[Value]) -> Value {
    closed.iter().map(ClosedTab::to_json).chain(unread.iter().cloned()).collect()
}

fn organize_json_of(host: &dyn RestoreHost) -> Value {
    let expanded_map: serde_json::Map<String, Value> = host.organize_expanded()
        .map(|set| organize_expanded_sorted(set).into_iter().map(|k| (k.clone(), Value::Bool(true))).collect())
        .unwrap_or_default();
    let order = host.organize_order().map(|o| json!(o)).unwrap_or_else(|| json!({}));
    json!({ "projectsCollapsed": host.organize_collapsed(), "expanded": expanded_map, "order": order })
}
