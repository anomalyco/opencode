//! Live persistence and incremental row diffing for restored window and shared global state.
//!
//! Every poll checks a cheap hash stamp ([`restore_stamp`]) and, only when something changed,
//! writes solely the window rows (`opencode.window.<id>.dat`), shared global keys
//! (`opencode.global.dat`), and per-tab draft documents that actually differ from what was last
//! persisted.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::TabKey;
use opencode_kit::servers::key::Route as Page;
use opencode_runtime::composer_mode::Mode;
use opencode_servers::tabs::ClosedTab;
use serde_json::{Value, json};

use crate::draft_stamp::drafts_stamp;
use crate::state::{PersistDebounceEffect, PersistDebounceEvent, organize_expanded_sorted};
use crate::{GLOBAL, RestoreHost, RestoreRoute, RestoreTab, RestoreVersions, doc, draft_doc, hydrated, parked, undo};

/// The page as Desktop's last active URL keeps it (`route-storage.ts`): Settings, while open, is
/// the page (`/settings?tab=`), whatever it was opened over.
fn page_href(host: &dyn RestoreHost) -> String {
    if host.settings_open() {
        return Page::Settings(Some(host.settings_page_id().to_owned())).href();
    }
    route_href(&host.route())
}

fn route_href(route: &RestoreRoute) -> String {
    match route {
        RestoreRoute::Home => Page::Home,
        RestoreRoute::Draft(id) => Page::Draft(id.clone()),
        RestoreRoute::Session { server, id } => Page::Session { server: server.clone(), session_id: id.clone() },
    }
    .href()
}

fn tabs_recent_json(host: &dyn RestoreHost) -> Value {
    let routed = host.routed_child();
    let key = routed
        .as_ref()
        .map(|(uid, _)| uid.clone())
        .or_else(|| host.current_tab_uid())
        .or_else(|| host.home_return_tab().map(str::to_owned))
        .and_then(|uid| host.tab_key_by_uid(&uid))
        .map(|k| k.encode());
    let target = host
        .last_project()
        .map(|(server, directory)| json!({ "server": server, "directory": directory }));
    let mut recent = json!({ "key": key, "target": target });
    // A subagent's page: the session routed in that tab, as Desktop keeps it on the tab itself
    // (`routeSessionId`, `packages/app/src/shell/tabs/tabs.tsx`). Without it `key` may be the tab
    // Home returns to, which says nothing of the page: a launch takes a page's tab from here only.
    if let (Some((_, session)), true) = (routed, key.is_some()) {
        recent["routeSessionId"] = json!(session);
    }
    recent
}

fn hot_side_ids<'a>(tabs: &'a [RestoreTab], route: &'a RestoreRoute) -> Vec<&'a str> {
    let mut ids: Vec<&str> = tabs.iter().map(|t| t.id.as_str()).collect();
    if let RestoreRoute::Session { id, .. } = route {
        ids.push(id.as_str());
    }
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

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct RestRank<'a> {
    tier: u8,
    closed_pos: usize,
    recency: Reverse<Option<i64>>,
    key: &'a str,
    idx: usize,
}

fn entry_closed_ms(entry: &Value) -> Option<i64> {
    entry
        .get("closed")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|c| c.get("closedMs").and_then(Value::as_i64))
        .max()
}

/// Bounds `side.rest`'s `sessions` map to the [`SIDE_REST_MAX_SESSIONS`] highest-priority /
/// most-recent cold entries while preserving canonical ascending key order.
fn bound_side_rest(host: &dyn RestoreHost, mut value: Value) -> Value {
    let Some(sessions) = value.get_mut("sessions").and_then(Value::as_object_mut) else {
        return value;
    };
    if sessions.len() <= SIDE_REST_MAX_SESSIONS {
        return value;
    }

    // `closed_tabs_doc` is oldest-first; reverse so rank 0 is the most recently closed tab.
    let mut closed_rank: HashMap<String, usize> = HashMap::new();
    for (rank, entry) in host.closed_tabs_doc().into_iter().rev().enumerate() {
        closed_rank.entry(entry.tab.session_id).or_insert(rank);
        if let Some(routed) = entry.tab.route_session_id {
            closed_rank.entry(routed).or_insert(rank);
        }
        if let Some(parent) = entry.tab.route_parent_id {
            closed_rank.entry(parent).or_insert(rank);
        }
    }

    let mut closed_draft_at: HashMap<String, i64> = HashMap::new();
    if let Some(arr) = host.closed_drafts_json().as_array() {
        for item in arr {
            if let (Some(id), Some(at)) = (
                item.get("draftID").and_then(Value::as_str),
                item.get("closedAt").and_then(Value::as_i64),
            ) {
                closed_draft_at.entry(id.to_owned()).and_modify(|cur| *cur = (*cur).max(at)).or_insert(at);
            }
        }
    }

    let mut pinned: HashSet<String> = HashSet::new();
    if let Some(pins) = host.sidebar_recent_json().get("pins").and_then(Value::as_array) {
        for pin in pins.iter().filter_map(Value::as_str) {
            if let Some((_, id)) = pin.split_once('\0')
                && !id.is_empty()
            {
                pinned.insert(id.to_owned());
            }
        }
    }

    let routed_child = host.routed_child().map(|(_, sid)| sid);
    let r = host.restore();

    let keep = {
        // Every map key is unique, so `RestRank` forms a strict total order and the selected
        // prefix of length `SIDE_REST_MAX_SESSIONS` is unique under `select_nth_unstable`.
        let mut ranked: Vec<RestRank<'_>> = sessions
            .iter()
            .enumerate()
            .map(|(idx, (k, entry))| {
                let key = k.as_str();
                let draft_at = closed_draft_at.get(key).copied();
                let (tier, closed_pos) = if routed_child.as_deref() == Some(key)
                    || r.shown.as_deref() == Some(key)
                    || r.drafts.contains_key(key)
                    || r.parked.contains_key(key)
                    || host.is_session_busy(key)
                {
                    (0, 0)
                } else if let Some(&rank) = closed_rank.get(key) {
                    (1, rank)
                } else if draft_at.is_some() {
                    (2, 0)
                } else if pinned.contains(key) || host.has_transcript(key) {
                    (3, 0)
                } else {
                    (4, 0)
                };
                let recency = [host.session_updated(key), entry_closed_ms(entry), draft_at]
                    .into_iter()
                    .flatten()
                    .max();
                RestRank { tier, closed_pos, recency: Reverse(recency), key, idx }
            })
            .collect();
        ranked.select_nth_unstable(SIDE_REST_MAX_SESSIONS);
        let mut mask = vec![false; sessions.len()];
        for entry in &ranked[..SIDE_REST_MAX_SESSIONS] {
            mask[entry.idx] = true;
        }
        mask
    };

    let mut idx = 0usize;
    sessions.retain(|_, _| {
        let kept = keep[idx];
        idx += 1;
        kept
    });
    value
}

fn side_rest_json(host: &dyn RestoreHost, is_rest: &dyn Fn(&str) -> bool) -> Value {
    bound_side_rest(host, host.side_json_where(is_rest))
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
        ("tabs.closed", closed_json(&host.closed_tabs_doc(), &host.restore().unread_closed)),
        ("rune.closedDrafts", host.closed_drafts_json()),
    ]
}

/// Every window's rows this one shares (Desktop's global `layout` sidebar & `tabsSidebarWidth`,
/// `sidebar.inbox`, `sidebar.organize`, `sidebar.view`, `sidebar.recent`).
fn global_keys(host: &dyn RestoreHost) -> [(&'static str, Value); 6] {
    [
        ("layout.sidebar", json!({ "opened": host.sidebar_open() })),
        ("layout.tabsSidebarWidth", json!(host.sidebar_width())),
        ("sidebar.inbox", host.restore().inbox.to_json_with_cutoffs(host.restore().inbox_server_cutoffs.as_ref())),
        ("sidebar.organize", organize_json_of(host)),
        ("sidebar.view", host.sidebar_view_json()),
        ("sidebar.recent", host.sidebar_recent_json()),
    ]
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
    let shown_stash = r.shown.as_deref().and_then(|k| host.active_queue_edit_stash(k));
    if let Some(k) = &r.shown {
        let entry = match &shown_stash {
            Some((stash, _, mode)) => (stash.entry.text.clone(), *mode),
            None => (host.composer().text.clone(), host.composer_mode()),
        };
        drafts.insert(k.clone(), entry);
    }
    drafts
        .into_iter()
        .filter_map(|(k, (text, mode))| {
            let parts = if r.shown.as_deref() == Some(k.as_str()) {
                match &shown_stash {
                    Some((stash, context, _)) => parked::stash_parts(stash, context),
                    None => parked::composer_parts(host),
                }
            } else {
                r.parked.get(&k).map(draft_doc::Parts::of)
            };
            let v = draft_doc::encode(&text, mode == Mode::Shell, parts, &r.blobs, r.blobs.pending_for(&k))?;
            Some((draft_tab_key(host, &k).encode(), v))
        })
        .collect()
}

/// Every draft's document as it stands, by tab key: what a closed window keeps (`windows::reopen`).
pub fn draft_documents(host: &dyn RestoreHost) -> HashMap<String, String> {
    drafts_now(host)
}

/// Records what stands now as written: the rows read at launch.
pub(crate) fn note_written(host: &mut dyn RestoreHost) {
    let keys: HashMap<&'static str, Value> = window_keys(host).into_iter().chain(global_keys(host)).collect();
    let drafts = drafts_now(host);
    let r = host.restore_mut();
    r.written.keys = keys;
    r.written.drafts.extend(drafts);
    r.side_rest_stamp.set(None);
    r.side_rest_ver.set(None);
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
    if let Some(tab_key) = host.tab_key_by_id(key) {
        return tab_key;
    }
    if key.starts_with("draft_") {
        return TabKey::draft(key);
    }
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
        host.route(),
        host.sidebar_open(),
        host.sidebar_width().to_bits(),
        shown_text,
        shown_mode,
        shown_stash.is_some(),
        host.closed_tabs_stamp(),
        r.inbox,
        &r.inbox_server_cutoffs,
    )
        .hash(&mut h);
    (r.drafts.len(), r.shown.as_deref()).hash(&mut h);
    // The rest of the shown draft and what the parked ones hold (`draft_doc`).
    (
        composer.range(),
        host.attach_files().len(),
        host.attach_paths().len(),
        host.attach_context().len(),
        host.quote_revision(),
    )
        .hash(&mut h);
    (r.parked.len(), r.blobs.revision).hash(&mut h);
    host.settings_open().then(|| host.settings_page_id()).hash(&mut h);
    host.side_stamp().hash(&mut h);
    host.organize_collapsed().hash(&mut h);
    if let Some(expanded) = host.organize_expanded() {
        organize_expanded_sorted(expanded).hash(&mut h);
    }
    if let Some(order) = host.organize_order() {
        order.hash(&mut h);
    }
    host.sidebar_recent_pins_stamp().hash(&mut h);
    host.sidebar_view_stamp().hash(&mut h);
    h.finish()
}

fn save_window_if_changed(host: &mut dyn RestoreHost, key: &'static str, value: Value) {
    if host.restore().written.keys.get(key) == Some(&value) {
        return;
    }
    doc::save_window_key(host, key, &value);
    host.restore_mut().written.keys.insert(key, value);
}

fn save_global_if_changed(host: &mut dyn RestoreHost, key: &'static str, value: Value) {
    if host.restore().written.keys.get(key) == Some(&value) {
        return;
    }
    match key.split_once('.') {
        Some(("layout", "sidebar")) => {
            // Keep legacy `layout.sidebar.width` untouched; vertical tabs width lives in `tabsSidebarWidth`.
            let opened = value["opened"].as_bool().unwrap_or(false);
            host.storage_update_json(GLOBAL, "layout", &mut |m| {
                let entry = m.entry("sidebar").or_insert_with(|| json!({}));
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert("opened".to_owned(), json!(opened));
                } else {
                    *entry = json!({ "opened": opened });
                }
            });
        }
        Some(("layout", sub)) => {
            let mut slot = Some((sub.to_owned(), value.clone()));
            host.storage_update_json(GLOBAL, "layout", &mut |m| {
                if let Some((k, v)) = slot.take() {
                    m.insert(k, v);
                }
            });
        }
        _ => host.storage_set_json(GLOBAL, key, &value),
    }
    host.restore_mut().written.keys.insert(key, value);
}

fn sync_all_drafts(host: &mut dyn RestoreHost) {
    let drafts = drafts_now(host);
    let gone: Vec<String> = host
        .restore()
        .written
        .drafts
        .keys()
        .filter(|k| !drafts.contains_key(*k))
        .cloned()
        .collect();
    for key in gone {
        host.restore_mut().written.drafts.remove(&key);
        if let Some(tab) = TabKey::parse(&key) {
            doc::save_window_draft(host, &tab, None);
            undo::forget_undo(host, &tab);
        }
    }
    for (key, draft) in drafts {
        if host.restore().written.drafts.get(&key) == Some(&draft) {
            continue;
        }
        if let Some(tab) = TabKey::parse(&key) {
            doc::save_window_draft(host, &tab, Some(draft.clone()));
        }
        host.restore_mut().written.drafts.insert(key, draft);
    }
}

fn sync_active_draft(host: &mut dyn RestoreHost) {
    let Some(k) = host.restore().shown.clone() else { return };
    let tab = draft_tab_key(host, &k);
    let encoded_key = tab.encode();
    let next = {
        let r = host.restore();
        if let Some((stash, context, mode)) = host.active_queue_edit_stash(&k) {
            let parts = parked::stash_parts(&stash, &context);
            draft_doc::encode(&stash.entry.text, mode == Mode::Shell, parts, &r.blobs, r.blobs.pending_for(&k))
        } else {
            let parts = parked::composer_parts(host);
            draft_doc::encode(&host.composer().text, host.composer_mode() == Mode::Shell, parts, &r.blobs, r.blobs.pending_for(&k))
        }
    };
    match next {
        Some(draft) => {
            if host.restore().written.drafts.get(&encoded_key) != Some(&draft) {
                doc::save_window_draft(host, &tab, Some(draft.clone()));
                let r = host.restore_mut();
                r.written.drafts.insert(encoded_key, draft);
                r.drafts_stamp.set(None);
            }
        }
        None => {
            if host.restore().written.drafts.contains_key(&encoded_key) {
                let r = host.restore_mut();
                r.written.drafts.remove(&encoded_key);
                r.drafts_stamp.set(None);
                doc::save_window_draft(host, &tab, None);
                undo::forget_undo(host, &tab);
            }
        }
    }
}

fn poll_restore_versioned(host: &mut dyn RestoreHost, v: RestoreVersions, now: bool) {
    let prev = host.restore().versions.get();
    let deferred = host.restore().side_deferred.get();
    if prev == Some(v) && (!deferred || (!now && host.side_resizing())) {
        return;
    }
    if host.restore().exit_route_ver.get() != Some(v.route) {
        let active = host.active_session_id().map(str::to_owned);
        host.set_active_exit_session(active.as_deref());
        host.restore().exit_route_ver.set(Some(v.route));
    }
    if !host.persists() {
        host.restore().versions.set(Some(v));
        return;
    }
    let route_recent_dirty = prev.is_none_or(|p| {
        p.route != v.route
            || p.tabs != v.tabs
            || p.home_return != v.home_return
            || p.home_state != v.home_state
            || p.settings_screen != v.settings_screen
            || p.settings_pages != v.settings_pages
            || p.sessions != v.sessions
            || p.checkout != v.checkout
            || p.launch != v.launch
    });
    if route_recent_dirty {
        let url = json!(page_href(host));
        let recent = tabs_recent_json(host);
        save_window_if_changed(host, "lastActiveUrl", url);
        save_window_if_changed(host, "tabs.recent", recent);
    }
    let side_or_hydration = prev.is_none_or(|p| p.side != v.side || p.hydrated != v.hydrated);
    let hot_inputs_changed = prev.is_none_or(|p| p.tabs != v.tabs || p.route != v.route);
    if deferred || side_or_hydration || hot_inputs_changed {
        if !now && host.side_resizing() {
            let r = host.restore();
            r.side_deferred.set(true);
            if !v.hydrated || prev.is_none_or(|p| !p.hydrated) {
                r.side_rest_stamp.set(None);
                r.side_rest_ver.set(None);
            }
        } else {
            let tabs = host.tabs();
            let route = host.route();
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
                    let resize_only_ok = !newly_hydrated
                        && !hot_changed
                        && host.restore().side_rest_stamp.get().is_some()
                        && snap.zip(host.restore().side_rest_ver.get()).is_some_and(|((cv, cb, all_hot), (pv, pb))| {
                            all_hot && cv.checked_sub(pv).is_some_and(|dv| cb.checked_sub(pb) == Some(dv))
                        });
                    if resize_only_ok {
                        if let Some((cv, cb, _)) = snap {
                            host.restore().side_rest_ver.set(Some((cv, cb)));
                        }
                    } else {
                        // `side_stamp_where(&is_rest)` filters `sessions` by `!is_hot(k)`, so any session
                        // with persisted panel state moving into or out of `hot` alters the kept count and
                        // digest; sessions absent from `sessions` do not affect `to_json_where(&is_rest)`.
                        let rest_stamp = host.side_stamp_where(&is_rest);
                        let rest_matches = !newly_hydrated
                            && rest_stamp.is_some()
                            && host.restore().side_rest_stamp.get() == rest_stamp;
                        if !rest_matches {
                            let side_rest = side_rest_json(host, &is_rest);
                            save_window_if_changed(host, "side.rest", side_rest);
                            host.restore().side_rest_stamp.set(rest_stamp);
                        }
                        host.restore().side_rest_ver.set(rest_stamp.and(snap.map(|(cv, cb, _)| (cv, cb))));
                    }
                } else {
                    host.restore().side_rest_stamp.set(None);
                    host.restore().side_rest_ver.set(None);
                }
                host.restore().hot_side_hash.set(Some(hash));
            }
            host.restore().side_deferred.set(false);
        }
    }
    // `unread_closed` only changes during `restore_ui` / `hydrate_restore`, both of which
    // invalidate `versions` to `None`.
    if v.hydrated && prev.is_none_or(|p| !p.hydrated || p.closed != v.closed) {
        let closed = closed_json(&host.closed_tabs_doc(), &host.restore().unread_closed);
        let drafts = host.closed_drafts_json();
        save_window_if_changed(host, "tabs.closed", closed);
        save_window_if_changed(host, "rune.closedDrafts", drafts);
    }
    if prev.is_none_or(|p| p.sidebar_open != v.sidebar_open) {
        let opened = json!({ "opened": host.sidebar_open() });
        save_global_if_changed(host, "layout.sidebar", opened);
    }
    if prev.is_none_or(|p| p.sidebar_w != v.sidebar_w) {
        let width = json!(host.sidebar_width());
        save_global_if_changed(host, "layout.tabsSidebarWidth", width);
    }
    if prev.is_none_or(|p| p.restore != v.restore) {
        let inbox = {
            let r = host.restore();
            r.inbox.to_json_with_cutoffs(r.inbox_server_cutoffs.as_ref())
        };
        save_global_if_changed(host, "sidebar.inbox", inbox);
    }
    if prev.is_none_or(|p| p.project_state != v.project_state) {
        let organize = organize_json_of(host);
        let view = host.sidebar_view_json();
        let recent = host.sidebar_recent_json();
        save_global_if_changed(host, "sidebar.organize", organize);
        save_global_if_changed(host, "sidebar.view", view);
        save_global_if_changed(host, "sidebar.recent", recent);
    }
    // Force a full sync on hydration transitions (`Loading -> Done` calls `take_drafts` without
    // calling `invalidate_stamp`, overwriting `written.drafts` for skipped in-memory keys).
    let hydrated_changed = prev.is_none_or(|p| p.hydrated != v.hydrated);
    let full_drafts = hydrated_changed
        || prev.is_none_or(|p| p.restore != v.restore || p.tabs != v.tabs || p.route != v.route || p.checkout != v.checkout);
    let active_draft = prev.is_some_and(|p| {
        p.composer != v.composer || p.attach != v.attach || p.quote != v.quote || p.add_menu != v.add_menu
    });
    if full_drafts {
        let stamp = drafts_stamp(host);
        let matches = !hydrated_changed && stamp.is_some() && host.restore().drafts_stamp.get() == stamp;
        if !matches {
            sync_all_drafts(host);
            host.restore().drafts_stamp.set(stamp);
        }
    } else if active_draft {
        sync_active_draft(host);
    }
    // Re-read after our own `written` writes so recording the stamp via `Cell` settles next poll.
    let after = host.restore_versions();
    let r = host.restore();
    r.versions.set(after);
    r.full_drafts_ver.set(after.map(|a| (a.restore, a.tabs, a.route, a.checkout, a.hydrated)));
}

/// Journals typed composer draft edits and deletions immediately while layout/tab/side rows wait
/// for [`PersistDebounce`], so a process kill never loses typed words or resurrects deleted text.
fn flush_drafts_immediate(
    host: &mut dyn RestoreHost,
    v: &mut RestoreVersions,
    persisted: &mut Option<RestoreVersions>,
) {
    let Some(mut prev) = *persisted else { return };
    if prev.hydrated != v.hydrated {
        return;
    }
    let full_key = (v.restore, v.tabs, v.route, v.checkout, v.hydrated);
    let full_dirty = (prev.restore != v.restore
        || prev.tabs != v.tabs
        || prev.route != v.route
        || prev.checkout != v.checkout)
        && host.restore().full_drafts_ver.get() != Some(full_key);
    let active_dirty = prev.composer != v.composer
        || prev.attach != v.attach
        || prev.quote != v.quote
        || prev.add_menu != v.add_menu;
    if !full_dirty && !active_dirty {
        return;
    }
    let restore_was_clean = prev.restore == v.restore;
    if full_dirty {
        let stamp = drafts_stamp(host);
        if stamp.is_none() || host.restore().drafts_stamp.get() != stamp {
            sync_all_drafts(host);
            host.restore().drafts_stamp.set(stamp);
        }
    } else {
        sync_active_draft(host);
    }
    if let Some(after) = host.restore_versions() {
        *v = after;
    }
    prev.composer = v.composer;
    prev.attach = v.attach;
    prev.quote = v.quote;
    prev.add_menu = v.add_menu;
    if restore_was_clean {
        prev.restore = v.restore;
    }
    let r = host.restore();
    r.full_drafts_ver.set(Some((v.restore, v.tabs, v.route, v.checkout, v.hydrated)));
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
    let Some(mut v) = host.restore_versions() else {
        poll_restore(host);
        return;
    };
    if host.restore().exit_route_ver.get() != Some(v.route) {
        let active = host.active_session_id().map(str::to_owned);
        host.set_active_exit_session(active.as_deref());
        host.restore().exit_route_ver.set(Some(v.route));
    }
    if !persists {
        let r = host.restore();
        r.versions.set(Some(v));
        let mut debounce = r.debounce.get();
        let _ = debounce.step(PersistDebounceEvent::Flushed);
        r.debounce.set(debounce);
        return;
    }
    let mut persisted = host.restore().versions.get();
    if !polled_blobs && persisted.is_none_or(|p| p.attach != v.attach || p.restore != v.restore) {
        draft_doc::poll_draft_files(host);
        if let Some(next_v) = host.restore_versions() {
            v = next_v;
        }
    }
    flush_drafts_immediate(host, &mut v, &mut persisted);
    let deferred_ready = host.restore().side_deferred.get() && !host.side_resizing();
    let mut debounce = host.restore().debounce.get();
    let effect = debounce.step(PersistDebounceEvent::Poll { current: v, persisted, deferred_ready, now });
    host.restore().debounce.set(debounce);
    match effect {
        PersistDebounceEffect::Skip => {}
        PersistDebounceEffect::WakeAt(at) => tx.wake_at(at),
        PersistDebounceEffect::FlushNow => poll_restore_versioned(host, v, false),
    }
}

/// Immediate persistence check respecting active panel resize drags. Callers outside the
/// scheduled tick (`save_on_close`, `save_on_quit`, visibility hide) use [`poll_restore_now`]
/// after running `show_draft` and `hydrate_restore`.
pub fn poll_restore(host: &mut dyn RestoreHost) {
    poll_restore_mode(host, false);
}

/// Like [`poll_restore`], but flushes `side` / `side.rest` unconditionally even while a panel
/// resize drag is active (used on visibility hide, window close, and app quit).
pub fn poll_restore_now(host: &mut dyn RestoreHost) {
    poll_restore_mode(host, true);
}

fn poll_restore_mode(host: &mut dyn RestoreHost, now: bool) {
    let mut debounce = host.restore().debounce.get();
    let _ = debounce.step(PersistDebounceEvent::Flushed);
    host.restore().debounce.set(debounce);
    if host.persists() {
        draft_doc::poll_draft_files(host);
    }
    if let Some(v) = host.restore_versions() {
        poll_restore_versioned(host, v, now);
        return;
    }
    let route = host.route();
    host.set_active_exit_session(route.session_id());
    let stamp = restore_stamp(host);
    if host.restore().stamp == Some(stamp) {
        return;
    }
    host.restore_mut().stamp = Some(stamp);
    if !host.persists() {
        return;
    }
    let is_hydrated = hydrated(host);
    for (key, value) in window_keys(host) {
        // The closed tabs and the other sessions' panels on disk aren't in memory until the
        // window is hydrated.
        if matches!(key, "tabs.closed" | "rune.closedDrafts" | "side.rest") && !is_hydrated {
            continue;
        }
        save_window_if_changed(host, key, value);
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
    let expanded_map: serde_json::Map<String, Value> = host
        .organize_expanded()
        .map(|set| organize_expanded_sorted(set).into_iter().map(|k| (k.clone(), Value::Bool(true))).collect())
        .unwrap_or_default();
    let order = host.organize_order().map(|o| json!(o)).unwrap_or_else(|| json!({}));
    json!({ "projectsCollapsed": host.organize_collapsed(), "expanded": expanded_map, "order": order })
}
