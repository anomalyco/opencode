//! Native `impl BrowserSurfaceHost for App`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use browser_pane::{ContextKind, PermissionStore, PreviewSpec, TabDriver};
use browser_policy::{AppSchemeSource, Refusal};
use opencode_feature_annotations::quote::QuoteHost;
use opencode_kit::client::Server;
use opencode_kit::model::{NoteComment, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_storage::StateClaim;
use opencode_ui::compact_comment::{FollowUp, PathSearch};
use opencode_ui::popup::Menu;
use rune::{FileDialogOptions, Tracked, Tx, Waker};
use rustc_hash::FxHashMap;

use crate::panels::{SIDE, panel_key};
use crate::plugin_host::native::embeds::EMBEDS;
use crate::{App, Route};

use super::super::extensions::{BROWSER_EXTENSIONS, BrowserExtensionsRuntime};
use super::super::host::{
    BrowserPaneTarget, BrowserSurfaceHost, CellStamp, ClipboardTextDone, CopyTextDone,
    CoreHostCells, FastVisibleTabs, FileDialogDone, HostAction, MenuPick, PreviewTarget,
    ResidencyHostCells, SiblingListedGuards, VisHostCells,
};
use super::super::prompts::{BROWSER_PROMPTS, PromptUiState};
use super::super::{BrowserPane, PLUGIN};
use super::{helpers, panels, to_session_pane, visible};

impl BrowserSurfaceHost for App {
    crate::kernel::forward_app_methods! {
        fn live_server_cloned(&self) -> Option<Server>;
        fn session(&self, id: &str) -> Option<&SessionInfo>;
        fn session_untracked(&self, id: &str) -> Option<&SessionInfo>;
        fn session_busy(&self, id: &str) -> bool;
        fn subtree_busy(&self, id: &str) -> bool;
        fn family_busy(&self, id: &str) -> bool;
        fn draft_dir(&self) -> &str;
        fn settings_open(&self) -> bool;
        fn find_focused(&self) -> bool;
        fn use_mock_browser(&self) -> bool;
        fn browser_plugin_ready(&self) -> bool;
        fn opens_as_page(&self, path: &str) -> bool;
        fn side_open(&self) -> bool;
        fn bottom_open(&self) -> bool;
        fn side_stored_open(&self) -> bool;
        fn bottom_stored_open(&self) -> bool;
        fn active_browser_tab_id(&self) -> Option<u64>;
        fn strip_browser_tab(&self, sid: &str) -> Option<u64>;
        fn focus_browser_page(&mut self, tab_id: u64);
        fn select_side_tab(&mut self, key: &str, tx: &mut Tx);
        fn browser_tab_external_url(&self, tab_id: u64) -> Option<String>;
        fn external_url_allowed_for_tab(&self, tab_id: u64, url: &str) -> bool;
        fn open_browser_tab_externally(&mut self, tab_id: u64, tx: &mut Tx);
        fn browser_context_for_opener(&self, opener_tab_id: u64) -> Option<(Option<TabDriver>, ContextKind)>;
        fn open_web_or_mock_tab(&mut self, owner: Option<&ServerKey>, sid: Option<&str>, url: &str, candidate: &str, from_address: bool, context: ContextKind, agent_driven: bool, bare_title: bool) -> u64;
        fn start_browser_install(&mut self);
        fn broad_workspace_refusal_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>) -> Option<Refusal>;
        fn broad_workspace_refusal_for_path(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>, target: &str) -> Option<Refusal>;
        fn browser_server_for_session(&self, sid: Option<&str>) -> ServerKey;
        fn browser_context_for_session_for(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> ContextKind;
        fn browser_file_roots_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>) -> Vec<String>;
        fn navigate_browser_tab(&mut self, tab_id: u64, url: &str);
        fn navigate_browser_tab_with_agent(&mut self, tab_id: u64, url: &str, agent: bool);
    }

    crate::kernel::impl_app_slot_methods!(
        BROWSER_PROMPTS => get: prompts, untracked: prompts_untracked, mut: prompts_mut -> PromptUiState;
        BROWSER_EXTENSIONS => get: extensions, untracked: extensions_untracked, mut: extensions_mut -> BrowserExtensionsRuntime
    );

    crate::kernel::forward_self_to! {
        helpers =>
            fn is_browser_owner_open_or_routed(&self, server: &ServerKey, owner: &str) -> bool = is_browser_owner_open_or_routed;
            fn open_or_closed_tab_server(&self, session_id: &str, strip_session_id: Option<&str>) -> Option<ServerKey> = open_or_closed_tab_server;
            fn parked_session_directory(&self, key: &ServerKey, sid: &str) -> Option<String> = parked_session_directory;
            fn open_tab_directory(&self, key: &ServerKey, sid: &str) -> Option<String> = open_tab_directory;
            fn core_host_cells(&self) -> CoreHostCells = core_host_cells;
            fn vis_host_cells(&self) -> VisHostCells = vis_host_cells;
            fn residency_host_cells(&self) -> ResidencyHostCells = residency_host_cells;
            fn version_host_stamp(&self) -> (CellStamp, bool) = version_host_stamp;
            fn submit_browser_note(&mut self, note: NoteComment, send: bool, from: &'static str, tx: &mut Tx) = submit_browser_note;
    }

    crate::kernel::forward_self_to! {
        panels =>
            fn active_side_tab_pane(&self, sid: &str, tracked: bool) -> Option<BrowserPaneTarget> = active_side_tab_pane;
            fn append_off_checkout_side_tab(&mut self, server: &ServerKey, sid: &str, key: &str) = append_off_checkout_side_tab;
            fn close_browser_strip_tab_and_forget(&mut self, server: &ServerKey, sid: &str, tab_id: u64, routed: bool, tx: &mut Tx) = close_browser_strip_tab_and_forget;
            fn remove_browser_tab_from_strips(&mut self, root: &str, key: &str) = remove_browser_tab_from_strips;
            fn remove_browser_tab_from_session_strip(&mut self, server: &ServerKey, sid: &str, key: &str) = remove_browser_tab_from_session_strip;
            fn session_strip_browser_ids_and_pane(&mut self, sid: &str, opener_key: &str) -> (Vec<u64>, Option<BrowserPaneTarget>) = session_strip_browser_ids_and_pane;
            fn insert_strip_tab_beside(&mut self, strip: &str, sid: &str, key: &str, after_key: &str, target_pane: BrowserPaneTarget, front: bool) = insert_strip_tab_beside;
            fn find_missing_strip_browser_tabs(&self, sid: &str, route_srv: &ServerKey) -> Vec<(u64, Option<u64>)> = find_missing_strip_browser_tabs;
            fn append_strip_tabs(&mut self, sid: &str, items: &[(u64, Option<u64>)]) = append_strip_tabs;
            fn is_strip_tab_not_covered_by_new_tab(&self, sid: &str, key: &str) -> bool = is_strip_tab_not_covered_by_new_tab;
            fn is_tab_selected_in_open_pane(&self, browser: &BrowserPane, tab_id: u64, side_open: bool, bottom_open: bool, sid: &str) -> bool = is_tab_selected_in_open_pane;
            fn resolved_open_pane_tabs(&self, side_open: bool, bottom_open: bool) -> Option<(String, Vec<(BrowserPaneTarget, String)>)> = resolved_open_pane_tabs;
            fn closing_held_browser_tab_ids(&self, sid: &str) -> Vec<(BrowserPaneTarget, u64)> = closing_held_browser_tab_ids;
            fn strip_session_for_browser_tab(&self, owner_srv: &ServerKey, owner_sid: &str, strip_hint: Option<&str>, tab_id: u64) -> Option<String> = strip_session_for_browser_tab;
            fn strip_has_browser_tab_untracked(&self, strip_sid: &str, tab_id: u64) -> bool = strip_has_browser_tab_untracked;
            fn build_browser_strip_map(&self) -> FxHashMap<u64, String> = build_browser_strip_map;
    }

    crate::kernel::forward_self_to! {
        visible =>
            fn sibling_guards_match(&self, guards: SiblingListedGuards) -> bool = sibling_guards_match;
            fn try_fast_visible_pane_tabs(&self, side_open: bool, bottom_open: bool) -> Option<FastVisibleTabs> = try_fast_visible_pane_tabs;
    }

    crate::kernel::forward_self_to! {
        crate::notifications =>
            fn extension_notifications_allowed(&self) -> bool = extension_notifications_allowed;
            fn clear_all_extension_notifications(&mut self) -> Vec<(String, String)> = clear_all_extensions;
            fn post_extension_notification(&mut self, os_id: &str, title: &str, body: &str, ext_id: &str, notif_id: &str) -> bool = post_extension;
            fn clear_extension_notification(&mut self, os_id: &str) = clear_extension;
            fn take_extension_notifications_evicted(&self) -> Vec<(String, String)> = take_extension_evicted;
    }

    crate::kernel::forward_stateless_to! {
        crate::storage =>
            fn storage_on_disk(&self) -> bool = on_disk;
            fn storage_text(&self, namespace: &str, key: &str) -> Option<Arc<str>> = text;
            fn storage_try_claim(&self, namespace: &str, key: &str, value: String, can_claim: Box<dyn FnOnce(Option<&str>) -> bool + Send>) -> StateClaim = try_claim;
            fn storage_set_and_commit(&self, namespace: &str, key: &str, value: String) = set_and_commit;
            fn storage_release_claim(&self, namespace: &str, key: &str, expected: &str) = release_claim;
    }

    crate::kernel::forward_stateless_to! {
        crate::plugin_host::services::store =>
            fn store_generation(&self) -> u64 = generation;
            fn store_version(&self, plugin: &str, key: &str) -> u64 = store_version;
            fn notify_store_changed(&self, plugin: &str, key: &str) = store_changed;
    }

    crate::kernel::forward_self_to! {
        super::super::tunnel =>
            fn grant_remote_navigation_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, url: &str) = grant_remote_navigation_for;
    }

    crate::kernel::forward_self_to! {
        super::super::openers =>
            fn browser_tab_owner(&self, tab_id: u64) -> Option<(&ServerKey, &str)> = browser_tab_owner;
            fn browser_panel_shows(&self, server: &ServerKey, sid: &str) -> bool = browser_panel_shows;
            fn active_browser_tab_for_session_on(&self, server: &ServerKey, sid: &str) -> Option<u64> = active_browser_tab_for_session_on;
            fn close_browser_tab_for_session_on(&mut self, server: &ServerKey, sid: &str, tab_id: u64, tx: &mut Tx) = close_browser_tab_for_session_on;
    }

    crate::kernel::forward_self_to! {
        super::super::preview =>
            fn browser_preview_supported(&self) -> bool = browser_preview_supported;
            fn session_server_is_local_for(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> bool = session_server_is_local_for;
            fn normalize_browser_url_for_session_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>, raw: &str, agent: bool) -> Result<String, String> = normalize_browser_url_for_session_for;
            fn resolve_preview_target_for(&self, owner: Option<&ServerKey>, sid: Option<&str>, fallback_dir: Option<&str>, url: &str, agent: bool) -> PreviewTarget = resolve_preview_target_for;
            fn resolve_workspace_file_target_with_suffix(&self, owner: Option<&ServerKey>, sid: &str, fallback_dir: Option<&str>, rel_path: &str, suffix: &str, agent: bool) -> PreviewTarget = resolve_workspace_file_target_with_suffix;
            fn reopen_resolved_preview_tab_for(&mut self, tab_id: u64, owner: Option<&ServerKey>, sid: Option<&str>, display_url: &str, spec: PreviewSpec) = reopen_resolved_preview_tab_for;
    }

    fn browser(&self) -> &BrowserPane { &self.workspace_panes.browser }
    fn browser_untracked(&self) -> &BrowserPane { Tracked::untracked(&self.workspace_panes.browser).as_ref() }
    fn browser_mut(&mut self) -> &mut BrowserPane { &mut self.workspace_panes.browser }
    fn touch_browser(&self) { Tracked::touch(&self.workspace_panes.browser); }
    fn browser_cell(&self) -> CellStamp { helpers::cell(&self.workspace_panes.browser) }
    fn effective_browser_cell(&self) -> CellStamp { super::super::poll_fast::effective_browser_cell(self) }
    fn absorb_non_semantic_bump(&self, pre_ver: u64, post_ver: u64) { super::super::poll_fast::absorb_non_semantic_bump(self, pre_ver, post_ver); }
    fn prompts_cell(&self) -> CellStamp { self.kernel.slots.try_tracked(&BROWSER_PROMPTS).map_or((0, 0), helpers::cell) }
    fn heard_stamp(&self) -> u64 { *self.kernel.slots.get(&crate::view::sidebar::pins::HEARD) }
    fn heard_stamp_untracked(&self) -> u64 { *self.kernel.slots.untracked(&crate::view::sidebar::pins::HEARD) }
    fn set_heard_stamp(&mut self, stamp: u64) {
        if self.heard_stamp_untracked() != stamp {
            *self.kernel.slots.get_mut(&crate::view::sidebar::pins::HEARD) = stamp;
        }
    }
    fn active_server(&self) -> &ServerKey { crate::servers::runtime::active(self) }
    fn live_server_for_owner(&self, key: &ServerKey) -> Option<Server> { crate::servers::runtime::live_server_for_key(self, key) }
    fn is_local_sidecar_key(&self, key: &ServerKey) -> bool { crate::servers::runtime::is_local_sidecar(key) }
    fn routed_session(&self) -> Option<(&ServerKey, &str)> {
        match &*self.route { Route::Session { server, id } => Some((server, id.as_str())), _ => None }
    }
    fn routed_session_untracked(&self) -> Option<(&ServerKey, &str)> {
        match Tracked::untracked(&self.route) { Route::Session { server, id } => Some((server, id.as_str())), _ => None }
    }
    fn is_draft_route_untracked(&self) -> bool { matches!(Tracked::untracked(&self.route), Route::Draft(_)) }
    fn tab_root_of<'a>(&'a self, server: &ServerKey, sid: &'a str) -> Cow<'a, str> { crate::session_state::tab_root_of(self, server, sid) }
    fn is_session_or_descendant_on(&self, server: &ServerKey, owner: &str, sid: &str) -> bool {
        owner == sid || crate::session_state::ancestors_any_on(self, server, owner, |a| a == sid)
    }
    fn home_dir(&self) -> Option<&str> { (!self.home.is_empty()).then_some(self.home.as_str()) }
    fn open_session_tab(&mut self, server: &ServerKey, sid: &str, tx: &mut Tx) {
        crate::session_menu::SessionMenuHost::open_session(self, server, sid, tx);
    }
    fn reveal_tab_in_pane(&mut self, server: &ServerKey, sid: &str, tab_id: u64, tx: &mut Tx) {
        self.show_pane_tab(tx, |s| {
            super::super::openers::register_existing_browser_tab_for_owner(s, server, sid, tab_id, true);
            s.workspace_panes.browser.host.focus_tab(tab_id);
        });
    }
    fn raw_waker(&self) -> Option<Waker> { (*self.waker).clone() }
    fn wake_untracked(&self) { if let Some(w) = Tracked::untracked(&self.waker).as_ref() { w(); } }
    fn window_hidden(&self) -> bool { self.window.hidden }
    fn window_blurred(&self) -> bool { self.plugins.window_blurred.get() }
    fn view_scale(&self) -> f32 { crate::windows::view_scale(self) }
    fn composer_focused(&self) -> bool { self.composer.focused }
    fn blur_composer_and_plugin_fields(&mut self) { self.composer.focused = false; crate::plugin_host::blur_fields(self); }
    fn browser_pref_bool(&self, key: &str, default: bool) -> bool { super::super::native::browser_pref_bool(key, default) }
    fn permission_store(&self) -> PermissionStore { super::super::permission_store() }
    fn is_embed_tab(&self, tab_id: u64) -> bool { crate::plugin_host::native::embeds::is_embed_tab(self, tab_id) }
    fn has_embed_pending_cdp(&self) -> bool { !self.kernel.slots.untracked(&EMBEDS).pending_cdp.is_empty() }
    fn has_focused_embed_tab(&self) -> bool { self.kernel.slots.untracked(&EMBEDS).focused_embed_tab.is_some() }
    fn embeds_entries_empty(&self) -> bool { self.kernel.slots.untracked(&EMBEDS).entries.is_empty() }
    fn all_embeds_empty(&self) -> bool {
        self.kernel.slots.untracked(&EMBEDS).entries.is_empty()
            && crate::surfaces::files::pdf::is_empty(self)
            && crate::surfaces::files::html_preview::is_empty(self)
            && crate::surfaces::mcp_apps::is_empty(self)
    }
    fn active_mounted_embed_tab_ids(&self) -> Vec<u64> { crate::plugin_host::native::embeds::active_mounted_tab_ids(self).into_iter().collect() }
    fn on_embed_engine_tab_closed(&mut self, tab_id: u64) -> bool { crate::plugin_host::native::embeds::on_engine_tab_closed(self, tab_id) }
    fn has_pending_cursor_update(&self) -> bool { crate::plugin_host::native::browser::has_pending_cursor_update(self) }
    fn bump_panels_scope(&self) { crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Panels); }
    fn revoke_browser_contract_tab(&mut self, tab_id: u64) { crate::plugin_host::services::browser_contract::revoke_tab(self, tab_id); }
    fn forget_mcp_apps_session_on(&mut self, server: &ServerKey, sid: &str) { crate::surfaces::mcp_apps::forget_session_on(self, server, sid); }
    fn browser_import_site(&mut self, site: Option<String>, choose: bool, tab_id: u64, tx: &mut Tx) {
        crate::plugin_host::browser_import_site(self, site, choose, tab_id, tx);
    }
    fn panes_shown(&self) -> (bool, bool) { crate::panels::panes_shown(self) }
    fn side_closing_active(&self) -> bool { self.kernel.slots.untracked(&SIDE).closing.session().is_some() }
    fn side_reveals_from_end(&self) -> bool { self.kernel.slots.untracked(&SIDE).reveals_from_end() }
    fn note_panel_moved(&self) { crate::panels::state::flight::note_moved(self); }
    fn side_version(&self) -> u64 { self.kernel.slots.version(&SIDE) }
    fn side_structural_version(&self) -> u64 { crate::panels::structural_version(self).1 }
    fn is_browser_side_tab_visible(&self, tab_id: u64) -> bool { self.side_tab_visible(&panel_key(PLUGIN, &tab_id.to_string())) }
    fn has_focused_browser_pane(&self, field: bool) -> bool { App::focused_browser_pane(self, field).is_some() }
    fn open_side_tab(&mut self, key: &str, target: Option<BrowserPaneTarget>, preview: bool, first: bool, tx: &mut Tx) {
        App::open_side_tab(self, key, target.map(to_session_pane), preview, first, tx);
    }
    fn open_side_tab_for_session(&mut self, sid: &str, key: &str, target: Option<BrowserPaneTarget>, preview: bool, first: bool) {
        App::open_side_tab_for_session(self, sid, key, target.map(to_session_pane), preview, first);
    }
    fn open_side_tab_for_session_keeping_keyboard(&mut self, sid: &str, key: &str, target: Option<BrowserPaneTarget>, preview: bool, first: bool) {
        let pane = target.map(to_session_pane);
        self.keeping_keyboard(|s| s.open_side_tab_for_session(sid, key, pane, preview, first));
    }
    fn rekey_session_tabs(&mut self, strip_sid: &str, map: &HashMap<String, String>) -> bool {
        if map.is_empty() {
            return false;
        }
        self.kernel.slots.get_mut(&SIDE).rekey_session_tabs(strip_sid, map)
    }
    fn defer(&self, action: HostAction) { App::later(self, Box::new(move |s: &mut App, tx: &mut Tx| action(s, tx))); }
    fn open_file_dialog(&mut self, options: FileDialogOptions, tx: &mut Tx, on_done: FileDialogDone) {
        tx.open_file(options, move |s: &mut App, picked, tx| on_done(s, picked.map_err(|_| ()), tx));
    }
    fn save_file_dialog(&mut self, options: FileDialogOptions, tx: &mut Tx, on_done: FileDialogDone) {
        tx.save_file(options, move |s: &mut App, answer, tx| on_done(s, answer.map_err(|_| ()), tx));
    }
    fn open_popup_menu(&mut self, menu: Menu, anchor: (f32, f32), tx: &mut Tx, on_pick: MenuPick) {
        crate::popup::open(self, menu, anchor, tx, move |s: &mut App, picked: Option<&str>, tx: &mut Tx| on_pick(s, picked, tx));
    }
    fn read_clipboard_text(&mut self, tx: &mut Tx, on_done: ClipboardTextDone) {
        tx.read_clipboard(move |s: &mut App, content: &rune::ClipboardContent, tx: &mut Tx| on_done(s, content.text(), tx));
    }
    fn copy_text_then(&mut self, tx: &mut Tx, text: String, on_done: CopyTextDone) {
        tx.copy_then(text, move |s: &mut App, res, tx| on_done(s, res.is_ok(), tx));
    }
    fn open_confirmed_app_url(&mut self, tx: &mut Tx, url: &str, source: AppSchemeSource) {
        crate::open_in::open_confirmed_app_url(tx, url, source);
    }
    fn open_workspace_file_source(&mut self, sid: &str, path: &str, tx: &mut Tx) {
        App::open_workspace_file_source(self, sid, path, false, None, true, tx);
    }
    fn quote_session_busy(&self) -> bool { QuoteHost::quote_session_busy(self) }
    fn quote_follow_up(&self) -> FollowUp { QuoteHost::quote_follow_up(self) }
    fn can_send_comment(&self) -> bool { QuoteHost::can_send_comment(self) }
    fn prepare_comment_path_search(&self, query: &str) -> PathSearch {
        opencode_feature_annotations::quote::editor::prepare_path_search(self, query)
    }
    fn has_extension_notifications(&self) -> bool { crate::notifications::has_extension_notifications() }
    fn build_version(&self) -> &'static str { crate::updater::build_version() }
    fn official_dirs(&self) -> Vec<PathBuf> { crate::dirs::official() }
    fn transcripts_cell(&self) -> CellStamp { helpers::cell(&self.transcripts) }
    fn edited_transcript_sessions(&self, cell: u64, from: u64, to: u64) -> Option<Vec<&str>> {
        self.transcript_edits.edited_sessions(cell, from, to)
    }
    fn parked_session_busy(&self, server: &ServerKey, sid: &str) -> bool { helpers::parked_session_busy(self, server, sid) }
    fn tab_session_busy(&self, tab_id: u64) -> bool { helpers::tab_session_busy(self, tab_id) }
    fn open_new_browser_tab_for_session(&mut self, sid: Option<&str>, url: &str, target_pane: Option<BrowserPaneTarget>, steal_focus: bool) -> u64 {
        App::open_new_browser_tab_for_session(self, sid, url, target_pane.map(to_session_pane), steal_focus)
    }
    fn open_new_browser_tab_with_context_for(&mut self, owner: Option<&ServerKey>, sid: Option<&str>, url: &str, target_pane: Option<BrowserPaneTarget>, steal_focus: bool, from_address: bool, context: ContextKind, driver: Option<TabDriver>) -> u64 {
        App::open_new_browser_tab_with_context_for(self, owner, sid, url, target_pane.map(to_session_pane), steal_focus, from_address, context, driver)
    }
    fn is_browser_tab_selected_in_open_pane(&self, browser: &BrowserPane, tab_id: u64) -> bool {
        super::super::residency::is_selected_in_open_pane(self, browser, tab_id)
    }
    fn mark_browser_tab_unseen(&mut self, tab_id: u64) { super::super::activity::mark_browser_tab_unseen(self, tab_id); }
    fn wake_browser_tab(&mut self, tab_id: u64, focused: bool) -> bool { super::super::residency::wake_browser_tab(self, tab_id, focused) }
    fn open_side_tab_for_browser_tab(&mut self, server: &ServerKey, sid: &str, tab_id: u64) {
        let key = panel_key(PLUGIN, &tab_id.to_string());
        super::super::openers::open_side_tab_for_owner_keeping_keyboard(self, server, sid, &key);
    }
}