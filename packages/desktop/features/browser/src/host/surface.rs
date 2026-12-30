//! Object-safe base host trait shared by the native browser surface and its RPC driver.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use browser_pane::{ContextKind, PermissionStore, PreviewSpec, TabDriver};
use browser_policy::{AppSchemeSource, Refusal};
use opencode_kit::client::Server;
use opencode_kit::model::{NoteComment, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_storage::StateClaim;
use opencode_ui::compact_comment::{FollowUp, PathSearch};
use opencode_ui::popup::Menu;
use rune::{FileDialogOptions, Tx, Waker};
use rustc_hash::FxHashMap;

use super::super::extensions::BrowserExtensionsRuntime;
use super::super::prompts::PromptUiState;
use super::{
    BrowserLinksHost, BrowserPane, BrowserPaneTarget, CellStamp, CoreHostCells, FastVisibleTabs,
    PreviewTarget, ResidencyHostCells, SiblingListedGuards, VisHostCells,
};

/// Callback invoked when a popup menu opened via [`BrowserSurfaceHost::open_popup_menu`] finishes.
pub type MenuPick = Box<dyn FnOnce(&mut dyn BrowserSurfaceHost, Option<&str>, &mut Tx)>;

/// Deferred UI-thread mutation queued via [`BrowserSurfaceHost::defer`].
pub type HostAction = Box<dyn FnOnce(&mut dyn BrowserSurfaceHost, &mut Tx) + Send>;

/// Callback invoked when a native open/save file dialog completes.
pub type FileDialogDone =
    Box<dyn FnOnce(&mut dyn BrowserSurfaceHost, Result<Option<PathBuf>, ()>, &mut Tx)>;

/// Callback invoked when a host clipboard text read finishes.
pub type ClipboardTextDone = Box<dyn FnOnce(&mut dyn BrowserSurfaceHost, &str, &mut Tx)>;

/// Callback invoked when a host clipboard text write finishes.
pub type CopyTextDone = Box<dyn FnOnce(&mut dyn BrowserSurfaceHost, bool, &mut Tx)>;

/// Object-safe base host boundary required by `surfaces/browser/**` and `surfaces/browser/rpc/**`.
pub trait BrowserSurfaceHost: BrowserLinksHost {
    // --- BrowserPane state access ---

    fn browser(&self) -> &BrowserPane;
    fn browser_untracked(&self) -> &BrowserPane;
    fn browser_mut(&mut self) -> &mut BrowserPane;
    fn touch_browser(&self);
    fn browser_cell(&self) -> CellStamp;
    fn effective_browser_cell(&self) -> CellStamp;
    fn absorb_non_semantic_bump(&self, pre_ver: u64, post_ver: u64);

    // --- Feature StateSlots access ---

    fn prompts(&self) -> &PromptUiState;
    fn prompts_untracked(&self) -> &PromptUiState;
    fn prompts_mut(&mut self) -> &mut PromptUiState;
    fn prompts_cell(&self) -> CellStamp;
    fn extensions(&self) -> &BrowserExtensionsRuntime;
    fn extensions_untracked(&self) -> &BrowserExtensionsRuntime;
    fn extensions_mut(&mut self) -> &mut BrowserExtensionsRuntime;
    fn heard_stamp(&self) -> u64;
    fn heard_stamp_untracked(&self) -> u64;
    fn set_heard_stamp(&mut self, stamp: u64);

    // --- Active server, route, sessions, tabs & directories ---

    fn active_server(&self) -> &ServerKey;
    fn live_server_cloned(&self) -> Option<Server>;
    fn live_server_for_owner(&self, key: &ServerKey) -> Option<Server>;
    fn is_local_sidecar_key(&self, key: &ServerKey) -> bool;
    fn routed_session(&self) -> Option<(&ServerKey, &str)>;
    fn routed_session_untracked(&self) -> Option<(&ServerKey, &str)>;
    fn is_draft_route_untracked(&self) -> bool;
    fn session(&self, id: &str) -> Option<&SessionInfo>;
    fn session_untracked(&self, id: &str) -> Option<&SessionInfo>;
    fn session_busy(&self, id: &str) -> bool;
    fn subtree_busy(&self, id: &str) -> bool;
    fn family_busy(&self, id: &str) -> bool;
    fn tab_root_of<'a>(&'a self, server: &ServerKey, sid: &'a str) -> Cow<'a, str>;
    fn is_browser_owner_open_or_routed(&self, server: &ServerKey, owner: &str) -> bool;
    fn is_session_or_descendant_on(&self, server: &ServerKey, owner: &str, sid: &str) -> bool;
    fn open_or_closed_tab_server(
        &self,
        session_id: &str,
        strip_session_id: Option<&str>,
    ) -> Option<ServerKey>;
    fn parked_session_directory(&self, key: &ServerKey, sid: &str) -> Option<String>;
    fn open_tab_directory(&self, key: &ServerKey, sid: &str) -> Option<String>;
    fn draft_dir(&self) -> &str;
    fn home_dir(&self) -> Option<&str>;
    fn open_session_tab(&mut self, server: &ServerKey, sid: &str, tx: &mut Tx);
    fn reveal_tab_in_pane(&mut self, server: &ServerKey, sid: &str, tab_id: u64, tx: &mut Tx);

    // --- Window, waker, focus, embeds & capabilities ---

    fn raw_waker(&self) -> Option<Waker>;
    fn wake_untracked(&self);
    fn window_hidden(&self) -> bool;
    fn window_blurred(&self) -> bool;
    fn view_scale(&self) -> f32;
    fn settings_open(&self) -> bool;
    fn composer_focused(&self) -> bool;
    fn find_focused(&self) -> bool;
    fn blur_composer_and_plugin_fields(&mut self);
    fn browser_rpc_enabled(&self) -> bool;
    fn use_mock_browser(&self) -> bool;
    fn browser_plugin_ready(&self) -> bool;
    fn opens_as_page(&self, path: &str) -> bool;
    fn browser_preview_supported(&self) -> bool;
    fn browser_pref_bool(&self, key: &str, default: bool) -> bool;
    fn permission_store(&self) -> PermissionStore;
    fn is_embed_tab(&self, tab_id: u64) -> bool;
    fn has_embed_pending_cdp(&self) -> bool;
    fn has_focused_embed_tab(&self) -> bool;
    fn embeds_entries_empty(&self) -> bool;
    fn all_embeds_empty(&self) -> bool;
    fn active_mounted_embed_tab_ids(&self) -> Vec<u64>;
    fn on_embed_engine_tab_closed(&mut self, tab_id: u64) -> bool;
    fn has_pending_cursor_update(&self) -> bool;
    fn bump_panels_scope(&self);
    fn revoke_browser_contract_tab(&mut self, tab_id: u64);
    fn forget_mcp_apps_session_on(&mut self, server: &ServerKey, sid: &str);
    fn browser_import_site(
        &mut self,
        site: Option<String>,
        choose: bool,
        tab_id: u64,
        tx: &mut Tx,
    );

    // --- Panel visibility, side-strip operations & structural versions ---

    fn panes_shown(&self) -> (bool, bool);
    fn side_open(&self) -> bool;
    fn bottom_open(&self) -> bool;
    fn side_stored_open(&self) -> bool;
    fn bottom_stored_open(&self) -> bool;
    fn side_closing_active(&self) -> bool;
    /// The side card is being uncovered from its leading edge as it slides into Full panel.
    fn side_reveals_from_end(&self) -> bool;
    fn note_panel_moved(&self);
    fn side_version(&self) -> u64;
    fn side_structural_version(&self) -> u64;
    fn is_browser_side_tab_visible(&self, tab_id: u64) -> bool;
    fn active_browser_tab_id(&self) -> Option<u64>;
    fn active_side_tab_pane(&self, sid: &str, tracked: bool) -> Option<BrowserPaneTarget>;
    fn strip_browser_tab(&self, sid: &str) -> Option<u64>;
    fn has_focused_browser_pane(&self, field: bool) -> bool;
    fn focus_browser_page(&mut self, tab_id: u64);
    fn select_side_tab(&mut self, key: &str, tx: &mut Tx);
    fn open_side_tab(
        &mut self,
        key: &str,
        target: Option<BrowserPaneTarget>,
        preview: bool,
        first: bool,
        tx: &mut Tx,
    );
    fn open_side_tab_for_session(
        &mut self,
        sid: &str,
        key: &str,
        target: Option<BrowserPaneTarget>,
        preview: bool,
        first: bool,
    );
    fn open_side_tab_for_session_keeping_keyboard(
        &mut self,
        sid: &str,
        key: &str,
        target: Option<BrowserPaneTarget>,
        preview: bool,
        first: bool,
    );
    fn append_off_checkout_side_tab(&mut self, server: &ServerKey, sid: &str, key: &str);
    fn close_browser_strip_tab_and_forget(
        &mut self,
        server: &ServerKey,
        sid: &str,
        tab_id: u64,
        routed: bool,
        tx: &mut Tx,
    );
    fn remove_browser_tab_from_strips(&mut self, root: &str, key: &str);
    fn remove_browser_tab_from_session_strip(&mut self, server: &ServerKey, sid: &str, key: &str);
    fn session_strip_browser_ids_and_pane(
        &mut self,
        sid: &str,
        opener_key: &str,
    ) -> (Vec<u64>, Option<BrowserPaneTarget>);
    #[allow(clippy::too_many_arguments)]
    fn insert_strip_tab_beside(
        &mut self,
        strip: &str,
        sid: &str,
        key: &str,
        after_key: &str,
        target_pane: BrowserPaneTarget,
        front: bool,
    );
    fn find_missing_strip_browser_tabs(
        &self,
        sid: &str,
        route_srv: &ServerKey,
    ) -> Vec<(u64, Option<u64>)>;
    fn append_strip_tabs(&mut self, sid: &str, items: &[(u64, Option<u64>)]);
    fn is_strip_tab_not_covered_by_new_tab(&self, sid: &str, key: &str) -> bool;
    fn is_tab_selected_in_open_pane(
        &self,
        browser: &BrowserPane,
        tab_id: u64,
        side_open: bool,
        bottom_open: bool,
        sid: &str,
    ) -> bool;
    fn resolved_open_pane_tabs(
        &self,
        side_open: bool,
        bottom_open: bool,
    ) -> Option<(String, Vec<(BrowserPaneTarget, String)>)>;
    fn closing_held_browser_tab_ids(&self, sid: &str) -> Vec<(BrowserPaneTarget, u64)>;
    fn strip_session_for_browser_tab(
        &self,
        owner_srv: &ServerKey,
        owner_sid: &str,
        strip_hint: Option<&str>,
        tab_id: u64,
    ) -> Option<String>;
    fn strip_has_browser_tab_untracked(&self, strip_sid: &str, tab_id: u64) -> bool;
    fn build_browser_strip_map(&self) -> FxHashMap<u64, String>;
    fn rekey_session_tabs(&mut self, strip_sid: &str, map: &HashMap<String, String>) -> bool;

    // --- Fast-poll stamps & visible-tab resolution ---

    fn store_generation(&self) -> u64;
    fn store_version(&self, plugin: &str, key: &str) -> u64;
    fn core_host_cells(&self) -> CoreHostCells;
    fn vis_host_cells(&self) -> VisHostCells;
    fn residency_host_cells(&self) -> ResidencyHostCells;
    fn version_host_stamp(&self) -> (CellStamp, bool);
    fn sibling_guards_match(&self, guards: SiblingListedGuards) -> bool;
    fn try_fast_visible_pane_tabs(
        &self,
        side_open: bool,
        bottom_open: bool,
    ) -> Option<FastVisibleTabs>;

    // --- Deferred tasks, dialogs, popup menus, clipboard & file opens ---

    fn defer(&self, action: HostAction);
    fn open_file_dialog(&mut self, options: FileDialogOptions, tx: &mut Tx, on_done: FileDialogDone);
    fn save_file_dialog(&mut self, options: FileDialogOptions, tx: &mut Tx, on_done: FileDialogDone);
    fn open_popup_menu(&mut self, menu: Menu, anchor: (f32, f32), tx: &mut Tx, on_pick: MenuPick);
    fn read_clipboard_text(&mut self, tx: &mut Tx, on_done: ClipboardTextDone);
    fn copy_text_then(&mut self, tx: &mut Tx, text: String, on_done: CopyTextDone);
    fn open_confirmed_app_url(&mut self, tx: &mut Tx, url: &str, source: AppSchemeSource);
    fn open_workspace_file_source(&mut self, sid: &str, path: &str, tx: &mut Tx);

    // --- Comments / quotes ---

    fn quote_session_busy(&self) -> bool;
    fn quote_follow_up(&self) -> FollowUp;
    fn can_send_comment(&self) -> bool;
    fn prepare_comment_path_search(&self, query: &str) -> PathSearch;
    fn submit_browser_note(
        &mut self,
        note: NoteComment,
        send: bool,
        from: &'static str,
        tx: &mut Tx,
    );

    // --- Extension OS notifications ---

    fn extension_notifications_allowed(&self) -> bool;
    fn has_extension_notifications(&self) -> bool;
    fn clear_all_extension_notifications(&mut self) -> Vec<(String, String)>;
    fn post_extension_notification(
        &mut self,
        os_id: &str,
        title: &str,
        body: &str,
        ext_id: &str,
        notif_id: &str,
    ) -> bool;
    fn clear_extension_notification(&mut self, os_id: &str);
    fn take_extension_notifications_evicted(&self) -> Vec<(String, String)>;

    // --- Storage & build metadata ---

    fn build_version(&self) -> &'static str;
    fn storage_on_disk(&self) -> bool;
    fn storage_text(&self, namespace: &str, key: &str) -> Option<Arc<str>>;
    fn storage_try_claim(
        &self,
        namespace: &str,
        key: &str,
        value: String,
        can_claim: Box<dyn FnOnce(Option<&str>) -> bool + Send>,
    ) -> StateClaim;
    fn storage_set_and_commit(&self, namespace: &str, key: &str, value: String);
    fn storage_release_claim(&self, namespace: &str, key: &str, expected: &str);
    fn official_dirs(&self) -> Vec<PathBuf>;

    // --- RPC & remaining desktop-side browser bridges ---

    fn rpc_session_directory(&self, key: &ServerKey, sid: &str) -> Option<String>;
    fn rpc_tab_or_session_busy(&self, tab_id: u64) -> bool;
    fn rpc_on_tab_hibernated(&mut self, tab_id: u64);
    fn rpc_on_tab_closed(&mut self, tab_id: u64);
    fn rpc_grant_remote_navigation_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, url: &str);

    fn browser_tab_external_url(&self, tab_id: u64) -> Option<String>;
    fn external_url_allowed_for_tab(&self, tab_id: u64, url: &str) -> bool;
    fn open_browser_tab_externally(&mut self, tab_id: u64, tx: &mut Tx);
    fn browser_context_for_opener(
        &self,
        opener_tab_id: u64,
    ) -> Option<(Option<TabDriver>, ContextKind)>;
    #[allow(clippy::too_many_arguments)]
    fn open_web_or_mock_tab(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        url: &str,
        candidate: &str,
        from_address: bool,
        context: ContextKind,
        agent_driven: bool,
        bare_title: bool,
    ) -> u64;
    fn open_new_browser_tab_for_session(
        &mut self,
        sid: Option<&str>,
        url: &str,
        target_pane: Option<BrowserPaneTarget>,
        steal_focus: bool,
    ) -> u64;
    #[allow(clippy::too_many_arguments)]
    fn open_new_browser_tab_with_context_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        url: &str,
        target_pane: Option<BrowserPaneTarget>,
        steal_focus: bool,
        from_address: bool,
        context: ContextKind,
        driver: Option<TabDriver>,
    ) -> u64;
    fn start_browser_install(&mut self);
    fn broad_workspace_refusal_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
    ) -> Option<Refusal>;

    // --- Surface helpers shared with `surfaces/browser/rpc/**` ---

    fn browser_tab_owner(&self, tab_id: u64) -> Option<(&ServerKey, &str)>;
    fn browser_panel_shows(&self, server: &ServerKey, sid: &str) -> bool;
    fn is_browser_tab_selected_in_open_pane(&self, browser: &BrowserPane, tab_id: u64) -> bool;
    fn browser_server_for_session(&self, sid: Option<&str>) -> ServerKey;
    fn remote_preview_home(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> Option<String>;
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
