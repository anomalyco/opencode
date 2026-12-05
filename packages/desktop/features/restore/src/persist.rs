//! Live persistence and incremental row diffing for restored window and shared global state.
//!
//! Every poll checks a cheap hash stamp ([`restore_stamp`]) and, only when something changed,
//! writes solely the window rows (`opencode.window.<id>.dat`), shared global keys
//! (`opencode.global.dat`), and per-tab draft documents that actually differ from what was last
//! persisted.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::key::Route as Page;
use opencode_servers::tabs::ClosedTab;
use opencode_kit::servers::TabKey;
use serde_json::{Value, json};
use opencode_runtime::composer_mode::Mode;

use crate::state::organize_expanded_sorted;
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

/// Order-independent hash of the session/tab IDs classified as `hot` (stored in `side` instead
/// of `side.rest`): switching between two already-open tabs leaves this unchanged.
pub(crate) fn hot_side_hash(tabs: &[RestoreTab], route: &RestoreRoute) -> u64 {
    let mut ids: Vec<&str> = tabs.iter().map(|t| t.id.as_str()).collect();
    if let RestoreRoute::Session { id, .. } = route {
        ids.push(id.as_str());
    }
    ids.sort_unstable();
    ids.dedup();
    let mut h = DefaultHasher::new();
    ids.hash(&mut h);
    h.finish()
}

/// The window's own rows (Desktop's `opencode.window.<id>.dat` keys) as they stand. The side
/// panels of sessions with a tab open here are `side` (in the boot record, the first frame
/// draws them); every other session's are `side.rest`, read after it, so the record doesn't
/// grow with every session ever opened (3,600 sessions made it 1.2 MB).
fn window_keys(host: &dyn RestoreHost) -> [(&'static str, Value); 6] {
    let tabs = host.tabs();
    let route = host.route();
    let hot = |k: &str| tabs.iter().any(|t| t.id == k) || matches!(&route, RestoreRoute::Session { id, .. } if id == k);
    [
        ("lastActiveUrl", json!(page_href(host))),
        ("tabs.recent", tabs_recent_json(host)),
        ("side", host.side_json_where(&hot)),
        ("side.rest", host.side_json_where(&|k| !hot(k))),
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
    if let Some(k) = &r.shown {
        drafts.insert(k.clone(), (host.composer().text.clone(), host.composer_mode()));
    }
    drafts
        .into_iter()
        .filter_map(|(k, (text, mode))| {
            let parts = if r.shown.as_deref() == Some(k.as_str()) {
                parked::composer_parts(host)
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
    host.last_project().hash(&mut h);
    (
        host.route(),
        host.sidebar_open(),
        host.sidebar_width().to_bits(),
        &composer.text,
        host.composer_mode(),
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
        let parts = parked::composer_parts(host);
        draft_doc::encode(&host.composer().text, host.composer_mode() == Mode::Shell, parts, &r.blobs, r.blobs.pending_for(&k))
    };
    match next {
        Some(draft) => {
            if host.restore().written.drafts.get(&encoded_key) != Some(&draft) {
                doc::save_window_draft(host, &tab, Some(draft.clone()));
                host.restore_mut().written.drafts.insert(encoded_key, draft);
            }
        }
        None => {
            if host.restore().written.drafts.contains_key(&encoded_key) {
                host.restore_mut().written.drafts.remove(&encoded_key);
                doc::save_window_draft(host, &tab, None);
                undo::forget_undo(host, &tab);
            }
        }
    }
}

fn poll_restore_versioned(host: &mut dyn RestoreHost, v: RestoreVersions) {
    let prev = host.restore().versions.get();
    if prev == Some(v) {
        return;
    }
    if prev.is_none_or(|p| p.route != v.route) {
        let active = host.active_session_id().map(str::to_owned);
        host.set_active_exit_session(active.as_deref());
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
    if side_or_hydration || hot_inputs_changed {
        let tabs = host.tabs();
        let route = host.route();
        let hash = hot_side_hash(&tabs, &route);
        let hot_changed = host.restore().hot_side_hash.get() != Some(hash);
        if side_or_hydration || hot_changed {
            let hot = |k: &str| {
                tabs.iter().any(|t| t.id == k)
                    || matches!(&route, RestoreRoute::Session { id, .. } if id == k)
            };
            let side = host.side_json_where(&hot);
            save_window_if_changed(host, "side", side);
            if v.hydrated {
                let side_rest = host.side_json_where(&|k| !hot(k));
                save_window_if_changed(host, "side.rest", side_rest);
            }
            host.restore().hot_side_hash.set(Some(hash));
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
    let full_drafts = prev.is_none_or(|p| p.restore != v.restore || p.tabs != v.tabs || p.route != v.route || p.checkout != v.checkout);
    let active_draft = prev.is_some_and(|p| {
        p.composer != v.composer || p.attach != v.attach || p.quote != v.quote || p.add_menu != v.add_menu
    });
    if full_drafts {
        sync_all_drafts(host);
    } else if active_draft {
        sync_active_draft(host);
    }
    // Re-read after our own `written` writes so recording the stamp via `Cell` settles next poll.
    let after = host.restore_versions();
    host.restore().versions.set(after);
}

/// Called every poll: on any change, hands only the dirty rows to storage (memory now, the
/// database behind). Callers outside the scheduled tick (`save_on_close`, `save_on_quit`,
/// visibility hide) run `show_draft` and `hydrate_restore` first; the per-frame schedule already
/// runs them before `poll_restore`.
pub fn poll_restore(host: &mut dyn RestoreHost) {
    if host.persists() {
        draft_doc::poll_draft_files(host);
    }
    if let Some(v) = host.restore_versions() {
        poll_restore_versioned(host, v);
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
