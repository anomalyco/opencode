//! Non-generic, object-safe host boundary and process-wide hooks for `workspace/servers`.
//!
//! `mod.rs`, `health.rs`, `half.rs`, `runtime.rs`, `runtime/refit.rs`, `snap.rs`, and `registry.rs` run against
//! `&dyn ServerRuntimeHost` / `&mut dyn ServerRuntimeHost` (plus lazy [`ServerEnv`] callbacks)
//! without depending on desktop `App`, `Route`, `kernel.slots`, `sidecar`, `dialog`, or
//! cross-feature callers.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::collections::BTreeSet;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use opencode_kit::client::Server as ClientServer;
use opencode_kit::model::Project;
use opencode_kit::servers::ServerKey;
use opencode_kit::servers::link::Link;
use opencode_plugin_runtime::server_sources::ServerRec;
use opencode_runtime::TabStatus;
#[cfg(not(target_arch = "wasm32"))]
use opencode_servers::ServerConn;
#[cfg(not(target_arch = "wasm32"))]
use opencode_servers::health::ProbeResult;
use rune::{Tx, Waker};
use serde_json::Value;

use super::Server;
use super::half::{Checkout, Half};
use super::health::HealthWake;
use super::runtime::TurnStamp;

/// Object-safe handle to a server's shared cross-window session data and event stream
/// (implemented by `windows::peer::ServerPeer` in the desktop adapter).
pub(crate) trait SharedServerPeer: Any {
    fn visit_user_message_ids(&self, visit: &mut dyn FnMut(&str));
}

/// Tracked cell `(id, version)` identity.
pub(crate) type CellVer = (u64, u64);

/// Untracked predicate checking whether `(server, id)` still has an open tab.
pub(crate) type OpenTabCheck<'a> = dyn Fn(&ServerKey, &str) -> bool + 'a;

/// Tri-state non-swapping readiness for a parked background server (mirrors
/// `opencode_feature_tick_cadence::background::ParkedReadiness` without a cross-feature dep).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Readiness {
    #[default]
    Idle,
    ReadyNow,
    DueAt(rune::time::Instant),
}

impl Readiness {
    #[inline]
    pub(super) fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::ReadyNow, _) | (_, Self::ReadyNow) => Self::ReadyNow,
            (Self::DueAt(a), Self::DueAt(b)) => Self::DueAt(if a <= b { a } else { b }),
            (Self::DueAt(t), Self::Idle) | (Self::Idle, Self::DueAt(t)) => Self::DueAt(t),
            (Self::Idle, Self::Idle) => Self::Idle,
        }
    }

    #[inline]
    pub(super) const fn is_ready(self) -> bool {
        matches!(self, Self::ReadyNow)
    }
}

/// Coarse active-route discriminant for `desired_stamp` (untracked).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteKind {
    Session,
    Draft,
    Other,
}

/// Untracked summary of the active window's `Source` for `active_server_semantic_stamp`.
#[derive(Clone, Copy)]
pub(crate) struct SourceSummary<'a> {
    pub(super) is_live: bool,
    pub(super) allow_send: bool,
    pub(super) is_local: bool,
    pub(super) base: &'a str,
}

/// Window-scoped cell versions shared by active and parked tab snapshot stamps (untracked).
#[derive(Clone, Copy)]
pub(crate) struct SharedStampCells {
    pub(super) tabs: CellVer,
    pub(super) pins: CellVer,
    pub(super) route: CellVer,
    pub(super) settings: CellVer,
    pub(super) new_worktree: CellVer,
    pub(super) permission_sent: CellVer,
    pub(super) menus: CellVer,
    pub(super) unread_gen: u64,
}

/// Active server vault cell versions for `tab_stamp` (untracked).
#[derive(Clone, Copy)]
pub(crate) struct ActiveServerCells {
    pub(super) sessions: CellVer,
    pub(super) projects: CellVer,
    pub(super) running: CellVer,
    pub(super) working_jobs: u64,
    pub(super) requests: CellVer,
    pub(super) pending: CellVer,
    pub(super) inboxes: CellVer,
    pub(super) synced: bool,
}

/// Parked server vault cell versions passed into `snap::is_parked_stale`.
#[derive(Clone, Copy)]
pub(super) struct ParkedSnapCells {
    pub(super) sessions: CellVer,
    pub(super) projects: CellVer,
    pub(super) running: CellVer,
    pub(super) requests: CellVer,
    pub(super) pending: CellVer,
    pub(super) inboxes: CellVer,
    pub(super) synced: bool,
}

/// Per-tab snapshot inputs gathered under one shared `MarksSnapshot`.
pub(crate) struct SessionTabProbe<'a> {
    pub(super) status: Option<TabStatus>,
    pub(super) project: Option<&'a Project>,
    pub(super) info_present: bool,
    pub(super) info_idle: bool,
    pub(super) info_archived: bool,
    pub(super) root: &'a str,
    pub(super) root_present: bool,
    pub(super) root_archived: bool,
    pub(super) marks_attention: bool,
    pub(super) marks_busy: bool,
    pub(super) marks_unread: bool,
    pub(super) family_busy: bool,
}

/// Result of resolving and probing the native `"sidecar"` slot on a worker thread.
#[cfg(not(target_arch = "wasm32"))]
pub(super) struct NativeProbeOutcome {
    pub(super) server: ClientServer,
    pub(super) result: ProbeResult,
    pub(super) pid: Option<u32>,
    pub(super) sidecar_gen: u64,
    pub(super) notice_gen: u64,
    pub(super) discovered: Option<(ClientServer, bool)>,
}

/// Process-wide storage, environment, and native sidecar callbacks used outside a window (`App`).
///
/// Supplied lazily by `super::adapter::server_env()` in PR 1/2 so `lib.rs` startup wiring stays
/// untouched.
#[derive(Clone, Copy)]
pub(super) struct ServerEnv {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) data_dir: fn() -> Option<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) demo_requested: fn() -> bool,
    pub(super) bump_plugins: fn(),
    pub(super) storage_text: fn(&str, &str) -> Option<Arc<str>>,
    pub(super) save_server_list: fn(Vec<Value>),
    pub(super) server_sources_version: fn() -> u64,
    pub(super) hidden_servers: fn() -> BTreeSet<ServerKey>,
    pub(super) hidden_servers_version: fn() -> u64,
    pub(super) sessions_structural: fn(u64, u64) -> CellVer,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) probe_sidecar: fn(ClientServer, &ServerConn, bool) -> NativeProbeOutcome,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) sidecar_published_version: fn() -> Option<u64>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) sidecar_current: fn() -> Option<ClientServer>,
}

/// Non-generic, object-safe per-window host boundary for the server registry, health poller,
/// checkout container, snapshot cache, and multi-server runtime.
pub(crate) trait ServerRuntimeHost {
    // ── Checkout & half swaps ─────────────────────────────────────────────────
    fn checkout(&self) -> &Checkout;
    fn checkout_mut(&mut self) -> &mut Checkout;
    fn checkout_mut_with_tab_check(
        &mut self,
        f: &mut dyn for<'a, 'b> FnMut(&'a mut Checkout, &'b OpenTabCheck<'b>),
    );
    fn swap_half_fields(&mut self, half: &mut Half);
    fn build_new_half(
        &mut self,
        key: &ServerKey,
        server: ClientServer,
        allow_send: bool,
        is_listed: bool,
        adopted: Option<Rc<dyn SharedServerPeer>>,
    ) -> Half;

    // ── Source, window state, registry & undo ─────────────────────────────────
    fn is_live(&self) -> bool;
    fn is_live_untracked(&self) -> bool;
    fn allow_send_untracked(&self) -> bool;
    fn source_version(&self) -> u64;
    /// Returns `source`'s untracked `(id, version)` when `contributed_plugin_servers` is backed
    /// solely by the shared `server_sources` registry, allowing `registry` snapshot caching;
    /// returns `None` to bypass caching.
    fn registry_source_cell_untracked(&self) -> Option<CellVer> {
        None
    }
    fn active_source_summary_untracked(&self) -> SourceSummary<'_>;
    fn server_base(&self) -> &str;
    fn has_no_story_stage(&self) -> bool;
    fn contributed_plugin_servers(&self) -> Vec<(String, ServerRec)>;
    fn offer_removed_server_undo(&mut self, server: Server, index: usize);

    // ── Health probing, clock & sidecar ───────────────────────────────────────
    fn clock(&self) -> f64;
    fn now_ms(&self) -> i64;
    fn health_wake_slot(&self) -> Option<&Cell<HealthWake>>;
    fn multi_server_health_visible(&self) -> bool;
    #[cfg(not(target_arch = "wasm32"))]
    fn window_id_untracked(&self) -> &str;
    #[cfg(not(target_arch = "wasm32"))]
    fn wake_window_by_id(&self, id: &str);
    fn inbox_or_window_waker(&self) -> Option<Waker>;
    fn poll_dialog(&mut self, tx: &mut Tx) -> bool;
    fn observe_sidecar_healthy(&mut self, pid: Option<u32>, version: &str, notice_gen: u64);
    #[cfg(target_arch = "wasm32")]
    fn launch_waiting(&self) -> bool;
    #[cfg(not(target_arch = "wasm32"))]
    fn is_sidecar_probe_fresh(&self, sidecar_gen: u64, from_fallback: &dyn Fn() -> bool) -> bool;
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_sidecar_notice(&mut self, tx: &mut Tx);

    // ── Snapshots & tabs ──────────────────────────────────────────────────────
    fn shared_stamp_cells(&self) -> SharedStampCells;
    fn active_server_cells(&self) -> ActiveServerCells;
    fn working_jobs_version(&self, key: &ServerKey) -> u64;
    fn sidebar_inbox_cells(&self) -> (CellVer, CellVer);
    fn nav_recent_list_sidebar_shown(&self) -> bool;
    fn active_sync_synced_untracked(&self) -> bool;
    fn server_session_tab_ids_untracked(&self, key: &ServerKey) -> Vec<String>;
    fn server_draft_tabs_untracked(&self, key: &ServerKey) -> Vec<(String, String)>;
    fn sync_server_tab_meta(&mut self, key: &ServerKey, id: &str) -> bool;
    fn visit_session_tab_snaps(
        &self,
        key: &ServerKey,
        ids: &[String],
        synced: bool,
        visit: &mut dyn FnMut(usize, SessionTabProbe<'_>),
    );
    fn project_at(&self, dir: &str) -> Option<&Project>;
    fn has_open_tab_untracked(&self, server: &ServerKey, id: &str) -> bool;
    fn tabs_cell(&self) -> CellVer;
    fn pins_cell(&self) -> CellVer;
    fn link_of(&self, server: &str) -> Link;

    // ── Session lookup & routing ──────────────────────────────────────────────
    #[cfg(not(target_arch = "wasm32"))]
    fn active_or_tab_session_server(&self, sid: &str) -> Option<ServerKey>;
    #[cfg(not(target_arch = "wasm32"))]
    fn has_tab_on_server(&self, key: &ServerKey) -> bool;
    fn has_session_untracked(&self, sid: &str) -> bool;
    fn has_tab_on_server_untracked(&self, key: &ServerKey) -> bool;
    fn settings_open_untracked(&self) -> bool;
    fn settings_pages_cell(&self) -> CellVer;
    fn route_stamp_untracked(&self) -> (CellVer, RouteKind);
    fn home_state_cell(&self) -> CellVer;
    fn settings_per_server_key(&self) -> Option<ServerKey>;
    fn route_desired_server(&self) -> ServerKey;

    // ── Peer lifecycle, turn scope, switching & background poll ───────────────
    fn turn_stamp_slot(&self) -> &TurnStamp;
    fn turn_stamp_slot_mut(&mut self) -> &TurnStamp;
    #[cfg(not(target_arch = "wasm32"))]
    fn has_window_id_untracked(&self) -> bool;
    fn peer_enter(&mut self);
    fn peer_leave(&mut self);
    fn peer_stash(&mut self);
    fn peer_unstash(&mut self);
    fn sync_shown(&self);
    fn prepare_server_switch(&self);
    fn finish_server_switch(&mut self);
    fn retry_sidecar_plugins_if_failed(&mut self, key: &ServerKey);
    fn leave_server_peer(&mut self, key: &ServerKey);
    fn forget_parked_server(&mut self, key: &ServerKey, old_base: &str);
    /// `key`'s half is new: what the server last listed shows in it until the server answers.
    fn restore_saved_list(&mut self, key: &ServerKey);
    fn launch_is_probing(&self, key: &str) -> bool;
    fn peer_reading(&self) -> Box<dyn Any>;
    fn peer_leave_and_touch_server(&mut self);
    fn peer_keep_reading(&mut self, reading: Box<dyn Any>);
    fn clear_launch_shown_read(&mut self);
    fn forget_server_caches(&mut self, key: &ServerKey, old_base: &str);
    fn launch_has_waiting_untracked(&self) -> bool;
    fn launch_is_waiting_untracked(&self, key: &str) -> bool;
    fn start_waiting_server(&mut self, tx: &mut Tx);
    fn cancel_bg_servers_wake(&mut self, tx: &mut Tx);
    fn can_throttle(&self) -> bool;
    fn bg_servers_in_throttle_window(&mut self, now: f64, tx: &mut Tx) -> bool;
    fn sidebar_inbox_redraw_untracked(&self) -> bool;
    fn parked_wake_seq(&self) -> u64;
    fn parked_half_readiness(
        &self,
        half: &Half,
        key: &ServerKey,
        now: f64,
        now_ms: i64,
        now_inst: rune::time::Instant,
    ) -> Readiness;
    fn should_poll_bg_servers(
        &mut self,
        now: f64,
        now_inst: rune::time::Instant,
        readiness: Readiness,
        wake_seq: u64,
        tx: &mut Tx,
    ) -> bool;
    fn bg_server_cursor_slot(&mut self) -> &Cell<usize>;
    fn start_waiting_on_server(&mut self, key: &ServerKey, tx: &mut Tx);
    fn stream_slice_exhausted(&self) -> bool;
    fn poll_background_on_server(&mut self, key: &ServerKey, tx: &mut Tx) -> bool;
    fn rearm_parked_stops(&self, tx: &mut Tx);
    fn run_per_server_systems(&mut self, tx: &mut Tx) -> bool;
}

const _: Option<&dyn ServerRuntimeHost> = None;
const _: Option<&dyn SharedServerPeer> = None;
