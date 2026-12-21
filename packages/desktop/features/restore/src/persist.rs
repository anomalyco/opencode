//! Live persistence and incremental row diffing for restored window and shared global state.
//!
//! Every poll checks a cheap hash stamp ([`restore_stamp`]) and, only when something changed,
//! writes solely the window rows (`opencode.window.<id>.dat`), shared global keys
//! (`opencode.global.dat`), and per-tab draft documents that actually differ from what was last
//! persisted.

mod drafts;
mod side;

use std::cell::Cell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::key::Route as Page;
use opencode_servers::tabs::ClosedTab;
use serde_json::{Value, json};

pub use self::drafts::{
    draft_document_of, draft_documents, draft_tab_key, flush_pending_active_draft,
    prepare_shown_draft_for_handoff,
};
use self::drafts::{drafts_now, sync_active_draft, sync_all_drafts, sync_all_drafts_stamped};
pub use self::side::{RestoreSideHost, SIDE_REST_MAX_SESSIONS};
pub(crate) use self::side::hot_side_hash;
use self::side::{
    clear_side_rest_cache, note_hot_versions, side_rest_json, sync_browser_tabs_restore,
    sync_side_restore, sync_side_restore_native,
};
use crate::state::{
    DRAFT_PERSIST_WAKE_KEY, Digest, DraftPersistDebounce, DraftPersistDebounceEffect,
    DraftPersistDebounceEvent, PersistDebounce, PersistDebounceEffect, PersistDebounceEvent,
    PreviewRouteDebounce, RouteDraftDebounce, RouteDraftDebounceEffect, RouteDraftDebounceEvent,
    digest_str, digest_value, organize_expanded_sorted,
};
use crate::{GLOBAL, RestoreHost, RestoreRoute, RestoreVersions, doc, draft_doc, hydrated};

/// The page as Desktop's last active URL keeps it (`route-storage.ts`): Settings, while open, is
/// the page (`/settings?tab=`), whatever it was opened over.
fn page_href(host: &dyn RestoreHost) -> String {
    if host.settings_open() {
        return Page::Settings(Some(host.settings_page_id().to_owned())).href();
    }
    match host.route() {
        RestoreRoute::Home => Page::Home,
        RestoreRoute::Draft(id) => Page::Draft(id),
        RestoreRoute::Session { server, id } => Page::Session {
            server,
            session_id: id,
        },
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

fn tabs_closed_json(host: &dyn RestoreHost) -> Value {
    closed_json(&host.closed_tabs_doc(), &host.restore().unread_closed)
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
/// `sidebar.inbox`, `sidebar.organize`).
fn global_entries() -> [GlobalEntry; 4] {
    [
        GlobalEntry {
            key: "layout.sidebar",
            changed: |p, v| p.sidebar_open != v.sidebar_open,
            build: |h| json!({ "opened": h.sidebar_open() }),
        },
        GlobalEntry {
            key: "layout.tabsSidebarWidth",
            changed: |p, v| p.sidebar_w != v.sidebar_w,
            build: |h| json!(h.sidebar_width()),
        },
        GlobalEntry {
            key: "sidebar.inbox",
            changed: |p, v| p.restore != v.restore,
            build: |h| h.restore().inbox.to_json(),
        },
        GlobalEntry {
            key: "sidebar.organize",
            changed: |p, v| p.project_state != v.project_state,
            build: organize_json_of,
        },
    ]
}

/// The window's own rows (Desktop's `opencode.window.<id>.dat` keys) as they stand. The side
/// panels of sessions with a tab open here are `side` (in the boot record, the first frame
/// draws them); up to `side::SIDE_REST_MAX_SESSIONS` other sessions' are `side.rest`, read after
/// it, so neither row grows without bound (3,600 sessions made `side.rest` 1.2 MB).
fn window_keys(host: &dyn RestoreHost) -> [(&'static str, Value); 9] {
    let tabs = host.tabs();
    let route = host.route();
    let hot = |k: &str| {
        tabs.iter().any(|t| t.id == k)
            || matches!(&route, RestoreRoute::Session { id, .. } if id == k)
    };
    [
        ("lastActiveUrl", json!(page_href(host))),
        ("tabs.recent", tabs_recent_json(host)),
        ("side", host.side_json_where(&hot)),
        ("side.rest", side_rest_json(host, &|k| !hot(k))),
        ("browser.tabs", host.browser_tabs_json_where(&hot)),
        ("browser.tabs.rest", host.browser_tabs_json_where(&|k| !hot(k))),
        ("browser.tabs.icons", host.browser_tabs_icons_json()),
        ("tabs.closed", tabs_closed_json(host)),
        ("rune.closedDrafts", host.closed_drafts_json()),
    ]
}

fn global_keys(host: &dyn RestoreHost) -> [(&'static str, Value); 4] {
    global_entries().map(|e| (e.key, (e.build)(host)))
}

/// Records content digests of what stands now as written: the rows read at launch.
pub(crate) fn note_written(host: &dyn RestoreHost) {
    let keys: HashMap<_, _> = window_keys(host)
        .into_iter()
        .chain(global_keys(host))
        .map(|(k, v)| (k, digest_value(&v)))
        .collect();
    let drafts: HashMap<String, Digest> = drafts_now(host)
        .into_iter()
        .map(|(k, v)| (k, digest_str(&v)))
        .collect();
    let r = host.restore();
    {
        let mut written = r.written.borrow_mut();
        written.keys = keys;
        written.drafts.extend(drafts);
    }
    clear_side_rest_cache(r);
    r.side_deferred.set(false);
    r.drafts_stamp.set(None);
    *r.active_draft_key.borrow_mut() = None;
}

pub(crate) fn restore_stamp(host: &dyn RestoreHost) -> u64 {
    let mut h = DefaultHasher::new();
    let r = host.restore();
    let composer = host.composer();
    let shown_stash = r
        .shown
        .as_deref()
        .and_then(|k| host.active_queue_edit_stash(k));
    let (shown_text, shown_mode) = match &shown_stash {
        Some((stash, _, mode)) => (stash.entry.text.as_str(), *mode),
        None => (composer.text.as_str(), host.composer_mode()),
    };
    host.last_project().hash(&mut h);
    host.hash_route(&mut h);
    (
        host.sidebar_open(),
        host.sidebar_width().to_bits(),
        shown_text,
        shown_mode,
        shown_stash.is_some(),
        host.closed_tabs_stamp(),
        r.inbox,
        r.drafts.len(),
        r.shown.as_deref(),
    )
        .hash(&mut h);
    // The rest of the shown draft and what the parked ones hold (`draft_doc`).
    (
        composer.range(),
        host.attach_files().len(),
        host.attach_paths().len(),
        host.attach_context().len(),
        host.quote_revision(),
        r.parked.len(),
        r.blobs.revision,
        host.settings_open().then(|| host.settings_page_id()),
        host.side_stamp(),
        host.organize_collapsed(),
    )
        .hash(&mut h);
    host.browser_tabs_stamp().hash(&mut h);
    if let Some(expanded) = host.organize_expanded() {
        organize_expanded_sorted(expanded).hash(&mut h);
    }
    if let Some(order) = host.organize_order() {
        order.hash(&mut h);
    }
    h.finish()
}

fn save_window_if_changed(host: &mut dyn RestoreHost, key: &'static str, value: Value) {
    let digest = digest_value(&value);
    if host.restore().written.borrow().keys.get(key) != Some(&digest) {
        doc::save_window_key_owned(host, key, value);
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
    if host.restore().written.borrow().keys.get(key) == Some(&digest) {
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
            let mut slot = Some((sub.to_owned(), value));
            host.storage_update_json(GLOBAL, "layout", &mut |m| {
                if let Some((k, v)) = slot.take() {
                    m.insert(k, v);
                }
            });
        }
        _ => host.storage_set_json_owned(GLOBAL, key, value),
    }
    host.restore().written.borrow_mut().keys.insert(key, digest);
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
    r.reset_draft_debounce();
    step_cell(&r.debounce, PersistDebounceEvent::Flushed, PersistDebounce::step);
}

fn route_recent_key(v: RestoreVersions) -> [u64; 9] {
    [v.route, v.tabs, v.home_return, v.home_state, v.settings_screen, v.settings_pages, v.sessions, v.checkout, v.launch]
}

fn composer_key(v: RestoreVersions) -> (u64, u64, u64, u64) {
    (v.composer, v.attach, v.quote, v.add_menu)
}

fn full_drafts_key(v: RestoreVersions) -> (u64, u64, u64, u64, bool) {
    (v.parked_drafts, v.tabs, v.route, v.checkout, v.hydrated)
}

fn full_drafts_changed(a: RestoreVersions, b: RestoreVersions) -> bool {
    (a.parked_drafts, a.tabs, a.route, a.checkout) != (b.parked_drafts, b.tabs, b.route, b.checkout)
}

/// Clears the cached `written` digest for window row `key` when an off-UI native writer
/// supersedes the boot-recorded digest, so synchronous shutdown flushes never skip writing.
pub fn clear_written_window_key(host: &dyn RestoreHost, key: &'static str) {
    host.restore().written.borrow_mut().keys.remove(key);
}

fn poll_restore_versioned_before_side(
    host: &mut dyn RestoreHost,
    prev: Option<RestoreVersions>,
    v: RestoreVersions,
    deferred: bool,
    now: bool,
) -> bool {
    if prev == Some(v) && (!deferred || (!now && host.side_resizing())) {
        return false;
    }
    sync_exit_route_if_changed(host, v.route);
    if !host.persists() {
        host.restore().versions.set(Some(v));
        return false;
    }
    if prev.is_none_or(|p| route_recent_key(p) != route_recent_key(v)) {
        save_window_entries(
            host,
            &[
                WindowEntry("lastActiveUrl", |h| json!(page_href(h))),
                WindowEntry("tabs.recent", tabs_recent_json),
            ],
        );
    }
    true
}

fn poll_restore_versioned_after_side(
    host: &mut dyn RestoreHost,
    prev: Option<RestoreVersions>,
    v: RestoreVersions,
    now: bool,
) {
    sync_browser_tabs_restore(host, prev, v, now);
    // `unread_closed` only changes during `restore_ui` / `hydrate_restore`, both of which
    // invalidate `versions` to `None`.
    if v.hydrated && prev.is_none_or(|p| !p.hydrated || p.closed != v.closed) {
        save_window_entries(
            host,
            &[
                WindowEntry("tabs.closed", tabs_closed_json),
                WindowEntry("rune.closedDrafts", |h| h.closed_drafts_json()),
            ],
        );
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
        sync_active_draft(host, (v.tabs, v.route, v.checkout));
    }
    // Re-read after our own `written` writes so recording the stamp via `Cell` settles next poll.
    let after = host.restore_versions();
    let r = host.restore();
    r.versions.set(after);
    r.full_drafts_ver.set(after.map(full_drafts_key));
    r.last_seen_route.set(after.map(|a| a.route));
    r.last_seen_hot_ver.set(after.map(|a| (a.tabs, a.route)));
    RouteDraftDebounce::reset(&r.route_draft_debounce);
    r.reset_draft_debounce();
}

fn poll_restore_versioned(host: &mut dyn RestoreHost, v: RestoreVersions, now: bool) {
    let prev = host.restore().versions.get();
    let deferred = host.restore().side_deferred.get();
    if !poll_restore_versioned_before_side(host, prev, v, deferred, now) {
        return;
    }
    sync_side_restore(host, prev, v, deferred, now);
    poll_restore_versioned_after_side(host, prev, v, now);
}

fn poll_restore_versioned_side(host: &mut dyn RestoreSideHost, v: RestoreVersions, now: bool) {
    let prev = host.restore().versions.get();
    let force_side = host.restore().side_deferred.get()
        || host.has_aborted_side_writes()
        || (now && host.has_pending_side_writes());
    if !poll_restore_versioned_before_side(host.as_restore_host_mut(), prev, v, force_side, now) {
        return;
    }
    sync_side_restore_native(host, prev, v, force_side, now);
    poll_restore_versioned_after_side(host.as_restore_host_mut(), prev, v, now);
}

/// Debounces active-composer draft journaling (200 ms settle / 1.0 s max wait) and coalesces
/// route-switch-driven draft stamps (250 ms), while route switches, submits, blur/hide, close,
/// quit, and `pagehide` flush immediately.
fn flush_drafts_debounced(
    host: &mut dyn RestoreHost,
    v: &mut RestoreVersions,
    persisted: &mut Option<RestoreVersions>,
    now: f64,
    tx: &mut rune::Tx,
) {
    let prev_seen_route = host.restore().last_seen_route.replace(Some(v.route));
    let Some(mut prev) = *persisted else { return };
    if prev.hydrated != v.hydrated {
        return;
    }
    let full_dirty = draft_dirty(host.restore(), prev, (v.parked_drafts, v.tabs, v.route, v.checkout), v.hydrated);
    if !full_dirty {
        if !step_active_draft_debounce(host.restore(), prev, composer_key(*v), now, || host.active_server(), tx) {
            return;
        }
    } else if prev_seen_route.is_some_and(|r| r != v.route) || host.restore().route_draft_debounce.get().is_pending() {
        host.restore().reset_draft_debounce();
        let event = RouteDraftDebounceEvent::RouteDirty { route: v.route, composer: composer_key(*v), now };
        match step_cell(&host.restore().route_draft_debounce, event, RouteDraftDebounce::step) {
            RouteDraftDebounceEffect::Skip => return,
            RouteDraftDebounceEffect::WakeAt(at) => { tx.wake_at(at); return; }
            RouteDraftDebounceEffect::FlushNow => {}
        }
    } else {
        let r = host.restore();
        RouteDraftDebounce::reset(&r.route_draft_debounce);
        r.reset_draft_debounce();
    }
    let restore_was_clean = prev.restore == v.restore;
    if full_dirty {
        sync_all_drafts_stamped(host, false);
    } else {
        sync_active_draft(host, (v.tabs, v.route, v.checkout));
    }
    *v = host.restore_versions().unwrap_or(*v);
    (prev.composer, prev.attach, prev.quote, prev.add_menu) = composer_key(*v);
    if restore_was_clean {
        prev.restore = v.restore;
    }
    let r = host.restore();
    r.reset_draft_debounce();
    r.full_drafts_ver.set(Some(full_drafts_key(*v)));
    r.versions.set(Some(prev));
    *persisted = Some(prev);
}

fn draft_dirty(r: &crate::Restore, prev: RestoreVersions, full: (u64, u64, u64, u64), hydrated: bool) -> bool {
    (prev.parked_drafts, prev.tabs, prev.route, prev.checkout) != full
        && r.full_drafts_ver.get() != Some((full.0, full.1, full.2, full.3, hydrated))
}

/// Steps `DraftPersistDebounce` when `!full_dirty`; returns `true` only on `FlushNow`
/// (leaving `draft_debounce` pending until the caller flushes and resets it).
fn step_active_draft_debounce(
    r: &crate::Restore, prev: RestoreVersions, composer: (u64, u64, u64, u64),
    now: f64, server: impl FnOnce() -> opencode_kit::servers::ServerKey, tx: &mut rune::Tx,
) -> bool {
    RouteDraftDebounce::reset(&r.route_draft_debounce);
    if composer_key(prev) == composer { r.reset_draft_debounce(); return false; }
    if !r.draft_debounce.get().is_pending() { *r.pending_draft_server.borrow_mut() = Some(server()); }
    let mut state = r.draft_debounce.get();
    match state.step(DraftPersistDebounceEvent::Dirty { composer, now }) {
        DraftPersistDebounceEffect::Skip => { r.draft_debounce.set(state); false }
        DraftPersistDebounceEffect::WakeAt(at) => { r.draft_debounce.set(state); tx.wake_at_key(DRAFT_PERSIST_WAKE_KEY, at); false }
        DraftPersistDebounceEffect::FlushNow => { tx.cancel_wake(DRAFT_PERSIST_WAKE_KEY); true }
    }
}

/// Arms `DraftPersistDebounce` for a retained same-route composer edit without polling.
/// Returns `true` only when the 1.0 s max-wait ceiling elapsed (`draft_debounce` stays pending
/// for [`flush_pending_active_draft`]); schedules a keyed next-frame wake on transition edge cases.
pub fn arm_draft_persist(
    r: &crate::Restore, composer: (u64, u64, u64, u64), full: (u64, u64, u64, u64),
    server: &opencode_kit::servers::ServerKey, now: f64, tx: &mut rune::Tx,
) -> bool {
    let Some(prev) = r.versions.get().filter(|p| {
        p.hydrated == r.hydrated() && now.is_finite()
            && r.last_seen_route.get() == Some(full.2) && !draft_dirty(r, *p, full, p.hydrated)
    }) else { tx.wake_after_key(DRAFT_PERSIST_WAKE_KEY, std::time::Duration::ZERO); return false; };
    step_active_draft_debounce(r, prev, composer, now, || server.clone(), tx)
}

/// Scheduled per-frame persistence tick: debounces expensive layout/tab/`side`/`side.rest`
/// serialization via `PersistDebounce` (1 s settle, 2 s max wait) while journaling typed composer
/// draft edits and deletions, crash-recovery route tracking, and draft blob uploads immediately.
/// Window hide, close (`save_on_close`), and quit (`save_on_quit`) call [`poll_restore_now`].
pub fn poll_restore_debounced(host: &mut dyn RestoreHost, now: f64, tx: &mut rune::Tx) {
    let versions = host.restore_versions();
    let _ = poll_restore_debounced_with(host, now, tx, versions);
}

enum DebouncedOutcome {
    Done(Option<RestoreVersions>),
    Flush(RestoreVersions),
}

fn prepare_debounced_restore(
    host: &mut dyn RestoreHost,
    now: f64,
    tx: &mut rune::Tx,
    mut versions: Option<RestoreVersions>,
) -> DebouncedOutcome {
    let persists = host.persists();
    let mut polled_blobs = false;
    if persists
        && (host.restore().blobs.has_arrived() || host.restore().blobs.has_deferred_queue_edit())
    {
        if draft_doc::poll_draft_files(host) {
            host.restore().note_parked_drafts_changed();
        }
        polled_blobs = true;
        versions = host.restore_versions();
    }
    let Some(mut v) = versions else {
        poll_restore(host);
        return DebouncedOutcome::Done(None);
    };
    sync_exit_route_if_changed(host, v.route);
    if !persists {
        let r = host.restore();
        r.versions.set(Some(v));
        r.last_seen_route.set(Some(v.route));
        mark_debounce_flushed(r);
        return DebouncedOutcome::Done(Some(v));
    }
    note_hot_versions(host, v);
    let mut persisted = host.restore().versions.get();
    if !polled_blobs && persisted.is_none_or(|p| p.attach != v.attach || p.parked_drafts != v.parked_drafts) {
        if draft_doc::poll_draft_files(host) {
            host.restore().note_parked_drafts_changed();
        }
        v = host.restore_versions().unwrap_or(v);
    }
    flush_drafts_debounced(host, &mut v, &mut persisted, now, tx);
    let debounce_current = if host.restore().draft_debounce.get().is_pending()
        && let Some(p) = persisted
    {
        RestoreVersions { composer: p.composer, attach: p.attach, quote: p.quote, add_menu: p.add_menu, ..v }
    } else {
        v
    };
    let deferred_ready = host.restore().side_deferred.get() && !host.side_resizing();
    let event = PersistDebounceEvent::Poll {
        current: debounce_current,
        persisted,
        deferred_ready,
        busy: host.persist_frame_busy(),
        now,
    };
    match step_cell(&host.restore().debounce, event, PersistDebounce::step) {
        PersistDebounceEffect::Skip => DebouncedOutcome::Done(Some(v)),
        PersistDebounceEffect::WakeAt(at) => {
            tx.wake_at(at);
            DebouncedOutcome::Done(Some(v))
        }
        PersistDebounceEffect::FlushNow => DebouncedOutcome::Flush(v),
    }
}

fn poll_restore_debounced_with(
    host: &mut dyn RestoreHost,
    now: f64,
    tx: &mut rune::Tx,
    versions: Option<RestoreVersions>,
) -> Option<RestoreVersions> {
    match prepare_debounced_restore(host, now, tx, versions) {
        DebouncedOutcome::Done(v) => v,
        DebouncedOutcome::Flush(v) => {
            poll_restore_versioned(host, v, false);
            host.restore_versions()
        }
    }
}

fn persist_tick_is_clean(host: &dyn RestoreHost, versions: Option<RestoreVersions>) -> bool {
    let r = host.restore();
    versions.is_some_and(|v| {
        r.versions.get() == Some(v)
            && r.exit_route_ver.get() == Some(v.route)
            && r.last_seen_route.get() == Some(v.route)
    }) && !r.blobs.has_arrived()
        && !r.blobs.has_deferred_queue_edit()
        && !r.side_deferred.get()
        && matches!(r.debounce.get(), PersistDebounce::Clean)
        && !r.route_draft_debounce.get().is_pending()
        && !r.draft_debounce.get().is_pending()
}

/// Scheduled per-frame persistence, preview, and offline-copy tick sharing one
/// [`RestoreHost::restore_versions`] read and short-circuiting cleanly when hydrated state,
/// debounces, and blob queues are idle.
pub fn poll_persist_tick(
    host: &mut dyn RestoreHost,
    now: f64,
    tx: &mut rune::Tx,
    is_settings: bool,
) -> bool {
    let mut versions = host.restore_versions();
    if !is_settings && !persist_tick_is_clean(host, versions) {
        versions = poll_restore_debounced_with(host, now, tx, versions);
    }
    crate::preview::poll_preview_with(host, false, versions);
    crate::copies::poll_copies(host, tx)
}

/// Returns `true` when any draft attachment blob read has arrived or a deferred queue-edit
/// reconciliation is pending on `r`.
#[inline]
pub fn has_pending_restore_blobs(r: &crate::Restore) -> bool {
    r.blobs.has_arrived() || r.blobs.has_deferred_queue_edit()
}

/// Returns `Some(next_due_clock)` when `host`'s restore, preview, and copy persistence state is
/// settled (or waiting strictly on a known monotonic debounce deadline `> now`) with zero pending
/// blob/copy/side work, so clean-epoch `restore.persist` ticks with `now < next_due_clock` can
/// return `false` in O(1) without building `restore_versions()` or probing transcripts.
pub fn clean_tick_next_due(
    host: &dyn RestoreSideHost,
    now: f64,
    is_settings: bool,
) -> Option<f64> {
    if !now.is_finite() {
        return None;
    }
    let r = host.restore();
    if (!is_settings && (!r.hydrated() || r.versions.get().is_none()))
        || has_pending_restore_blobs(r)
        || r.side_deferred.get()
        || r.copies.has_pending()
        || r.copies.has_deferred()
        || host.has_aborted_side_writes()
    {
        return None;
    }
    fn tighten(next_due: &mut f64, now: f64, limit: f64) -> Option<()> {
        if !limit.is_finite() || now >= limit { return None; }
        *next_due = next_due.min(limit);
        Some(())
    }
    let mut next_due = f64::INFINITY;
    if !is_settings {
        if let PersistDebounce::Pending { due, wake_armed, .. } = r.debounce.get() {
            tighten(&mut next_due, now, due.min(wake_armed) - 1e-5)?;
        }
        if let RouteDraftDebounce::Pending { due, wake_armed, .. } = r.route_draft_debounce.get() {
            tighten(&mut next_due, now, due.min(wake_armed) - 1e-5)?;
        }
        if let DraftPersistDebounce::Pending { due, wake_armed, .. } = r.draft_debounce.get() {
            tighten(&mut next_due, now, due.min(wake_armed) - 1e-5)?;
        }
    }
    match r.preview_debounce.get() {
        PreviewRouteDebounce::Unseen => return None,
        PreviewRouteDebounce::Settled { .. } => {}
        PreviewRouteDebounce::Waiting { due, .. } => tighten(&mut next_due, now, due - 2e-4)?,
    }
    Some(next_due)
}

/// Like [`poll_persist_tick`], using [`RestoreSideHost`] for zero-`Value` native `SideState`
/// persistence, off-UI `SideSnapshot` serialization, and liveness-cached preview polling.
pub fn poll_persist_tick_side(
    host: &mut dyn RestoreSideHost,
    now: f64,
    tx: &mut rune::Tx,
    is_settings: bool,
) -> bool {
    let mut versions = host.restore_versions();
    let aborted_side = !is_settings && host.has_aborted_side_writes();
    if !is_settings && (!persist_tick_is_clean(host.as_restore_host(), versions) || aborted_side) {
        versions = match prepare_debounced_restore(host.as_restore_host_mut(), now, tx, versions) {
            DebouncedOutcome::Done(Some(v)) if aborted_side && !host.side_resizing() => {
                poll_restore_versioned_side(host, v, false);
                host.restore_versions()
            }
            DebouncedOutcome::Done(v) => v,
            DebouncedOutcome::Flush(v) => {
                poll_restore_versioned_side(host, v, false);
                host.restore_versions()
            }
        };
    }
    crate::preview::poll_preview_with_side(host, false, versions);
    crate::copies::poll_copies(host.as_restore_host_mut(), tx)
}

/// Immediate or forced persistence using [`RestoreSideHost`]'s native `SideState` boundary.
pub fn poll_restore_side(host: &mut dyn RestoreSideHost, now: bool) {
    mark_debounce_flushed(host.restore());
    if host.persists() && draft_doc::poll_draft_files(host.as_restore_host_mut()) {
        host.restore().note_parked_drafts_changed();
    }
    if let Some(v) = host.restore_versions() {
        return poll_restore_versioned_side(host, v, now);
    }
    poll_restore_mode(host.as_restore_host_mut(), now);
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

fn flush_persisted_with(host: &mut dyn RestoreHost, flush_snapshots: fn(&mut dyn RestoreHost)) {
    if !host.persists() { return; }
    host.leave_queue_edits();
    let _shown = crate::show_draft(host);
    let _hydrated = crate::hydrate_restore(host);
    poll_restore_now(host);
    crate::places::flush_places(host);
    flush_snapshots(host);
    host.flush_persisted_terminals();
}

/// Flushes persisted state on window close, running `flush_snapshots` when `host.persists()`.
pub fn save_on_close_with(host: &mut dyn RestoreHost, flush_snapshots: fn(&mut dyn RestoreHost)) {
    host.before_close(); host.commit_pending_undos();
    flush_persisted_with(host, flush_snapshots);
    host.after_close(); host.storage_flush(opencode_storage::FlushReason::Close, false);
}

/// Flushes persisted state on app quit, running `flush_snapshots` when `host.persists()`.
pub fn save_on_quit_with(host: &mut dyn RestoreHost, flush_snapshots: fn(&mut dyn RestoreHost)) {
    host.commit_pending_undos(); flush_persisted_with(host, flush_snapshots);
    host.notify_quitting(); host.after_quit();
}

fn poll_restore_mode(host: &mut dyn RestoreHost, now: bool) {
    mark_debounce_flushed(host.restore());
    if host.persists() && draft_doc::poll_draft_files(host) {
        host.restore().note_parked_drafts_changed();
    }
    if let Some(v) = host.restore_versions() {
        return poll_restore_versioned(host, v, now);
    }
    let route = host.route();
    host.set_active_exit_session(route.session_id());
    let stamp = restore_stamp(host);
    if host.restore().stamp.get() == Some(stamp) {
        return;
    }
    host.restore().stamp.set(Some(stamp));
    if !host.persists() {
        return;
    }
    let is_hydrated = hydrated(host);
    for (key, value) in window_keys(host) {
        // The closed tabs and the other sessions' panels on disk aren't in memory until the
        // window is hydrated.
        if is_hydrated || !matches!(key, "tabs.closed" | "rune.closedDrafts" | "side.rest" | "browser.tabs.rest" | "browser.tabs.icons") {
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
    closed
        .iter()
        .map(ClosedTab::to_json)
        .chain(unread.iter().cloned())
        .collect()
}

fn organize_json_of(host: &dyn RestoreHost) -> Value {
    let expanded_map: serde_json::Map<String, Value> = host
        .organize_expanded()
        .map(|set| {
            organize_expanded_sorted(set)
                .into_iter()
                .map(|k| (k.clone(), Value::Bool(true)))
                .collect()
        })
        .unwrap_or_default();
    let order = host
        .organize_order()
        .map(|o| json!(o))
        .unwrap_or_else(|| json!({}));
    json!({ "projectsCollapsed": host.organize_collapsed(), "expanded": expanded_map, "order": order })
}
