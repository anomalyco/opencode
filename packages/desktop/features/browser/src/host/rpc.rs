//! Object-safe host boundary for the `experimental.browser` v4 RPC driver (`surfaces/browser/rpc`).

use std::collections::BTreeSet;

use browser_pane::PreviewSpec;
use opencode_kit::client::Server;
use opencode_kit::model::BrowserGrant;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rustc_hash::FxHashSet;
use serde_json::Value;

use super::super::rpc::BrowserRpcState;
use super::{
    BrowserPane, BrowserSurfaceHost, BusyCellsStamp, CellStamp, RpcReconcileHostStamp,
    TabsSyncHostCells,
};

/// Payload opened by [`BrowserRpcHost::open_agent_tab`].
pub enum AgentTabTarget {
    Web(String),
    Preview { display_url: String, spec: PreviewSpec },
}

/// Readiness of a deferred sub-agent browser-tab cleanup marker on a parked server.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeferredSubagentReadiness {
    /// Authoritatively confirmed idle sub-agent: run cleanup now.
    Ready,
    /// Server is transiently unsynchronized/unavailable or a descendant is still active: keep marker.
    Wait,
    /// Authoritatively superseded (not a sub-agent, running again, or zero tabs left): drop marker.
    Drop,
}

/// Object-safe host boundary for `surfaces/browser/rpc/**`.
pub trait BrowserRpcHost: BrowserSurfaceHost {
    // --- RPC state slot access ---

    fn rpc_untracked(&self) -> &BrowserRpcState;
    fn try_rpc_untracked(&self) -> Option<&BrowserRpcState>;
    fn rpc_mut(&mut self) -> &mut BrowserRpcState;
    fn rpc_cell(&self) -> CellStamp;
    fn browser_untracked_and_rpc_mut(&mut self) -> (&BrowserPane, &mut BrowserRpcState);

    // --- Express control-event subscription ---

    fn clear_express_subscription(&mut self);
    fn poll_express_frames(&mut self) -> Option<Vec<Value>>;

    // --- Multi-server active + parked runtime queries ---

    fn live_server_for_key(&self, key: &ServerKey) -> Option<Server>;
    fn server_launch_unlisted(&self, key: &ServerKey) -> bool;
    fn other_server_uses_base(&self, except: &ServerKey, base: &str) -> bool;
    fn parked_server_count(&self) -> usize;
    fn has_parked_active_work(&self) -> bool;
    fn parked_browser_rpc_stamp(&self) -> u64;
    fn active_sync_synced(&self) -> bool;
    fn has_queued_start(&self, sid: &str) -> bool;
    fn has_queued_start_untracked(&self, sid: &str) -> bool;
    fn active_has_no_in_flight_work(&self) -> bool;
    fn active_work_queues_empty(&self) -> bool;
    fn has_any_held_browser_grant_active_untracked(&self) -> bool;
    fn is_side_effects_armed(&self, server: &ServerKey, sid: &str) -> bool;
    fn is_route_side_effects_armed(&self) -> bool;
    fn is_child_session_on(&self, server: &ServerKey, sid: &str) -> bool;
    fn session_active_or_unsynced_on(
        &self,
        server: &ServerKey,
        sid: &str,
        parked_sse_ready: bool,
    ) -> bool;
    fn parked_session_known(&self, server: &ServerKey, sid: &str) -> bool;
    fn parked_server_synced(&self, server: &ServerKey) -> bool;
    fn subagent_chain_here(&self, start_sid: &str) -> Vec<String>;
    fn session_self_active_here(&self, sid: &str) -> bool;
    fn subtree_active_here(&self, sid: &str) -> bool;
    fn parked_subagent_deferred_readiness(
        &self,
        server: &ServerKey,
        sid: &str,
    ) -> DeferredSubagentReadiness;
    fn session_directory_on(&self, server: &ServerKey, sid: &str) -> Option<String>;
    fn session_running_on(&self, server: &ServerKey, sid: &str) -> bool;
    fn session_browser_grant_on(&self, server: &ServerKey, sid: &str) -> Option<BrowserGrant>;
    fn session_root_on(&self, server: &ServerKey, sid: &str) -> String;
    fn parked_session_busy(&self, server: &ServerKey, sid: &str) -> bool;
    fn session_or_subtree_busy_on(&self, server: &ServerKey, sid: &str) -> bool;
    fn parked_busy_ancestors(
        &self,
        server: &ServerKey,
        starting_sids: &[&str],
    ) -> FxHashSet<String>;

    // --- Open tabs, windows, stamps & transcripts ---

    fn has_open_non_draft_tab(&self, server: &ServerKey, sid: &str) -> bool;
    fn open_non_draft_tabs_untracked(&self) -> Vec<(&ServerKey, &str, &str)>;
    fn other_windows_shown_on(&self, server: &ServerKey) -> Vec<String>;
    fn clear_held_browser_grants_on_active(&mut self, session_ids: &[&str]);
    fn rpc_reconcile_host_stamp(&self) -> RpcReconcileHostStamp;
    fn tabs_sync_host_cells(&self) -> TabsSyncHostCells;
    fn busy_cells_stamp(&self) -> BusyCellsStamp;
    fn transcripts_cell(&self) -> CellStamp;
    fn edited_transcript_sessions(&self, cell: u64, from: u64, to: u64) -> Option<Vec<&str>>;

    // --- Capabilities, files preview, tab placement & identity ---

    fn probe_server_directory(&self) -> String;
    fn sync_rune_mcp_attached_sessions(&self, updates: Vec<(Server, BTreeSet<String>)>);
    fn pinned_local_root(&self, raw_dir: &str) -> Option<String>;
    fn open_non_html_preview_in_files(&mut self, sid: &str, path: &str, tx: &mut Tx);
    fn open_agent_tab(
        &mut self,
        server: &ServerKey,
        sid: &str,
        target: AgentTabTarget,
        focus: bool,
        background: bool,
        keep_keyboard: bool,
    ) -> Option<u64>;
    fn close_silent_strip_tab(
        &mut self,
        server: &ServerKey,
        sid: &str,
        tab_id: u64,
        tx: Option<&mut Tx>,
    );
    fn window_title(&self) -> &'static str;
}
