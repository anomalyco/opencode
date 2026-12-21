//! The `wasm32` backend: the browser's own stores behind the same path-free API, as Desktop's web
//! build keeps them (`packages/app/src/runtime/persistence/{storage,drafts}.ts`).
//!
//! - `localStorage` holds `state` (`<name>:<key>`, as Desktop's web `persisted()` does), window
//!   frames, plugin overrides and trust. It's read once, synchronously, at open: the whole state
//!   cache is in memory before the first frame. State and window writes go through Desktop's
//!   `WriteBehind` machine (2 s; `pagehide`/`visibilitychange` flush immediately).
//! - `IndexedDB` (`opencode-rune-storage`, v1) holds documents, blobs, the outbox, session
//!   previews and caches. Document (3 s) and preview/cache (5 s) writes coalesce via `WriteBehind`
//!   (flushed on `FlushReason`/`pagehide`/`OutboxOp::Put`), eliminating per-keystroke transactions.
//!   Unreferenced blobs are swept atomically by Desktop's `DraftGc` machine using persisted
//!   `touched_at` metadata.

mod coalesce;
pub(crate) mod idb;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use rune_core::machine::Seq;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use self::coalesce::{
    DocValue, StateKey, StateValue, TaggedValue, caches_event, docs_event, flush_all,
    flush_docs_for_outbox, has_any_pending, load_docs, load_state, ls_set_classified,
    previews_event, replay_draft_journal, state_event, unpack_tagged, windows_event,
};
use self::idb::{Idb, QueuedIdb, collect, get, open_idb, put_blob_with_meta};
use crate::cache::DocsIndex;
use crate::machine::draft_gc::{self, DraftGcEffect, DraftGcEvent, DraftGcState, STARTUP_COLLECT_DELAY_MS};
use crate::machine::write_behind::{self as wb, WriteBehindEvent, WriteBehindState};
use crate::{Cmd, FlushReason, FlushReport, Storage, WindowFrame};

pub(super) const FRAMES: &str = "rune.window_state";
const PLUGINS: &str = "rune.plugin";
const TRUST: &str = "rune.plugin_trust";
const MAX_LEGACY_SETTINGS_V3_BYTES: usize = 512 * 1024;

/// What the open read.
#[derive(Clone, Debug, Default)]
pub struct BootReport {
    pub keys: usize,
    pub micros: f64,
    pub error: Option<String>,
    /// Never set on the web (the browser's storage has no file to move aside); native's twin.
    pub damaged: Option<std::path::PathBuf>,
    pub created: bool,
    pub journal_replayed: bool,
}

pub(crate) struct Web {
    pub(super) ls: Option<web_sys::Storage>,
    /// Active server base URL captured from `StorageConfig::app` (`app.sidecar.last()`), used to
    /// qualify `"sidecar"` IndexedDB preview/cache keys so `?server=A` and `?server=B` never collide.
    sidecar: Option<String>,
    pub(crate) idb: Idb,
    pub(super) seq: Seq,
    pub(super) state: WriteBehindState<StateKey, StateValue>,
    pub(super) windows: WriteBehindState<String, Option<WindowFrame>>,
    pub(super) docs: WriteBehindState<String, DocValue>,
    pub(super) previews: WriteBehindState<String, TaggedValue>,
    pub(super) caches: WriteBehindState<String, TaggedValue>,
    gc: DraftGcState,
    /// In-memory mirror of recently touched blobs (persisted in IDB `"blobs"` under `"meta:<id>"`).
    pub(crate) touched: HashMap<String, i64>,
    pub(super) docs_index_waiters: Vec<crate::Loaded>,
    pub(crate) cache: Arc<std::sync::Mutex<crate::cache::Cache>>,
}

pub(crate) struct Backend {
    web: Option<Rc<RefCell<Web>>>,
}

// SAFETY: wasm32-unknown-unknown has one thread; the Rc inside is never seen by another.
#[allow(unsafe_code)]
unsafe impl Send for Backend {}
// SAFETY: as above, one thread.
#[allow(unsafe_code)]
unsafe impl Sync for Backend {}

pub(crate) fn now_ms() -> i64 {
    js_sys::Date::now() as i64
}

enum ActiveWindows {
    Empty,
    Active(HashSet<String>),
}

pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn server_hash(sidecar: Option<&str>) -> Option<u64> {
    let base = sidecar?.trim().trim_end_matches('/');
    (!base.is_empty()).then(|| fnv1a_64(base.as_bytes()))
}

fn parse_window_ids(raw: &str) -> Option<Vec<String>> {
    let ids = serde_json::from_str::<Vec<String>>(raw).ok()?;
    Some(ids.into_iter().filter(|id| !id.is_empty()).map(|id| crate::window_namespace(&id)).collect())
}

fn read_active_windows(
    ls: Option<&web_sys::Storage>,
    ss: Option<&web_sys::Storage>,
    sidecar: Option<&str>,
) -> ActiveWindows {
    let mut active = HashSet::new();
    active.insert("opencode.window.browser.dat".to_owned());
    if let Some(hash) = server_hash(sidecar) {
        active.insert(format!("opencode.window.browser.{hash:016x}.dat"));
        // Eagerly hydrate this browser tab's own sessionStorage-backed window namespace.
        if let Some(tab_id) = ss
            .and_then(|s| s.get_item(&format!("opencode.tab_window_id.{hash:016x}")).ok().flatten())
            .filter(|s| !s.is_empty())
        {
            active.insert(crate::window_namespace(&tab_id));
        }
        // Eagerly hydrate the last-active server window namespace so new tabs can seed from it.
        if let Some(raw) = ls
            .and_then(|s| s.get_item(&format!("opencode.settings:browserLastWindow.{hash:016x}")).ok().flatten())
        {
            let last_id = serde_json::from_str::<String>(&raw).ok().unwrap_or(raw);
            if !last_id.is_empty() {
                active.insert(crate::window_namespace(&last_id));
            }
        }
    }
    if let Some(raw) = ls.and_then(|ls| ls.get_item("opencode.settings:windowIds").ok().flatten())
        && let Some(names) = parse_window_ids(&raw)
    {
        if names.is_empty() {
            return ActiveWindows::Empty;
        }
        active.extend(names);
    }
    ActiveWindows::Active(active)
}

/// Defers only rows that never break boot-packet plugin coverage or `StateStore::items(&window_ns)`:
/// truly lazy plugin namespaces (`plugin.terminal`), cold boot rows (`rune.dev:plugins.contributions`,
/// `opencode.global.dat:rune.launch.{list,catalog}*`, `opencode.global.dat:legacy`), and inactive
/// other-server / other-tab `opencode.window.browser.*` namespaces.
fn is_lazy_web_row(name: &str, key: &str, active: &ActiveWindows) -> bool {
    crate::is_lazy_plugin_namespace(name)
        || crate::cache::is_cold_boot_row(name, key)
        || (name.starts_with("opencode.window.browser.") && matches!(active, ActiveWindows::Active(s) if !s.contains(name)))
}

fn normalize_sidecar(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().trim_end_matches('/').to_owned()).filter(|s| !s.is_empty())
}

fn preview_idb_key(sidecar: Option<&str>, server: &str, session: &str) -> String {
    let scope = match (server, sidecar) {
        ("sidecar", Some(base)) => base,
        _ => server,
    };
    [scope, "\n", session].concat()
}

fn cache_idb_key(sidecar: Option<&str>, key: &str) -> String {
    match (sidecar, key.strip_prefix("rune.copy\nsidecar\n")) {
        (Some(base), Some(rest)) => ["rune.copy\n", base, "\n", rest].concat(),
        _ => key.to_owned(),
    }
}

impl Storage {
    /// Opens the browser's stores: hot boot keys read from `localStorage` now, cold/lazy rows
    /// indexed as `StateVal::Stored` without `ls.get_item`, IndexedDB opening behind.
    pub fn open_web() -> (Storage, BootReport) {
        Self::open_web_with_sidecar(None)
    }

    fn open_web_with_sidecar(sidecar: Option<String>) -> (Storage, BootReport) {
        let start = js_sys::Date::now();
        let mut report = BootReport::default();
        let win = web_sys::window();
        let ls = win.as_ref().and_then(|w| w.local_storage().ok().flatten());
        let ss = win.as_ref().and_then(|w| w.session_storage().ok().flatten());
        let active_windows = read_active_windows(ls.as_ref(), ss.as_ref(), sidecar.as_deref());
        let mut cache = crate::cache::Cache { complete: true, docs_index: DocsIndex::Loading, ..Default::default() };
        let mut rows: BTreeMap<String, BTreeMap<String, crate::cache::StateVal>> = BTreeMap::new();
        let mut seeded_settings_v3: Option<Arc<str>> = None;
        if let Some(ls) = &ls {
            for i in 0..ls.length().unwrap_or(0) {
                let Some(full) = ls.key(i).ok().flatten() else { continue };
                let Some((name, key)) = full.split_once(':') else { continue };
                if !(name.starts_with("opencode.") || name.starts_with("plugin.") || name.starts_with("rune.")) {
                    continue;
                }
                if !matches!(name, FRAMES | PLUGINS | TRUST) && is_lazy_web_row(name, key, &active_windows) {
                    report.keys += 1;
                    rows.entry(name.to_owned()).or_default().insert(key.to_owned(), crate::cache::StateVal::Stored);
                    continue;
                }
                let Some(value) = ls.get_item(&full).ok().flatten() else { continue };
                report.keys += 1;
                match name {
                    FRAMES => {
                        if let Some(f) = serde_json::from_str(&value).ok().as_ref().and_then(WindowFrame::from_json) {
                            cache.windows.insert(key.to_owned(), f);
                        }
                    }
                    PLUGINS => { cache.plugins.insert(key.to_owned(), value == "1"); }
                    TRUST => { cache.trust.insert(key.to_owned(), value); }
                    _ => {
                        rows.entry(name.to_owned())
                            .or_default()
                            .insert(key.to_owned(), crate::cache::StateVal::Present(value.into()));
                    }
                }
            }
            // v2.5.1 web persisted `settings.v3` at bare `localStorage["settings.v3"]` without a
            // namespace prefix. Seed `opencode.global.dat:settings.v3` once when absent, leaving
            // the bare key intact for rollback.
            if !rows.get("opencode.global.dat").is_some_and(|m| m.contains_key("settings.v3"))
                && let Some(raw) = ls.get_item("settings.v3").ok().flatten()
                && !raw.trim().is_empty()
                && raw.len() <= MAX_LEGACY_SETTINGS_V3_BYTES
                && serde_json::from_str::<serde_json::Value>(&raw).ok().is_some_and(|v| v.is_object())
            {
                let value: Arc<str> = raw.into();
                report.keys += 1;
                rows.entry("opencode.global.dat".to_owned())
                    .or_default()
                    .insert("settings.v3".to_owned(), crate::cache::StateVal::Present(value.clone()));
                seeded_settings_v3 = Some(value);
            }
        }
        for (name, rows) in rows {
            cache.state.insert(name, crate::cache::Namespace::Loaded { rows, revision: 1 });
        }
        let active_set = match &active_windows {
            ActiveWindows::Active(s) => Some(s),
            ActiveWindows::Empty => None,
        };
        let replayed_docs = replay_draft_journal(ls.as_ref(), active_set, &mut cache);
        let cache = Arc::new(std::sync::Mutex::new(cache));
        let mut seq = Seq::default();
        let (gc, gc_effects) = draft_gc::initial(&mut seq, now_ms(), STARTUP_COLLECT_DELAY_MS);
        let web = Rc::new(RefCell::new(Web {
            ls,
            sidecar,
            idb: Idb::Opening(Vec::new()),
            seq,
            state: WriteBehindState::Idle,
            windows: WriteBehindState::Idle,
            docs: WriteBehindState::Idle,
            previews: WriteBehindState::Idle,
            caches: WriteBehindState::Idle,
            gc,
            touched: HashMap::new(),
            docs_index_waiters: Vec::new(),
            cache: cache.clone(),
        }));
        crate::outbox::web::attach_web(&web);
        if let Some(value) = seeded_settings_v3 {
            state_event(
                &web,
                WriteBehindEvent::Set {
                    key: ("opencode.global.dat".to_owned(), "settings.v3".to_owned()),
                    value: (Some(value), 0),
                },
            );
        }
        for (key, value, seq) in replayed_docs {
            docs_event(&web, WriteBehindEvent::Set { key, value: (value, seq) });
        }
        open_idb(&web);
        gc_run(&web, gc_effects.into_iter().collect());
        report.micros = (js_sys::Date::now() - start) * 1000.0;
        (Storage::from_parts(cache, Backend { web: Some(web) }), report)
    }
}

impl Backend {
    pub(crate) fn memory() -> Backend {
        Backend { web: None }
    }

    pub(crate) fn send(&self, cmd: Cmd) {
        match &self.web {
            Some(web) => handle(web, cmd),
            None => offline(cmd),
        }
    }

    pub(crate) fn on_docs_index_ready(&self, wake: crate::Loaded) {
        let Some(web) = &self.web else {
            wake();
            return;
        };
        let ready = {
            let mut w = web.borrow_mut();
            if lock_cache(&w.cache).docs_index == DocsIndex::Ready {
                true
            } else {
                w.docs_index_waiters.push(wake);
                return;
            }
        };
        if ready {
            wake();
        }
    }

    /// Journal pending documents before publishing the corresponding editor
    /// state. A browser exit can interrupt the IndexedDB transaction.
    pub(crate) fn checkpoint_drafts(&self) {
        let Some(web) = &self.web else { return };
        coalesce::snapshot_draft_journal(web);
        state_event(web, WriteBehindEvent::FlushRequested);
        docs_event(web, WriteBehindEvent::FlushRequested);
    }

    pub(crate) fn flush(&self, reason: FlushReason, _deadline: std::time::Duration) -> FlushReport {
        if matches!(reason, FlushReason::Close | FlushReason::Quit) {
            crate::outbox::web::release_all_leases();
        }
        let Some(web) = self.web.as_ref().filter(|w| has_any_pending(&w.borrow())) else {
            return FlushReport { clean: true, ..FlushReport::default() };
        };
        let rows = flush_all(web, reason);
        FlushReport { clean: false, rows, ..FlushReport::default() }
    }

    pub(crate) fn first_frame(&self, done: Option<crate::Loaded>) {
        if let Some(done) = done {
            done();
        }
    }

    pub(crate) fn close_with(&self, reason: FlushReason) -> FlushReport {
        self.flush(reason, std::time::Duration::ZERO)
    }

    pub(crate) fn evictable_docs(&self) -> bool {
        self.web.as_ref().is_some_and(|w| matches!(w.borrow().idb, Idb::Open(_)))
    }

    pub(crate) fn evictable_state(&self) -> bool {
        self.web.as_ref().is_some_and(|w| w.borrow().ls.is_some())
    }

    pub(crate) fn tracks_dirty_docs(&self) -> bool {
        self.web.as_ref().is_some_and(|w| !matches!(w.borrow().idb, Idb::Failed | Idb::Closing))
    }

    pub(crate) fn tracks_dirty_state(&self) -> bool {
        self.evictable_state()
    }

    pub(crate) fn read_state_cold(&self, name: &str, key: &str) -> crate::ColdRead {
        let Some(web) = self.web.as_ref() else { return crate::ColdRead::Unavailable };
        let w = web.borrow();
        // Preserve read-your-own-writes when this tab has an unflushed coalesced write for `(name, key)`.
        if let Some((val, _)) = wb::peek(&w.state, &(name.to_owned(), key.to_owned())) {
            return match val {
                Some(v) => crate::ColdRead::Present(v.clone()),
                None => crate::ColdRead::Absent,
            };
        }
        let Some(ls) = w.ls.as_ref() else { return crate::ColdRead::Unavailable };
        match ls.get_item(&[name, ":", key].concat()) {
            Ok(Some(v)) => crate::ColdRead::Present(Arc::from(v)),
            Ok(None) => crate::ColdRead::Absent,
            Err(_) => crate::ColdRead::Unavailable,
        }
    }

    pub(crate) fn shrink_memory(&self) {}
    pub(crate) fn sqlite_memory_bytes(&self) -> usize {
        0
    }
}

pub(super) fn offline(cmd: Cmd) {
    match cmd {
        Cmd::PluginRecord { done: Some(done), .. } => done(Ok(())),
        Cmd::Outbox { op, done } => crate::outbox::offline(op, done),
        Cmd::LoadState { done: Some(done), .. } | Cmd::LoadDocs { done: Some(done), .. } | Cmd::LoadOutbox { done: Some(done) } => done(),
        Cmd::GetBlob { done, .. } | Cmd::GetCache { done, .. } => done(None),
        Cmd::GetPreview { done, .. } => done(None),
        Cmd::CommitSoon => {}
        _ => {}
    }
}

fn handle(web: &Rc<RefCell<Web>>, cmd: Cmd) {
    match cmd {
        Cmd::State { name, key, value, seq } => {
            state_event(web, WriteBehindEvent::Set { key: (name, key), value: (value, seq) });
        }
        Cmd::ClearState { name } => {
            let n = name.clone();
            state_event(web, WriteBehindEvent::Drop(Box::new(move |k: &StateKey, _: &StateValue| k.0 == n)));
            let prefix = [name.as_str(), ":"].concat();
            let keys: Vec<String> = {
                let w = web.borrow();
                let Some(ls) = &w.ls else { return };
                (0..ls.length().unwrap_or(0))
                    .filter_map(|i| ls.key(i).ok().flatten())
                    .filter(|k| k.starts_with(&prefix))
                    .collect()
            };
            for k in keys {
                let _ = ls_set_classified(web, &k, None);
            }
        }
        Cmd::Window { id, frame } => {
            windows_event(web, WriteBehindEvent::Set { key: id, value: frame });
        }
        Cmd::PluginRecord { id, record, done } => {
            let r = ls_set_classified(web, &format!("{PLUGINS}:{id}"), record.enabled.map(|on| if on { "1" } else { "0" }))
                .and_then(|()| ls_set_classified(web, &format!("{TRUST}:{id}"), record.trusted.as_deref()));
            if let Some(done) = done {
                done(r.map_err(|(e, _)| crate::StorageError(e)));
            }
        }
        Cmd::LoadState { names, done } => load_state(web, names, done),
        Cmd::Doc { key, value, seq } => {
            docs_event(web, WriteBehindEvent::Set { key, value: (value, seq) });
        }
        Cmd::Preview { server, session, value } => {
            let idb_key = preview_idb_key(web.borrow().sidecar.as_deref(), &server, &session);
            previews_event(web, WriteBehindEvent::Set { key: idb_key, value });
        }
        Cmd::Cache { key, value } => {
            let idb_key = cache_idb_key(web.borrow().sidecar.as_deref(), &key);
            caches_event(web, WriteBehindEvent::Set { key: idb_key, value });
        }
        Cmd::CommitSoon => {}
        other => idb_cmd(web, other),
    }
}

/// Runs `f` after `ms` on the page's event loop. A stale timer is fenced by its machine's attempt.
#[inline]
pub(super) fn later(ms: u64, f: impl FnOnce() + 'static) {
    let mut f = Some(f);
    later_boxed(ms, Box::new(move || {
        if let Some(run) = f.take() {
            run();
        }
    }));
}

#[inline(never)]
fn later_boxed(ms: u64, f: Box<dyn FnMut()>) {
    let Some(window) = web_sys::window() else { return };
    let callback = Closure::<dyn FnMut()>::wrap(f);
    if window
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            i32::try_from(ms).unwrap_or(i32::MAX),
        )
        .is_ok()
    {
        drop(callback.into_js_value());
    }
}

pub(crate) fn lock_cache(cache: &Arc<std::sync::Mutex<crate::cache::Cache>>) -> std::sync::MutexGuard<'_, crate::cache::Cache> {
    cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(super) fn idb_cmd(web: &Rc<RefCell<Web>>, cmd: Cmd) {
    if let Idb::Opening(queue) = &mut web.borrow_mut().idb {
        queue.push(QueuedIdb::Cmd(cmd));
        return;
    }
    if matches!(web.borrow().idb, Idb::Failed | Idb::Closing) {
        offline(cmd);
        return;
    }
    let now = now_ms();
    match cmd {
        Cmd::Blob { id, data } => {
            put_blob_with_meta(web, &id, &data, now);
            web.borrow_mut().touched.insert(id, now);
            gc_event(web, DraftGcEvent::BlobUploaded { at_ms: now });
        }
        Cmd::Outbox { op, done } => {
            if let crate::OutboxOp::Put(build) = op {
                let put = build();
                flush_docs_for_outbox(web, &put.clear_documents);
                crate::outbox::web::handle_put(web, put, done);
            } else {
                crate::outbox::web::handle(web, op, done);
            }
        }
        Cmd::LoadDocs { keys, done } => load_docs(web, keys, done),
        Cmd::LoadOutbox { done } => crate::outbox::web::load_outbox(web, done),
        Cmd::GetBlob { id, done } => get(web, "blobs", &id, move |v| done(idb::bytes(&v))),
        Cmd::GetPreview { server, session, done } => {
            let (idb_key, pending) = {
                let w = web.borrow();
                let idb_key = preview_idb_key(w.sidecar.as_deref(), &server, &session);
                let pending = wb::peek(&w.previews, &idb_key).cloned();
                (idb_key, pending)
            };
            if let Some(pending) = pending {
                done(pending.map(|(at, b)| (at, b.to_vec())));
                return;
            }
            get(web, "previews", &idb_key, move |v| done(unpack_tagged(&v)));
        }
        Cmd::GetCache { key, min_version, max_version, done } => {
            let (idb_key, pending) = {
                let w = web.borrow();
                let idb_key = cache_idb_key(w.sidecar.as_deref(), &key);
                let pending = wb::peek(&w.caches, &idb_key).cloned();
                (idb_key, pending)
            };
            if let Some(pending) = pending {
                done(pending.filter(|(ver, _)| (min_version..=max_version).contains(ver)).map(|(_, b)| b.to_vec()));
                return;
            }
            get(web, "caches", &idb_key, move |v| {
                done(unpack_tagged(&v).filter(|(ver, _)| (min_version..=max_version).contains(ver)).map(|(_, data)| data))
            });
        }
        other => offline(other),
    }
}

pub(super) fn gc_event(web: &Rc<RefCell<Web>>, event: DraftGcEvent) {
    let effects: Vec<_> = {
        let mut w = web.borrow_mut();
        let Web { seq, gc, .. } = &mut *w;
        draft_gc::step(seq, gc, event).into_iter().collect()
    };
    gc_run(web, effects);
}

fn gc_run(web: &Rc<RefCell<Web>>, effects: Vec<DraftGcEffect>) {
    for effect in effects {
        match effect {
            DraftGcEffect::ArmTimer { attempt, delay_ms } => {
                let again = web.clone();
                later(u64::try_from(delay_ms).unwrap_or(0), move || {
                    gc_event(&again, DraftGcEvent::TimerFired { attempt, at_ms: now_ms() });
                });
            }
            DraftGcEffect::Collect { attempt, at_ms, before_ms } => collect(web, attempt, at_ms, before_ms),
            DraftGcEffect::ReportError(e) => web_sys::console::warn_1(&format!("opencode-storage: blob sweep failed: {e}").into()),
            DraftGcEffect::CancelTimer => {}
        }
    }
}

/// Browser store configuration captured via [`StorageConfig::app`].
pub struct StorageConfig {
    sidecar: Option<String>,
}

impl StorageConfig {
    pub fn app(app: crate::AppStorage) -> Option<StorageConfig> {
        Some(StorageConfig { sidecar: normalize_sidecar(app.sidecar.last().cloned()) })
    }
    pub fn on_packet(self, _sent: fn()) -> StorageConfig { self }
    pub fn after_claim(self) -> StorageConfig { self }
    pub fn early_cache(self, _key: &'static str, _version: i64, _offer: impl FnOnce(&[u8]) + Send + 'static) -> StorageConfig { self }
}

/// Zero-copy `wasm32` open handle: `localStorage` is already hydrated into `Storage` synchronously,
/// so `storage.rs` transitions directly to `Phase::Ready(storage)` without serializing or cloning
/// a `BootPacket`.
pub struct Opening {
    ready: Option<(Storage, BootReport)>,
}

impl Opening {
    pub fn boot(&self) -> crate::BootPacket {
        self.ready.as_ref().map(|(s, _)| crate::boot_packet::from_cache(&s.cache())).unwrap_or_default()
    }
    pub fn try_storage(&mut self) -> Option<(Storage, BootReport)> {
        self.ready.take()
    }
    pub fn proceed(&self) {}

    pub fn storage(mut self) -> (Storage, BootReport) {
        self.ready.take().unwrap_or_else(|| {
            (Storage::memory(), BootReport { error: Some("the storage was taken already".into()), ..BootReport::default() })
        })
    }
}

impl Storage {
    /// Opens browser storage synchronously without eagerly building a `BootPacket`.
    pub fn open_async(config: StorageConfig) -> Opening {
        let (storage, report) = Storage::open_web_with_sidecar(config.sidecar);
        Opening { ready: Some((storage, report)) }
    }
}

/// Desktop's databases aren't reachable from a browser.
pub fn desktop_recent_tabs(_dirs: &[std::path::PathBuf]) -> Option<(serde_json::Value, serde_json::Value)> {
    None
}
