//! Desktop host adapter implementing [`ServerRuntimeHost`] for [`App`], supplying process-wide
//! [`ServerEnv`] callbacks and concrete `App` forwarding entrypoints for
//! `workspace/servers/{mod,health,half,runtime,snap,registry}.rs`.
//!
//! Checkout swap/readiness/snapshot helpers live in [`checkout`], desktop-typed `Half` fields
//! and `Checkout` helpers live in [`half_ext`], and native sidecar probe discovery / `SidecarHost`
//! live in [`sidecar`].

#![forbid(unsafe_code)]

mod checkout;
mod half_ext;
#[cfg(not(target_arch = "wasm32"))]
mod sidecar;

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_kit::client::Server as ClientServer;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_kit::servers::link::Link;
use opencode_plugin_runtime::server_sources::ServerRec;
use rune::{Tracked, Tx, Waker};
use serde_json::Value;

pub use checkout::with_server;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use checkout::{all_cache_refs, live_server_for_key, same_cache_refs, visit_parked_stores};
pub(crate) use checkout::{
    runtime_drop_peer, runtime_keep_peer, runtime_peer, with_server_no_snap,
};
pub(crate) use half_ext::{with_parked_browser_rpc_data, with_parked_session_data};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use sidecar::init_sidecar;

use super::Server;
use super::half::{Checkout, Half};
use super::health::{self, HealthWake};
use super::host::{
    ActiveServerCells, CellVer, OpenTabCheck, Readiness, RouteKind, ServerEnv, ServerRuntimeHost,
    SessionTabProbe, SharedServerPeer, SharedStampCells, SourceSummary,
};
use super::runtime::TurnStamp;
use super::{machine, registry, runtime, snap};
use crate::tick::ParkedReadiness;
use crate::windows::peer;
use crate::{App, Route, Source};

pub(super) fn server_env() -> ServerEnv {
    ServerEnv {
        #[cfg(not(target_arch = "wasm32"))]
        data_dir: crate::dirs::data,
        #[cfg(not(target_arch = "wasm32"))]
        demo_requested: crate::demo::requested,
        bump_plugins: crate::plugin_host::bump,
        storage_text: crate::storage::text,
        save_server_list: |list| {
            crate::storage::update("opencode.global.dat", "server", |m| {
                m.insert("list".into(), Value::Array(list));
            });
        },
        server_sources_version: crate::plugin_host::server_sources::version,
        hidden_servers: crate::projects::home::hidden,
        hidden_servers_version: crate::projects::home::store_version,
        sessions_structural: crate::session_cost::sessions_structural_version_cell,
        #[cfg(not(target_arch = "wasm32"))]
        probe_sidecar: sidecar::probe_native,
        #[cfg(not(target_arch = "wasm32"))]
        sidecar_published_version: || {
            super::sidecar::managed().then(super::sidecar::published_version)
        },
        #[cfg(not(target_arch = "wasm32"))]
        sidecar_current: super::sidecar::current,
    }
}

#[inline]
fn slot_cell<T: 'static>(s: &App, id: &'static opencode_kernel::Slot<T>) -> CellVer {
    (s.kernel.slots.cell_id(id), s.kernel.slots.version(id))
}

#[inline]
fn from_readiness(r: Readiness) -> ParkedReadiness {
    match r {
        Readiness::Idle => ParkedReadiness::Idle,
        Readiness::ReadyNow => ParkedReadiness::ReadyNow,
        Readiness::DueAt(due) => ParkedReadiness::DueAt(due),
    }
}

fn start_waiting(s: &mut App, tx: &mut Tx) {
    crate::tick::ensure_wrapped_inbox_wake(s);
    App::open_outbox(s);
    crate::launch::start(s, tx);
}

impl ServerRuntimeHost for App {
    fn checkout(&self) -> &Checkout {
        &self.checkout
    }

    fn checkout_mut(&mut self) -> &mut Checkout {
        &mut self.checkout
    }

    fn checkout_mut_with_tab_check(
        &mut self,
        f: &mut dyn for<'a, 'b> FnMut(&'a mut Checkout, &'b OpenTabCheck<'b>),
    ) {
        let tabs = Tracked::untracked(&self.tabs);
        let pins = self.kernel.slots.try_untracked(&crate::tabs::pins::PINS);
        f(&mut self.checkout, &|srv, id| {
            tabs.iter().any(|t| t.server == *srv && t.id == id)
                || pins.is_some_and(|p| p.doc.is_pinned_on(srv, id))
        });
    }

    fn swap_half_fields(&mut self, half: &mut Half) {
        checkout::swap_half_fields(self, half);
    }

    fn build_new_half(
        &mut self,
        key: &ServerKey,
        server: ClientServer,
        allow_send: bool,
        is_listed: bool,
        adopted: Option<Rc<dyn SharedServerPeer>>,
    ) -> Half {
        checkout::build_new_half(self, key, server, allow_send, is_listed, adopted)
    }

    fn is_live(&self) -> bool {
        App::live(self)
    }

    fn is_live_untracked(&self) -> bool {
        matches!(Tracked::untracked(&self.source), Source::Live { .. })
    }

    fn allow_send_untracked(&self) -> bool {
        matches!(
            *Tracked::untracked(&self.source),
            Source::Live {
                allow_send: true,
                ..
            }
        )
    }

    fn source_version(&self) -> u64 {
        Tracked::version(&self.source)
    }

    fn registry_source_cell_untracked(&self) -> Option<CellVer> {
        Some(snap::cell(&self.source))
    }

    fn active_source_summary_untracked(&self) -> SourceSummary<'_> {
        match Tracked::untracked(&self.source) {
            Source::Live {
                server, allow_send, ..
            } => SourceSummary {
                is_live: true,
                allow_send: *allow_send,
                is_local: server.is_local(),
                base: server.base.as_str(),
            },
            Source::Fixture => SourceSummary {
                is_live: false,
                allow_send: false,
                is_local: false,
                base: "",
            },
        }
    }

    fn server_base(&self) -> &str {
        App::server_base(self)
    }

    fn has_no_story_stage(&self) -> bool {
        self.fixture_run.stage.is_none()
    }

    fn contributed_plugin_servers(&self) -> Vec<(String, ServerRec)> {
        crate::plugin_host::contributed_servers(self)
            .into_iter()
            .filter(|c| !c.by_address() && c.rec.listed)
            .map(|c| (c.key, c.rec))
            .collect()
    }

    fn offer_removed_server_undo(&mut self, server: Server, index: usize) {
        crate::undo::offer(
            self,
            opencode_i18n::t!("rune.undo.serverRemoved"),
            crate::undo::Undoable::Server { server, index },
        );
    }

    fn clock(&self) -> f64 {
        *self.clock
    }

    fn now_ms(&self) -> i64 {
        *self.now_ms
    }

    fn health_wake_slot(&self) -> Option<&Cell<HealthWake>> {
        self.kernel.slots.try_untracked(&health::HEALTH_WAKE)
    }

    fn multi_server_health_visible(&self) -> bool {
        let sl = &self.kernel.slots;
        *Tracked::untracked(&self.route) == Route::Home
            || self.settings_open_untracked()
            || Tracked::untracked(&self.window).is_settings()
            || super::dialog::is_open(self)
            || super::connect_screen::should_show(self)
            || sl.try_untracked(&crate::switcher::SWITCHER).is_some_and(|sw| sw.is_open())
            || sl.try_untracked(&crate::project_switcher::PROJECT_SWITCHER).is_some_and(|ps| ps.is_open())
            || sl.try_untracked(&crate::projects::HOME_STATE)
                .is_some_and(|h| !matches!(h.browser, crate::projects::home::Browser::Closed))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn window_id_untracked(&self) -> &str {
        Tracked::untracked(&self.window).id.as_str()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn wake_window_by_id(&self, id: &str) {
        if let Some(app) = crate::windows::app_handle_of(id) {
            app.wake();
        }
    }

    fn inbox_or_window_waker(&self) -> Option<Waker> {
        self.launch
            .inbox_wake
            .clone()
            .or_else(|| (*self.waker).clone())
    }

    fn poll_dialog(&mut self, tx: &mut Tx) -> bool {
        super::dialog::poll(self, tx)
    }

    fn observe_sidecar_healthy(&mut self, pid: Option<u32>, version: &str, notice_gen: u64) {
        #[cfg(not(target_arch = "wasm32"))]
        super::sidecar::observe_running_service(pid, version, notice_gen);
        #[cfg(target_arch = "wasm32")]
        let _ = (pid, notice_gen);
        crate::plugin_host::servers::set_own_version(self, version);
    }

    #[cfg(target_arch = "wasm32")]
    fn launch_waiting(&self) -> bool {
        crate::launch::waiting(self)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_sidecar_probe_fresh(&self, sidecar_gen: u64, from_fallback: &dyn Fn() -> bool) -> bool {
        sidecar_gen == super::sidecar::published_version()
            && !(from_fallback() && super::sidecar::managed() && super::sidecar::is_starting())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn poll_sidecar_notice(&mut self, tx: &mut Tx) {
        super::sidecar::poll_notice(self, tx);
    }

    fn shared_stamp_cells(&self) -> SharedStampCells {
        SharedStampCells {
            tabs: snap::cell(&self.tabs),
            pins: slot_cell(self, &crate::tabs::pins::PINS),
            route: snap::cell(&self.route),
            settings: snap::cell(&self.settings),
            new_worktree: slot_cell(self, &crate::new_worktree::NEW_WORKTREE),
            permission_sent: slot_cell(self, &crate::permission::PERMISSION_SENT),
            menus: slot_cell(self, &crate::session_menu::MENUS),
            unread_gen: crate::session_menu::unread::current_generation(),
        }
    }

    fn active_server_cells(&self) -> ActiveServerCells {
        ActiveServerCells {
            sessions: crate::session_cost::sessions_structural_version(self),
            projects: snap::cell(&self.projects),
            running: snap::cell(&self.running),
            working_jobs: App::working_jobs_version(self, self.checkout.active_untracked()),
            requests: snap::cell(&self.requests),
            pending: snap::cell(&self.pending),
            inboxes: snap::cell(&self.inboxes),
            synced: Tracked::untracked(&self.stops).active_sync.synced(),
        }
    }

    fn working_jobs_version(&self, key: &ServerKey) -> u64 {
        App::working_jobs_version(self, key)
    }

    fn sidebar_inbox_cells(&self) -> (CellVer, CellVer) {
        (
            snap::cell(self.sidebar_inbox.state_tracked()),
            snap::cell(&self.sidebar_inbox.branches),
        )
    }

    fn nav_recent_list_sidebar_shown(&self) -> bool {
        self.settings.new_navigation.recent_list() && App::shows_sidebar(self)
    }

    fn active_sync_synced_untracked(&self) -> bool {
        Tracked::untracked(&self.stops).active_sync.synced()
    }

    fn server_session_tab_ids_untracked(&self, key: &ServerKey) -> Vec<String> {
        let mut ids: Vec<String> = Tracked::untracked(&self.tabs)
            .iter()
            .filter(|t| !t.is_draft() && t.server == *key)
            .map(|t| t.id.clone())
            .collect();
        if let Some(pins) = self.kernel.slots.try_untracked(&crate::tabs::pins::PINS) {
            for r in pins.doc.refs() {
                if r.server == *key && !ids.iter().any(|id| id == &r.session_id) {
                    ids.push(r.session_id.clone());
                }
            }
        }
        ids
    }

    fn server_draft_tabs_untracked(&self, key: &ServerKey) -> Vec<(String, String)> {
        Tracked::untracked(&self.tabs)
            .iter()
            .filter(|t| t.is_draft() && t.server == *key)
            .map(|t| (t.id.clone(), t.directory.clone()))
            .collect()
    }

    fn sync_server_tab_meta(&mut self, key: &ServerKey, id: &str) -> bool {
        if let Some((title, dir)) =
            App::session(self, id).map(|i| (i.title.to_string(), i.directory.clone()))
            && Tracked::untracked(&self.tabs)
                .iter()
                .any(|t| t.id == id && t.server == *key && (t.title != title || t.directory != dir))
            && let Some(t) = self
                .tabs
                .iter_mut()
                .find(|t| t.id == id && t.server == *key)
        {
            t.title = title;
            t.directory = dir;
            return true;
        }
        false
    }

    fn visit_session_tab_snaps(
        &self,
        key: &ServerKey,
        ids: &[String],
        synced: bool,
        visit: &mut dyn FnMut(usize, SessionTabProbe<'_>),
    ) {
        checkout::visit_session_tab_snaps(self, key, ids, synced, visit);
    }

    fn project_at(&self, dir: &str) -> Option<&Project> {
        App::project_at(self, dir)
    }

    fn has_open_tab_untracked(&self, server: &ServerKey, id: &str) -> bool {
        Tracked::untracked(&self.tabs)
            .iter()
            .any(|t| t.server == *server && t.id == id)
            || self
                .kernel
                .slots
                .try_untracked(&crate::tabs::pins::PINS)
                .is_some_and(|p| p.doc.is_pinned_on(server, id))
    }

    fn tabs_cell(&self) -> CellVer {
        snap::cell(&self.tabs)
    }

    fn pins_cell(&self) -> CellVer {
        slot_cell(self, &crate::tabs::pins::PINS)
    }

    fn link_of(&self, server: &str) -> Link {
        crate::reconnect::link_of(self, server)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn active_or_tab_session_server(&self, sid: &str) -> Option<ServerKey> {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == sid && !t.is_draft()) {
            return Some(tab.server.clone());
        }
        if let Route::Session { id, server } = &*self.route
            && id == sid
        {
            return Some(server.clone());
        }
        if App::session(self, sid).is_some() {
            return Some(runtime::active_host(self).clone());
        }
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn has_tab_on_server(&self, key: &ServerKey) -> bool {
        self.tabs.iter().any(|t| t.server == *key)
    }

    fn has_session_untracked(&self, sid: &str) -> bool {
        App::session_untracked(self, sid).is_some()
    }

    fn has_tab_on_server_untracked(&self, key: &ServerKey) -> bool {
        Tracked::untracked(&self.tabs)
            .iter()
            .any(|t| t.server == *key)
    }

    fn settings_open_untracked(&self) -> bool {
        self.kernel
            .slots
            .untracked(&crate::settings::SETTINGS_SCREEN)
            .is_open()
    }

    fn settings_pages_cell(&self) -> CellVer {
        slot_cell(self, &crate::settings::SETTINGS_PAGES)
    }

    fn route_stamp_untracked(&self) -> (CellVer, RouteKind) {
        let kind = match Tracked::untracked(&self.route) {
            Route::Session { .. } => RouteKind::Session,
            Route::Draft(_) => RouteKind::Draft,
            Route::Home | Route::Automations => RouteKind::Other,
        };
        (snap::cell(&self.route), kind)
    }

    fn home_state_cell(&self) -> CellVer {
        slot_cell(self, &crate::projects::HOME_STATE)
    }

    fn settings_per_server_key(&self) -> Option<ServerKey> {
        if !App::settings_open(self) {
            return None;
        }
        let sp = self.kernel.slots.get(&crate::settings::SETTINGS_PAGES);
        sp.page.per_server().then(|| sp.server.key.clone())
    }

    fn route_desired_server(&self) -> ServerKey {
        match &*self.route {
            Route::Session { server, .. } => server.clone(),
            Route::Draft(id) => self
                .tabs
                .iter()
                .find(|t| t.id == *id)
                .map_or_else(|| crate::projects::home::server(self), |t| t.server.clone()),
            Route::Home | Route::Automations => crate::projects::home::server(self),
        }
    }

    fn turn_stamp_slot(&self) -> &TurnStamp {
        self.kernel.slots.untracked(&runtime::TURN_STAMP)
    }

    fn turn_stamp_slot_mut(&mut self) -> &TurnStamp {
        self.kernel
            .slots
            .get_or_default_untracked(&runtime::TURN_STAMP)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn has_window_id_untracked(&self) -> bool {
        !Tracked::untracked(&self.window).id.is_empty()
    }

    fn peer_enter(&mut self) {
        peer::enter(self);
    }

    fn peer_leave(&mut self) {
        peer::leave(self);
    }

    fn peer_stash(&mut self) {
        peer::stash(self);
    }

    fn peer_unstash(&mut self) {
        peer::unstash(self);
    }

    fn sync_shown(&self) {
        crate::windows::sync_shown(self);
    }

    fn prepare_server_switch(&self) {
        crate::plugin_host::dormant::bump_goal_epoch(self);
        self.pages.set_active(None);
    }

    fn finish_server_switch(&mut self) {
        crate::start_location::cancel_pending_new_session(self);
        crate::surfaces::split::on_server_switch(self);
        if matches!(
            &*self.source,
            Source::Live {
                requests: Some(_),
                ..
            }
        ) {
            crate::subagents::jobs::list_all(self);
        }
    }

    fn retry_sidecar_plugins_if_failed(&mut self, key: &ServerKey) {
        crate::plugin_host::retry_sidecar_plugins_if_failed(self, key);
    }

    fn leave_server_peer(&mut self, key: &ServerKey) {
        let _ = with_server(self, key, peer::leave_server);
    }

    fn forget_parked_server(&mut self, key: &ServerKey, old_base: &str) {
        self.launch.forget(key.as_str());
        self.services.server_links.forget(key.as_str());
        App::forget_server_caches(self, key, old_base);
    }

    fn restore_saved_list(&mut self, key: &ServerKey) {
        let _ = with_server(self, key, crate::launch::saved_list::restore);
    }

    fn launch_is_probing(&self, key: &str) -> bool {
        matches!(
            self.launch.phase(key),
            Some(crate::launch::Phase::Probing { .. })
        )
    }

    fn peer_reading(&self) -> Box<dyn Any> {
        Box::new(peer::reading(self))
    }

    fn peer_leave_and_touch_server(&mut self) {
        peer::leave_and_touch_server(self);
    }

    fn peer_keep_reading(&mut self, reading: Box<dyn Any>) {
        let Ok(reading) = reading.downcast::<peer::Reading>() else {
            unreachable!("ServerRuntimeHost::peer_keep_reading passed foreign type");
        };
        peer::keep_reading(self, *reading);
    }

    fn clear_launch_shown_read(&mut self) {
        self.launch.shown_read = None;
    }

    fn forget_server_caches(&mut self, key: &ServerKey, old_base: &str) {
        App::forget_server_caches(self, key, old_base);
    }

    fn launch_has_waiting_untracked(&self) -> bool {
        Tracked::untracked(&self.launch).has_waiting()
    }

    fn launch_is_waiting_untracked(&self, key: &str) -> bool {
        Tracked::untracked(&self.launch)
            .phase(key)
            .is_some_and(|p| matches!(p, crate::launch::Phase::Waiting { .. }))
    }

    fn start_waiting_server(&mut self, tx: &mut Tx) {
        start_waiting(self, tx);
    }

    fn cancel_bg_servers_wake(&mut self, tx: &mut Tx) {
        crate::tick::cancel_bg_servers_wake(self, tx);
    }

    fn can_throttle(&self) -> bool {
        crate::tick::can_throttle(self)
    }

    fn bg_servers_in_throttle_window(&mut self, now: f64, tx: &mut Tx) -> bool {
        crate::tick::bg_servers_in_throttle_window(self, now, tx)
    }

    fn sidebar_inbox_redraw_untracked(&self) -> bool {
        self.sidebar_inbox.state_untracked().redraw
    }

    fn parked_wake_seq(&self) -> u64 {
        crate::tick::parked_wake_seq(self)
    }

    fn parked_half_readiness(
        &self,
        half: &Half,
        key: &ServerKey,
        now: f64,
        now_ms: i64,
        now_inst: rune::time::Instant,
    ) -> Readiness {
        checkout::parked_half_readiness(self, half, key, now, now_ms, now_inst)
    }

    fn should_poll_bg_servers(
        &mut self,
        now: f64,
        now_inst: rune::time::Instant,
        readiness: Readiness,
        wake_seq: u64,
        tx: &mut Tx,
    ) -> bool {
        crate::tick::should_poll_bg_servers(
            self,
            now,
            now_inst,
            from_readiness(readiness),
            wake_seq,
            tx,
        )
    }

    fn bg_server_cursor_slot(&mut self) -> &Cell<usize> {
        self.kernel
            .slots
            .get_or_default_untracked(&runtime::BG_SERVER_CURSOR)
    }

    fn start_waiting_on_server(&mut self, key: &ServerKey, tx: &mut Tx) {
        let _ = with_server(self, key, |s| start_waiting(s, tx));
    }

    fn stream_slice_exhausted(&self) -> bool {
        crate::incoming::stream_slice_exhausted(self)
    }

    fn poll_background_on_server(&mut self, key: &ServerKey, tx: &mut Tx) -> bool {
        checkout::with_server_inner(self, key, false, |s| runtime::background(s, key, tx))
            .unwrap_or(false)
    }

    fn rearm_parked_stops(&self, tx: &mut Tx) {
        crate::tick::rearm_parked_stops(self, tx);
    }

    fn run_per_server_systems(&mut self, tx: &mut Tx) -> bool {
        checkout::run_per_server_systems(self, tx)
    }
}

impl App {
    /// The server the window works against, when it isn't the app's own (a plugin's `<plugin>:<id>`,
    /// an added server's address): what plugins see as the current server.
    pub fn server_key(&self) -> Option<String> {
        let here = runtime::active_host(self);
        (!here.is_sidecar()).then(|| here.as_str().to_owned())
    }
}

// ── Concrete `App` forwarding entrypoints ─────────────────────────────────────

pub fn add(s: &mut App, server: machine::Saved) {
    super::add_saved(server, Some(Box::new(s.deliverer())));
}
pub fn remove_offering(s: &mut App, url: &str) {
    super::remove_offering_host(s, url);
}

pub fn health_retry(s: &App, tx: &mut Tx) -> Option<u64> {
    health::retry_host(s, tx)
}
pub fn health_retry_quiet(s: &App, tx: &mut Tx) {
    health::retry_quiet_host(s, tx);
}
pub fn health_nudge(s: &App, key: &ServerKey, tx: &mut Tx) {
    health::nudge_host(s, key, tx);
}
pub fn health_streaming(s: &App, key: &ServerKey, up: bool, tx: &mut Tx) {
    health::streaming_host(s, key, up, tx);
}
pub fn health_poll(s: &mut App, tx: &mut Tx) -> bool {
    health::poll_host(s, tx)
}
pub fn health_on_visibility(s: &App, shown: bool, tx: &mut Tx) {
    health::on_visibility_host(s, shown, tx);
}

pub fn registry_list(s: &App) -> Vec<registry::Entry> {
    registry::list_host(s)
}
pub fn registry_visible(s: &App) -> Vec<registry::Entry> {
    registry::visible_host(s)
}
pub fn registry_is_hidden(s: &App, key: &ServerKey) -> bool {
    registry::is_hidden_host(s, key)
}
pub fn registry_can_hide(s: &App, key: &ServerKey) -> bool {
    registry::can_hide_host(s, key)
}
pub fn registry_label_of(s: &App, key: &ServerKey) -> String {
    registry::label_of_host(s, key)
}
pub fn registry_tag_of(s: &App, key: &ServerKey) -> Option<String> {
    registry::tag_of_host(s, key)
}

pub fn runtime_active(s: &App) -> &ServerKey {
    runtime::active_host(s)
}
pub fn runtime_bind(s: &mut App, server: ClientServer) -> ClientServer {
    runtime::bind_host(s, server)
}
pub fn runtime_desired(s: &App) -> ServerKey {
    runtime::desired_host(s)
}
pub fn runtime_enter(s: &mut App) {
    runtime::enter_host(s);
}
pub fn runtime_leave(s: &mut App) {
    runtime::leave_host(s);
}
pub fn runtime_leave_all(s: &mut App) {
    runtime::leave_all_host(s);
}
pub fn runtime_list_saved(s: &mut App) {
    runtime::list_saved_host(s);
}
pub fn runtime_moved(s: &mut App, server: &ClientServer) {
    runtime::moved_host(s, server);
}
pub fn runtime_switch(s: &mut App, key: &ServerKey) {
    runtime::switch_host(s, key);
}
pub fn runtime_poll(s: &mut App, tx: &mut Tx) -> bool {
    runtime::poll_host(s, tx)
}
pub fn runtime_poll_background(s: &mut App, tx: &mut Tx) -> bool {
    runtime::poll_background_host(s, tx)
}
