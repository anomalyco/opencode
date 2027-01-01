//! Thin inherent `App` forwarding wrappers preserving existing `apps/desktop` call sites while
//! the browser surface logic lives in free functions over `BrowserSurfaceHost`.

use browser_pane::{ContextKind, PickedElement, PreviewSpec, TabDriver};
use browser_policy::AppSchemeSource;
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rune::time::Instant;
use rune_psychoscript::Completer;
use serde_json::Value;

use crate::App;
use crate::panels::SessionPane;

use super::super::preview::PreviewTarget;
use super::super::{
    activity, audio, comment, cookie_import, links, openers, persist, poll, preview, residency,
};
use super::from_session_pane;

#[allow(dead_code)]
impl App {
    // --- activity ---
    pub fn browser_tab_asking(&self, id: u64) -> bool {
        activity::browser_tab_asking(self, id)
    }
    pub fn browser_tab_unseen(&self, id: u64) -> bool {
        activity::browser_tab_unseen(self, id)
    }
    pub fn mark_browser_tab_unseen(&mut self, id: u64) {
        activity::mark_browser_tab_unseen(self, id);
    }

    // --- audio ---
    pub(crate) fn sync_browser_audio_prefs(&mut self) {
        audio::sync_browser_audio_prefs(self);
    }
    pub fn browser_heard_stamp(&self) -> u64 {
        audio::browser_heard_stamp(self)
    }
    pub(crate) fn note_browser_heard(&mut self) -> bool {
        audio::note_browser_heard(self)
    }
    pub fn session_browser_heard(&self, server: &ServerKey, sid: &str) -> Option<u64> {
        audio::session_browser_heard(self, server, sid)
    }
    pub fn reveal_browser_tab(&mut self, id: u64, tx: &mut Tx) {
        audio::reveal_browser_tab(self, id, tx);
    }
    pub fn set_session_browser_muted(&mut self, server: &ServerKey, sid: &str, muted: bool) {
        audio::set_session_browser_muted(self, server, sid, muted);
    }
    pub fn session_browser_audio(&self, server: &ServerKey, sid: &str) -> Option<bool> {
        audio::session_browser_audio(self, server, sid)
    }

    // --- comment ---
    pub fn browser_overlay_active(&self, tab_id: u64) -> bool {
        comment::browser_overlay_active(self, tab_id)
    }
    pub fn browser_overlay_accent(&self, tab_id: u64) -> bool {
        comment::browser_overlay_accent(self, tab_id)
    }
    pub fn open_browser_element_comment(&mut self, element: PickedElement) {
        comment::open_browser_element_comment(self, element);
    }
    pub fn open_browser_page_note(&mut self, tab_id: u64) {
        comment::open_browser_page_note(self, tab_id);
    }
    pub fn close_browser_overlay(&mut self) {
        comment::close_browser_overlay(self);
    }
    pub fn reveal_browser_note_href(&mut self, href: &str, tx: &mut Tx) {
        comment::reveal_browser_note_href(self, href, tx);
    }

    // --- cookie_import ---
    pub(crate) fn start_cookie_file_import(&mut self, title: String, done: Completer, tx: &mut Tx) {
        cookie_import::start_cookie_file_import(self, title, done, tx);
    }
    pub(crate) fn start_browser_import(
        &mut self,
        source: String,
        profile: String,
        sites: Option<Vec<String>>,
        done: Completer,
    ) {
        cookie_import::start_browser_import(self, source, profile, sites, done);
    }
    pub(crate) fn start_source_sites(&mut self, source: String, profile: String, done: Completer) {
        cookie_import::start_source_sites(source, profile, done);
    }
    pub(crate) fn browser_cookie_count(&self) -> Option<usize> {
        cookie_import::browser_cookie_count(self)
    }
    pub(crate) fn start_profile_clear(&mut self, done: Completer) {
        cookie_import::start_profile_clear(self, done);
    }
    pub(crate) fn cookie_jobs_deadline(&self) -> Option<Instant> {
        cookie_import::cookie_jobs_deadline(self)
    }
    pub(crate) fn pump_cookie_import_with_engine(&mut self, connected: bool, ready: bool) -> bool {
        cookie_import::pump_cookie_import_with_engine(self, connected, ready)
    }

    // --- links (native review) ---
    pub(crate) fn queue_browser_app_link_review(
        &mut self,
        sid: &str,
        href: &str,
        source: AppSchemeSource,
    ) -> bool {
        links::queue_browser_app_link_review(self, sid, href, source)
    }
    pub(crate) fn queue_browser_app_link_review_for_tab(
        &mut self,
        tab_id: u64,
        href: &str,
        source: AppSchemeSource,
    ) -> bool {
        links::queue_browser_app_link_review_for_tab(self, tab_id, href, source)
    }
    pub(crate) fn poll_app_link_reviews(&mut self) -> bool {
        links::poll_app_link_reviews(self)
    }
    pub(crate) fn is_browser_tab_drawn_in_open_pane(&self, tab_id: u64) -> bool {
        links::is_browser_tab_drawn_in_open_pane(self, tab_id)
    }
    pub(crate) fn is_browser_tab_currently_selected_and_open(&self, tab_id: u64) -> bool {
        links::is_browser_tab_currently_selected_and_open(self, tab_id)
    }
    pub(crate) fn sync_app_link_reviews(&mut self) -> bool {
        links::sync_app_link_reviews(self)
    }
    pub(crate) fn observe_app_link_review_layout(&mut self, token: &str, rect: [f32; 4], tx: &mut Tx) {
        links::observe_app_link_review_layout(self, token, rect, tx);
    }
    pub(crate) fn note_app_link_pointer(
        &mut self,
        token: &str,
        is_action: bool,
        phase: rune::Phase,
        cancelled: bool,
        tx: &mut Tx,
    ) {
        links::note_app_link_pointer(self, token, is_action, phase, cancelled, tx);
    }
    pub(crate) fn observe_app_link_window_rect(&mut self, win_rect: [f32; 4], tx: &mut Tx) -> bool {
        links::observe_app_link_window_rect(self, win_rect, tx)
    }
    pub(crate) fn observe_app_link_target_box(
        &mut self,
        token: &str,
        rect: [f32; 4],
        win_rect: Option<[f32; 4]>,
        tx: &mut Tx,
    ) {
        links::observe_app_link_target_box(self, token, rect, win_rect, tx);
    }
    pub(crate) fn observe_app_link_target_text(&mut self, token: &str, rect: [f32; 4], tx: &mut Tx) {
        links::observe_app_link_target_text(self, token, rect, tx);
    }
    pub(crate) fn confirm_app_link_review(&mut self, token: &str, tx: &mut Tx) {
        links::confirm_app_link_review(self, token, tx);
    }
    pub(crate) fn dismiss_app_link_review(&mut self, token: &str, tx: &mut Tx) {
        links::dismiss_app_link_review(self, token, tx);
    }

    // --- openers ---
    pub fn browser_tab_owner(&self, id: u64) -> Option<(&ServerKey, &str)> {
        openers::browser_tab_owner(self, id)
    }
    pub fn browser_tab_session(&self, id: u64) -> Option<&str> {
        openers::browser_tab_session(self, id)
    }
    pub(crate) fn browser_panel_shows(&self, server: &ServerKey, sid: &str) -> bool {
        openers::browser_panel_shows(self, server, sid)
    }
    pub fn active_browser_tab_for_session(&self, sid: &str) -> Option<u64> {
        openers::active_browser_tab_for_session(self, sid)
    }
    pub(crate) fn active_browser_tab_for_session_on(&self, server: &ServerKey, sid: &str) -> Option<u64> {
        openers::active_browser_tab_for_session_on(self, server, sid)
    }
    pub fn default_browser_tab_for_session(&self, sid: &str) -> Option<u64> {
        openers::default_browser_tab_for_session(self, sid)
    }
    pub(crate) fn append_off_checkout_side_tab(&mut self, server: &ServerKey, sid: &str, key: &str) {
        openers::append_off_checkout_side_tab(self, server, sid, key);
    }
    pub(crate) fn open_side_tab_for_owner_keeping_keyboard(&mut self, server: &ServerKey, sid: &str, key: &str) {
        openers::open_side_tab_for_owner_keeping_keyboard(self, server, sid, key);
    }
    pub fn register_existing_browser_tab(&mut self, id: u64) {
        openers::register_existing_browser_tab(self, id);
    }
    pub fn register_existing_browser_tab_for_session(&mut self, sid: &str, id: u64, steal_focus: bool) {
        openers::register_existing_browser_tab_for_session(self, sid, id, steal_focus);
    }
    pub(crate) fn register_existing_browser_tab_for_owner(
        &mut self,
        server: &ServerKey,
        sid: &str,
        id: u64,
        steal_focus: bool,
    ) {
        openers::register_existing_browser_tab_for_owner(self, server, sid, id, steal_focus);
    }
    pub fn close_browser_tab_for_session(&mut self, sid: &str, id: u64, tx: &mut Tx) {
        openers::close_browser_tab_for_session(self, sid, id, tx);
    }
    pub(crate) fn close_browser_tab_for_session_on(
        &mut self,
        server: &ServerKey,
        sid: &str,
        id: u64,
        tx: &mut Tx,
    ) {
        openers::close_browser_tab_for_session_on(self, server, sid, id, tx);
    }
    pub fn close_browser_tabs_for_session(&mut self, server: &ServerKey, sid: &str) {
        openers::close_browser_tabs_for_session(self, server, sid);
    }
    pub(crate) fn purge_browser_tab_state(&mut self, id: u64) {
        openers::purge_browser_tab_state(self, id);
    }
    pub fn forget_browser_tab(&mut self, id: u64) {
        openers::forget_browser_tab(self, id);
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_new_browser_tab_beside_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        url: &str,
        opener_id: u64,
        front: bool,
        context: ContextKind,
        driver: Option<TabDriver>,
    ) -> u64 {
        openers::open_new_browser_tab_beside_for(self, owner, sid, url, opener_id, front, context, driver)
    }
    pub(crate) fn note_browser_addressed(&mut self, id: u64) {
        openers::note_browser_addressed(self, id);
    }
    pub(crate) fn sync_browser_openers(&mut self) -> bool {
        openers::sync_browser_openers(self)
    }
    pub fn browser_tab_unnamed(&self, id: u64) -> bool {
        openers::browser_tab_unnamed(self, id)
    }

    // --- persist ---
    pub fn restore_browser_tabs(&mut self, value: &Value) -> bool {
        persist::restore_browser_tabs(self, value)
    }
    pub fn restore_browser_tabs_rest(&mut self, tabs: &Value, icons: &Value) -> bool {
        persist::restore_browser_tabs_rest(self, tabs, icons)
    }
    pub fn browser_tabs_json_where(&self, pred: &dyn Fn(&str) -> bool) -> Value {
        persist::browser_tabs_json_where(self, pred)
    }
    pub fn browser_tabs_stamp_where(&self, pred: &dyn Fn(&str) -> bool) -> Option<u64> {
        persist::browser_tabs_stamp_where(self, pred)
    }
    pub fn browser_tabs_icons_json(&self) -> Value {
        persist::browser_tabs_icons_json(self)
    }
    pub fn browser_tabs_icons_stamp(&self) -> Option<u64> {
        persist::browser_tabs_icons_stamp(self)
    }
    pub fn browser_tabs_stamp(&self) -> u64 {
        persist::browser_tabs_stamp(self)
    }

    // --- poll ---
    pub(crate) fn prune_panel_surface_tab(&self, id: u64) {
        poll::prune_panel_surface_tab(self, id);
    }
    pub(crate) fn note_closing_browser_tab_viewport(&self, pane: SessionPane, tab_id: u64) {
        poll::note_closing_browser_tab_viewport(self, from_session_pane(pane), tab_id);
    }
    pub fn sync_visible_browser_tabs(&mut self) {
        poll::sync_visible_browser_tabs(self);
    }
    pub(crate) fn browser_visibility_wake_at(&self, now: Instant, connected: bool) -> Option<Instant> {
        poll::browser_visibility_wake_at(self, now, connected)
    }
    pub fn on_browser_window_visibility(&mut self, shown: bool) {
        poll::on_browser_window_visibility(self, shown);
    }
    pub fn set_browser_window_minimized(&mut self, minimized: bool) {
        poll::set_browser_window_minimized(self, minimized);
    }
    pub fn poll_browser(&mut self) -> bool {
        poll::poll_browser(self)
    }
    pub(crate) fn poll_browser_at(&mut self, now: Instant, now_clock: f64) -> (bool, bool, bool) {
        poll::poll_browser_at(self, now, now_clock)
    }

    // --- preview ---
    pub fn browser_preview_supported(&self) -> bool {
        preview::browser_preview_supported(self)
    }
    pub(crate) fn preview_server_for(&self, sid: Option<&str>) -> Option<(ServerKey, Server)> {
        preview::preview_server_for(self, sid)
    }
    pub(crate) fn preview_server_for_owner(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
    ) -> Option<(ServerKey, Server)> {
        preview::preview_server_for_owner(self, owner, sid)
    }
    pub(crate) fn session_server_is_local(&self, sid: Option<&str>) -> bool {
        preview::session_server_is_local(self, sid)
    }
    pub(crate) fn session_server_is_local_for(&self, owner: Option<&ServerKey>, sid: Option<&str>) -> bool {
        preview::session_server_is_local_for(self, owner, sid)
    }
    pub(crate) fn browser_session_directory(&self, sid: &str) -> String {
        preview::browser_session_directory(self, sid)
    }
    pub(crate) fn browser_session_directory_for(
        &self,
        owner: Option<&ServerKey>,
        sid: &str,
        fallback_dir: Option<&str>,
    ) -> String {
        preview::browser_session_directory_for(self, owner, sid, fallback_dir)
    }
    pub(crate) fn browser_offers_workspace(&self, sid: Option<&str>) -> bool {
        preview::browser_offers_workspace(self, sid)
    }
    pub(crate) fn browser_offers_workspace_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
    ) -> bool {
        preview::browser_offers_workspace_for(self, owner, sid, fallback_dir)
    }
    pub fn resolve_preview_target(&self, sid: Option<&str>, url: &str, agent: bool) -> PreviewTarget {
        preview::resolve_preview_target(self, sid, url, agent)
    }
    pub(crate) fn resolve_preview_target_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        url: &str,
        agent: bool,
    ) -> PreviewTarget {
        preview::resolve_preview_target_for(self, owner, sid, fallback_dir, url, agent)
    }
    pub(crate) fn resolve_workspace_file_target(&self, sid: &str, rel_path: &str, agent: bool) -> PreviewTarget {
        preview::resolve_workspace_file_target(self, sid, rel_path, agent)
    }
    pub(crate) fn resolve_workspace_file_target_with_suffix(
        &self,
        owner: Option<&ServerKey>,
        sid: &str,
        fallback_dir: Option<&str>,
        rel_path: &str,
        suffix: &str,
        agent: bool,
    ) -> PreviewTarget {
        preview::resolve_workspace_file_target_with_suffix(self, owner, sid, fallback_dir, rel_path, suffix, agent)
    }
    pub(crate) fn resolve_outside_html_target(&self, sid: &str, path: &str) -> PreviewTarget {
        preview::resolve_outside_html_target(self, sid, path)
    }
    pub(crate) fn outside_html_preview(&self, sid: &str, path: &str) -> Option<(String, PreviewSpec)> {
        preview::outside_html_preview(self, sid, path)
    }
    pub fn open_workspace_preview_tab(
        &mut self,
        sid: &str,
        rel_path: &str,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
    ) -> u64 {
        preview::open_workspace_preview_tab(self, sid, rel_path, target_pane.map(from_session_pane), steal_focus)
    }
    pub fn try_open_artifact_link(&mut self, sid: &str, href: &str) -> bool {
        preview::try_open_artifact_link(self, sid, href)
    }
    pub(crate) fn insert_mock_blank_tab(&mut self, url: &str, title: &str) -> u64 {
        preview::insert_mock_blank_tab(self, url, title)
    }
    pub(crate) fn finish_opened_browser_tab_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        id: u64,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
        driver: Option<TabDriver>,
    ) -> u64 {
        preview::finish_opened_browser_tab_for(self, owner, sid, id, target_pane.map(from_session_pane), steal_focus, driver)
    }
    pub(crate) fn open_refused_with_driver_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        code: &str,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
        driver: Option<TabDriver>,
    ) -> u64 {
        preview::open_refused_with_driver_for(self, owner, sid, code, target_pane.map(from_session_pane), steal_focus, driver)
    }
    pub(crate) fn open_resolved_preview_tab(
        &mut self,
        sid: Option<&str>,
        display_url: &str,
        spec: PreviewSpec,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
        driver: Option<TabDriver>,
    ) -> u64 {
        preview::open_resolved_preview_tab(self, sid, display_url, spec, target_pane.map(from_session_pane), steal_focus, driver)
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_resolved_preview_tab_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        display_url: &str,
        spec: PreviewSpec,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
        driver: Option<TabDriver>,
    ) -> u64 {
        preview::open_resolved_preview_tab_for(self, owner, sid, display_url, spec, target_pane.map(from_session_pane), steal_focus, driver)
    }
    pub(crate) fn reopen_resolved_preview_tab(&mut self, id: u64, sid: Option<&str>, display_url: &str, spec: PreviewSpec) {
        preview::reopen_resolved_preview_tab(self, id, sid, display_url, spec);
    }
    pub(crate) fn reopen_resolved_preview_tab_for(
        &mut self,
        id: u64,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        display_url: &str,
        spec: PreviewSpec,
    ) {
        preview::reopen_resolved_preview_tab_for(self, id, owner, sid, display_url, spec);
    }
    pub(crate) fn open_refused_browser_tab(
        &mut self,
        sid: Option<&str>,
        code: &str,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
    ) -> u64 {
        preview::open_refused_browser_tab(self, sid, code, target_pane.map(from_session_pane), steal_focus)
    }
    pub(crate) fn open_refused_browser_tab_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        code: &str,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
    ) -> u64 {
        preview::open_refused_browser_tab_for(self, owner, sid, code, target_pane.map(from_session_pane), steal_focus)
    }
    pub(crate) fn attach_browser_tab_to_session_for(
        &mut self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        id: u64,
        target_pane: Option<SessionPane>,
        steal_focus: bool,
    ) {
        preview::attach_browser_tab_to_session_for(self, owner, sid, id, target_pane.map(from_session_pane), steal_focus);
    }
    pub fn normalize_browser_url_for_session(&self, sid: Option<&str>, raw: &str, agent: bool) -> Result<String, String> {
        preview::normalize_browser_url_for_session(self, sid, raw, agent)
    }
    pub(crate) fn normalize_browser_url_for_session_for(
        &self,
        owner: Option<&ServerKey>,
        sid: Option<&str>,
        fallback_dir: Option<&str>,
        raw: &str,
        agent: bool,
    ) -> Result<String, String> {
        preview::normalize_browser_url_for_session_for(self, owner, sid, fallback_dir, raw, agent)
    }
    pub(crate) fn has_pending_preview_work(&self, b: &super::super::BrowserPane) -> bool {
        preview::has_pending_preview_work(self, b)
    }
    pub(crate) fn bind_preview_tab(&mut self, tab_id: u64, sid: Option<&str>) {
        preview::bind_preview_tab(self, tab_id, sid);
    }
    pub(crate) fn bind_preview_tab_for(&mut self, tab_id: u64, owner: Option<&ServerKey>, sid: Option<&str>) {
        preview::bind_preview_tab_for(self, tab_id, owner, sid);
    }
    pub(crate) fn revoke_preview_binding(&mut self, tab_id: u64) {
        preview::revoke_preview_binding(self, tab_id);
    }
    pub(crate) fn pump_preview_fetches(&mut self) -> bool {
        preview::pump_preview_fetches(self)
    }

    // --- residency ---
    pub fn hibernate_browser_tab(&mut self, tab_id: u64) -> bool {
        residency::hibernate_browser_tab(self, tab_id)
    }
    pub(crate) fn hibernate_browser_tab_ids(&mut self, tab_ids: &[u64]) {
        residency::hibernate_browser_tab_ids(self, tab_ids);
    }
    pub(crate) fn eligible_browser_tabs_to_hibernate(&self, server: &ServerKey, sid: &str) -> Vec<u64> {
        residency::eligible_browser_tabs_to_hibernate(self, server, sid)
    }
    pub fn hibernate_browser_tabs_for_session(&mut self, server: &ServerKey, sid: &str) {
        residency::hibernate_browser_tabs_for_session(self, server, sid);
    }
    pub fn hibernate_orphaned_browser_tabs(&mut self) {
        residency::hibernate_orphaned_browser_tabs(self);
    }
    pub fn ensure_preview_binding(&mut self, tab_id: u64) {
        residency::ensure_preview_binding(self, tab_id);
    }
    pub fn wake_browser_tab(&mut self, tab_id: u64, focused: bool) -> bool {
        residency::wake_browser_tab(self, tab_id, focused)
    }
    pub fn wake_browser_tab_to_url(
        &mut self,
        tab_id: u64,
        url: &str,
        context: ContextKind,
        focused: bool,
    ) -> bool {
        residency::wake_browser_tab_to_url(self, tab_id, url, context, focused)
    }
    pub(crate) fn tick_browser_residency_at(&mut self, now: Instant, connected: bool) {
        residency::tick_browser_residency_at(self, now, connected);
    }
    pub(crate) fn browser_residency_wake_at(&self, now: Instant, connected: bool) -> Option<Instant> {
        residency::browser_residency_wake_at(self, now, connected)
    }
    pub fn drain_extension_wake_tabs(&mut self) -> bool {
        residency::drain_extension_wake_tabs(self)
    }
}