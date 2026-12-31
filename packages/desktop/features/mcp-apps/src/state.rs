//! Process-window state slot, revision stamping, quiet-poll gating, and lifecycle entry points for
//! native MCP Apps views.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use opencode_kit::model::ToolStatus;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rune::{Tx, Waker};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use super::host::{McpAppsHost, QuietHostCells};
use super::lifecycle::{
    CachedHostContext, HostContext, can_open_tab, current_host_context, evict_hidden_tabs,
    is_drifted_url, is_entry_wanted, remove_keys, spawn_resource_load, teardown_entry,
};
use super::machine::{
    PagePhase, Placement, ReadyView, TabEvent, TabPhase, ViewEffect, ViewEvent, ViewPhase, step_tab, step_view,
};
use super::panel;
pub use super::model_context::{
    ActiveModelContext, ModelContextUpdate, active_model_contexts, clear_model_context,
    format_active_model_contexts_for_prompt, has_active_model_contexts, model_context_version,
};
use super::protocol::{ExtractedView, McpAppCall, McpAppDocument, extract_views};
use super::reveal::Reveal;
use super::server::McpAppHttpServer;

pub(super) const MAX_ENTRIES: usize = 64;
pub(super) const MAX_LIVE_TABS: usize = 16;
pub(super) const MAX_GROUPS: usize = 256;
const MAX_PENDING_ENSURE: usize = 64;
const MAX_EXTRACTED_CACHE: usize = MAX_ENTRIES;

/// Stable key identifying one MCP App view across sessions and servers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ViewKey {
    pub server: ServerKey,
    pub session: String,
    pub tab_id: String,
}

impl ViewKey {
    pub fn new(server: ServerKey, session: String, tab_id: String) -> Self {
        Self {
            server,
            session,
            tab_id,
        }
    }
}

pub(super) struct PendingEnsure {
    pub(super) key: ViewKey,
    pub(super) call: Rc<McpAppCall>,
    pub(super) input: Rc<Value>,
    /// The same document, already loaded for another view of the group.
    pub(super) document: Option<McpAppDocument>,
}

pub(super) struct LoadReply {
    pub(super) key: ViewKey,
    pub(super) attempt: u64,
    pub(super) result: Result<Value, String>,
}

struct CachedViews {
    call_id: Box<str>,
    is_execute: bool,
    status: ToolStatus,
    metadata_hash: u64,
    input_hash: u64,
    views: Rc<[ExtractedView]>,
}

pub struct McpAppEntry {
    pub(super) call: Rc<McpAppCall>,
    pub(super) input: Rc<Value>,
    pub(super) phase: ViewPhase,
    pub(super) placement: Placement,
    pub(super) last_used: Instant,
    pub(super) mount_gen: u64,
    pub(super) model_context: Option<ModelContextUpdate>,
}

impl McpAppEntry {
    pub(super) fn ready(&self) -> Option<&ReadyView> {
        match &self.phase {
            ViewPhase::Ready(r) => Some(r),
            ViewPhase::Loading { .. } | ViewPhase::Failed { .. } => None,
        }
    }

    pub(super) fn ready_mut(&mut self) -> Option<&mut ReadyView> {
        match &mut self.phase {
            ViewPhase::Ready(r) => Some(r),
            ViewPhase::Loading { .. } | ViewPhase::Failed { .. } => None,
        }
    }
}

/// Process-window state slot for MCP App views (zero fields added to `struct App`).
pub struct McpApps {
    pub(super) entries: FxHashMap<ViewKey, McpAppEntry>,
    pub(super) tab_to_key: FxHashMap<u64, ViewKey>,
    pub(super) token_to_key: HashMap<String, ViewKey>,
    session_revs: HashMap<ServerKey, HashMap<String, u64>>,
    pub(super) panel_rev: u64,
    pub(super) model_context_rev: u64,
    pub(super) opened_side_sessions: FxHashSet<(ServerKey, String)>,
    pub(super) groups: HashMap<ViewKey, super::group::GroupState>,
    next_group_seq: u64,
    pub(super) reveals: RefCell<HashMap<ViewKey, Reveal>>,
    pub(super) selections: RefCell<HashMap<ViewKey, ViewKey>>,
    pub(super) mounted_inline: RefCell<FxHashMap<ViewKey, u64>>,
    pub(super) pending_ensure: RefCell<Vec<PendingEnsure>>,
    pub(super) pending_ensure_count: AtomicUsize,
    pub(super) host_context: RefCell<Option<CachedHostContext>>,
    extracted_cache: RefCell<VecDeque<CachedViews>>,
    pub(super) load_tx: mpsc::Sender<LoadReply>,
    pub(super) load_rx: mpsc::Receiver<LoadReply>,
    pub(super) load_ready: Arc<AtomicUsize>,
    pub(super) waker: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) focused_tab: Option<u64>,
    pub(super) last_status_seq: u64,
    quiet_stamp: Cell<Option<McpAppsQuietStamp>>,
    next_mount_gen: u64,
}

impl Default for McpApps {
    fn default() -> Self {
        let (load_tx, load_rx) = mpsc::channel();
        Self {
            entries: FxHashMap::default(),
            tab_to_key: FxHashMap::default(),
            token_to_key: HashMap::new(),
            session_revs: HashMap::new(),
            panel_rev: 0,
            model_context_rev: 0,
            opened_side_sessions: FxHashSet::default(),
            groups: HashMap::new(),
            next_group_seq: 1,
            reveals: RefCell::new(HashMap::new()),
            selections: RefCell::new(HashMap::new()),
            mounted_inline: RefCell::new(FxHashMap::default()),
            pending_ensure: RefCell::new(Vec::new()),
            pending_ensure_count: AtomicUsize::new(0),
            host_context: RefCell::new(None),
            extracted_cache: RefCell::new(VecDeque::new()),
            load_tx,
            load_rx,
            load_ready: Arc::new(AtomicUsize::new(0)),
            waker: None,
            focused_tab: None,
            last_status_seq: 0,
            quiet_stamp: Cell::new(None),
            next_mount_gen: 1,
        }
    }
}

impl McpApps {
    pub fn set_waker(&mut self, waker: Waker) {
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || waker());
        self.waker = Some(Arc::clone(&cb));
        if let Some(srv) = McpAppHttpServer::try_global() {
            srv.set_waker(cb);
        }
    }

    pub(super) fn wake(&self) {
        if let Some(w) = &self.waker {
            w();
        }
    }

    pub(super) fn queue_ensure(&self, item: PendingEnsure) {
        let mut q = self.pending_ensure.borrow_mut();
        if q.len() >= MAX_PENDING_ENSURE || q.iter().any(|p| p.key == item.key) {
            return;
        }
        q.push(item);
        self.pending_ensure_count.store(q.len(), Ordering::Release);
        drop(q);
        self.wake();
    }

    pub(super) fn alloc_mount_gen(&mut self) -> u64 {
        let g = self.next_mount_gen;
        self.next_mount_gen = self.next_mount_gen.wrapping_add(1).max(1);
        g
    }

    pub(super) fn alloc_group_seq(&mut self) -> u64 {
        let seq = self.next_group_seq;
        self.next_group_seq = self.next_group_seq.wrapping_add(1).max(1);
        seq
    }

    pub(super) fn cached_views(&self, call: &session_view::tools::Call<'_>) -> Rc<[ExtractedView]> {
        let summary = call.summary();
        let is_execute = call.name == "execute";
        let metadata_hash = summary.metadata_hash;
        let input_hash = summary.input.input_hash;
        {
            let mut cache = self.extracted_cache.borrow_mut();
            if let Some(pos) = cache.iter().rposition(|entry| {
                entry.metadata_hash == metadata_hash
                    && entry.input_hash == input_hash
                    && entry.is_execute == is_execute
                    && entry.status == *call.status
                    && entry.call_id.as_ref() == call.id
            }) {
                if pos + 1 != cache.len()
                    && let Some(entry) = cache.remove(pos)
                {
                    let views = Rc::clone(&entry.views);
                    cache.push_back(entry);
                    return views;
                }
                if let Some(entry) = cache.get(pos) {
                    return Rc::clone(&entry.views);
                }
            }
        }
        let views: Rc<[ExtractedView]> =
            Rc::from(extract_views(call.name, call.status, call.payload));
        let mut cache = self.extracted_cache.borrow_mut();
        if let Some(old) = cache
            .iter()
            .rposition(|entry| entry.call_id.as_ref() == call.id && entry.is_execute == is_execute)
        {
            cache.remove(old);
        }
        if cache.len() >= MAX_EXTRACTED_CACHE {
            cache.pop_front();
        }
        cache.push_back(CachedViews {
            call_id: Box::from(call.id),
            is_execute,
            status: call.status.clone(),
            metadata_hash,
            input_hash,
            views: Rc::clone(&views),
        });
        views
    }

    #[cfg(feature = "perf-monitor")]
    pub fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let mut total = self.entries.capacity() * (size_of::<(ViewKey, McpAppEntry)>() + 1)
            + self.tab_to_key.capacity() * (size_of::<(u64, ViewKey)>() + 1)
            + self.token_to_key.capacity() * (size_of::<(String, ViewKey)>() + 1)
            + self
                .session_revs
                .capacity()
                .saturating_mul(size_of::<(ServerKey, HashMap<String, u64>)>() + 1)
            + McpAppHttpServer::estimated_bytes_if_started();
        total = total.saturating_add(
            self.groups
                .capacity()
                .saturating_mul(size_of::<(ViewKey, super::group::GroupState)>() + 1),
        );
        for k in self.groups.keys() {
            total = total
                .saturating_add(k.session.capacity())
                .saturating_add(k.tab_id.capacity());
        }
        total = total.saturating_add(self.reveal_bytes());
        for (server, by_session) in &self.session_revs {
            total = total
                .saturating_add(server.as_str().len())
                .saturating_add(
                    by_session
                        .capacity()
                        .saturating_mul(size_of::<(String, u64)>() + 1),
                );
            for sid in by_session.keys() {
                total = total.saturating_add(sid.capacity());
            }
        }
        if let Ok(ctx) = self.host_context.try_borrow()
            && let Some(cached) = ctx.as_ref()
        {
            total = total.saturating_add(cached.estimated_bytes());
        }
        let mut seen_rc: FxHashSet<usize> = FxHashSet::default();
        let mut account_payload = |total: &mut usize, call: &Rc<McpAppCall>, input: &Rc<Value>| {
            if seen_rc.insert(Rc::as_ptr(call).addr()) {
                *total = total.saturating_add(call.estimated_bytes());
            }
            if seen_rc.insert(Rc::as_ptr(input).addr()) {
                *total = total.saturating_add(opencode_kit::json::value_heap_bytes(input));
            }
        };
        if let Ok(cache) = self.extracted_cache.try_borrow() {
            total = total.saturating_add(cache.capacity() * size_of::<CachedViews>());
            for entry in cache.iter() {
                total = total
                    .saturating_add(entry.call_id.len())
                    .saturating_add(entry.views.len() * size_of::<ExtractedView>());
                for v in entry.views.iter() {
                    account_payload(&mut total, &v.call, &v.input);
                }
            }
        }
        if let Ok(pending) = self.pending_ensure.try_borrow() {
            total = total.saturating_add(pending.capacity() * size_of::<PendingEnsure>());
            for item in pending.iter() {
                total = total
                    .saturating_add(item.key.session.capacity())
                    .saturating_add(item.key.tab_id.capacity());
                account_payload(&mut total, &item.call, &item.input);
            }
        }
        for (k, e) in &self.entries {
            total = total
                .saturating_add(k.session.capacity())
                .saturating_add(k.tab_id.capacity());
            account_payload(&mut total, &e.call, &e.input);
            if let Some(context) = &e.model_context { total = total.saturating_add(context.estimated_bytes()); }
            match &e.phase {
                ViewPhase::Loading { .. } => {}
                ViewPhase::Failed { message, .. } => {
                    total = total.saturating_add(message.capacity());
                }
                ViewPhase::Ready(r) => {
                    total = total
                        .saturating_add(r.document.estimated_bytes())
                        .saturating_add(r.token.capacity())
                        .saturating_add(r.url.capacity());
                }
            }
        }
        total
    }
}

pub(super) fn bump_session_rev(host: &mut dyn McpAppsHost, server: &ServerKey, session: &str) {
    let state = host.mcp_apps_mut();
    if let Some(by_session) = state.session_revs.get_mut(server) {
        if let Some(rev) = by_session.get_mut(session) {
            *rev = rev.wrapping_add(1).max(1);
        } else {
            by_session.insert(session.to_owned(), 1);
        }
        return;
    }
    state
        .session_revs
        .insert(server.clone(), HashMap::from([(session.to_owned(), 1)]));
}

pub(super) fn bump_panel_rev(host: &mut dyn McpAppsHost) {
    let state = host.mcp_apps_mut();
    state.panel_rev = state.panel_rev.wrapping_add(1).max(1);
}

pub(super) const INLINE_SURFACE_PREFIX: &str = "mcp-app-surf-i-";
pub(super) const PANEL_SURFACE_PREFIX: &str = "mcp-app-surf-p-";

/// IME focus, click-anchor, and live caret-rect stamp for the currently focused MCP App surface
/// matching `placement` (and optional `(server, session)`), or `None` when none is focused.
pub(super) fn focused_ime_stamp(
    host: &dyn McpAppsHost,
    state: &McpApps,
    placement: Placement,
    scope: Option<(&ServerKey, &str)>,
) -> Option<(u64, browser_pane::SurfaceImeStamp)> {
    let tid = state.focused_tab?;
    let key = state.tab_to_key.get(&tid)?;
    if let Some((server, session)) = scope
        && (key.server != *server || key.session != session)
    {
        return None;
    }
    if state.entries.get(key)?.placement != placement {
        return None;
    }
    let prefix = match placement {
        Placement::Inline => INLINE_SURFACE_PREFIX,
        Placement::SidePanel => PANEL_SURFACE_PREFIX,
    };
    let browser = host.browser_host_untracked();
    let ime = opencode_ui::virtual_key::with_prefixed_key(prefix, &key.tab_id, |k| {
        browser.surface_ime_stamp(k, tid)
    });
    Some((tid, ime))
}

/// Narrow per-session revision stamp mixed into timeline rows carrying MCP Apps (`0` when a
/// session has no tracked MCP App entries).
pub fn stamp(host: &dyn McpAppsHost, session: &str) -> u64 {
    let Some(state) = host.try_mcp_apps_untracked() else {
        return 0;
    };
    let active = host.active_server();
    let rev = state
        .session_revs
        .get(active)
        .and_then(|by_session| by_session.get(session))
        .copied()
        .unwrap_or(0);
    let pending = state.pending_ensure_count.load(Ordering::Acquire);
    if rev == 0 && pending == 0 {
        return 0;
    }
    let status_seq = host.browser_host_untracked().status_seq();
    let ime = focused_ime_stamp(host, state, Placement::Inline, Some((active, session)));
    let mut h = DefaultHasher::new();
    (rev, pending, status_seq, ime, host.zoom().to_bits()).hash(&mut h);
    h.finish().max(1)
}

pub fn is_empty(host: &dyn McpAppsHost) -> bool {
    host.try_mcp_apps_untracked()
        .is_none_or(|s| s.entries.is_empty() && s.pending_ensure_count.load(Ordering::Acquire) == 0)
}

/// Exact untracked input stamp gating the per-entry scan in [`pending_work`] once every entry
/// is `ViewPhase::Ready` with a live attached, idle, synced (including settled `load_error`),
/// undrifted tab (no pending prompt) and matching host context.
#[derive(Clone, Copy, PartialEq, Eq)]
struct McpAppsQuietStamp {
    cells: QuietHostCells,
    status_seq: u64,
    theme: usize,
    theme_gen: u64,
    locale: usize,
    zoom_bits: u32,
    appearance_bits: u8,
}

fn quiet_stamp(host: &dyn McpAppsHost, status_seq: u64) -> McpAppsQuietStamp {
    let appearance_bits = u8::from(host.dark_untracked())
        | (u8::from(rune::theme::blends_srgb()) << 1)
        | (u8::from(opencode_ui::themes::raised_contrast()) << 2)
        | (u8::from(opencode_ui::readability::active()) << 3);
    McpAppsQuietStamp {
        cells: host.quiet_host_cells(),
        status_seq,
        theme: opencode_ui::themes::active(),
        theme_gen: opencode_ui::themes::generation(),
        locale: opencode_i18n::I18N.locale_untracked(),
        zoom_bits: host.zoom().to_bits(),
        appearance_bits,
    }
}

pub(super) enum PendingWork {
    Idle,
    Immediate,
    WithContext(HostContext),
}

pub(super) fn pending_work(host: &dyn McpAppsHost) -> PendingWork {
    let Some(state) = host.try_mcp_apps_untracked() else {
        return PendingWork::Idle;
    };
    if state.pending_ensure_count.load(Ordering::Acquire) > 0
        || state.load_ready.load(Ordering::Acquire) > 0
        || state.has_pending_reveal()
        || McpAppHttpServer::has_inbound()
    {
        state.quiet_stamp.set(None);
        return PendingWork::Immediate;
    }
    if state.entries.is_empty() {
        state.quiet_stamp.set(None);
        return PendingWork::Idle;
    }
    let browser = host.browser_host_untracked();
    let status_seq = browser.status_seq();
    if state.last_status_seq != status_seq {
        state.quiet_stamp.set(None);
        return PendingWork::Immediate;
    }
    let stamp = quiet_stamp(host, status_seq);
    if state.quiet_stamp.get() == Some(stamp) {
        return PendingWork::Idle;
    }
    let active = host.active_server();
    let ctx = current_host_context(host);
    let mut can_open: Option<bool> = None;
    let mut cacheable = true;
    let has_work = state.entries.iter().any(|(key, entry)| {
        if key.server == *active && host.mcp_apps_disabled(&key.session) {
            return true;
        }
        let Some(ready) = entry.ready() else {
            cacheable = false;
            return false;
        };
        if ready.sent_context.dark != ctx.dark
            || ready.sent_context.bg_hex.as_str() != &*ctx.bg_hex
            || ready.sent_context.locale != ctx.locale
        {
            return true;
        }
        match &ready.tab {
            TabPhase::Spawning => {
                cacheable = false;
                *can_open.get_or_insert_with(|| can_open_tab(host))
                    && is_entry_wanted(host, state, key, entry)
            }
            TabPhase::Attached {
                tab_id,
                last_loading,
                last_load_error,
                ..
            } => match browser.tab(*tab_id) {
                Some(tab) => {
                    let zoom_drift = (tab.zoom
                        - super::group::target_page_zoom(host.zoom(), entry.placement))
                    .abs()
                        > 0.001;
                    tab.loading
                        || *last_loading
                        || tab.load_error != *last_load_error
                        || tab.prompts.waiting_on_user()
                        || is_drifted_url(&tab.url, &ready.url)
                        || zoom_drift
                }
                None => {
                    cacheable = false;
                    *can_open.get_or_insert_with(|| can_open_tab(host))
                        && is_entry_wanted(host, state, key, entry)
                }
            },
        }
    });
    if has_work {
        state.quiet_stamp.set(None);
        PendingWork::WithContext(ctx)
    } else {
        let settled = cacheable
            && opencode_ui::themes::generation() == stamp.theme_gen
            && opencode_ui::themes::active() == stamp.theme;
        state.quiet_stamp.set(settled.then_some(stamp));
        PendingWork::Idle
    }
}

pub fn has_pending_work(host: &dyn McpAppsHost) -> bool {
    !matches!(pending_work(host), PendingWork::Idle)
}

pub fn is_mcp_app_tab(host: &dyn McpAppsHost, tab_id: u64) -> bool {
    host.try_mcp_apps_untracked()
        .is_some_and(|s| s.tab_to_key.contains_key(&tab_id))
}

pub fn active_visible_tab_ids(host: &dyn McpAppsHost) -> Vec<u64> {
    let Some(state) = host.try_mcp_apps_untracked() else {
        return Vec::new();
    };
    if state.entries.is_empty() {
        return Vec::new();
    }
    let browser = host.browser_host_untracked();
    let parent_visible = host.parent_visible();
    let active_srv = host.active_server();
    let active_sid = host.active_session_id();
    let mounted = state.mounted_inline.borrow();
    let mut out = Vec::new();
    for (key, entry) in &state.entries {
        let Some(ready) = entry.ready() else { continue };
        let Some(tid) = ready.tab.tab_id() else {
            continue;
        };
        let Some(tab) = browser.tab(tid) else {
            continue;
        };
        let same_server = key.server == *active_srv;
        let keep_loading = same_server && (tab.loading
                || matches!(
                    ready.tab,
                    TabPhase::Attached {
                        page: PagePhase::Loading,
                        ..
                    }
                ));
        let shown = parent_visible
            && same_server
            && match entry.placement {
                Placement::Inline => {
                    active_sid == Some(key.session.as_str())
                        && (mounted.contains_key(key) || state.held_for(key).is_some())
                }
                Placement::SidePanel => {
                    let pkey = panel::panel_key(&key.tab_id);
                    host.panel_shows(&key.session) && host.side_tab_visible(&pkey)
                }
            };
        if (shown || keep_loading) && !out.contains(&tid) {
            out.push(tid);
        }
    }
    out
}

pub fn on_engine_tab_closed(host: &mut dyn McpAppsHost, tab_id: u64) -> bool {
    let Some(key) = host.mcp_apps_mut().tab_to_key.remove(&tab_id) else {
        return false;
    };
    let mut had_panel = false;
    {
        let state = host.mcp_apps_mut();
        if state.focused_tab == Some(tab_id) {
            state.focused_tab = None;
        }
        if let Some(entry) = state.entries.get_mut(&key) {
            had_panel = entry.placement == Placement::SidePanel;
            if let Some(ready) = entry.ready_mut() {
                step_tab(&mut ready.tab, TabEvent::Detach(tab_id));
            }
        }
    }
    bump_session_rev(host, &key.server, &key.session);
    if had_panel {
        bump_panel_rev(host);
    }
    true
}

pub fn close_all(host: &mut dyn McpAppsHost) {
    let has_groups = host.try_mcp_apps_untracked().is_some_and(|state| {
        state.extracted_cache.borrow_mut().clear();
        *state.host_context.borrow_mut() = None;
        state.reveals.borrow_mut().clear();
        !state.groups.is_empty()
    });
    if is_empty(host) {
        if has_groups {
            host.mcp_apps_mut().groups.clear();
        }
        return;
    }
    let entries = {
        let state = host.mcp_apps_mut();
        state.tab_to_key.clear();
        state.token_to_key.clear();
        state.session_revs.clear();
        state.opened_side_sessions.clear();
        state.groups.clear();
        state.mounted_inline.borrow_mut().clear();
        state.pending_ensure.borrow_mut().clear();
        state.pending_ensure_count.store(0, Ordering::Release);
        state.focused_tab = None;
        state.panel_rev = state.panel_rev.wrapping_add(1).max(1);
        std::mem::take(&mut state.entries)
    };
    for entry in entries.into_values() {
        teardown_entry(host, entry);
    }
}

pub fn forget_session_on(host: &mut dyn McpAppsHost, server: &ServerKey, sid: &str) {
    let has_groups = host.try_mcp_apps_untracked().is_some_and(|state| {
        state.extracted_cache.borrow_mut().clear();
        state
            .reveals
            .borrow_mut()
            .retain(|k, _| !(k.server == *server && k.session == sid));
        state.groups.keys().any(|k| k.server == *server && k.session == sid)
    });
    if has_groups {
        host.mcp_apps_mut()
            .groups
            .retain(|k, _| !(k.server == *server && k.session == sid));
    }
    if !is_empty(host) {
        let keys: Vec<ViewKey> = host
            .mcp_apps_untracked()
            .entries
            .keys()
            .filter(|k| k.server == *server && k.session == sid)
            .cloned()
            .collect();
        if !keys.is_empty() {
            remove_keys(host, &keys, None);
        }
    }
    let has_rev = host
        .try_mcp_apps_untracked()
        .and_then(|s| s.session_revs.get(server))
        .is_some_and(|by_session| by_session.contains_key(sid));
    if has_rev {
        let state = host.mcp_apps_mut();
        let empty = state.session_revs.get_mut(server).is_some_and(|by_session| {
            by_session.remove(sid);
            by_session.is_empty()
        });
        if empty {
            state.session_revs.remove(server);
        }
    }
}

pub fn on_flag_disabled(host: &mut dyn McpAppsHost, server: &ServerKey, tx: &mut Tx) {
    let has_groups = host.try_mcp_apps_untracked().is_some_and(|state| {
        state.extracted_cache.borrow_mut().clear();
        state.reveals.borrow_mut().retain(|k, _| k.server != *server);
        state.groups.keys().any(|k| k.server == *server)
    });
    if has_groups {
        host.mcp_apps_mut().groups.retain(|k, _| k.server != *server);
    }
    if is_empty(host) {
        return;
    }
    let keys: Vec<ViewKey> = host
        .mcp_apps_untracked()
        .entries
        .keys()
        .filter(|k| k.server == *server)
        .cloned()
        .collect();
    if !keys.is_empty() {
        remove_keys(host, &keys, Some(tx));
    }
}

pub fn on_rest(host: &mut dyn McpAppsHost) {
    if let Some(state) = host.try_mcp_apps_untracked() {
        let mut cache = state.extracted_cache.borrow_mut();
        if cache.capacity() > 0 {
            cache.clear();
            cache.shrink_to_fit();
        }
        let mut reveals = state.reveals.borrow_mut();
        let reveal_target = reveals.len().max(16);
        if reveals.capacity() > reveal_target * 2 {
            reveals.shrink_to(reveal_target);
        }
        if state.entries.is_empty() && state.pending_ensure_count.load(Ordering::Acquire) == 0 {
            *state.host_context.borrow_mut() = None;
        }
    }
    if is_empty(host) {
        return;
    }
    evict_hidden_tabs(host, MAX_LIVE_TABS / 2);
    let state = host.mcp_apps_mut();
    let target = state.entries.len().max(16);
    if state.entries.capacity() > target * 2 {
        state.entries.shrink_to(target);
    }
    let group_target = state.groups.len().max(16);
    if state.groups.capacity() > group_target * 2 {
        state.groups.shrink_to(group_target);
    }
}

pub fn on_ime(host: &mut dyn McpAppsHost, ime: &rune::Ime) -> bool {
    if host.ime_blocked_by_focus() {
        return false;
    }
    let Some(tid) = host.try_mcp_apps_untracked().and_then(|s| s.focused_tab) else {
        return false;
    };
    if !host
        .browser_host_untracked()
        .tab_ime_needs_dispatch(tid, ime)
    {
        return false;
    }
    host.browser_host_mut().embed_ime(tid, ime)
}

pub(super) fn retry_view(host: &mut dyn McpAppsHost, key: &ViewKey, tx: &mut Tx) {
    let spawn = {
        let state = host.mcp_apps_mut();
        let Some(entry) = state.entries.get_mut(key) else {
            return;
        };
        match step_view(&mut entry.phase, ViewEvent::Retried) {
            ViewEffect::Load { attempt } => Some((
                attempt,
                entry.call.server.clone(),
                entry.call.resource_uri.clone(),
            )),
            ViewEffect::None => None,
        }
    };
    if let Some((attempt, server_name, uri)) = spawn {
        spawn_resource_load(host, key.clone(), attempt, server_name, uri);
        bump_session_rev(host, &key.server, &key.session);
        bump_panel_rev(host);
        tx.instant();
    }
}
