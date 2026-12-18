//! Experimental MCP Apps (`io.modelcontextprotocol/ui`) desktop host.
//!
//! Renders interactive views attached to completed MCP tool calls (and completed Code Mode
//! `execute` inner calls) inside isolated `ContextKind::Private` `browser-pane` tabs backed by a
//! static loopback wrapper page (`server`) with an opaque-origin sandboxed `srcdoc` iframe and a
//! JSON-RPC 2.0 bridge (`protocol`, `bridge`). Views can move to a native transient `"mcp-app"`
//! side-panel tab (`panel`) while staying live. On `wasm32`, `web` exposes zero-sized no-op stubs.

#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::*;

#[cfg(not(target_arch = "wasm32"))]
mod bridge;
#[cfg(not(target_arch = "wasm32"))]
mod lifecycle;
#[cfg(not(target_arch = "wasm32"))]
mod machine;
#[cfg(not(target_arch = "wasm32"))]
mod panel;
#[cfg(not(target_arch = "wasm32"))]
mod poll;
#[cfg(not(target_arch = "wasm32"))]
mod protocol;
#[cfg(not(target_arch = "wasm32"))]
mod server;
#[cfg(not(target_arch = "wasm32"))]
mod view;

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};

    use opencode_kernel::{Feature, KernelBuilder, Slot};
    use opencode_kit::model::ToolStatus;
    use opencode_kit::servers::ServerKey;
    use rune::time::Instant;
    use rune::{El, Tx, Waker};
    use rustc_hash::{FxHashMap, FxHashSet};
    use serde_json::Value;

    use super::lifecycle::{
        CachedHostContext, HostContext, can_open_tab, current_host_context, evict_hidden_tabs,
        is_drifted_url, is_entry_wanted, remove_keys, spawn_resource_load, teardown_entry,
    };
    use super::machine::{Placement, ReadyView, TabEvent, TabPhase, ViewEffect, ViewEvent, ViewPhase, step_tab, step_view};
    use super::panel;
    use super::protocol::{ExtractedView, McpAppCall, extract_views};
    use super::server::McpAppHttpServer;
    use super::view;
    use crate::App;
    use crate::palette::Pal;

    pub use super::panel::{
        PLUGIN, panel_closed, panel_list, panel_registration, panel_render,
        panel_tab_on_active_server, panel_version,
    };
    pub use super::poll::poll;

    pub(super) const MAX_ENTRIES: usize = 64;
    pub(super) const MAX_LIVE_TABS: usize = 16;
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

    pub(super) struct McpAppEntry {
        pub(super) call: Rc<McpAppCall>,
        pub(super) input: Rc<Value>,
        pub(super) phase: ViewPhase,
        pub(super) placement: Placement,
        pub(super) last_used: Instant,
        pub(super) mount_gen: u64,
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
        pub(super) token_to_key: FxHashMap<String, ViewKey>,
        session_revs: FxHashMap<(ServerKey, String), u64>,
        pub(super) panel_rev: u64,
        pub(super) opened_side_sessions: FxHashSet<(ServerKey, String)>,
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
                token_to_key: FxHashMap::default(),
                session_revs: FxHashMap::default(),
                panel_rev: 0,
                opened_side_sessions: FxHashSet::default(),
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
        pub(super) fn set_waker(&mut self, waker: Waker) {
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

        pub(super) fn cached_views(
            &self,
            call: &session_view::tools::Call<'_>,
        ) -> Rc<[ExtractedView]> {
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
            if let Some(old) = cache.iter().rposition(|entry| {
                entry.call_id.as_ref() == call.id && entry.is_execute == is_execute
            }) {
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
        pub(crate) fn estimated_bytes(&self) -> usize {
            use std::mem::size_of;
            let mut total = self.entries.capacity() * (size_of::<(ViewKey, McpAppEntry)>() + 1)
                + self.tab_to_key.capacity() * (size_of::<(u64, ViewKey)>() + 1)
                + self.token_to_key.capacity() * (size_of::<(String, ViewKey)>() + 1)
                + self.session_revs.capacity() * (size_of::<((ServerKey, String), u64)>() + 1)
                + McpAppHttpServer::estimated_bytes_if_started();
            if let Ok(ctx) = self.host_context.try_borrow()
                && let Some(cached) = ctx.as_ref()
            {
                total = total.saturating_add(cached.estimated_bytes());
            }
            let mut seen_rc: FxHashSet<usize> = FxHashSet::default();
            let mut account_payload =
                |total: &mut usize, call: &Rc<McpAppCall>, input: &Rc<Value>| {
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

    pub static MCP_APPS: Slot<McpApps> = Slot::new();

    /// Kernel feature registration for MCP Apps.
    pub struct McpAppsFeature;

    impl Feature<App> for McpAppsFeature {
        fn id(&self) -> &'static str {
            "feature.mcp_apps"
        }

        fn register(&self, builder: &mut KernelBuilder<App>) {
            builder.register_slot(&MCP_APPS);
            builder.add_setup("mcp_apps.waker", |s, w| {
                s.kernel.slots.get_mut(&MCP_APPS).set_waker(w);
            });
            builder
                .schedule(crate::tick::stage::REACT_PANELS, "mcp_apps.poll", |s, _, tx| {
                    poll(s, tx)
                })
                .after("files.poll");
        }
    }

    pub(super) fn bump_session_rev(app: &mut App, server: &ServerKey, session: &str) {
        let state = app.kernel.slots.get_mut(&MCP_APPS);
        let key = (server.clone(), session.to_owned());
        let rev = state.session_revs.entry(key).or_insert(0);
        *rev = rev.wrapping_add(1).max(1);
    }

    pub(super) fn bump_panel_rev(app: &mut App) {
        let state = app.kernel.slots.get_mut(&MCP_APPS);
        state.panel_rev = state.panel_rev.wrapping_add(1).max(1);
    }

    /// Narrow per-session revision stamp mixed into timeline rows carrying MCP Apps (`0` when a
    /// session has no tracked MCP App entries).
    pub fn stamp(app: &App, session: &str) -> u64 {
        let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) else {
            return 0;
        };
        let active = crate::servers::runtime::active(app);
        let rev = state
            .session_revs
            .iter()
            .find(|((srv, sid), _)| *srv == *active && sid == session)
            .map_or(0, |(_, &r)| r);
        let pending = state.pending_ensure_count.load(Ordering::Acquire);
        if rev == 0 && pending == 0 {
            return 0;
        }
        let status_seq = rune::Tracked::untracked(&app.workspace_panes.browser)
            .host
            .status_seq();
        let mut h = DefaultHasher::new();
        (rev, pending, status_seq).hash(&mut h);
        h.finish().max(1)
    }

    pub fn render(
        app: &App,
        p: &Pal,
        session: &str,
        call: &session_view::tools::Call<'_>,
    ) -> Option<El> {
        view::render_inline(app, p, session, call)
    }

    pub fn height(app: &App, session: &str, call: &session_view::tools::Call<'_>) -> f32 {
        view::estimate_height(app, session, call)
    }

    pub fn is_empty(app: &App) -> bool {
        app.kernel.slots.try_untracked(&MCP_APPS).is_none_or(|s| {
            s.entries.is_empty() && s.pending_ensure_count.load(Ordering::Acquire) == 0
        })
    }

    /// Exact untracked input stamp gating the per-entry scan in [`pending_work`] once every entry
    /// is `ViewPhase::Ready` with a live attached, idle, error-free, undrifted tab (no pending
    /// prompt) and matching host context.
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct McpAppsQuietStamp {
        mcp_apps: (u64, u64),
        browser: (u64, u64),
        status_seq: u64,
        checkout: (u64, u64),
        source: (u64, u64),
        flags: (u64, u64),
        sessions_lineage: (u64, u64),
        tabs: (u64, u64),
        theme: usize,
        theme_gen: u64,
        locale: usize,
        appearance_bits: u8,
    }

    fn quiet_stamp(app: &App, status_seq: u64) -> McpAppsQuietStamp {
        use rune::Tracked;
        let slots = &app.kernel.slots;
        let appearance_bits = u8::from(Tracked::untracked(&app.plugins).dark.get())
            | (u8::from(rune::theme::blends_srgb()) << 1)
            | (u8::from(crate::themes::raised_contrast()) << 2)
            | (u8::from(opencode_ui::readability::active()) << 3);
        McpAppsQuietStamp {
            mcp_apps: (slots.cell_id(&MCP_APPS), slots.version(&MCP_APPS)),
            browser: (
                Tracked::id(&app.workspace_panes.browser),
                Tracked::version(&app.workspace_panes.browser),
            ),
            status_seq,
            checkout: (Tracked::id(app.checkout.tracked()), app.checkout.version()),
            source: (Tracked::id(&app.source), Tracked::version(&app.source)),
            flags: slots
                .try_tracked(&crate::session::meta::flags::FLAGS)
                .map_or((0, 0), |t| (Tracked::id(t), Tracked::version(t))),
            sessions_lineage: crate::session_cost::sessions_lineage_version(app),
            tabs: (Tracked::id(&app.tabs), Tracked::version(&app.tabs)),
            theme: crate::themes::active(),
            theme_gen: crate::themes::generation(),
            locale: opencode_i18n::I18N.locale_untracked(),
            appearance_bits,
        }
    }

    pub(super) enum PendingWork {
        Idle,
        Immediate,
        WithContext(HostContext),
    }

    pub(super) fn pending_work(app: &App) -> PendingWork {
        let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) else {
            return PendingWork::Idle;
        };
        if state.pending_ensure_count.load(Ordering::Acquire) > 0
            || state.load_ready.load(Ordering::Acquire) > 0
            || McpAppHttpServer::has_inbound()
        {
            state.quiet_stamp.set(None);
            return PendingWork::Immediate;
        }
        if state.entries.is_empty() {
            state.quiet_stamp.set(None);
            return PendingWork::Idle;
        }
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        let status_seq = host.status_seq();
        if state.last_status_seq != status_seq {
            state.quiet_stamp.set(None);
            return PendingWork::Immediate;
        }
        let stamp = quiet_stamp(app, status_seq);
        if state.quiet_stamp.get() == Some(stamp) {
            return PendingWork::Idle;
        }
        let active = crate::servers::runtime::active(app);
        let ctx = current_host_context(app);
        let mut can_open: Option<bool> = None;
        let mut cacheable = true;
        let has_work = state.entries.iter().any(|(key, entry)| {
            if key.server == *active && crate::session::meta::flags::mcp_apps_disabled(app, &key.session) {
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
                    *can_open.get_or_insert_with(|| can_open_tab(app))
                        && is_entry_wanted(app, state, key, entry)
                }
                TabPhase::Attached {
                    tab_id,
                    last_loading,
                    last_load_error,
                } => match host.tab(*tab_id) {
                    Some(tab) => {
                        if tab.load_error.is_some() {
                            cacheable = false;
                        }
                        tab.loading
                            || *last_loading
                            || tab.load_error != *last_load_error
                            || tab.prompts.waiting_on_user()
                            || is_drifted_url(&tab.url, &ready.url)
                    }
                    None => {
                        cacheable = false;
                        *can_open.get_or_insert_with(|| can_open_tab(app))
                            && is_entry_wanted(app, state, key, entry)
                    }
                },
            }
        });
        if has_work {
            state.quiet_stamp.set(None);
            PendingWork::WithContext(ctx)
        } else {
            let settled = cacheable
                && crate::themes::generation() == stamp.theme_gen
                && crate::themes::active() == stamp.theme;
            state.quiet_stamp.set(settled.then_some(stamp));
            PendingWork::Idle
        }
    }

    pub fn has_pending_work(app: &App) -> bool {
        !matches!(pending_work(app), PendingWork::Idle)
    }

    pub fn is_mcp_app_tab(app: &App, tab_id: u64) -> bool {
        app.kernel
            .slots
            .try_untracked(&MCP_APPS)
            .is_some_and(|s| s.tab_to_key.contains_key(&tab_id))
    }

    pub fn active_visible_tab_ids(app: &App) -> Vec<u64> {
        let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) else {
            return Vec::new();
        };
        if state.entries.is_empty() {
            return Vec::new();
        }
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        let parent_visible = !app.window.hidden
            && !rune::Tracked::untracked(&app.workspace_panes.browser)
                .visibility
                .window
                .is_hidden()
            && !app.settings_open();
        let active_srv = crate::servers::runtime::active(app);
        let active_sid = app.active_session_id();
        let mounted = state.mounted_inline.borrow();
        let mut out = Vec::new();
        for (key, entry) in &state.entries {
            let Some(ready) = entry.ready() else { continue };
            let Some(tid) = ready.tab.tab_id() else { continue };
            let Some(tab) = host.tab(tid) else { continue };
            let same_server = key.server == *active_srv;
            let keep_loading = same_server && (tab.loading || !ready.initialized);
            let shown = parent_visible
                && same_server
                && match entry.placement {
                    Placement::Inline => {
                        active_sid == Some(key.session.as_str()) && mounted.contains_key(key)
                    }
                    Placement::SidePanel => {
                        let pkey = panel::panel_key(&key.tab_id);
                        app.panel_session_id() == Some(app.panel_root(&key.session))
                            && opencode_feature_panels::side_tab_visible(app, &pkey)
                    }
                };
            if (shown || keep_loading) && !out.contains(&tid) {
                out.push(tid);
            }
        }
        out
    }

    pub fn on_engine_tab_closed(app: &mut App, tab_id: u64) -> bool {
        let Some(key) = app.kernel.slots.get_mut(&MCP_APPS).tab_to_key.remove(&tab_id) else {
            return false;
        };
        let mut had_panel = false;
        {
            let state = app.kernel.slots.get_mut(&MCP_APPS);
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
        bump_session_rev(app, &key.server, &key.session);
        if had_panel {
            bump_panel_rev(app);
        }
        true
    }

    pub fn close_all(app: &mut App) {
        if let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) {
            state.extracted_cache.borrow_mut().clear();
            *state.host_context.borrow_mut() = None;
        }
        if is_empty(app) {
            return;
        }
        let entries = {
            let state = app.kernel.slots.get_mut(&MCP_APPS);
            state.tab_to_key.clear();
            state.token_to_key.clear();
            state.session_revs.clear();
            state.opened_side_sessions.clear();
            state.mounted_inline.borrow_mut().clear();
            state.pending_ensure.borrow_mut().clear();
            state.pending_ensure_count.store(0, Ordering::Release);
            state.focused_tab = None;
            state.panel_rev = state.panel_rev.wrapping_add(1).max(1);
            std::mem::take(&mut state.entries)
        };
        for entry in entries.into_values() {
            teardown_entry(app, entry);
        }
    }

    pub fn forget_session_on(app: &mut App, server: &ServerKey, sid: &str) {
        if let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) {
            state.extracted_cache.borrow_mut().clear();
        }
        if is_empty(app) {
            return;
        }
        let keys: Vec<ViewKey> = app
            .kernel
            .slots
            .untracked(&MCP_APPS)
            .entries
            .keys()
            .filter(|k| k.server == *server && k.session == sid)
            .cloned()
            .collect();
        if !keys.is_empty() {
            remove_keys(app, &keys, None);
        }
    }

    pub fn on_flag_disabled(app: &mut App, server: &ServerKey, tx: &mut Tx) {
        if let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) {
            state.extracted_cache.borrow_mut().clear();
        }
        if is_empty(app) {
            return;
        }
        let keys: Vec<ViewKey> = app
            .kernel
            .slots
            .untracked(&MCP_APPS)
            .entries
            .keys()
            .filter(|k| k.server == *server)
            .cloned()
            .collect();
        if !keys.is_empty() {
            remove_keys(app, &keys, Some(tx));
        }
    }

    pub fn on_rest(app: &mut App) {
        if let Some(state) = app.kernel.slots.try_untracked(&MCP_APPS) {
            let mut cache = state.extracted_cache.borrow_mut();
            if cache.capacity() > 0 {
                cache.clear();
                cache.shrink_to_fit();
            }
            if state.entries.is_empty() && state.pending_ensure_count.load(Ordering::Acquire) == 0
            {
                *state.host_context.borrow_mut() = None;
            }
        }
        if is_empty(app) {
            return;
        }
        evict_hidden_tabs(app, MAX_LIVE_TABS / 2);
        let state = app.kernel.slots.get_mut(&MCP_APPS);
        let target = state.entries.len().max(16);
        if state.entries.capacity() > target * 2 {
            state.entries.shrink_to(target);
        }
    }

    pub fn on_ime(app: &mut App, ime: &rune::Ime) -> bool {
        if app.composer.focused || crate::plugin_host::field_focused(app) {
            return false;
        }
        let Some(tid) = app
            .kernel
            .slots
            .try_untracked(&MCP_APPS)
            .and_then(|s| s.focused_tab)
        else {
            return false;
        };
        if !rune::Tracked::untracked(&app.workspace_panes.browser)
            .host
            .tab_ime_needs_dispatch(tid, ime)
        {
            return false;
        }
        app.workspace_panes.browser.host.embed_ime(tid, ime)
    }

    pub(super) fn retry_view(app: &mut App, key: &ViewKey, tx: &mut Tx) {
        let spawn = {
            let state = app.kernel.slots.get_mut(&MCP_APPS);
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
            spawn_resource_load(app, key.clone(), attempt, server_name, uri);
            bump_session_rev(app, &key.server, &key.session);
            bump_panel_rev(app);
            tx.instant();
        }
    }

}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    MCP_APPS, McpApps, McpAppsFeature, PLUGIN, ViewKey, active_visible_tab_ids, close_all,
    forget_session_on, has_pending_work, height, is_empty, is_mcp_app_tab, on_engine_tab_closed,
    on_flag_disabled, on_ime, on_rest, panel_closed, panel_list, panel_registration, panel_render,
    panel_tab_on_active_server, panel_version, render, stamp,
};
#[cfg(not(target_arch = "wasm32"))]
use native::{
    LoadReply, MAX_ENTRIES, MAX_LIVE_TABS, McpAppEntry, PendingEnsure, PendingWork,
    bump_panel_rev, bump_session_rev, pending_work, retry_view,
};
#[cfg(not(target_arch = "wasm32"))]
use lifecycle::{
    can_open_tab, current_host_context, evict_excess_entries, evict_hidden_tabs, is_drifted_url,
    is_entry_wanted, open_tab, register_document, remove_keys, session_dir, spawn_resource_load,
};
