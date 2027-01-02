//! What survives a relaunch beyond the tabs: the open page, every composer draft, the closed
//! tabs ⇧⌘T reopens and the inbox's disclosures. The auto-rebuild restarts the app on each
//! merge, so live mode keeps this current on every change, in the app's database
//! (`opencode_storage`), one row per thing, written behind: the window's own (its page, panes and
//! closed tabs as `lastActiveUrl`, `tabs.recent`, `side`, `tabs.closed` of
//! `opencode.window.<id>.dat`, each draft its own document), and what every window shares in
//! Desktop's global keys (`layout`'s sidebar, `sidebar.inbox`, `sidebar.organize`, `sidebar.view`,
//! `sidebar.recent`). A keystroke writes only its draft's document; a sidebar drag only `layout`.
//!
//! All entrypoints operate on non-generic `&dyn RestoreHost` / `&mut dyn RestoreHost`.

#![forbid(unsafe_code)]

pub mod copies;
#[cfg(target_arch = "wasm32")]
pub mod copies_bridge;
#[cfg(not(target_arch = "wasm32"))] pub(crate) use copies as copies_ops;
#[cfg(target_arch = "wasm32")] pub(crate) use copies_bridge as copies_ops;
#[cfg(not(target_arch = "wasm32"))] pub(crate) use undo as undo_ops;
#[cfg(target_arch = "wasm32")] pub(crate) use copies_bridge as undo_ops;
pub mod doc;
pub mod draft_doc;
mod draft_stamp;
pub mod host;
pub mod parked;
pub mod persist;
pub mod places;
pub mod preview;
pub mod state;
pub mod undo;
mod wake;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opencode_i18n::t;
use opencode_kit::servers::key::Route as Page;
use opencode_servers::tabs::WindowDoc;
use opencode_kit::servers::{ServerKey, TabKey};
use opencode_ui::toast;
use serde_json::Value;
use opencode_runtime::composer_mode::Mode;

pub use copies::{Copies, ask_copy, poll_copies};
pub use doc::{load_window_raw, read_window, save_window_draft, save_window_key, window_drafts};
pub use draft_doc::{
    BlobStub, Blobs, Decoded, Parts, PartsFiles, decode as decode_draft, encode as encode_draft,
    hydrate_draft_files, poll_draft_files, retry_unhydrated_draft_files,
};
pub use host::RestoreHost;
pub use parked::{
    ContextFile, DehydratedFile, DraftPromotion, Parked, ParkedFile, composer_holds, composer_parked,
    draft_has_content, draft_parked, drop_shown_draft, land_inline, land_upload, park_draft,
    park_shown_draft, promote_draft_state, prune_promoted_sessions, resolve_promoted_draft,
};
pub use persist::{draft_document_of, draft_documents, draft_tab_key, poll_persist_tick, poll_restore, poll_restore_debounced, poll_restore_now};
pub use places::{Kept as KeptPlaces, flush_places, land_place, poll_places, restore_places};
pub use preview::{
    BOOT_PREVIEW_TTL_SECS, Previews, clear_boot_preview, clear_stale_boot_previews, encode as encode_preview,
    hydrate_boot_preview, poll_preview, preview_place, stamp as preview_stamp,
};
pub use state::{
    DraftText, Hydration, InboxUi, OrganizeState, Restore, RestoreRoute, RestoreTab, RestoreVersions,
    StorageNotice, draft_key, organize_json, parse_organize,
};
pub use undo::{Kept as KeptUndo, flush_undo, poll_undo, undo_document};

use persist::{closed_json, hot_side_hash, note_written, restore_stamp};
use state::{Written, digest_value, shrink_map_2x};

/// The app-wide keys Desktop keeps the sidebar's and the inbox's state in.
pub const GLOBAL: &str = "opencode.global.dat";

/// The shown session while its transcript is only the boot record's preview: the first frame
/// draws it, and the server's first page of it ends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColdTranscript {
    pub id: String,
    /// The session has messages before the preview's first: the timeline lays the preview out as
    /// it will stand once they land above it (at its end, with the gap a prompt has under a turn),
    /// so nothing moves when they do.
    pub older: bool,
}
/// Minimum sidebar width restored from global layout (`sidebar.rs`).
pub const SIDEBAR_MIN: f32 = 136.0;
/// Maximum sidebar width restored from global layout (`sidebar.rs`).
pub const SIDEBAR_MAX: f32 = 640.0;

/// A saved page.
#[derive(Debug, PartialEq)]
enum Saved {
    Route(RestoreRoute),
    /// Settings on this tab, which closes to Home (Desktop's `source` without a saved one).
    Settings(String),
}

fn route_from(href: &str) -> Option<Saved> {
    Some(match Page::parse(href)? {
        Page::Home | Page::Settings(None) => Saved::Route(RestoreRoute::Home),
        Page::Settings(Some(tab)) => Saved::Settings(tab),
        Page::Draft(id) => Saved::Route(RestoreRoute::Draft(id)),
        Page::Session { server, session_id } => Saved::Route(RestoreRoute::session(server, session_id)),
    })
}

/// Puts back the window's saved page, drafts, closed tabs and panes, and what every window
/// shares (live mode, before the first frame). `server` is the app's own server.
pub fn restore_ui(host: &mut dyn RestoreHost, doc: &WindowDoc, server: &str) {
    let tabs = host.tabs();
    let home_return = doc.recent.as_ref().and_then(|key| tabs.iter().find(|t| t.key() == *key)).map(|t| t.uid.clone());
    host.set_home_return_tab(home_return);

    let namespace = opencode_storage::window_namespace(host.window_id());
    let recent = host.storage_json(&namespace, "tabs.recent");
    // The session that was routed in that tab, said only beside the key it was saved with.
    let routed = recent.as_ref().filter(|r| doc.recent.is_some() && r["key"].as_str().and_then(TabKey::parse) == doc.recent);
    host.set_saved_routed_child(routed.and_then(|r| r["routeSessionId"].as_str()).map(str::to_owned));
    let last_project = recent.and_then(|r| {
        Some((ServerKey::new(r["target"]["server"].as_str()?), r["target"]["directory"].as_str()?.to_owned()))
    });
    host.set_last_project(last_project);

    {
        let r = host.restore_mut();
        r.drafts = HashMap::new();
        r.draft_owners.clear();
        r.shown_server = None;
        r.shown_unhydrated = None;
    }
    // `restore_ui` resets `Written::default()` and calls `note_written` below, so skip
    // computing immediately-discarded draft digests on the pre-Frame-0 boot path.
    take_drafts(host, &doc.drafts, false);
    host.restore_closed_tabs(&doc.closed);
    host.restore_mut().unread_closed = doc.unread_closed.clone();

    let inbox_v = host.storage_json(GLOBAL, "sidebar.inbox").unwrap_or(Value::Null);
    let organize_v = host.storage_json(GLOBAL, "sidebar.organize").unwrap_or(Value::Null);
    let layout_v = host.storage_json(GLOBAL, "layout").unwrap_or(Value::Null);
    host.restore_mut().inbox = InboxUi::from_json(&inbox_v);
    host.apply_organize(parse_organize(&organize_v));

    let saved = match doc.last_active_url.as_deref().and_then(route_from) {
        Some(Saved::Route(route)) => Some(route),
        Some(Saved::Settings(tab)) => {
            host.open_restored_settings(&tab);
            Some(RestoreRoute::Home)
        }
        None => None,
    };

    // The window starts on the app's own server (`App::load_live`).
    let own = ServerKey::sidecar();
    let waiting = host.sidecar_launch_waiting();
    host.restore_mut().boot_previews.clear();

    let mut skipped_session = false;
    if let Some(route) = saved {
        let lost = match &route {
            // A session of another server keeps its page while its tab does: that server
            // answers after the window opens.
            RestoreRoute::Session { server, id } => {
                !(waiting && *server == own) && !tabs.iter().any(|t| t.id == *id) && !(*server == own && host.has_session(id))
            }
            RestoreRoute::Draft(id) => !tabs.iter().any(|t| t.id == *id && t.is_draft),
            RestoreRoute::Home => false,
        };
        if !lost {
            if let RestoreRoute::Session { server: on, id } = &route {
                if host.take_skip_restore(id) {
                    let title = tabs
                        .iter()
                        .find(|t| t.matches(on, id) && !t.title.trim().is_empty())
                        .map(|t| t.title.trim().to_owned())
                        .or_else(|| host.session_title(id).map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned))
                        .unwrap_or_default();
                    host.note_skipped_restore(on.clone(), id.clone(), title);
                    skipped_session = true;
                } else {
                    host.note_restoring_session(id);
                }
            }
            if !skipped_session {
                if let RestoreRoute::Session { server: on, id } = &route
                    && (waiting || *on != own)
                    && !host.has_transcript(id)
                    && let Some(used) = preview::take_boot_preview(host, on, id)
                {
                    let older = preview::older_on(host, &used, id);
                    host.set_cold_transcript(ColdTranscript { id: id.clone(), older });
                }
                host.set_route(route);
            }
        }
    }

    // Deferred launches (`waiting`) stash non-active background tabs' boot previews right after
    // Frame 0 in `on_ready` (`stash_background_boot_previews`) before `storage::presented()` drops
    // the boot packet, keeping Frame 0 O(1) in tab count while preserving instant tab switches.
    // Non-deferred launches (headless `--live`, local server disabled) stash remote previews here.
    if !waiting {
        for tab in tabs.iter().filter(|t| !t.is_draft && t.server != own) {
            preview::stash_boot_preview(host, &tab.server, &tab.id);
        }
    }

    let sidebar = &layout_v["sidebar"];
    if let Some(open) = sidebar["opened"].as_bool() {
        host.set_sidebar_open(open);
    }
    // The vertical tabs sidebar's width lives in `layout.tabsSidebarWidth`, kept apart from
    // legacy `layout.sidebar.width` so stale values from the old sidebar are not reused
    // (`packages/app/src/shell/state/layout.tsx`, `opencode#68275`).
    if let Some(w) = layout_v["tabsSidebarWidth"].as_f64().filter(|w| w.is_finite()) {
        host.set_sidebar_width((w as f32).clamp(SIDEBAR_MIN, SIDEBAR_MAX));
    }
    host.restore_side_json(doc.side.as_ref().unwrap_or(&Value::Null));
    let browser_tabs_v = host.storage_json(&namespace, "browser.tabs").unwrap_or(Value::Null);
    let browser_rekeyed = host.restore_browser_tabs(&browser_tabs_v);
    places::restore_places(host);
    host.load_persisted_terminals(server);
    let _ = show_draft(host);

    // What was read is what's stored: nothing is written until something changes.
    *host.restore().written.borrow_mut() = Written::default();
    note_written(host);
    // `side` is stored as it was read (a profile from before `side.rest` has every session's
    // panels in it): once hydrated, the split is written (`hydrate_restore`). `written.keys`
    // stores structural `RowDigest`s compared by `PERSIST_FLUSH` (`save_window_if_changed`), so
    // both rows keep `digest_value` parity rather than raw-text `digest_str`.
    if !browser_rekeyed {
        let mut written = host.restore().written.borrow_mut();
        if let Some(side) = &doc.side {
            written.keys.insert("side", digest_value(side));
        }
        written.keys.insert("browser.tabs", digest_value(&browser_tabs_v));
    } else {
        let mut written = host.restore().written.borrow_mut();
        written.keys.remove("side");
        written.keys.remove("browser.tabs");
    }
    let initial_hot = hot_side_hash(&host.tabs(), &host.route());
    if let Some(versions) = host.restore_versions() {
        let r = host.restore();
        r.versions.set(Some(versions));
        r.hot_side_hash.set(Some(initial_hot));
    } else {
        let stamp = restore_stamp(host);
        host.restore().stamp.set(Some(stamp));
    }
    if skipped_session || browser_rekeyed {
        let r = host.restore();
        if skipped_session {
            r.written.borrow_mut().keys.remove("lastActiveUrl");
        }
        r.invalidate_stamp();
    }
    if host.storage_is_ready() {
        hydrate_restore(host);
    }
}

/// Stashes raw boot-packet preview bytes for non-active open tabs right after Frame 0 presents
/// (before `storage::presented()` drops the boot packet), keeping Frame 0 O(1) in tab count
/// while preserving synchronous Frame-0 previews on tab switch.
pub fn stash_background_boot_previews(host: &mut dyn RestoreHost) {
    let own = ServerKey::sidecar();
    let waiting = host.sidecar_launch_waiting();
    let tabs = host.tabs();
    for tab in tabs.iter().filter(|t| !t.is_draft && (waiting || t.server != own)) {
        preview::stash_boot_preview(host, &tab.server, &tab.id);
    }
}

fn show_trouble_toast(host: &mut dyn RestoreHost, title: &str, desc: &str) {
    if let Some(id) = host.restore().storage_trouble_toast.take() { host.toast_dismiss_id(id); }
    let id = host.toast_fail_id(title, desc);
    host.restore().storage_trouble_toast.set((id != 0).then_some(id));
}

/// Says where the window's state is when it isn't simply the saved state ([`StorageNotice`]),
/// from the first poll on: a held file's stand-in shows with its notice. True when it did.
pub fn tell_storage_notice(host: &mut dyn RestoreHost) -> bool {
    match host.take_storage_notice() {
        Some(StorageNotice::Memory(why)) => {
            host.toast_fail(t!("rune.storage.memoryOnly.title"), &t!("rune.storage.memoryOnly.description", why = toast::plain(&why)));
        }
        Some(StorageNotice::Waiting) => show_trouble_toast(host, t!("rune.storage.waiting.title"), t!("rune.storage.waiting.description")),
        Some(StorageNotice::InUse) => host.toast_fail(t!("rune.storage.inUse.title"), t!("rune.storage.inUse.description")),
        Some(StorageNotice::Damaged(kept)) => {
            host.toast_fail(t!("rune.storage.damaged.title"), &t!("rune.storage.damaged.description", path = toast::plain(&kept)));
        }
        Some(StorageNotice::Checkpoint) => show_trouble_toast(host, t!("rune.storage.memoryOnly.title"), t!("rune.storage.checkpoint.description")),
        Some(StorageNotice::FirstRun) => show_trouble_toast(host, t!("rune.storage.memoryOnly.title"), t!("rune.storage.firstRun.description")),
        Some(StorageNotice::Saving) => {
            if let Some(id) = host.restore().storage_trouble_toast.take() { host.toast_dismiss_id(id); }
            host.toast_succeed(t!("rune.storage.saving.title"), "");
        }
        Some(StorageNotice::NotSaving { full: true, .. }) => show_trouble_toast(host, t!("rune.storage.diskFull.title"), t!("rune.storage.diskFull.description")),
        Some(StorageNotice::NotSaving { full: false, why }) => {
            show_trouble_toast(host, t!("rune.storage.notSaving.title"), &t!("rune.storage.writeFailed.description", why = toast::plain(&why)));
        }
        Some(StorageNotice::SeedDroppedDrafts { count, official_dir }) => {
            let title = if count == 1 {
                t!("rune.storage.seedDroppedDrafts.titleOne").to_owned()
            } else {
                t!("rune.storage.seedDroppedDrafts.titleMany", count = count)
            };
            let desc = if official_dir.is_empty() {
                t!("rune.storage.seedDroppedDrafts.description").to_owned()
            } else {
                t!("rune.storage.seedDroppedDrafts.descriptionPath", path = toast::plain(&official_dir))
            };
            host.toast_fail(&title, &desc);
        }
        Some(StorageNotice::SeedFailed { why, settled }) => {
            let title = t!("rune.storage.seedFailed.title");
            let desc = if settled {
                t!("rune.storage.seedFailed.descriptionFinal", why = toast::plain(&why))
            } else {
                t!("rune.storage.seedFailed.descriptionRetry", why = toast::plain(&why))
            };
            host.toast_fail(title, &desc);
        }
        None => return false,
    }
    true
}

fn shown_composer_untouched(host: &dyn RestoreHost, key: &str) -> bool {
    let c = host.composer();
    c.text.is_empty()
        && c.history_len() == (0, 0)
        && host.composer_mode() == Mode::Normal
        && host.attach_files().is_empty()
        && host.attach_paths().is_empty()
        && host.attach_context().is_empty()
        && !host.quote_any()
        && host.active_queue_edit_stash(key).is_none()
        && !host.restore().blobs.has_any_for(key)
}

fn has_parked_shell(modes: &[(String, Mode)], key: &str) -> bool {
    modes.iter().rev().find(|(k, _)| k.as_str() == key).is_some_and(|(_, m)| *m == Mode::Shell)
}

fn written_has_draft(host: &dyn RestoreHost, key: &str, server: Option<&ServerKey>) -> bool {
    host.restore().written.borrow().drafts.keys().any(|enc| match TabKey::parse(enc) {
        Some(TabKey::Draft(id)) => id == key,
        Some(TabKey::Session { session_id, server: owner }) => {
            session_id == key && server.is_none_or(|s| host.same_peer_key(s, &owner))
        }
        None => false,
    })
}

/// Takes saved drafts into the window: a draft is its text, or `{ text, mode }` for one in
/// shell mode, as Desktop keeps the mode in the draft it persists (`ComposerPersistedState.mode`).
/// A draft the window already holds keeps its own, except when the shown tab opened empty while
/// awaiting async draft hydration (for example on `wasm32` before IndexedDB loads) and the
/// composer is still untouched. When `record_written` is true (post-Frame-0 hydration), records
/// canonical serialized `digest_value(d)` digests matching `persist/drafts.rs` so non-canonical
/// JSON escapes never trigger unnecessary writes.
fn take_drafts(host: &mut dyn RestoreHost, drafts: &[(TabKey, Value)], record_written: bool) {
    let mut ran_codec = false;
    let mut parked_modes: Option<Vec<(String, Mode)>> = None;
    let mut queued = Vec::new();
    let mut queued_loaded = false;
    for (key, d) in drafts {
        let k = match key {
            TabKey::Draft(id) => id.clone(),
            TabKey::Session { session_id, .. } => session_id.clone(),
        };
        let (hydrate_shown, clear_unhydrated, skip) = {
            let r = host.restore();
            if record_written {
                r.written.borrow_mut().drafts.insert(key.encode(), digest_value(d));
            }
            let has_parked_queue = match key {
                TabKey::Draft(_) => false,
                TabKey::Session { server, .. } => {
                    if !queued_loaded {
                        queued_loaded = true;
                        if host.has_parked_queue_drafts() {
                            host.parked_queue_drafts(&mut queued);
                        }
                    }
                    queued.iter().any(|(srv, sid, ..)| sid == &k && host.same_peer_key(srv, server))
                }
            };
            let has_memory = r.drafts.contains_key(&k)
                || r.parked.contains_key(&k)
                || r.edits.contains_key(&k)
                || r.blobs.has_any_for(&k)
                || has_parked_queue
                || has_parked_shell(parked_modes.get_or_insert_with(|| host.parked_composer_modes()), &k);
            let is_shown = r.shown.as_deref() == Some(k.as_str());
            let matches_shown_server = match key {
                TabKey::Draft(_) => true,
                TabKey::Session { server, .. } => {
                    r.shown_server.as_ref().is_none_or(|s| host.same_peer_key(s, server))
                }
            };
            let waiting_shown =
                is_shown && matches_shown_server && r.shown_unhydrated.as_deref() == Some(k.as_str());
            let hydrate_shown =
                record_written && waiting_shown && !has_memory && shown_composer_untouched(host, &k);
            (hydrate_shown, waiting_shown, has_memory || (is_shown && !hydrate_shown))
        };
        if skip {
            if clear_unhydrated {
                host.restore_mut().shown_unhydrated = None;
            }
            continue;
        }
        let draft = draft_doc::decode(d);
        let parked_kept = draft.parked.worth_keeping(&draft.text);
        let keep_owner = !draft.text.trim().is_empty() || parked_kept || draft.shell;
        {
            let r = host.restore_mut();
            if clear_unhydrated {
                r.shown_unhydrated = None;
            }
            if !draft.text.is_empty() {
                if draft.text.len() >= DraftText::COMPRESS_MIN_BYTES {
                    ran_codec = true;
                }
                r.drafts.insert(k.clone(), DraftText::settled(&draft.text));
            }
            if parked_kept {
                r.parked.insert(k.clone(), draft.parked);
            }
            if let TabKey::Session { server, .. } = key && keep_owner {
                r.draft_owners.insert(k.clone(), server.clone());
            }
        }
        if draft.shell {
            host.park_composer_mode(k.clone(), Mode::Shell);
            if !hydrate_shown && let Some(modes) = &mut parked_modes {
                modes.push((k.clone(), Mode::Shell));
            }
        }
        if hydrate_shown && (!draft.text.is_empty() || parked_kept || draft.shell) {
            parked::put_composer_draft(host, Some(&k));
            if draft.shell {
                host.swap_composer_mode_draft(None, Some(&k));
            }
        }
    }
    if ran_codec {
        opencode_kit::model::release_tls_zstd_contexts();
    }
}

/// The storage is ready (or the drafts it was reading came in): the window takes its closed
/// tabs and the drafts the boot packet didn't hold. Steps [`Hydration`]; true when it did
/// (the window has more to draw).
pub fn hydrate_restore(host: &mut dyn RestoreHost) -> bool {
    match &host.restore().hydration {
        Hydration::Done => return false,
        Hydration::Loading { read } if !read.load(Ordering::Acquire) => return false,
        _ if !host.storage_is_ready() => return false,
        _ => {}
    }
    let mut expired = Vec::new();
    if matches!(host.restore().hydration, Hydration::Boot) {
        let hydrated = doc::load_hydration_rows(host);
        let now_ms = host.now_ms();
        // Tabs closed since launch stay newest.
        expired = host.hydrate_closed_tabs(&hydrated.closed, &hydrated.closed_drafts, now_ms);
        let closed = closed_json(&host.closed_tabs_doc(), &hydrated.unread_closed);
        let closed_drafts = host.closed_drafts_json();
        host.restore_side_rest(&hydrated.side_rest);
        let browser_rekeyed =
            host.restore_browser_tabs_rest(&hydrated.browser_tabs_rest, &hydrated.browser_tabs_icons);
        let r = host.restore_mut();
        r.unread_closed = hydrated.unread_closed;
        {
            let mut written = r.written.borrow_mut();
            written.keys.insert("tabs.closed", digest_value(&closed));
            written.keys.insert("rune.closedDrafts", digest_value(&closed_drafts));
            if !browser_rekeyed {
                written.keys.insert("side.rest", digest_value(&hydrated.side_rest));
                written.keys.insert("browser.tabs.rest", digest_value(&hydrated.browser_tabs_rest));
                written.keys.insert("browser.tabs.icons", digest_value(&hydrated.browser_tabs_icons));
            } else {
                written.keys.remove("side.rest");
                written.keys.remove("browser.tabs.rest");
                written.keys.remove("browser.tabs.icons");
            }
        }
        // The next poll compares every row with what's stored (writes only what differs).
        r.invalidate_stamp();
    }
    let (ready, pending) = doc::window_drafts(host);
    take_drafts(host, &ready, true);
    // A draft closed more than a week ago goes with its words.
    if !expired.is_empty() {
        let r = host.restore_mut();
        for id in expired {
            r.clear_draft_memory(&id);
        }
    }
    // A draft that still can't be read after its load stays where it is, unshown.
    if pending.is_empty() || matches!(host.restore().hydration, Hydration::Loading { .. }) {
        let r = host.restore_mut();
        r.hydration = Hydration::Done;
        r.shown_unhydrated = None;
        return true;
    }
    let read = Arc::new(AtomicBool::new(false));
    host.restore_mut().hydration = Hydration::Loading { read: read.clone() };
    let keys: Vec<&str> = pending.iter().map(String::as_str).collect();
    let waker = host.waker();
    host.storage_load_docs(
        &keys,
        Box::new(move || {
            read.store(true, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        }),
    );
    true
}

/// Whether the window has everything it saved (`Hydration::Done`).
pub fn hydrated(host: &dyn RestoreHost) -> bool {
    host.restore().hydrated()
}

/// Flushes and drops off-route/expired `Copies::deferred` buffers (or all deferred buffers when
/// `force_deferred` is true), shrinking empty map capacity, and drops stale `boot_previews` for
/// live/online servers approved by `can_drop_boot_preview` once initial hydration is complete and
/// [`BOOT_PREVIEW_TTL_SECS`] has elapsed since launch. Callers should guard with
/// [`Restore::has_trimmable`] via an untracked read so clean windows never bump `RESTORE`.
pub fn trim_restore(
    host: &mut dyn RestoreHost,
    force_deferred: bool,
    can_drop_boot_preview: Option<&dyn Fn(&ServerKey) -> bool>,
) {
    let current_route = match host.route() {
        RestoreRoute::Session { server, id } => Some((server, id)),
        _ => None,
    };
    copies_ops::flush_due_deferred(host, current_route.as_ref(), force_deferred, None);
    let clock = host.clock();
    if let Some(can_drop) = can_drop_boot_preview
        && host.restore().hydrated()
        && clock.is_finite()
        && clock >= preview::BOOT_PREVIEW_TTL_SECS
    {
        let _ = preview::clear_stale_boot_previews(host, can_drop);
    }
    if can_drop_boot_preview.is_some() || force_deferred {
        trim_drafts_and_edits(host);
    }
}

/// Maintenance / FullRest trim for inactive drafts, disk-confirmed parked blobs, empty-undo
/// parked editors, and collection slack. Only bumps `RESTORE` when work is actually present.
fn trim_drafts_and_edits(host: &mut dyn RestoreHost) {
    let (has_work, orphan_owners) = {
        let r = host.restore();
        let shown = r.shown.as_deref();
        let win = host.window_id();
        let mut modes: Option<Vec<(String, Mode)>> = None;
        let orphans: Vec<String> = r
            .draft_owners
            .iter()
            .filter(|(k, srv)| {
                let key = k.as_str();
                shown != Some(key)
                    && !r.drafts.contains_key(key)
                    && !r.parked.get(key).is_some_and(|p| !p.is_empty())
                    && !r.blobs.has_any_for(key)
                    && !parked::has_staged_attachments(win, *srv, key)
                    && !modes
                        .get_or_insert_with(|| host.parked_composer_modes())
                        .iter()
                        .rev()
                        .find(|(mk, _)| mk.as_str() == key)
                        .is_some_and(|(_, m)| *m == Mode::Shell)
            })
            .map(|(k, _)| k.clone())
            .collect();
        let work = !orphans.is_empty()
            || r.drafts.iter().any(|(k, d)| shown != Some(k.as_str()) && d.can_trim())
            || r.parked.iter().any(|(k, p)| shown != Some(k.as_str()) && p.has_dehydratable())
            || r.edits.iter().any(|(k, e)| shown != Some(k.as_str()) && e.history_len() == (0, 0))
            || r.has_collection_slack();
        (work, orphans)
    };
    if !has_work {
        return;
    }
    let mut ran_codec = false;
    {
        let r = host.restore_mut();
        let Restore { drafts, parked, edits, draft_owners, blobs, undo, written, shown, .. } = r;
        let shown = shown.as_deref();
        for (k, d) in drafts.iter_mut() {
            if shown != Some(k.as_str()) {
                ran_codec |= d.settle();
            }
        }
        for (k, p) in parked.iter_mut() {
            if shown != Some(k.as_str()) {
                p.dehydrate_confirmed();
            }
            p.shrink_slack();
        }
        // Only drop inactive editors with empty undo/redo history so unpersisted undo is never lost.
        edits.retain(|k, e| shown == Some(k.as_str()) || e.history_len() != (0, 0));
        for k in orphan_owners {
            draft_owners.remove(&k);
        }
        // Prune dead weak blob refs after dehydration drops `Arc<[u8]>` buffers.
        blobs.trim_slack();
        undo.shrink_slack();
        shrink_map_2x(drafts);
        shrink_map_2x(parked);
        shrink_map_2x(edits);
        shrink_map_2x(draft_owners);
        shrink_map_2x(&mut written.borrow_mut().drafts);
    }
    if ran_codec {
        opencode_kit::model::release_tls_zstd_contexts();
    }
}

/// Settings reopened on its page loads what the page reads, once the server is the source.
pub fn resume_settings_page(host: &mut dyn RestoreHost) {
    if host.settings_open() {
        host.reopen_settings_page(&mut rune::Tx::default());
    }
}

fn flush_snapshots(host: &mut dyn RestoreHost) {
    undo_ops::flush_undo(host);
    preview::poll_preview(host, true);
}

/// When the window closes: the newest draft goes out to the storage, which lands it at once.
pub fn save_on_close(host: &mut dyn RestoreHost) {
    persist::save_on_close_with(host, flush_snapshots);
}

/// When the app starts to quit (`App::on_quit`, every window): what the window keeps is
/// queued, the window list and its frame with it; the last window to quit lands every
/// window's rows in one transaction before the process may end (`windows::quit_saved`).
pub fn save_on_quit(host: &mut dyn RestoreHost) {
    persist::save_on_quit_with(host, flush_snapshots);
}

/// Swaps the composer's draft when the route moves to another: its words, pills, attachments,
/// context and quotes go with the draft they were made in. A story's composer is its own.
pub fn show_draft(host: &mut dyn RestoreHost) -> bool {
    let route = host.route();
    let key = draft_key(&route);
    let next_server = match &route {
        RestoreRoute::Session { server, .. } => Some(server.clone()),
        RestoreRoute::Draft(id) => Some(parked::owner_server_for_draft(host, id)),
        RestoreRoute::Home => None,
    };
    if key == host.restore().shown || host.stage_active() {
        if !host.stage_active() && host.restore().shown_server != next_server {
            let server_changed = host.restore().shown_server.as_ref().is_some_and(|prev| {
                next_server.as_ref().is_none_or(|next| !host.same_peer_key(prev, next))
            });
            if let Some(id) = key.as_deref()
                && !id.starts_with("draft_")
            {
                if host.restore().shown_server.is_some() {
                    host.park_queue_edit(id);
                }
                let r = host.restore_mut();
                r.shown_server = next_server;
                if server_changed {
                    r.shown_unhydrated = None;
                }
                host.resume_queue_edit(id);
                return true;
            }
            let r = host.restore_mut();
            r.shown_server = next_server;
            if server_changed {
                r.shown_unhydrated = None;
            }
        }
        return false;
    }
    // Before any draft showed, what a scene put in the composer is the page's draft.
    if host.restore().shown.is_none()
        && (!host.composer().text.is_empty()
            || !host.attach_files().is_empty()
            || !host.attach_paths().is_empty()
            || host.quote_any())
    {
        let r = host.restore_mut();
        r.shown = key;
        r.shown_server = next_server;
        return false;
    }
    let old_shown = host.restore().shown.clone();
    let has_queue_edit = old_shown.as_deref().is_some_and(|k| host.has_queue_edit(k))
        || key.as_deref().is_some_and(|k| host.has_queue_edit(k));
    if let Some(old) = old_shown.as_deref() {
        host.park_queue_edit(old);
    }
    let old_was_normal = host.composer_mode() == Mode::Normal;
    host.swap_composer_mode_draft(old_shown.as_deref(), key.as_deref());
    let has_entry = |r: &Restore, k: &str| {
        r.drafts.contains_key(k) || r.parked.contains_key(k) || r.edits.contains_key(k)
            || r.draft_owners.contains_key(k) || r.blobs.has_any_for(k)
    };
    let clean_empty = old_was_normal && !has_queue_edit
        && parked::composer_is_clean_empty(host.composer())
        && host.attach_files().is_empty() && host.attach_paths().is_empty() && host.attach_context().is_empty()
        && !host.quote_any() && !parked::has_any_staged() && !host.has_parked_queue_drafts()
        && {
            let r = host.restore();
            old_shown.as_deref().is_none_or(|k| !has_entry(r, k))
                && key.as_deref().is_none_or(|k| !has_entry(r, k))
        };
    if clean_empty {
        let _ = host.take_quotes();
        host.suggest_drop();
        {
            let r = host.restore_mut_untracked();
            r.shown = key.clone();
            r.shown_server = next_server;
            r.shown_unhydrated = None;
        }
        let mark_unhydrated = !host.restore().hydrated()
            && key.as_deref().is_some_and(|k| {
                shown_composer_untouched(host, k)
                    && !written_has_draft(host, k, host.restore().shown_server())
            });
        if mark_unhydrated {
            host.restore_mut_untracked().shown_unhydrated = key.clone();
        }
        if let Some(next) = key.as_deref() {
            host.resume_queue_edit(next);
        }
        return false;
    }
    // The field itself (its undo history) waits for the draft to show again when non-empty.
    let edit = parked::snapshot_edit(host.composer());
    let (text, parked) = parked::take_composer_draft(host, old_shown.as_deref());
    let (old, old_server) = {
        let r = host.restore_mut();
        r.shown_unhydrated = None;
        (r.shown.take(), r.shown_server.take())
    };
    if let Some(old) = old {
        parked::park_draft_for(host, old.clone(), text, parked, old_server);
        parked::keep_edit(host, old, edit);
    }
    let had_memory = key.as_deref().is_some_and(|k| {
        let r = host.restore();
        r.drafts.contains_key(k)
            || r.parked.contains_key(k)
            || r.edits.contains_key(k)
            || r.blobs.has_any_for(k)
    });
    // Another draft replaces this one: no list or recalled prompt applies to it (`history.reset`).
    host.suggest_drop();
    parked::put_composer_draft(host, key.as_deref());
    let shown_unhydrated = (!host.restore().hydrated() && !had_memory)
        .then(|| {
            key.as_deref()
                .filter(|k| {
                    shown_composer_untouched(host, k)
                        && !written_has_draft(host, k, next_server.as_ref())
                })
                .map(str::to_owned)
        })
        .flatten();
    {
        let r = host.restore_mut();
        r.shown = key.clone();
        r.shown_server = next_server;
        r.shown_unhydrated = shown_unhydrated;
    }
    if let Some(next) = key.as_deref() {
        host.resume_queue_edit(next);
        parked::deliver_parked_attachments(host, next);
    }
    true
}
