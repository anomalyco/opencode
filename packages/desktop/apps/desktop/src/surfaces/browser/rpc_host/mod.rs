//! Desktop host adapter implementing [`BrowserSurfaceHost`], [`BrowserRpcHost`], and
//! [`Feature<App>`] for the embedded browser's `experimental.browser` v4 RPC driver.

mod parked;
mod tabs;

use std::collections::BTreeSet;

use browser_pane::{ContextKind, PreviewSpec};
use browser_policy::Refusal;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::browser_rpc::CONTROL_EVENT;
use opencode_kit::client::{EventReceiver, Incoming, Server};
use opencode_kit::model::{BrowserGrant, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::{Tracked, Tx};
use rustc_hash::FxHashSet;
use serde_json::Value;

use crate::panels::{SIDE, panel_key};
use crate::{App, Route};

use super::host::{
    AgentTabTarget, BrowserRpcHost, BrowserSurfaceHost, BusyCellsStamp, CellStamp,
    DeferredSubagentReadiness, RpcReconcileHostStamp, TabsSyncHostCells,
};
use super::preview::PreviewTarget;
use super::rpc::BrowserRpcState;
use super::{BrowserPane, PLUGIN};

pub static BROWSER_RPC: Slot<BrowserRpcState> = Slot::new();

#[derive(Default)]
struct Express {
    sub: Option<(String, EventReceiver)>,
}

static EXPRESS: Slot<Express> = Slot::new();

pub struct BrowserRpcFeature;

impl Feature<App> for BrowserRpcFeature {
    fn id(&self) -> &'static str {
        "browser-rpc"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        super::rpc::diag_log::configure(crate::dirs::logs);
        builder.register_slot(&BROWSER_RPC);
        builder.add_setup("browser_rpc.waker", |s, w| {
            s.kernel.slots.get_mut(&BROWSER_RPC).set_waker(w);
        });
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "browser_rpc.poll", |s, _, tx| {
                super::rpc::poll(s, tx)
            })
            .after("browser.poll");
    }
}

impl App {
    /// Crate-visible bridge for `surfaces::browser::preview` to read `BROWSER_RPC`'s recorded
    /// directory for `(key, sid)` without widening `BrowserRpcState::sessions` visibility.
    /// Callers running during `rpc` poll dispatch (while `sessions` is temporarily taken via
    /// `std::mem::take`) also forward `att.location.directory` via `fallback_dir`.
    pub(crate) fn browser_rpc_session_directory(
        &self,
        key: &ServerKey,
        sid: &str,
    ) -> Option<String> {
        super::rpc::browser_rpc_session_directory(self, key, sid)
    }

    /// Crate-visible bridge for `tick_cadence` to query `is_quiet_settled_poll` without widening
    /// `surfaces::browser::rpc::stamp`'s module visibility.
    #[inline]
    pub(crate) fn is_browser_rpc_quiet_settled(&self, browser_dormant: bool) -> bool {
        super::rpc::is_quiet_settled_poll(self, browser_dormant)
    }

    /// Lock-free non-tracked `BROWSER_RPC` epochs (`connected_bases_ver`, `outbound_results_ver`
    /// plus a pending-worker-message bit) read by `CadenceCleanCert` so off-thread completions
    /// invalidate cached quiet certificates in 0 ms without dropping messages.
    #[inline]
    pub(crate) fn browser_rpc_cert_epochs(&self) -> (u64, u64) {
        super::rpc::cert_epochs(self)
    }

    /// Earliest window-clock deadline (`f64`, or `f64::INFINITY` when zero timers are armed) for
    /// `BROWSER_RPC`, or `None` if an armed deadline is imminent (`<= 1 ms`).
    pub(crate) fn browser_rpc_next_due_clock(&self, now_clock: f64) -> Option<f64> {
        super::rpc::next_due_clock(self, now_clock)
    }
}

#[inline]
fn cell<T>(t: &Tracked<T>) -> CellStamp {
    (Tracked::id(t), Tracked::version(t))
}

impl BrowserSurfaceHost for App {
    crate::kernel::forward_app_methods! {
        fn live_server_cloned(&self) -> Option<Server>;
        fn session(&self, id: &str) -> Option<&SessionInfo>;
        fn session_untracked(&self, id: &str) -> Option<&SessionInfo>;
        fn session_busy(&self, id: &str) -> bool;
        fn subtree_busy(&self, id: &str) -> bool;
        fn family_busy(&self, id: &str) -> bool;
        fn browser_rpc_enabled(&self) -> bool;
        fn use_mock_browser(&self) -> bool;
        fn browser_preview_supported(&self) -> bool;
        fn browser_tab_owner(&self, tab_id: u64) -> Option<(&ServerKey, &str)>;
        fn browser_panel_shows(&self, server: &ServerKey, sid: &str) -> bool;
        fn browser_server_for_session(&self, sid: Option<&str>) -> ServerKey;
        fn session_server_is_local_for(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> bool;
        fn browser_context_for_session_for(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> ContextKind;
        fn browser_file_roots_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>) -> Vec<String>;
        fn active_browser_tab_for_session_on(&self, server: &ServerKey, sid: &str) -> Option<u64>;
        fn normalize_browser_url_for_session_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>, raw: &str, agent: bool) -> Result<String, String>;
        fn resolve_preview_target_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>, url: &str, agent: bool) -> PreviewTarget;
        fn resolve_workspace_file_target_with_suffix(&self, owner: Option<&ServerKey>, sid: &str, fallback_dir: Option<&str>, rel_path: &str, suffix: &str, agent: bool) -> PreviewTarget;
        fn broad_workspace_refusal_for_path(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>, target: &str) -> Option<Refusal>;
        fn mark_browser_tab_unseen(&mut self, tab_id: u64);
        fn navigate_browser_tab(&mut self, tab_id: u64, url: &str);
        fn navigate_browser_tab_with_agent(&mut self, tab_id: u64, url: &str, agent: bool);
        fn reopen_resolved_preview_tab_for(&mut self, tab_id: u64, owner: Option<&ServerKey>, sid: Option<&str>, display_url: &str, spec: PreviewSpec);
        fn wake_browser_tab(&mut self, tab_id: u64, focused: bool) -> bool;
        fn close_browser_tab_for_session_on(&mut self, server: &ServerKey, sid: &str, tab_id: u64, tx: &mut Tx);
    }

    fn browser(&self) -> &BrowserPane {
        &self.workspace_panes.browser
    }

    fn browser_untracked(&self) -> &BrowserPane {
        Tracked::untracked(&self.workspace_panes.browser).as_ref()
    }

    fn browser_mut(&mut self) -> &mut BrowserPane {
        &mut self.workspace_panes.browser
    }

    fn browser_cell(&self) -> CellStamp {
        cell(&self.workspace_panes.browser)
    }

    fn effective_browser_cell(&self) -> CellStamp {
        super::poll_fast::effective_browser_cell(self)
    }

    fn absorb_cdp_only_bump(&self, pre_ver: u64, post_ver: u64) {
        super::poll_fast::absorb_cdp_only_bump(self, pre_ver, post_ver);
    }

    fn active_server(&self) -> &ServerKey {
        crate::servers::runtime::active(self)
    }

    fn routed_session(&self) -> Option<(&ServerKey, &str)> {
        match &*self.route {
            Route::Session { server, id } => Some((server, id.as_str())),
            _ => None,
        }
    }

    fn routed_session_untracked(&self) -> Option<(&ServerKey, &str)> {
        match Tracked::untracked(&self.route) {
            Route::Session { server, id } => Some((server, id.as_str())),
            _ => None,
        }
    }

    fn is_draft_route_untracked(&self) -> bool {
        matches!(Tracked::untracked(&self.route), Route::Draft(_))
    }

    fn is_embed_tab(&self, tab_id: u64) -> bool {
        crate::plugin_host::native::embeds::is_embed_tab(self, tab_id)
    }

    fn has_embed_pending_cdp(&self) -> bool {
        !self
            .kernel
            .slots
            .untracked(&crate::plugin_host::native::embeds::EMBEDS)
            .pending_cdp
            .is_empty()
    }

    fn panes_shown(&self) -> (bool, bool) {
        crate::panels::panes_shown(self)
    }

    fn note_panel_moved(&self) {
        crate::panels::state::flight::note_moved(self);
    }

    fn side_version(&self) -> u64 {
        self.kernel.slots.version(&SIDE)
    }

    fn side_structural_version(&self) -> u64 {
        crate::panels::structural_version(self).1
    }

    fn is_browser_tab_selected_in_open_pane(&self, browser: &BrowserPane, tab_id: u64) -> bool {
        super::residency::is_selected_in_open_pane(self, browser, tab_id)
    }

    fn is_browser_side_tab_visible(&self, tab_id: u64) -> bool {
        self.side_tab_visible(&panel_key(PLUGIN, &tab_id.to_string()))
    }

    fn open_side_tab_for_browser_tab(&mut self, server: &ServerKey, sid: &str, tab_id: u64) {
        let key = panel_key(PLUGIN, &tab_id.to_string());
        self.open_side_tab_for_owner_keeping_keyboard(server, sid, &key);
    }
}

impl BrowserRpcHost for App {
    crate::kernel::forward_app_methods! {
        fn pinned_local_root(&self, raw_dir: &str) -> Option<String>;
    }

    fn rpc_untracked(&self) -> &BrowserRpcState {
        self.kernel.slots.untracked(&BROWSER_RPC)
    }

    fn try_rpc_untracked(&self) -> Option<&BrowserRpcState> {
        self.kernel.slots.try_untracked(&BROWSER_RPC)
    }

    fn rpc_mut(&mut self) -> &mut BrowserRpcState {
        self.kernel.slots.get_mut(&BROWSER_RPC)
    }

    fn rpc_cell(&self) -> CellStamp {
        (self.kernel.slots.cell_id(&BROWSER_RPC), self.kernel.slots.version(&BROWSER_RPC))
    }

    fn browser_untracked_and_rpc_mut(&mut self) -> (&BrowserPane, &mut BrowserRpcState) {
        (
            Tracked::untracked(&self.workspace_panes.browser).as_ref(),
            self.kernel.slots.get_mut(&BROWSER_RPC),
        )
    }

    fn clear_express_subscription(&mut self) {
        if self.kernel.slots.try_untracked(&EXPRESS).is_some_and(|st| st.sub.is_some()) {
            self.kernel.slots.get_mut(&EXPRESS).sub = None;
        }
    }

    fn poll_express_frames(&mut self) -> Option<Vec<Value>> {
        let current = crate::windows::peer::base(self).map(str::to_owned);
        let st = self.kernel.slots.get_or_default(&EXPRESS);
        if st.sub.as_ref().map(|(base, _)| base) != current.as_ref() {
            st.sub = None;
        }
        let Some((_, rx)) = &st.sub else {
            let sub = self
                .workspace_panes
                .browser
                .host
                .message_waker()
                .and_then(|wake| crate::windows::peer::subscribe_to(self, CONTROL_EVENT, wake));
            self.kernel.slots.get_or_default(&EXPRESS).sub = sub;
            return None;
        };
        Some(
            rx.try_iter()
                .filter_map(|m| match m {
                    Incoming::Event { data, .. }
                        if matches!(data["type"].as_str(), Some("command" | "cancel")) =>
                    {
                        Some(data)
                    }
                    _ => None,
                })
                .collect(),
        )
    }

    fn live_server_for_key(&self, key: &ServerKey) -> Option<Server> {
        crate::servers::runtime::live_server_for_key(self, key)
    }

    fn server_launch_unlisted(&self, key: &ServerKey) -> bool {
        matches!(
            Tracked::untracked(&self.launch).phase(key.as_str()),
            Some(crate::launch::Phase::Unlisted)
        )
    }

    fn other_server_uses_base(&self, except: &ServerKey, base: &str) -> bool {
        crate::servers::runtime::other_server_uses_base(self, except, base)
    }

    fn parked_server_count(&self) -> usize {
        crate::servers::runtime::parked_count(self)
    }

    fn has_parked_active_work(&self) -> bool {
        self.checkout.has_parked_active_work()
    }

    fn parked_browser_rpc_stamp(&self) -> u64 {
        self.checkout.parked_browser_rpc_stamp()
    }

    fn active_sync_synced(&self) -> bool {
        Tracked::untracked(&self.stops).active_sync.synced()
    }

    fn has_queued_start(&self, sid: &str) -> bool {
        self.queue.starts.has(sid)
    }

    fn has_queued_start_untracked(&self, sid: &str) -> bool {
        Tracked::untracked(&self.queue.starts).has(sid)
    }

    fn active_has_no_in_flight_work(&self) -> bool {
        parked::active_has_no_in_flight_work(self)
    }

    fn active_work_queues_empty(&self) -> bool {
        parked::active_work_queues_empty(self)
    }

    fn has_any_held_browser_grant_active_untracked(&self) -> bool {
        Tracked::untracked(&self.sessions)
            .iter()
            .any(|info| info.browser == BrowserGrant::Held)
    }

    fn is_side_effects_armed(&self, server: &ServerKey, sid: &str) -> bool {
        crate::session::meta::open::is_side_effects_armed(self, server, sid)
    }

    fn is_route_side_effects_armed(&self) -> bool {
        crate::session::meta::open::is_route_side_effects_armed(self)
    }

    fn is_child_session_on(&self, server: &ServerKey, sid: &str) -> bool {
        parked::is_child_session_on(self, server, sid)
    }

    fn session_active_or_unsynced_on(
        &self,
        server: &ServerKey,
        sid: &str,
        parked_sse_ready: bool,
    ) -> bool {
        parked::session_active_or_unsynced_on(self, server, sid, parked_sse_ready)
    }

    fn parked_session_known(&self, server: &ServerKey, sid: &str) -> bool {
        parked::parked_session_known(self, server, sid)
    }

    fn parked_server_synced(&self, server: &ServerKey) -> bool {
        parked::parked_server_synced(self, server)
    }

    fn subagent_chain_here(&self, start_sid: &str) -> Vec<String> {
        parked::subagent_chain_here(self, start_sid)
    }

    fn session_self_active_here(&self, sid: &str) -> bool {
        parked::session_self_active_here(self, sid)
    }

    fn subtree_active_here(&self, sid: &str) -> bool {
        parked::subtree_active_here(self, sid)
    }

    fn parked_subagent_deferred_readiness(
        &self,
        server: &ServerKey,
        sid: &str,
    ) -> DeferredSubagentReadiness {
        parked::parked_subagent_deferred_readiness(self, server, sid)
    }

    fn session_directory_on(&self, server: &ServerKey, sid: &str) -> Option<String> {
        parked::session_directory_on(self, server, sid)
    }

    fn session_running_on(&self, server: &ServerKey, sid: &str) -> bool {
        parked::session_running_on(self, server, sid)
    }

    fn session_browser_grant_on(&self, server: &ServerKey, sid: &str) -> Option<BrowserGrant> {
        parked::session_browser_grant_on(self, server, sid)
    }

    fn session_root_on(&self, server: &ServerKey, sid: &str) -> String {
        parked::session_root_on(self, server, sid)
    }

    fn parked_session_busy(&self, server: &ServerKey, sid: &str) -> bool {
        parked::parked_session_busy(self, server, sid)
    }

    fn session_or_subtree_busy_on(&self, server: &ServerKey, sid: &str) -> bool {
        parked::session_or_subtree_busy_on(self, server, sid)
    }

    fn parked_busy_ancestors(
        &self,
        server: &ServerKey,
        starting_sids: &[&str],
    ) -> FxHashSet<String> {
        parked::parked_busy_ancestors(self, server, starting_sids)
    }

    fn has_open_non_draft_tab(&self, server: &ServerKey, sid: &str) -> bool {
        self.tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == sid)
    }

    fn open_non_draft_tabs_untracked(&self) -> Vec<(&ServerKey, &str, &str)> {
        Tracked::untracked(&self.tabs)
            .iter()
            .filter(|t| !t.is_draft())
            .map(|t| (&t.server, t.id.as_str(), t.directory.as_str()))
            .collect()
    }

    fn other_windows_shown_on(&self, server: &ServerKey) -> Vec<String> {
        crate::windows::other_windows_shown(&self.window.id, server)
    }

    fn clear_held_browser_grants_on_active(&mut self, session_ids: &[&str]) {
        parked::clear_held_browser_grants_on_active(self, session_ids);
    }

    fn rpc_reconcile_host_stamp(&self) -> RpcReconcileHostStamp {
        RpcReconcileHostStamp {
            source: cell(&self.source),
            checkout: cell(self.checkout.tracked()),
            starts: cell(&self.queue.starts),
            tabs: cell(&self.tabs),
            route: cell(&self.route),
            sessions: crate::session_cost::sessions_structural_version(self),
            running: cell(&self.running),
            inboxes: cell(&self.inboxes),
            pending: cell(&self.pending),
            requests: cell(&self.requests),
            launch: cell(&self.launch),
            rune_mcp_ver: self.kernel.slots.version(&crate::rune_mcp::RUNE_MCP),
            default_dir_ver: Tracked::version(&self.default_dir),
            server_runtime_ver: crate::servers::runtime::version(),
            parked_stamp: self.checkout.parked_browser_rpc_stamp(),
            pending_side_effects_ver: self
                .kernel
                .slots
                .version(&crate::session::meta::open::PENDING_SIDE_EFFECTS),
            active_synced: Tracked::untracked(&self.stops).active_sync.synced(),
        }
    }

    fn tabs_sync_host_cells(&self) -> TabsSyncHostCells {
        TabsSyncHostCells {
            checkout: cell(self.checkout.tracked()),
            tabs: cell(&self.tabs),
            sessions: crate::session_cost::sessions_structural_version(self),
            launch: cell(&self.launch),
        }
    }

    fn busy_cells_stamp(&self) -> BusyCellsStamp {
        BusyCellsStamp {
            checkout: cell(self.checkout.tracked()),
            source: cell(&self.source),
            stops: cell(&self.stops),
            running: cell(&self.running),
            inboxes: cell(&self.inboxes),
            starts: cell(&self.queue.starts),
            unsent: cell(&self.unsent),
        }
    }

    fn transcripts_cell(&self) -> CellStamp {
        cell(&self.transcripts)
    }

    fn edited_transcript_sessions(&self, cell: u64, from: u64, to: u64) -> Option<Vec<&str>> {
        self.transcript_edits.edited_sessions(cell, from, to)
    }

    fn probe_server_directory(&self) -> String {
        let draft = matches!(*self.route, Route::Draft(_))
            .then(|| self.draft_dir())
            .filter(|d| !d.is_empty());
        crate::start_location::server_directory(self)
            .filter(|d| !d.is_empty())
            .or(draft)
            .unwrap_or(&self.default_dir)
            .to_owned()
    }

    fn sync_rune_mcp_attached_sessions(&self, updates: Vec<(Server, BTreeSet<String>)>) {
        let window_id = self.kernel.slots.untracked(&crate::rune_mcp::RUNE_MCP).window_id();
        for (srv, sessions) in updates {
            crate::rune_mcp::set_browser_rpc_attached_sessions(window_id, &srv, sessions);
        }
    }

    fn open_non_html_preview_in_files(&mut self, sid: &str, path: &str, tx: &mut Tx) {
        tabs::open_non_html_preview_in_files(self, sid, path, tx);
    }

    fn open_agent_tab(
        &mut self,
        server: &ServerKey,
        sid: &str,
        target: AgentTabTarget,
        focus: bool,
        background: bool,
        keep_keyboard: bool,
    ) -> Option<u64> {
        tabs::open_agent_tab(self, server, sid, target, focus, background, keep_keyboard)
    }

    fn close_silent_strip_tab(
        &mut self,
        server: &ServerKey,
        sid: &str,
        tab_id: u64,
        tx: Option<&mut Tx>,
    ) {
        tabs::close_silent_strip_tab(self, server, sid, tab_id, tx);
    }

    fn window_title(&self) -> &'static str {
        crate::launch::window_title()
    }
}
