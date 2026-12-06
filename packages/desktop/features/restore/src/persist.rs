//! Live persistence and incremental row diffing for restored window and shared global state.
//!
//! Every poll checks a cheap hash stamp ([`restore_stamp`]) and, only when something changed,
//! writes solely the window rows (`opencode.window.<id>.dat`), shared global keys
//! (`opencode.global.dat`), and per-tab draft documents that actually differ from what was last
//! persisted.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, PromptComment};
use opencode_kit::servers::key::Route as Page;
use opencode_kit::servers::{ServerKey, TabKey};
use opencode_runtime::composer_mode::Mode;
use opencode_servers::tabs::ClosedTab;
use serde_json::{Value, json};

use crate::state::organize_expanded_sorted;
use crate::{ContextFile, GLOBAL, Parked, RestoreHost, RestoreRoute, RestoreTab, RestoreVersions, doc, draft_doc, hydrated, parked, undo};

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
    r.side_rest_stamp.set(None);
    r.side_rest_ver.set(None);
    r.side_deferred.set(false);
    r.drafts_stamp.set(None);
}

struct HashWriter<'a, H>(&'a mut H);

impl<H: Hasher> std::io::Write for HashWriter<'_, H> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_json<T: serde::Serialize + ?Sized>(v: &T, h: &mut impl Hasher) -> Option<()> {
    0u8.hash(h);
    serde_json::to_writer(HashWriter(h), v).ok()
}

fn hash_draft_tab_key(
    host: &dyn RestoreHost,
    key: &str,
    route: &mut Option<RestoreRoute>,
    server: &mut Option<ServerKey>,
    h: &mut impl Hasher,
) {
    if let Some(tab_key) = host.tab_key_by_id(key) {
        match &tab_key {
            TabKey::Draft(id) => (0u8, id).hash(h),
            TabKey::Session { server: s, session_id } => (1u8, s, session_id).hash(h),
        }
        return;
    }
    if key.starts_with("draft_") {
        (0u8, key).hash(h);
        return;
    }
    let r = route.get_or_insert_with(|| host.route());
    let srv = match r {
        RestoreRoute::Session { server: s, id } if id == key => s,
        _ => server.get_or_insert_with(|| host.current_server()),
    };
    (1u8, srv, key).hash(h);
}

struct DraftEntry<'a, P, Q> {
    key: &'a str,
    text: &'a str,
    shell: bool,
    has_rich: bool,
    caret: Option<usize>,
    pills: P,
    files: &'a [Attachment],
    paths: &'a [PathAttachment],
    context: &'a [ContextFile],
    quotes: Q,
    blobs: &'a draft_doc::Blobs,
    pending: Option<&'a Vec<Value>>,
}

struct DraftStampAcc {
    count: usize,
    sum_a: u64,
    sum_b: u64,
    xor_a: u64,
    xor_b: u64,
    route: Option<RestoreRoute>,
    server: Option<ServerKey>,
}

impl DraftStampAcc {
    fn new() -> Self {
        Self { count: 0, sum_a: 0, sum_b: 0, xor_a: 0, xor_b: 0, route: None, server: None }
    }

    /// Feeds one canonical draft entry matching `draft_doc::encode` identically whether live in
    /// the composer (`shown`) or parked. Returns `None` on a `serde_json` write error to force a
    /// full `sync_all_drafts` fallback.
    fn push<'a, 'p, 'q, P, Q>(&mut self, host: &dyn RestoreHost, entry: DraftEntry<'a, P, Q>) -> Option<()>
    where
        P: Iterator<Item = (Range<usize>, &'p str)>,
        Q: Iterator<Item = &'q PromptComment>,
    {
        let pending_slice = entry.pending.map_or(&[][..], Vec::as_slice);
        let has_pending = !pending_slice.is_empty();
        if !entry.has_rich && !has_pending && !entry.shell && entry.text.trim().is_empty() {
            return Some(());
        }
        let mut eh = DefaultHasher::new();
        hash_draft_tab_key(host, entry.key, &mut self.route, &mut self.server, &mut eh);
        entry.text.hash(&mut eh);
        entry.shell.hash(&mut eh);
        let rich_or_pending = entry.has_rich || has_pending;
        rich_or_pending.hash(&mut eh);
        if rich_or_pending {
            if entry.has_rich {
                entry.caret.filter(|&c| c != entry.text.len()).hash(&mut eh);
                let mut pill_count = 0usize;
                for (r, id) in entry.pills {
                    pill_count += 1;
                    (r.start, r.end, id).hash(&mut eh);
                }
                pill_count.hash(&mut eh);
                entry.paths.len().hash(&mut eh);
                for p in entry.paths {
                    hash_json(p, &mut eh)?;
                }
                entry.context.len().hash(&mut eh);
                for c in entry.context {
                    let ContextFile { path, start, end } = c;
                    (path, start, end).hash(&mut eh);
                }
                let mut quote_count = 0usize;
                for q in entry.quotes {
                    quote_count += 1;
                    hash_json(q, &mut eh)?;
                }
                quote_count.hash(&mut eh);
                let mut file_count = 0usize;
                for f in entry.files {
                    let Attachment { mime, name, bytes, media } = f;
                    match (media, entry.blobs.id(bytes)) {
                        (Some(media), _) => {
                            file_count += 1;
                            (1u8, name, mime, media).hash(&mut eh);
                        }
                        (None, Some(id)) => {
                            file_count += 1;
                            (2u8, name, mime, bytes.len(), id).hash(&mut eh);
                        }
                        (None, None) => {}
                    }
                }
                file_count.hash(&mut eh);
            } else {
                // Matches `draft_doc::encode`'s `rich.unwrap_or_default()` when only pending blobs exist.
                (Option::<usize>::None, 0usize, 0usize, 0usize, 0usize, 0usize).hash(&mut eh);
            }
            pending_slice.len().hash(&mut eh);
            for v in pending_slice {
                hash_json(v, &mut eh)?;
            }
        }
        let a = eh.finish();
        1u8.hash(&mut eh);
        let b = eh.finish();
        self.count += 1;
        self.sum_a = self.sum_a.wrapping_add(a);
        self.sum_b = self.sum_b.wrapping_add(b);
        self.xor_a ^= a;
        self.xor_b ^= b;
        Some(())
    }

    fn finish(self) -> (u64, u64) {
        let mut out = DefaultHasher::new();
        (self.count, self.sum_a, self.sum_b, self.xor_a, self.xor_b).hash(&mut out);
        let lo = out.finish();
        1u8.hash(&mut out);
        let hi = out.finish();
        (lo, hi)
    }
}

/// Deterministic 128-bit stamp over every input to [`drafts_now`] (`r.drafts`, `r.parked`,
/// `r.blobs` pending + resolved ids, `parked_composer_modes`, active composer/`shown`, and each
/// non-empty draft's resolved [`draft_tab_key`]). Canonical across park/unpark swaps so route
/// switches and unrelated `RESTORE` bumps skip `sync_all_drafts` without missing any change.
fn drafts_stamp(host: &dyn RestoreHost) -> Option<(u64, u64)> {
    let r = host.restore();
    let shown = r.shown.as_deref();
    let parked_modes = host.parked_composer_modes();
    let is_parked_shell = |k: &str| {
        parked_modes.iter().rev().find(|(mk, _)| mk.as_str() == k).is_some_and(|(_, m)| *m == Mode::Shell)
    };
    let mut acc = DraftStampAcc::new();
    let mut push_parked = |k: &str, text: &str| -> Option<()> {
        let (has_rich, caret, pills, files, paths, context, quotes) = match r.parked.get(k) {
            Some(Parked { pills, caret, files, paths, context, quotes }) => {
                let rich = !files.is_empty()
                    || !paths.is_empty()
                    || !context.is_empty()
                    || !quotes.is_empty()
                    || (!text.trim().is_empty()
                        && (!pills.is_empty() || caret.is_some_and(|c| c != text.len())));
                (rich, *caret, pills.as_slice(), files.as_slice(), paths.as_slice(), context.as_slice(), quotes.as_slice())
            }
            None => (false, None, &[][..], &[][..], &[][..], &[][..], &[][..]),
        };
        acc.push(
            host,
            DraftEntry {
                key: k,
                text,
                shell: is_parked_shell(k),
                has_rich,
                caret,
                pills: pills.iter().map(|(range, id)| (range.clone(), id.as_str())),
                files,
                paths,
                context,
                quotes: quotes.iter(),
                blobs: &r.blobs,
                pending: r.blobs.pending_for(k),
            },
        )
    };
    for (k, text) in &r.drafts {
        if shown != Some(k.as_str()) {
            push_parked(k, text)?;
        }
    }
    for k in r.parked.keys() {
        if shown != Some(k.as_str()) && !r.drafts.contains_key(k) {
            push_parked(k, "")?;
        }
    }
    for k in r.blobs_pending() {
        if shown != Some(k.as_str()) && !r.drafts.contains_key(k) && !r.parked.contains_key(k) {
            push_parked(k, "")?;
        }
    }
    for (i, (k, _)) in parked_modes.iter().enumerate() {
        if shown != Some(k.as_str())
            && !r.drafts.contains_key(k)
            && !r.parked.contains_key(k)
            && r.blobs.pending_for(k).is_none()
            && !parked_modes[..i].iter().any(|(pk, _)| pk == k)
        {
            push_parked(k, "")?;
        }
    }
    if let Some(k) = shown {
        let composer = host.composer();
        let text = composer.text.as_str();
        let shell = host.composer_mode() == Mode::Shell;
        let caret = composer.range().1.min(text.len());
        let files = host.attach_files();
        let paths = host.attach_paths();
        let context = host.attach_context();
        let has_quotes = host.quote_any();
        let has_rich = !files.is_empty()
            || !paths.is_empty()
            || !context.is_empty()
            || has_quotes
            || (!text.trim().is_empty() && (composer.pills().next().is_some() || caret != text.len()));
        let quotes = if has_quotes { host.quote_comments() } else { Vec::new() };
        acc.push(
            host,
            DraftEntry {
                key: k,
                text,
                shell,
                has_rich,
                caret: Some(caret),
                pills: composer.pills(),
                files,
                paths,
                context,
                quotes: quotes.into_iter(),
                blobs: &r.blobs,
                pending: r.blobs.pending_for(k),
            },
        )?;
    }
    Some(acc.finish())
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
                            let side_rest = host.side_json_where(&is_rest);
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
    host.restore().versions.set(after);
}

/// Called every poll: on any change, hands only the dirty rows to storage (memory now, the
/// database behind). Callers outside the scheduled tick (`save_on_close`, `save_on_quit`,
/// visibility hide) run `show_draft` and `hydrate_restore` first; the per-frame schedule already
/// runs them before `poll_restore`.
pub fn poll_restore(host: &mut dyn RestoreHost) {
    poll_restore_mode(host, false);
}

/// Like [`poll_restore`], but flushes `side` / `side.rest` unconditionally even while a panel
/// resize drag is active (used on visibility hide, window close, and app quit).
pub fn poll_restore_now(host: &mut dyn RestoreHost) {
    poll_restore_mode(host, true);
}

fn poll_restore_mode(host: &mut dyn RestoreHost, now: bool) {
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
