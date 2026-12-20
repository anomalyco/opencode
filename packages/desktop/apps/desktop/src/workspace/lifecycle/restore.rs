//! Desktop host adapter for `opencode-feature-restore` (`features/restore`).

pub use opencode_feature_restore::*;

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use opencode_feature_panels::persist::SideSnapshot;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::client::PathAttachment;
use opencode_kit::model::{Attachment, PromptComment, Transcript};
use opencode_kit::servers::{ServerKey, TabKey};
use opencode_runtime::composer_mode::Mode;
use opencode_servers::tabs::{ClosedTab, WindowDoc};
use opencode_storage::{FlushReason, Lookup, Storage};
use opencode_ui::scroller::Place;
use rune::Tx;
use serde_json::{Map, Value};

use crate::{App, Route};

pub(crate) static RESTORE: Slot<Restore> = Slot::new_untracked_mut();
static KEPT_PLACES: Slot<places::Kept> = Slot::new();
static SIDE_PERSIST: Slot<SidePersistCache> = Slot::new();

/// RAII guard for an off-UI `side` / `side.rest` job so dropped or panicking spawns mark `aborted = seq`.
struct SideWriteGuard { seq: u64, seq_arc: Arc<AtomicU64>, committed: Arc<AtomicU64>, aborted: Arc<AtomicU64>, done: bool }
impl SideWriteGuard {
    fn commit(mut self) { self.done = true; self.committed.store(self.seq, Ordering::Release); }
    fn superseded(mut self) { self.done = true; }
}
impl Drop for SideWriteGuard {
    fn drop(&mut self) { if !self.done && self.seq_arc.load(Ordering::Acquire) == self.seq { self.aborted.store(self.seq, Ordering::Release); } }
}

/// Per-key stamp, sequence, completion, and abort tracking for `"side"` or `"side.rest"`.
#[derive(Default)]
struct SideWriteTrack { stamp: Cell<Option<(u64, u64)>>, seq: Arc<AtomicU64>, committed: Arc<AtomicU64>, aborted: Arc<AtomicU64>, commit_lock: Arc<Mutex<()>> }

impl SideWriteTrack {
    fn is_pending(&self) -> bool { let s = self.seq.load(Ordering::Acquire); s > 0 && self.committed.load(Ordering::Acquire) != s }
    fn is_aborted(&self) -> bool { let s = self.seq.load(Ordering::Acquire); s > 0 && self.aborted.load(Ordering::Acquire) == s }
    fn next_seq(&self) -> u64 {
        loop {
            let cur = self.seq.load(Ordering::Acquire);
            let next = cur.wrapping_add(1).max(1);
            if self.seq.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire).is_ok() { return next; }
        }
    }
    fn write_sync(&self, ns: &str, key: &'static str, value: &Value) {
        let seq = self.next_seq();
        let _guard = self.commit_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::storage::set_json(ns, key, value);
        self.committed.store(seq, Ordering::Release);
    }
    /// Dispatches off-UI JSON serialization; returns `false` if the background spawn failed.
    fn dispatch_async(&self, host: &App, ns: String, key: &'static str, snap: SideSnapshot) -> bool {
        let seq = self.next_seq();
        let (seq_arc, committed, aborted, commit_lock) = (Arc::clone(&self.seq), Arc::clone(&self.committed), Arc::clone(&self.aborted), Arc::clone(&self.commit_lock));
        let guard = SideWriteGuard { seq, seq_arc: Arc::clone(&seq_arc), committed, aborted: Arc::clone(&aborted), done: false };
        host.run_background(Box::new(move || {
            if seq_arc.load(Ordering::Acquire) != seq { guard.superseded(); return; }
            let text = snap.to_json_string();
            let _lock = commit_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if seq_arc.load(Ordering::Acquire) != seq { guard.superseded(); return; }
            crate::storage::set(&ns, key, text);
            guard.commit();
        }));
        aborted.load(Ordering::Acquire) != seq
    }
    fn cancel(&self) -> bool {
        let had = self.seq.load(Ordering::Acquire) > 0;
        if had {
            let seq = self.next_seq();
            let _guard = self.commit_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.committed.store(seq, Ordering::Release);
        }
        self.stamp.set(None);
        had
    }
}

thread_local! { static IN_PERSIST_TICK: Cell<bool> = const { Cell::new(false) }; }

struct InPersistTickGuard(bool);
impl InPersistTickGuard { fn enter() -> Self { Self(IN_PERSIST_TICK.with(|c| c.replace(true))) } }
impl Drop for InPersistTickGuard { fn drop(&mut self) { IN_PERSIST_TICK.with(|c| c.set(self.0)); } }

struct RestoreAsyncGuard { in_flight: Arc<AtomicUsize>, outcome_gen: Arc<AtomicU64>, done: AtomicBool }
impl RestoreAsyncGuard {
    fn finish(&self) { if !self.done.swap(true, Ordering::AcqRel) { self.outcome_gen.fetch_add(1, Ordering::Release); self.in_flight.fetch_sub(1, Ordering::Release); } }
}
impl Drop for RestoreAsyncGuard { fn drop(&mut self) { self.finish(); } }

const RESTORE_SCROLL_SETTLE_SECS: f64 = 0.120;
const RESTORE_SCROLL_MAX_WAIT_SECS: f64 = 5.0;
/// Keyed trailing wake for non-urgent `restore.persist` deferred across active scroll/drag (`"rstr_scr"`).
const RESTORE_SCROLL_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7273_7472_5f73_6372);

#[derive(Clone, Copy, PartialEq, Eq)]
struct UrgentPersistVer { route: u64, tabs: u64, checkout: u64, composer: u64, attach: u64, quote: u64, add_menu: u64, parked_drafts: u64 }
fn urgent_persist_ver(s: &App) -> UrgentPersistVer {
    let sl = &s.kernel.slots;
    UrgentPersistVer {
        route: rune::Tracked::version(&s.route), tabs: rune::Tracked::version(&s.tabs), checkout: s.checkout.version(),
        composer: rune::Tracked::version(&s.composer).wrapping_add(sl.version(&crate::queue::QUEUE_OPS)),
        attach: rune::Tracked::version(s.composer_ext.attach.queue_tracked()), quote: sl.version(&crate::quote::QUOTE),
        add_menu: sl.version(&crate::add_menu::ADD_MENU), parked_drafts: sl.untracked(&RESTORE).parked_drafts_version().wrapping_add(sl.try_untracked(&crate::queue::QUEUE_OPS).map_or(0, |q| q.parked_drafts_rev())),
    }
}

#[derive(Clone, Copy)] enum DeferMode { None, Urgent, Normal }
#[derive(Clone, Copy, Default)]
enum ScrollDefer { #[default] Idle, Deferred { first: f64, wake_armed: f64 }, PendingCancel }
enum ScrollDeferEvent { Poll { now: f64, mode: DeferMode }, Flush { has_tx: bool } }
enum ScrollDeferEffect { Run { cancel_wake: bool }, Skip, WakeAt(f64) }

impl ScrollDefer {
    fn step(&mut self, event: ScrollDeferEvent) -> ScrollDeferEffect {
        match (*self, event) {
            (Self::Idle, ScrollDeferEvent::Flush { .. } | ScrollDeferEvent::Poll { mode: DeferMode::None, .. }) => ScrollDeferEffect::Run { cancel_wake: false },
            (Self::Deferred { .. } | Self::PendingCancel, ScrollDeferEvent::Flush { has_tx: false }) => { *self = Self::PendingCancel; ScrollDeferEffect::Run { cancel_wake: false } }
            (Self::Deferred { .. } | Self::PendingCancel, ScrollDeferEvent::Flush { has_tx: true } | ScrollDeferEvent::Poll { mode: DeferMode::None, .. }) => { *self = Self::Idle; ScrollDeferEffect::Run { cancel_wake: true } }
            (cur, ScrollDeferEvent::Poll { now, .. }) if !now.is_finite() => { *self = Self::Idle; ScrollDeferEffect::Run { cancel_wake: !matches!(cur, Self::Idle) } }
            (Self::Idle | Self::PendingCancel, ScrollDeferEvent::Poll { now, mode }) => { let settle = match mode { DeferMode::Urgent => 0.016, DeferMode::Normal | DeferMode::None => RESTORE_SCROLL_SETTLE_SECS }; let due = now + settle; *self = Self::Deferred { first: now, wake_armed: due }; ScrollDeferEffect::WakeAt(due) }
            (Self::Deferred { first, wake_armed }, ScrollDeferEvent::Poll { now, mode }) => {
                let (settle, max_wait) = match mode { DeferMode::Urgent => (0.016, 0.064), DeferMode::Normal | DeferMode::None => (RESTORE_SCROLL_SETTLE_SECS, RESTORE_SCROLL_MAX_WAIT_SECS) };
                let (origin, hard_cap) = (first.min(now), first.min(now) + max_wait);
                if now + 1e-4 >= hard_cap { *self = Self::Idle; return ScrollDeferEffect::Run { cancel_wake: true }; }
                let next_due = (now + settle).min(hard_cap);
                if wake_armed > now + 1e-4 && wake_armed <= next_due + 1e-4 { *self = Self::Deferred { first: origin, wake_armed }; ScrollDeferEffect::Skip }
                else { *self = Self::Deferred { first: origin, wake_armed: next_due }; ScrollDeferEffect::WakeAt(next_due) }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct CleanPersistTick { tracked_epoch: (u64, u64), checkout_ver: u64, async_outcome_gen: u64, next_due_clock: f64, is_settings: bool }

/// Per-window untracked caches (`Cell`/`Arc` — zero slot bumps) for native `SideState` stamping,
/// off-UI `SideSnapshot` barriers, `preview_liveness`, scroll deferral, and the clean-epoch gate.
#[derive(Default)]
struct SidePersistCache {
    hot: SideWriteTrack, rest: SideWriteTrack, preview_liveness: Cell<Option<[u64; 9]>>, clean_tick: Cell<Option<CleanPersistTick>>,
    scroll_defer: Cell<ScrollDefer>, last_urgent: Cell<Option<UrgentPersistVer>>, prev_focused: Cell<bool>,
    async_in_flight: Arc<AtomicUsize>, async_outcome_gen: Arc<AtomicU64>, place_wait_wake: Cell<Option<f64>>,
}

impl SidePersistCache {
    fn arm_async(&self) -> RestoreAsyncGuard {
        self.async_in_flight.fetch_add(1, Ordering::AcqRel);
        RestoreAsyncGuard { in_flight: Arc::clone(&self.async_in_flight), outcome_gen: Arc::clone(&self.async_outcome_gen), done: AtomicBool::new(false) }
    }
    #[inline]
    fn has_async_work(&self, expected_gen: u64) -> bool { self.async_in_flight.load(Ordering::Acquire) > 0 || self.async_outcome_gen.load(Ordering::Acquire) != expected_gen }
    fn step_scroll_defer(&self, event: ScrollDeferEvent, tx: Option<&mut Tx>) -> bool {
        let mut st = self.scroll_defer.get();
        let fx = st.step(event);
        self.scroll_defer.set(st);
        match fx {
            ScrollDeferEffect::Run { cancel_wake } => { if cancel_wake && let Some(tx) = tx { tx.cancel_wake(RESTORE_SCROLL_WAKE_KEY); } true }
            ScrollDeferEffect::Skip => false,
            ScrollDeferEffect::WakeAt(due) => { if let Some(tx) = tx { tx.wake_at_key(RESTORE_SCROLL_WAKE_KEY, due); } false }
        }
    }
    /// Cancels in-flight off-UI `side` / `side.rest` jobs and waits for active `storage::set`.
    fn cancel_async_writes(&self) -> (bool, bool) {
        let out = (self.hot.cancel(), self.rest.cancel());
        self.preview_liveness.set(None); self.clean_tick.set(None);
        let _ = self.step_scroll_defer(ScrollDeferEvent::Flush { has_tx: false }, None);
        out
    }
}

/// Wraps a restore-tick waker so async preview/copy/storage completions bump `async_outcome_gen`.
#[inline]
pub(crate) fn wrap_persist_waker(app: &App, waker: Option<rune::Waker>) -> Option<rune::Waker> {
    if !IN_PERSIST_TICK.with(Cell::get) { return waker; }
    let waker = waker?;
    let Some(cache) = app.kernel.slots.try_untracked(&SIDE_PERSIST) else { return Some(waker) };
    let guard = Arc::new(cache.arm_async());
    Some(Arc::new(move || { guard.outcome_gen.fetch_add(1, Ordering::Release); guard.finish(); waker(); }))
}

/// The draft key for a desktop [`Route`]: a session's id, or a draft tab's.
pub fn draft_key(route: &Route) -> Option<String> {
    draft_key_ref(route).map(str::to_owned)
}

pub(crate) fn draft_key_ref(route: &Route) -> Option<&str> {
    match route { Route::Session { id, .. } | Route::Draft(id) => Some(id), Route::Home | Route::Automations => None }
}

fn to_restore_route(route: &Route) -> RestoreRoute {
    match route {
        Route::Home | Route::Automations => RestoreRoute::Home,
        Route::Draft(id) => RestoreRoute::Draft(id.clone()),
        Route::Session { server, id } => RestoreRoute::Session { server: server.clone(), id: id.clone() },
    }
}

fn from_restore_route(route: RestoreRoute) -> Route {
    match route {
        RestoreRoute::Home => Route::Home,
        RestoreRoute::Draft(id) => Route::Draft(id),
        RestoreRoute::Session { server, id } => Route::Session { server, id },
    }
}

impl RestoreHost for App {
    crate::kernel::impl_app_slot_methods! {
        RESTORE => get: restore, mut: restore_mut -> Restore;
        KEPT_PLACES => get: kept_places, mut: kept_places_mut -> places::Kept;
    }
    fn restore_mut_untracked(&mut self) -> &mut Restore { self.kernel.slots.get_or_default_mut_untracked(&RESTORE) }
    fn has_queue_edit(&self, session: &str) -> bool { self.kernel.slots.try_untracked(&crate::queue::QUEUE_OPS).is_some_and(|ops| ops.has_edit(session)) }
    crate::kernel::delegate_app_host_methods!(window_id, stage_active, composer, settings_open, active_server, transcript, toast_fail, toast_succeed);
    crate::kernel::forward_app_methods! {
        fn park_queue_edit(&mut self, session: &str);
        fn resume_queue_edit(&mut self, session: &str);
        fn leave_queue_edits(&mut self);
        fn active_queue_edit_stash(&self, session: &str) -> Option<(opencode_runtime::SavedDraft, Vec<ContextFile>, Mode)>;
        fn has_parked_queue_drafts(&self) -> bool;
        fn parked_queue_drafts(&self, out: &mut Vec<(ServerKey, String, String, Mode, Parked)>);
        fn suggest_drop(&mut self);
        fn read_toward_place(&mut self, id: &str, tx: &mut Tx) -> bool;
        fn restore_browser_tabs(&mut self, value: &Value) -> bool;
        fn restore_browser_tabs_rest(&mut self, tabs: &Value, icons: &Value) -> bool;
        fn browser_tabs_json_where(&self, pred: &dyn Fn(&str) -> bool) -> Value;
        fn browser_tabs_stamp_where(&self, pred: &dyn Fn(&str) -> bool) -> Option<u64>;
        fn browser_tabs_icons_json(&self) -> Value;
        fn browser_tabs_icons_stamp(&self) -> Option<u64>;
        fn browser_tabs_stamp(&self) -> u64;
        fn load_persisted_terminals(&mut self, server: &str);
    }
    crate::kernel::forward_stateless_to!(crate::storage =>
        fn storage_is_ready(&self) -> bool = is_ready;
        fn storage_json(&self, namespace: &str, key: &str) -> Option<Value> = json;
        fn storage_set_json(&mut self, namespace: &str, key: &str, value: &Value) = set_json;
        fn storage_set_json_owned(&mut self, namespace: &str, key: &str, value: Value) = set_json_owned;
        fn storage_delete(&mut self, namespace: &str, key: &str) = delete;
        fn storage_update_json(&mut self, namespace: &str, key: &str, edit: &mut dyn FnMut(&mut Map<String, Value>)) = update;
        fn storage_window_rows(&self, window_id: &str) -> BTreeMap<String, Arc<str>> = window_rows;
        fn storage_doc(&self, key: &str) -> Lookup = doc;
        fn storage_set_doc(&mut self, key: &str, value: Option<String>) = set_doc;
        fn storage_doc_keys(&self, prefix: &str) -> Vec<String> = doc_keys;
        fn storage_load_docs(&mut self, keys: &[&str], done: Box<dyn FnOnce() + Send>) = load_docs;
        fn storage_boot_preview(&self, server: &str, session: &str) -> Option<(i64, Vec<u8>)> = boot_preview;
        fn storage_set_preview(&mut self, server: &str, session: &str, value: Option<(i64, Arc<[u8]>)>) = set_preview;
        fn storage_flush(&mut self, reason: FlushReason, wait: bool) = flush;
    );
    crate::kernel::forward_stateless_to!(crate::launch::last_exit =>
        fn take_skip_restore(&mut self, session_id: &str) -> bool = take_skip_restore;
        fn note_restoring_session(&mut self, session_id: &str) = note_restoring_session;
        fn set_active_exit_session(&mut self, session_id: Option<&str>) = set_active_session;
    );

    fn restore_versions(&self) -> Option<RestoreVersions> {
        let slots = &self.kernel.slots;
        // `RestoreVersions.sessions` only guards `tabs.recent` (`routed_child()` parent lineage);
        // metadata-only (`updated`, `title`, `viewed`, `busy`) and `.cost` ticks keep lineage intact.
        let (sessions_id, sessions_ver) = crate::session_cost::sessions_lineage_version(self);
        Some(RestoreVersions {
            route: rune::Tracked::version(&self.route),
            tabs: rune::Tracked::version(&self.tabs),
            home_return: rune::Tracked::version(&self.gestures.home_return_tab),
            composer: rune::Tracked::version(&self.composer).wrapping_add(slots.version(&crate::queue::QUEUE_OPS)),
            attach: rune::Tracked::version(self.composer_ext.attach.queue_tracked()),
            sidebar_open: rune::Tracked::version(&self.sidebar_open),
            sidebar_w: rune::Tracked::version(&self.sidebar_w),
            closed: rune::Tracked::version(&self.gestures.closed),
            project_state: self.project_state.state_version(),
            side: slots.version(&crate::panels::SIDE),
            browser: App::browser_tabs_stamp(self),
            restore: slots.version(&RESTORE),
            parked_drafts: slots.untracked(&RESTORE).parked_drafts_version().wrapping_add(slots.try_untracked(&crate::queue::QUEUE_OPS).map_or(0, |q| q.parked_drafts_rev())),
            add_menu: slots.version(&crate::add_menu::ADD_MENU),
            quote: slots.version(&crate::quote::QUOTE),
            home_state: slots.version(&crate::projects::HOME_STATE),
            settings_screen: slots.version(&crate::settings::SETTINGS_SCREEN),
            settings_pages: slots.version(&crate::settings::SETTINGS_PAGES),
            sessions: sessions_id ^ sessions_ver.rotate_left(17),
            checkout: self.checkout.version(),
            launch: rune::Tracked::version(&self.launch),
            hydrated: slots.untracked(&RESTORE).hydrated(),
        })
    }

    fn run_background(&self, job: Box<dyn FnOnce() + Send>) {
        let guard = self.kernel.slots.untracked(&SIDE_PERSIST).arm_async();
        crate::plugin_host::tasks::run(Box::new(move || { let _guard = guard; job(); }));
    }
    fn route(&self) -> RestoreRoute { to_restore_route(&self.route) }
    fn hash_route(&self, state: &mut dyn Hasher) {
        let mut state = state;
        match &*self.route {
            Route::Home | Route::Automations => 0u8.hash(&mut state),
            Route::Session { server, id } => (1u8, server, id.as_str()).hash(&mut state),
            Route::Draft(id) => (2u8, id.as_str()).hash(&mut state),
        }
    }
    fn set_route(&mut self, route: RestoreRoute) { *self.route = from_restore_route(route); }

    fn tabs(&self) -> Vec<RestoreTab> {
        self.tabs.iter().map(|t| RestoreTab { uid: t.uid(), id: t.id.clone(), server: t.server.clone(), title: t.title.clone(), is_draft: t.is_draft() }).collect()
    }

    fn current_tab_uid(&self) -> Option<String> { App::current_tab(self) }
    fn home_return_tab(&self) -> Option<&str> { self.gestures.home_return_tab.as_deref() }
    fn set_home_return_tab(&mut self, uid: Option<String>) { *self.gestures.home_return_tab = uid; }
    fn routed_child(&self) -> Option<(String, String)> { crate::launch::saved::page_tab::routed_child(self) }
    fn set_saved_routed_child(&mut self, session: Option<String>) { crate::launch::saved::page_tab::said(self, session); }
    fn tab_key_by_uid(&self, uid: &str) -> Option<TabKey> { self.tab(uid).map(crate::tabs::Tab::key) }
    fn tab_key_by_id(&self, id: &str) -> Option<TabKey> { self.tabs.iter().find(|t| t.id == id).map(crate::tabs::Tab::key) }
    fn tab_server_by_id(&self, id: &str) -> Option<ServerKey> { self.tabs.iter().find(|t| t.id == id).map(|t| t.server.clone()) }
    fn session_tab_ids(&self) -> Vec<String> { self.tabs.iter().filter(|t| !t.is_draft()).map(|t| t.id.clone()).collect() }
    fn restore_closed_tabs(&mut self, closed: &[ClosedTab]) { *self.gestures.closed = crate::tabs::Closed::from_doc(closed); }

    fn hydrate_closed_tabs(&mut self, closed_doc: &[ClosedTab], closed_drafts: &Value, now_ms: i64) -> Vec<String> {
        let states = rune::Tracked::untracked(&self.services.session_states);
        let kept: Vec<_> = closed_doc.iter().filter(|c| states.get(c.tab.server.as_str(), &c.tab.session_id) != Some(crate::session_state::Resolution::NotFound)).cloned().collect();
        let mut closed = crate::tabs::Closed::from_doc(&kept);
        let expired = closed.take_drafts_json(closed_drafts, now_ms);
        for e in self.gestures.closed.entries().cloned().collect::<Vec<_>>() {
            if e.tab.is_draft() { closed.push_draft(e, now_ms); } else { closed.push(e); }
        }
        *self.gestures.closed = closed;
        expired
    }

    fn closed_tabs_doc(&self) -> Vec<ClosedTab> { self.gestures.closed.to_doc() }
    fn closed_drafts_json(&self) -> Value { self.gestures.closed.drafts_json() }
    fn closed_tabs_stamp(&self) -> u64 { rune::Tracked::version(&self.gestures.closed) }
    fn composer_version(&self) -> u64 { rune::Tracked::version(&self.composer) }
    fn composer_mode(&self) -> Mode { self.kernel.slots.get(&crate::add_menu::ADD_MENU).mode }
    fn park_composer_mode(&mut self, key: String, mode: Mode) { self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).park(key, mode); }
    fn swap_composer_mode_draft(&mut self, from: Option<&str>, to: Option<&str>) {
        let add = self.kernel.slots.untracked(&crate::add_menu::ADD_MENU);
        if add.mode != Mode::default() || add.parked().any(|(k, _)| from == Some(k) || to == Some(k)) {
            self.kernel.slots.get_mut(&crate::add_menu::ADD_MENU).swap_draft(from, to);
        }
    }
    fn parked_composer_modes(&self) -> Vec<(String, Mode)> { self.kernel.slots.get(&crate::add_menu::ADD_MENU).parked().map(|(k, m)| (k.to_owned(), m)).collect() }

    fn attach_files(&self) -> &[Attachment] { &self.composer_ext.attach.files }
    fn attach_paths(&self) -> &[PathAttachment] { &self.composer_ext.attach.paths }
    fn attach_context(&self) -> &[ContextFile] { &self.composer_ext.attach.context }
    fn push_attach_file(&mut self, file: Attachment) { self.composer_ext.attach.files.push(file); }
    fn insert_attach_file_at(&mut self, index: usize, file: Attachment) {
        let idx = index.min(self.composer_ext.attach.files.len());
        self.composer_ext.attach.files.insert(idx, file);
    }
    fn add_attach_file(&mut self, file: Attachment) -> bool { self.composer_ext.attach.add(file) }
    fn add_attach_path(&mut self, path: PathAttachment) { self.composer_ext.attach.add_path(path); }
    fn take_attach_files(&mut self) -> Vec<Attachment> { if rune::Tracked::untracked(self.composer_ext.attach.queue_tracked()).files.is_empty() { return Vec::new(); } std::mem::take(&mut self.composer_ext.attach.files) }
    fn take_attach_paths(&mut self) -> Vec<PathAttachment> { if rune::Tracked::untracked(self.composer_ext.attach.queue_tracked()).paths.is_empty() { return Vec::new(); } std::mem::take(&mut self.composer_ext.attach.paths) }
    fn take_attach_context(&mut self) -> Vec<ContextFile> { if rune::Tracked::untracked(self.composer_ext.attach.queue_tracked()).context.is_empty() { return Vec::new(); } std::mem::take(&mut self.composer_ext.attach.context) }
    fn set_attach_files(&mut self, files: Vec<Attachment>) { if !files.is_empty() || !rune::Tracked::untracked(self.composer_ext.attach.queue_tracked()).files.is_empty() { self.composer_ext.attach.files = files; } }
    fn set_attach_paths(&mut self, paths: Vec<PathAttachment>) { if !paths.is_empty() || !rune::Tracked::untracked(self.composer_ext.attach.queue_tracked()).paths.is_empty() { self.composer_ext.attach.paths = paths; } }
    fn set_attach_context(&mut self, context: Vec<ContextFile>) { if !context.is_empty() || !rune::Tracked::untracked(self.composer_ext.attach.queue_tracked()).context.is_empty() { self.composer_ext.attach.context = context; } }

    fn quote_any(&self) -> bool { self.kernel.slots.get(&crate::quote::QUOTE).any() }
    fn quote_revision(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.kernel.slots.get(&crate::quote::QUOTE).revision().hash(&mut h);
        h.finish()
    }
    fn quote_comments(&self) -> Vec<&PromptComment> { self.kernel.slots.get(&crate::quote::QUOTE).items.iter().map(|q| &q.comment).collect() }
    fn take_quotes(&mut self) -> Vec<PromptComment> {
        let quotes = self.kernel.slots.untracked(&crate::quote::QUOTE);
        if quotes.items.is_empty() && matches!(quotes.comment, crate::quote::machine::Comment::Closed) {
            return Vec::new();
        }
        self.kernel.slots.get_mut(&crate::quote::QUOTE).take()
    }
    fn push_quote(&mut self, comment: PromptComment) { self.kernel.slots.get_mut(&crate::quote::QUOTE).push(comment); }

    fn last_project(&self) -> Option<(&ServerKey, &str)> { self.kernel.slots.get(&crate::projects::HOME_STATE).last_project.as_ref().map(|(s, d)| (s, d.as_str())) }
    fn set_last_project(&mut self, project: Option<(ServerKey, String)>) { self.kernel.slots.get_mut(&crate::projects::HOME_STATE).last_project = project; }
    fn sidebar_open(&self) -> bool { *self.sidebar_open }
    fn set_sidebar_open(&mut self, open: bool) { *self.sidebar_open = open; }
    fn sidebar_width(&self) -> f32 { *self.sidebar_w }
    fn set_sidebar_width(&mut self, width: f32) { *self.sidebar_w = width; }
    fn organize_collapsed(&self) -> bool { self.project_state.organize_collapsed }
    fn organize_expanded(&self) -> Option<&HashSet<String>> { Some(&self.project_state.organize_expanded) }
    fn organize_order(&self) -> Option<&BTreeMap<String, Vec<String>>> { Some(&self.project_state.organize_order) }

    fn session_pinned(&self, id: &str) -> bool { crate::tabs::pins::state(self).doc.refs().any(|r| r.session_id == id) }
    fn apply_organize(&mut self, state: OrganizeState) {
        let st = &mut *self.project_state;
        (st.organize_collapsed, st.organize_expanded, st.organize_order) = (state.collapsed, state.expanded, state.order);
    }

    fn settings_page_id(&self) -> &str { self.kernel.slots.get(&crate::settings::SETTINGS_PAGES).page.id() }

    fn open_restored_settings(&mut self, tab: &str) {
        self.set_settings_open(true);
        self.kernel.slots.get_mut(&crate::settings::SETTINGS_PAGES).page = crate::settings::pages::Page::parse(tab);
        crate::plugin_host::dormant::wake_settings(self);
    }

    fn reopen_settings_page(&mut self, tx: &mut Tx) {
        crate::plugin_host::dormant::wake_settings(self);
        let page = std::mem::take(&mut self.kernel.slots.get_mut(&crate::settings::SETTINGS_PAGES).page);
        self.open_settings_page(page, tx);
    }

    fn has_other_windows(&self) -> bool { crate::windows::has_other_windows(&rune::Tracked::untracked(&self.window).id) }
    fn current_server(&self) -> ServerKey { crate::servers::runtime::current() }
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool { crate::servers::runtime::same_peer_key(a, b) }
    fn normalize_peer_key(&self, k: &ServerKey) -> ServerKey {
        if !k.is_sidecar() && cfg!(target_arch = "wasm32") && crate::servers::runtime::same_peer_key(k, &ServerKey::sidecar()) { ServerKey::sidecar() } else { k.clone() }
    }
    fn sidecar_launch_waiting(&self) -> bool { self.launch.phase(ServerKey::SIDECAR).is_some_and(crate::launch::Phase::waiting) }
    fn is_cold_transcript(&self, id: &str) -> bool { self.launch.cold_transcripts.contains_key(id) }
    fn is_session_busy(&self, id: &str) -> bool { self.session_busy(id) }
    fn set_cold_transcript(&mut self, cold: ColdTranscript) { self.launch.cold_transcripts.insert(cold.id, cold.older); }
    fn more_above(&self, id: &str) -> bool { self.pages.more_above(id) || self.transcripts.get(id).is_some_and(Transcript::has_cold) }
    fn has_session(&self, id: &str) -> bool { self.sessions.iter().any(|s| s.id == id) }
    fn session_title(&self, id: &str) -> Option<&str> { self.sessions.iter().find(|s| s.id == id).map(|s| &*s.title) }
    fn session_updated(&self, id: &str) -> Option<i64> { self.session(id).map(|s| s.updated) }
    fn transcript_version(&self, id: &str) -> Option<u64> { self.has_transcript(id).then(|| self.own_transcript_version(id)) }
    fn has_transcript_on(&self, server: &ServerKey, id: &str) -> bool {
        use crate::servers::runtime::same_peer_key;
        if same_peer_key(server, self.checkout.active_untracked()) { return self.has_transcript(id); }
        let mut keys = self.checkout.keys_untracked_ref().skip(1);
        let mut found = false;
        self.checkout.for_each_parked(|link, _, _, _| {
            if let Some(key) = keys.next() && !found && same_peer_key(key, server) {
                found = link.with_home_data(|_, _, t, _, _| t.contains_key(id)).unwrap_or(false);
            }
        });
        found
    }
    fn insert_transcript(&mut self, id: String, transcript: Transcript) { self.transcript_edits.edit_or_insert(&mut self.transcripts, &id, |t, _| { *t = transcript; (Some(0), ()) }); }

    fn restore_expanded(&mut self, touched: Vec<(String, bool)>) { self.timeline_fx.expanded.restore(touched); }
    fn touched_expanded(&self) -> Vec<(String, bool)> { self.timeline_fx.expanded.touched().map(|(k, v)| (k.clone(), v)).collect() }
    fn restore_places(&mut self, places: Vec<Place>) { self.timeline_fx.ends.restore(places); }
    fn reopen_place(&mut self, id: &str) { self.timeline_fx.ends.reopen(id); }
    fn place_due(&self, id: &str) -> bool { self.timeline_fx.ends.due(id) }
    fn place_due_row(&self, id: &str) -> Option<&str> { self.timeline_fx.ends.due_row(id) }
    fn land_place(&mut self, id: &str, tx: &mut Tx) { if rune::Tracked::untracked(&self.timeline_fx.ends).due(id) { self.timeline_fx.ends.land(id, tx); host::cancel_place_wait_wake(self, tx); } }
    fn wait_place(&mut self, id: &str, now: f64) -> Option<f64> { rune::Tracked::untracked(&self.timeline_fx.ends).peek_wait(id, now).unwrap_or_else(|| self.timeline_fx.ends.wait_deadline(id, now)) }
    fn place_wait_wake(&self) -> Option<&Cell<Option<f64>>> { self.kernel.slots.try_untracked(&SIDE_PERSIST).map(|c| &c.place_wait_wake) }
    fn timeline_place(&self, id: &str) -> Option<(String, f32)> { self.timeline_fx.ends.place(id) }
    fn timeline_places(&self, sessions: &[&str]) -> Vec<Place> { self.timeline_fx.ends.places(sessions.iter().copied()) }

    fn places_stamp(&self) -> Option<(u64, u64, u64, u64, bool)> {
        let ends = rune::Tracked::untracked(&self.timeline_fx.ends);
        let shown = match rune::Tracked::untracked(&self.route) { Route::Session { id, .. } => Some(id.as_str()), _ => None };
        Some((
            rune::Tracked::version(&self.route),
            rune::Tracked::version(&self.tabs),
            rune::Tracked::version(&self.timeline_fx.ends),
            rune::Tracked::version(&self.timeline_fx.expanded),
            shown.is_some_and(|id| !ends.at_end(id)),
        ))
    }

    fn timeline_has_row(&self, id: &str, row: &str) -> bool { self.transcripts.get(id).is_some_and(|t| session_view::timeline::has_row(self, t, row)) }
    fn timeline_row_message(&self, id: &str, row: &str) -> Option<usize> { session_view::timeline::row_message(self, self.transcripts.get(id)?, row) }
    fn settle_timeline_jump(&mut self, tx: &mut Tx) { session_view::jump::settle(self, tx); }
    fn has_pages_gap(&self, id: &str) -> bool { self.pages.gap(id) }

    fn on_copy_received(&mut self, id: &str) {
        self.pages.sync.preview(id);
        if let Some(o) = &mut *self.opening && o.id == id { o.step(crate::session_pages::OpenEvent::Received); }
        if rune::Tracked::untracked(&self.unsent).has_unresolved_for_session(id) { self.show_outbox(); }
    }

    fn restore_side_json(&mut self, value: &Value) {
        self.kernel.slots.untracked(&SIDE_PERSIST).hot.stamp.set(None);
        self.kernel.slots.get_mut(&crate::panels::SIDE).restore_json(value);
        crate::terminal::split::maybe_wake_for_restored_tabs(self);
    }
    fn restore_side_rest(&mut self, value: &Value) {
        self.kernel.slots.untracked(&SIDE_PERSIST).rest.stamp.set(None);
        self.kernel.slots.get_mut(&crate::panels::SIDE).restore_rest(value);
        crate::terminal::split::maybe_wake_for_restored_tabs(self);
    }
    fn side_json_where(&self, pred: &dyn Fn(&str) -> bool) -> Value { self.kernel.slots.get(&crate::panels::SIDE).to_json_where(pred) }
    fn side_stamp_where(&self, pred: &dyn Fn(&str) -> bool) -> Option<(u64, u64)> { Some(self.kernel.slots.untracked(&crate::panels::SIDE).stamp_hash_where(pred)) }
    fn side_stamp(&self) -> u64 { self.kernel.slots.version(&crate::panels::SIDE) }
    fn side_resizing(&self) -> bool { crate::tick::is_resize_dragging(self) }
    fn persist_frame_busy(&self) -> bool { crate::tick::can_throttle(self) && crate::tick::is_persist_frame_busy() }
    fn take_side_resize_only(&self, is_hot: &dyn Fn(&str) -> bool) -> Option<(u64, u64, bool)> {
        let (bumps, ok) = self.kernel.slots.untracked(&crate::panels::SIDE).take_resize_only(is_hot);
        Some((self.kernel.slots.version(&crate::panels::SIDE), bumps, ok))
    }

    fn flush_persisted_terminals(&mut self) {
        self.queue_terminal_save();
        crate::terminal::flush_persisted();
    }

    fn with_storage(&self, op: Box<dyn FnOnce(&Storage) + Send>) { crate::storage::with_storage(move |s| op(s)); }

    fn take_storage_notice(&mut self) -> Option<StorageNotice> {
        use crate::storage::Notice;
        crate::storage::take_notice().map(|n| match n {
            Notice::Memory(why) => StorageNotice::Memory(why),
            Notice::InUse => StorageNotice::InUse,
            Notice::Waiting => StorageNotice::Waiting,
            Notice::Damaged(kept) => StorageNotice::Damaged(kept),
            Notice::Checkpoint => StorageNotice::Checkpoint,
            Notice::FirstRun => StorageNotice::FirstRun,
            Notice::Saving => StorageNotice::Saving,
            Notice::NotSaving { full, why } => StorageNotice::NotSaving { full, why },
            Notice::SeedDroppedDrafts { count, official_dir } => StorageNotice::SeedDroppedDrafts { count, official_dir },
            Notice::SeedFailed { why, settled } => StorageNotice::SeedFailed { why, settled },
        })
    }

    fn note_skipped_restore(&mut self, server: ServerKey, session_id: String, title: String) {
        crate::crash_notice::note_skipped(self.kernel.slots.get_mut(&crate::crash_notice::CRASH_NOTICE), server, session_id, title);
    }

    fn commit_pending_undos(&mut self) { crate::undo::commit_all(self); }

    fn before_close(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        crate::surfaces::browser::rpc::dispose_all(self);
        self.tear_back();
        self.close_rune_mcp();
    }

    fn after_close(&mut self) {
        self.window_closed();
        crate::servers::runtime::leave_all(self);
    }

    fn notify_quitting(&mut self) { crate::notifications::quitting(self); }

    fn after_quit(&mut self) {
        self.window_quitting();
        crate::windows::quit_saved(&self.window.id);
    }
}

impl persist::RestoreSideHost for App {
    fn as_restore_host(&self) -> &dyn RestoreHost { self }
    fn as_restore_host_mut(&mut self) -> &mut dyn RestoreHost { self }

    fn persist_hot_side(&mut self, hot_ids: &[&str], sync: bool) -> bool {
        if self.window.id.is_empty() { return false; }
        let side = self.kernel.slots.untracked(&crate::panels::SIDE);
        let stamp = side.stamp_hash_keys(hot_ids);
        let track = &self.kernel.slots.untracked(&SIDE_PERSIST).hot;
        if !sync && !track.is_aborted() && track.stamp.get() == Some(stamp) { return false; }
        let ns = opencode_storage::window_namespace(&self.window.id);
        // Browser builds have no OS worker threads and `pagehide` cannot drain JSPI fibers, so
        // keep dirty writes synchronous on `wasm32` while unchanged ticks still short-circuit above.
        if sync || cfg!(target_arch = "wasm32") {
            track.write_sync(&ns, "side", &side.to_json_sorted_keys(hot_ids));
        } else if !track.dispatch_async(self, ns.clone(), "side", side.snapshot_sorted_keys(hot_ids)) {
            track.write_sync(&ns, "side", &side.to_json_sorted_keys(hot_ids));
        }
        track.stamp.set(Some(stamp));
        true
    }

    fn persist_rest_side(&mut self, is_rest: &dyn Fn(&str) -> bool, sync: bool) -> (Option<(u64, u64)>, bool) {
        if self.window.id.is_empty() { return (None, false); }
        let side = self.kernel.slots.untracked(&crate::panels::SIDE);
        let selected = self.select_side_rest_keys(side, is_rest);
        let stamp = side.stamp_hash_keys(&selected);
        let track = &self.kernel.slots.untracked(&SIDE_PERSIST).rest;
        if !sync && !track.is_aborted() && track.stamp.get() == Some(stamp) { return (Some(stamp), false); }
        let ns = opencode_storage::window_namespace(&self.window.id);
        if sync || cfg!(target_arch = "wasm32") {
            let value = side.to_json_sorted_keys(&selected);
            track.write_sync(&ns, "side.rest", &value);
        } else {
            let snap = side.snapshot_sorted_keys(&selected);
            if !track.dispatch_async(self, ns.clone(), "side.rest", snap) {
                let value = side.to_json_sorted_keys(&selected);
                track.write_sync(&ns, "side.rest", &value);
            }
        }
        track.stamp.set(Some(stamp));
        (Some(stamp), true)
    }

    fn clear_side_persist_rest_cache(&self) { self.kernel.slots.untracked(&SIDE_PERSIST).rest.stamp.set(None); }
    fn has_pending_side_writes(&self) -> bool { let c = self.kernel.slots.untracked(&SIDE_PERSIST); c.hot.is_pending() || c.rest.is_pending() }
    fn has_aborted_side_writes(&self) -> bool { let c = self.kernel.slots.untracked(&SIDE_PERSIST); c.hot.is_aborted() || c.rest.is_aborted() }
    fn preview_liveness_ver(&self) -> Option<[u64; 9]> {
        use rune::Tracked as T;
        Some([
            T::version(&self.running), T::version(&self.inboxes), T::version(&self.pending),
            T::version(&self.stops), T::version(&self.queue.starts), T::version(&self.source),
            T::version(&self.unsent), T::version(&self.launch), T::version(&self.pages),
        ])
    }
    fn cached_preview_liveness_ver(&self) -> Option<[u64; 9]> { self.kernel.slots.untracked(&SIDE_PERSIST).preview_liveness.get() }
    fn set_cached_preview_liveness_ver(&self, ver: Option<[u64; 9]>) { self.kernel.slots.untracked(&SIDE_PERSIST).preview_liveness.set(ver); }
}

impl App {
    /// Selects up to `SIDE_REST_MAX_SESSIONS` cold session keys directly over `&SideState` using
    /// the exact ranking tiers of `bound_side_rest`, with zero `serde_json::Value` DOM builds.
    fn select_side_rest_keys<'a>(
        &self,
        side: &'a opencode_feature_panels::SideState,
        is_rest: &dyn Fn(&str) -> bool,
    ) -> Vec<&'a str> {
        let max = persist::SIDE_REST_MAX_SESSIONS;
        if side.count_where(is_rest) <= max { return side.select_keys_where(is_rest, max, |key, _| key); }
        let closed = rune::Tracked::untracked(&self.gestures.closed);
        let closed_sessions: Vec<&str> = closed.entries().filter(|e| !e.tab.is_draft()).map(|e| e.tab.id.as_str()).collect();
        let mut closed_rank: rustc_hash::FxHashMap<&str, usize> = rustc_hash::FxHashMap::default();
        for (rank, &id) in closed_sessions.iter().rev().enumerate() { closed_rank.entry(id).or_insert(rank); }
        let mut closed_draft_at: rustc_hash::FxHashMap<String, i64> = rustc_hash::FxHashMap::default();
        if closed.entries().any(|e| e.tab.is_draft()) {
            for item in closed.drafts_json().as_array().into_iter().flatten() {
                if let (Some(id), Some(at)) = (item["draftID"].as_str(), item["closedAt"].as_i64()) {
                    closed_draft_at.entry(id.to_owned()).and_modify(|cur| *cur = (*cur).max(at)).or_insert(at);
                }
            }
        }
        let pinned: rustc_hash::FxHashSet<&str> = crate::tabs::pins::state(self).doc.refs().map(|r| r.session_id.as_str()).collect();
        let routed_child = self.routed_child().map(|(_, sid)| sid);
        let r = self.kernel.slots.untracked(&RESTORE);
        let transcripts = rune::Tracked::untracked(&self.transcripts);
        side.select_keys_where(is_rest, max, |key, st| {
            let draft_at = closed_draft_at.get(key).copied();
            let tier = if routed_child.as_deref() == Some(key)
                || r.shown.as_deref() == Some(key)
                || r.drafts.contains_key(key)
                || r.parked.contains_key(key)
                || self.session_busy(key)
            {
                (0u8, 0usize)
            } else if let Some(&rank) = closed_rank.get(key) {
                (1, rank)
            } else if draft_at.is_some() {
                (2, 0)
            } else if pinned.contains(key) || transcripts.contains_key(key) {
                (3, 0)
            } else {
                (4, 0)
            };
            let recency = [self.session_updated(key), st.latest_closed_ms(), draft_at].into_iter().flatten().max();
            (tier, Reverse(recency))
        })
    }

    fn flush_launch_saved(&mut self) {
        crate::tabs::strip_motion::flush_pending_closes(self);
        crate::launch::save_first_screen(self);
        let (had_side, had_rest) = self.kernel.slots.untracked(&SIDE_PERSIST).cancel_async_writes();
        if had_side { persist::clear_written_window_key(self, "side"); }
        if had_rest { persist::clear_written_window_key(self, "side.rest"); }
        self.kernel.slots.untracked(&RESTORE).invalidate_cached_stamps();
    }

    pub fn restore_ui(&mut self, doc: &WindowDoc, server: &str) { restore_ui(self, doc, server); self.kernel.slots.untracked(&RESTORE).note_parked_drafts_changed(); }
    pub fn tell_storage_notice(&mut self) -> bool { tell_storage_notice(self) }
    pub fn hydrate_restore(&mut self) -> bool { let c = !self.window.is_settings() && hydrate_restore(self); if c { self.kernel.slots.untracked(&RESTORE).note_parked_drafts_changed(); } c }
    pub fn resume_settings_page(&mut self) { resume_settings_page(self); }

    pub fn save_on_close(&mut self) {
        if self.window.is_settings() {
            self.before_close();
            self.after_close();
            self.storage_flush(FlushReason::Close, false);
            return;
        }
        self.flush_launch_saved();
        save_on_close(self);
    }

    pub fn save_on_quit(&mut self) {
        if self.window.is_settings() { self.after_quit(); return; }
        self.flush_launch_saved();
        save_on_quit(self);
    }

    pub(crate) fn show_draft(&mut self) -> bool {
        let flush = !self.stage_active() && self.persists() && { let r = self.kernel.slots.untracked(&RESTORE); r.has_pending_draft_debounce() && (r.shown != draft_key(&self.route) || r.pending_draft_server_differs(crate::servers::runtime::active(self))) };
        if flush { persist::flush_pending_active_draft(self); }
        let changed = show_draft(self);
        if changed { self.kernel.slots.untracked(&RESTORE).note_parked_drafts_changed(); }
        changed
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn draft_documents(&self) -> std::collections::HashMap<String, String> { draft_documents(self) }
    pub(crate) fn flush_pending_draft(&mut self) { if self.persists() && self.kernel.slots.untracked(&RESTORE).has_pending_draft_debounce() { persist::flush_pending_active_draft(self); } }
    pub(crate) fn arm_composer_draft_persist(&mut self, tx: &mut Tx) {
        if !crate::attended() || rune::Tracked::untracked(&self.window).is_settings() || !matches!(*rune::Tracked::untracked(&self.source), crate::Source::Live { .. }) { return; }
        let (v, now, r, srv) = (urgent_persist_ver(self), tx.clock(), self.kernel.slots.untracked(&RESTORE), self.checkout.active_untracked());
        let flush = persist::arm_draft_persist(r, (v.composer, v.attach, v.quote, v.add_menu), (v.parked_drafts, v.tabs, v.route, v.checkout), srv, now, tx);
        undo::arm_undo_settle(r, &rune::Tracked::untracked(&self.window).id, srv, rune::Tracked::untracked(&self.composer), rune::Tracked::version(&self.composer), now, tx);
        if flush { let _p = rune::tracked::Paused::new(); persist::flush_pending_active_draft(self); }
    }
    pub(crate) fn draft_document_of(&self, k: &str) -> Option<String> {
        if self.persists() && let Some((doc, draft)) = persist::prepare_shown_draft_for_handoff(self) { crate::storage::set_doc(&doc, Some(draft)); }
        draft_document_of(self, k)
    }
    pub fn poll_restore(&mut self, now: bool) {
        let c = self.kernel.slots.untracked(&SIDE_PERSIST);
        c.clean_tick.set(None);
        let _ = c.step_scroll_defer(ScrollDeferEvent::Flush { has_tx: false }, None);
        if !self.window.is_settings() { persist::poll_restore_side(self, now); }
    }
    pub(crate) fn composer_holds(&self, key: &str) -> bool { composer_holds(self, key) }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn draft_parked(&self, key: &str) -> Option<Parked> { draft_parked(self, key) }
    pub(crate) fn park_draft(&mut self, key: String, text: String, parked: Parked) { park_draft(self, key, text, parked); self.kernel.slots.untracked(&RESTORE).note_parked_drafts_changed(); }
    pub(crate) fn draft_has_content(&self, key: &str) -> bool { draft_has_content(self, key) }
    pub(crate) fn has_pending_draft_blobs(&self) -> bool { draft_key_ref(&self.route).is_some_and(|k| self.kernel.slots.untracked(&RESTORE).has_pending_draft_blobs(k)) }
    pub(crate) fn has_any_draft_blobs(&self) -> bool { draft_key(&self.route).is_some_and(|k| self.kernel.slots.untracked(&RESTORE).has_any_draft_blobs(&k)) }
    pub(crate) fn cancel_draft_blobs(&mut self, key: &str) { if self.kernel.slots.untracked(&RESTORE).has_any_draft_blobs(key) { self.kernel.slots.get_mut(&RESTORE).cancel_draft_blobs(key); } }
    pub(crate) fn cancel_pending_draft_blobs(&mut self, key: &str) { if self.kernel.slots.untracked(&RESTORE).has_pending_draft_blobs(key) { self.kernel.slots.get_mut(&RESTORE).cancel_pending_draft_blobs(key); } }
    pub(crate) fn promote_draft_blobs(&mut self, from: &str, to: &str) { if self.kernel.slots.untracked(&RESTORE).has_any_draft_blobs(from) { self.kernel.slots.get_mut(&RESTORE).promote_draft_blobs(from, to); } }
    pub(crate) fn retry_unhydrated_draft_blobs(&mut self, key: &str, mark_retried: bool) -> bool {
        if !self.kernel.slots.untracked(&RESTORE).has_retryable_unhydrated_blobs(key) { return false; }
        let retried = retry_unhydrated_draft_files(self, key, mark_retried);
        if retried { self.kernel.slots.untracked(&RESTORE).note_parked_drafts_changed(); }
        retried
    }
    pub(crate) fn park_shown_draft(&mut self) {
        if self.persists() && self.kernel.slots.untracked(&RESTORE).has_pending_draft_debounce() { persist::flush_pending_active_draft(self); }
        park_shown_draft(self);
        self.kernel.slots.untracked(&RESTORE).note_parked_drafts_changed();
    }
    pub(crate) fn drop_shown_draft(&mut self) { self.kernel.slots.untracked(&RESTORE).reset_draft_debounce(); drop_shown_draft(self); self.kernel.slots.untracked(&RESTORE).note_parked_drafts_changed(); }
    pub(crate) fn land_inline(&mut self, server: &ServerKey, key: Option<&str>, file: Attachment) -> bool { land_inline(self, server, key, file) }
    pub(crate) fn land_upload(&mut self, server: &ServerKey, key: Option<&str>, r: PathAttachment) { land_upload(self, server, key, r); }
    pub(crate) fn land_place(&mut self, id: &str, tx: &mut Tx) -> bool { land_place(self, id, tx) }
    pub(crate) fn poll_places(&mut self, now: f64, tx: &mut Tx) -> bool { poll_places(self, now, tx) }
    pub(crate) fn poll_preview(&mut self, now: bool) { preview::poll_preview_side(self, now); }
    pub(crate) fn poll_undo(&mut self, now: f64, tx: &mut Tx) { poll_undo(self, now, tx); }
}

/// Kernel feature registration for window state restoration, drafts, places, previews, and copies.
pub struct RestoreFeature;

impl Feature<App> for RestoreFeature {
    fn id(&self) -> &'static str { "feature.restore" }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        use crate::tick::stage;
        builder.register_slot(&RESTORE).register_slot(&crate::view::COMPOSER_EDITOR_REGION).register_slot(&KEPT_PLACES).register_slot(&SIDE_PERSIST);
        builder.schedule(stage::INGEST_HYDRATE, "restore.places", |s, now, tx| s.poll_places(now, tx));
        // Precaution: both `restore.places` and `restore.undo` write to restore state and storage.
        builder.schedule(stage::INGEST_HYDRATE, "restore.undo", |s, now, tx| { s.poll_undo(now, tx); false }).after("restore.places");
        // Each draft keeps its own composer in any window, saved or not (`restore::show_draft`).
        // Known: runs after `status_toast.poll` (`REACT_STATUS`) and `narrow.poll` settle `route`,
        // and after `composer_input.attach` (`REACT_PANELS`).
        builder.schedule(stage::REACT_SHELL, "restore.show_draft", |s, _, _| s.show_draft()).after("narrow.poll");
        builder.schedule(stage::PERSIST_FLUSH, "restore.persist", |s, now, tx| {
            if !s.persists() { return false; }
            let is_settings = s.window.is_settings();
            let mut changed = s.tell_storage_notice();
            if !is_settings && !s.kernel.slots.untracked(&RESTORE).hydrated() { changed |= s.hydrate_restore(); }
            changed |= crate::crash_notice::poll(s);
            let cache = s.kernel.slots.untracked(&SIDE_PERSIST);
            let r = s.kernel.slots.untracked(&RESTORE);
            let focused = rune::Tracked::untracked(&s.window).focused;
            let blur_flush = !is_settings && cache.prev_focused.replace(focused) && !focused && r.has_pending_draft_debounce();
            // Compare urgent versions before the clean-tick shortcut so untracked parked-draft bumps are never swallowed.
            let cur_urgent = urgent_persist_ver(s);
            let urgent_changed = cache.last_urgent.get() != Some(cur_urgent);
            if !changed && !blur_flush && !urgent_changed
                && let Some(c) = cache.clean_tick.get()
                && c.is_settings == is_settings && now.is_finite() && now < c.next_due_clock
                && c.tracked_epoch == rune::tracked::current_mutation_epoch()
                && c.checkout_ver == s.checkout.version()
                && !cache.has_async_work(c.async_outcome_gen)
                && !cache.hot.is_aborted() && !cache.rest.is_aborted()
                && (is_settings || r.hydrated()) && !persist::has_pending_restore_blobs(r)
            { let _ = cache.step_scroll_defer(ScrollDeferEvent::Flush { has_tx: true }, Some(tx)); return false; }
            let urgent_pending = urgent_changed || r.has_pending_draft_debounce() || r.has_pending_route_draft_debounce();
            let missing_transcript = !is_settings && matches!(rune::Tracked::untracked(&s.route), Route::Session { id, .. } if !rune::Tracked::untracked(&s.transcripts).contains_key(id));
            let can_defer = !changed && !blur_flush && !rune::quitting() && crate::tick::can_throttle(s)
                && (crate::tick::is_persist_frame_busy() || crate::tick::is_scroll_or_drag_active()) && (is_settings || r.hydrated()) && !persist::has_pending_restore_blobs(r) && !missing_transcript;
            let mode = if !can_defer { DeferMode::None } else if urgent_pending { DeferMode::Urgent } else { DeferMode::Normal };
            if !cache.step_scroll_defer(ScrollDeferEvent::Poll { now, mode }, Some(tx)) { return false; }
            let outcome_before = cache.async_outcome_gen.load(Ordering::Acquire);
            if blur_flush { s.kernel.slots.untracked(&SIDE_PERSIST).clean_tick.set(None); persist::poll_restore_side(s, false); }
            { let _guard = InPersistTickGuard::enter(); changed |= persist::poll_persist_tick_side(s, now, tx, is_settings); }
            let post_urgent = urgent_persist_ver(s);
            let cache = s.kernel.slots.untracked(&SIDE_PERSIST);
            cache.last_urgent.set(Some(post_urgent));
            let next_clean = (!changed && !cache.has_async_work(outcome_before))
                .then(|| persist::clean_tick_next_due(&*s, now, is_settings)).flatten()
                .map(|next_due_clock| CleanPersistTick { tracked_epoch: rune::tracked::current_mutation_epoch(), checkout_ver: s.checkout.version(), async_outcome_gen: outcome_before, next_due_clock, is_settings });
            cache.clean_tick.set(next_clean);
            changed
        });
    }
}
