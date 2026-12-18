//! Minimal object-safe base host trait shared by the browser surface and its RPC driver.
//!
//! Extended when the remaining non-`rpc` `surfaces/browser/*` helpers move off `impl App`.

use browser_pane::{ContextKind, PreviewSpec};
use browser_policy::Refusal;
use opencode_kernel::AppEnv;
use opencode_kit::client::Server;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::{BrowserPane, CellStamp, PreviewTarget};

/// Object-safe base host boundary required by `surfaces/browser/rpc/**`.
pub trait BrowserSurfaceHost: AppEnv {
    // --- BrowserPane state access ---

    fn browser(&self) -> &BrowserPane;
    fn browser_untracked(&self) -> &BrowserPane;
    fn browser_mut(&mut self) -> &mut BrowserPane;
    fn browser_cell(&self) -> CellStamp;
    fn effective_browser_cell(&self) -> CellStamp;
    fn absorb_cdp_only_bump(&self, pre_ver: u64, post_ver: u64);

    // --- Active server, route & session reads ---

    fn active_server(&self) -> &ServerKey;
    fn live_server_cloned(&self) -> Option<Server>;
    fn routed_session(&self) -> Option<(&ServerKey, &str)>;
    fn routed_session_untracked(&self) -> Option<(&ServerKey, &str)>;
    fn is_draft_route_untracked(&self) -> bool;
    fn session(&self, id: &str) -> Option<&SessionInfo>;
    fn session_untracked(&self, id: &str) -> Option<&SessionInfo>;
    fn session_busy(&self, id: &str) -> bool;
    fn subtree_busy(&self, id: &str) -> bool;
    fn family_busy(&self, id: &str) -> bool;

    // --- Browser capability & embed state ---

    fn browser_rpc_enabled(&self) -> bool;
    fn use_mock_browser(&self) -> bool;
    fn browser_preview_supported(&self) -> bool;
    fn is_embed_tab(&self, tab_id: u64) -> bool;
    fn has_embed_pending_cdp(&self) -> bool;

    // --- Panel visibility & structural versions ---

    fn panes_shown(&self) -> (bool, bool);
    fn note_panel_moved(&self);
    fn side_version(&self) -> u64;
    fn side_structural_version(&self) -> u64;

    // --- Temporary until PR 3 moves non-`rpc` `surfaces/browser/*` helpers onto `&dyn BrowserSurfaceHost` ---

    fn browser_tab_owner(&self, tab_id: u64) -> Option<(&ServerKey, &str)>;
    fn browser_panel_shows(&self, server: &ServerKey, sid: &str) -> bool;
    fn is_browser_tab_selected_in_open_pane(&self, browser: &BrowserPane, tab_id: u64) -> bool;
    fn is_browser_side_tab_visible(&self, tab_id: u64) -> bool;
    fn browser_server_for_session(&self, sid: Option<&str>) -> ServerKey;
    fn session_server_is_local_for(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> bool;
    fn browser_context_for_session_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
    ) -> ContextKind;
    fn browser_file_roots_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
    ) -> Vec<String>;
    fn active_browser_tab_for_session_on(&self, server: &ServerKey, sid: &str) -> Option<u64>;
    fn normalize_browser_url_for_session_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        raw: &str,
        agent: bool,
    ) -> Result<String, String>;
    fn resolve_preview_target_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        url: &str,
        agent: bool,
    ) -> PreviewTarget;
    fn resolve_workspace_file_target_with_suffix(
        &self,
        owner: Option<&ServerKey>,
        sid: &str,
        fallback_dir: Option<&str>,
        rel_path: &str,
        suffix: &str,
        agent: bool,
    ) -> PreviewTarget;
    fn broad_workspace_refusal_for_path(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        target: &str,
    ) -> Option<Refusal>;
    fn mark_browser_tab_unseen(&mut self, tab_id: u64);
    fn navigate_browser_tab(&mut self, tab_id: u64, url: &str);
    fn navigate_browser_tab_with_agent(&mut self, tab_id: u64, url: &str, agent: bool);
    fn reopen_resolved_preview_tab_for(
        &mut self,
        tab_id: u64,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        display_url: &str,
        spec: PreviewSpec,
    );
    fn wake_browser_tab(&mut self, tab_id: u64, focused: bool) -> bool;
    fn open_side_tab_for_browser_tab(&mut self, server: &ServerKey, sid: &str, tab_id: u64);
    fn close_browser_tab_for_session_on(
        &mut self,
        server: &ServerKey,
        sid: &str,
        tab_id: u64,
        tx: &mut Tx,
    );
}
