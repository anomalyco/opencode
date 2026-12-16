//! Pure-Rust desktop driver for the OpenCode server's `experimental.browser` v4 RPC protocol
//! (`packages/gui-plugins/src/browser/{pane,pane-machine,machine,model}.ts`, `PRE-08` `#63500`).
//!
//! Lives in `StateSlots` (`BROWSER_RPC`, zero fields on `struct App`), wakes zero plugin VMs, and
//! keeps every session's tab namespace (`tab_<uuid>`) isolated by construction.

mod agent_tabs;
mod comes_back;
mod effects;
mod exec;
pub mod express;
mod frames;
mod hold;
mod idle_prune;
mod pending_previews;
pub(super) mod reconcile;
mod router;
mod session;
mod stamp;
mod start_gate;
mod suppression;
pub(crate) mod diag_log;
mod tunnel;
mod workers;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, Sender};

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::browser_rpc::{
    AttachEffect, AttachEvent, AttachOutcome, Command, Outcome, RpcCallError, RpcCallErrorKind,
    decode_control,
    failure_code,
};
use opencode_kit::client::Server;
use opencode_kit::servers::ServerKey;
use rune::{Tx, Waker, time::Instant};
use serde_json::Value;

pub use self::agent_tabs::{find_reusable_agent_tab, note_agent_nav, note_agent_opened_tab, on_descendant_removed, on_execution_ended, on_execution_started, on_user_selected_tab, tab_user_takeovers};
pub use self::comes_back::{on_browser_plugin_changed, on_location_shutdown, person_came};
use self::effects::{PollGuard, PollGuardEffect, PollScope, apply_batch_effects};
/// True when `browser.poll` ingested CDP events, dropped events, or advanced the renderer epoch
/// earlier in this same tick (even if `browser.poll` returned `changed == false`), preventing
/// `SKIP_BROWSER_RPC_QUIET` from deferring same-tick CDP delivery.
#[inline]
pub(crate) fn has_same_tick_browser_events(app: &App) -> bool {
    if !app.live() || !app.browser_rpc_enabled() {
        return false;
    }
    let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    host.has_cdp_events()
        || host.cdp_events_dropped() > st.router.last_logged_cdp_drops
        || host.renderer_epoch() != st.last_renderer_epoch
}
pub use self::exec::wake::{is_tab_or_session_busy, on_tab_closed, on_tab_hibernated};
use self::reconcile::{reconcile_sessions, resolve_server, same_handle, session_running_on};
pub(crate) use self::reconcile::has_active_rpc_work;
pub use self::reconcile::{dispose_all, on_server_replaced};
pub(crate) use self::session::trim_cold_captures;
use self::session::SessionAttachment;
pub use self::tunnel::{grant_remote_navigation, grant_remote_navigation_for};
pub use self::start_gate::hold_start_gate;
use self::start_gate::{StartWaiter, drain_start_waiters};
use self::suppression::{maybe_start_capability_probe, server_suppressed, session_suppressed, sync_mcp_suppression};
use crate::{App, Source};

pub static BROWSER_RPC: Slot<BrowserRpcState> = Slot::new();

pub struct BrowserRpcFeature;

impl Feature<App> for BrowserRpcFeature {
    fn id(&self) -> &'static str {
        "browser-rpc"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&BROWSER_RPC);
        builder.add_setup("browser_rpc.waker", |s, w| {
            s.kernel.slots.get_mut(&BROWSER_RPC).waker = Some(w);
        });
        builder
            .schedule(crate::tick::stage::REACT_PANELS, "browser_rpc.poll", |s, _, tx| {
                poll(s, tx)
            })
            .after("browser.poll");
    }
}

pub(super) enum WorkerMsg {
    AttachEnded {
        server_key: ServerKey,
        session_id: String,
        generation: u64,
        attempt: u64,
        outcome: AttachOutcome,
    },
    /// The session's Location answered its plugin list (`AttachEffect::ListPlugins`): `any` when it names a plugin.
    PluginsListed { server_key: ServerKey, session_id: String, generation: u64, attempt: u64, any: bool },
    /// Prewarmed binary WebSocket stream connected and now owns attachment liveness (`opencode#66217`).
    StreamActivated { server_key: ServerKey, session_id: String, attempt: u64 },
    /// Liveness-owning binary WebSocket stream closed or was replaced (`opencode#66217`).
    StreamEnded { server_key: ServerKey, session_id: String, attempt: u64, replaced: bool, reason: String },
    CommandFetched {
        server_key: ServerKey,
        session_id: String,
        connection_id: String,
        request_id: String,
        result: Result<Command, RpcCallError>,
    },
    ProbeEnded {
        server_key: ServerKey,
        server: Server,
        generation: u64,
        supported: Option<bool>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServerRpcVerdict {
    Probing,
    Supported,
    LegacyAllowed,
    TransientError,
}

type LiveTabsCache = Option<((u64, u64), (u64, u32))>;

pub struct BrowserRpcState {
    sessions: BTreeMap<(ServerKey, String), SessionAttachment>,
    /// Cold stash of `host_id -> tab_<uuid>` wire tab IDs preserved when an offscreen idle
    /// session owning only hibernated tabs is pruned; cleaned on tab/session close.
    preserved_wire_tabs: BTreeMap<(ServerKey, String), BTreeMap<u64, String>>,
    /// Cold stash of desktop-owned captures preserved across idle pruning so offscreen captures
    /// never pin a `browser-rpc-attach` OS thread; restored on lazy re-attach and trimmed on rest.
    preserved_captures: BTreeMap<(ServerKey, String), session::PreservedSessionCaptures>,
    /// Sessions that attach while they stay open: the ones the person routed into on this window,
    /// and the ones that ran in a tab nobody had opened (`comes_back::unopened`).
    routed_sessions: BTreeSet<(ServerKey, String)>,
    /// The session on screen at the last poll: a change is the person coming to a session.
    on_screen: Option<(ServerKey, String)>,
    /// Starts whose `POST /api/session` returned (`Incoming::PromptGate`), so `attach` never races
    /// the create into `Blocked::Missing`. Pruned once the start leaves `app.queue.starts`.
    created_starts: BTreeSet<(ServerKey, String)>,
    /// New-session starts holding their one prompt (`start_gate.rs`).
    start_waiters: Vec<StartWaiter>,
    sse_connected: BTreeMap<ServerKey, bool>,
    /// Per-server endpoint capability verdict (`LegacyAllowed` stays sticky across empty
    /// sessions/tab close/slow SSE until reconnect or `plugin.updated`).
    server_verdicts: BTreeMap<ServerKey, (Server, u64, ServerRpcVerdict)>,
    probe_gen: u64,
    mcp_suppressed: BTreeMap<ServerKey, (Server, BTreeSet<String>)>,
    tunnels: tunnel::RemoteTunnelManager,
    worker_tx: Sender<WorkerMsg>,
    pub(super) worker_rx: Receiver<WorkerMsg>,
    /// Single buffered worker completion peeked when a bounded poll slice hits its budget.
    pub(super) held_worker_msg: Option<WorkerMsg>,
    /// Reusable reconcile scratch maps avoiding per-reconcile `BTreeMap`/`String` churn.
    reconcile_scratch: std::cell::RefCell<reconcile::ReconcileScratch>,
    waker: Option<Waker>,
    next_diag_scope: u64,
    ref_counter: u64,
    pub(super) last_renderer_epoch: u64,
    /// App-wide single active trace owner (`Some(host_id)` while tracing; official `shared.trace`).
    pub(super) active_trace_host: Option<u64>,
    router: router::EventRouter,
    holds: hold::RpcHoldManager,
    agent_tabs: agent_tabs::AgentTabTracker,
    wake: std::cell::Cell<hold::RpcWake>,
    idle_sweep: std::cell::Cell<idle_prune::IdleSweepState>,
    reconcile_stamp: std::cell::Cell<Option<stamp::ReconcileStamp>>,
    tabs_sync_stamp: std::cell::Cell<Option<stamp::TabsSyncStamp>>,
    session_summary: std::cell::Cell<Option<(u64, stamp::SessionSummary)>>,
    live_tabs_cache: std::cell::Cell<LiveTabsCache>,
    holds_quiet_cache: std::cell::Cell<Option<(stamp::HoldsQuietStamp, Option<Instant>)>>,
    holds_busy_cache: std::cell::Cell<Option<stamp::HoldsBusyCache>>,
    /// Untracked re-entrancy guard while `sessions` is moved out (`poll` / `apply_batch_effects`).
    poll_guard: std::cell::Cell<PollGuard>,
    /// Narrow `Tracked` cell bumped only when UI-visible RPC ownership or suppression changes,
    /// isolating UI readers from internal poll/command/CDP/timer ticks on `BROWSER_RPC`.
    ui_tracked: rune::Tracked<()>,
    ui_digest: std::cell::Cell<u64>,
}

impl Default for BrowserRpcState {
    fn default() -> Self {
        let (worker_tx, worker_rx) = mpsc::channel();
        let st = Self {
            sessions: BTreeMap::new(), preserved_wire_tabs: BTreeMap::new(),
            preserved_captures: BTreeMap::new(),
            routed_sessions: BTreeSet::new(), on_screen: None,
            created_starts: BTreeSet::new(), start_waiters: Vec::new(), sse_connected: BTreeMap::new(),
            server_verdicts: BTreeMap::new(), probe_gen: 0, mcp_suppressed: BTreeMap::new(),
            tunnels: Default::default(), worker_tx, worker_rx, held_worker_msg: None,
            reconcile_scratch: Default::default(), waker: None,
            next_diag_scope: 1, ref_counter: 0, last_renderer_epoch: 0, active_trace_host: None,
            router: Default::default(), holds: Default::default(), agent_tabs: Default::default(),
            wake: std::cell::Cell::new(hold::RpcWake::Idle),
            idle_sweep: std::cell::Cell::new(idle_prune::IdleSweepState::Idle),
            reconcile_stamp: Default::default(), tabs_sync_stamp: Default::default(),
            session_summary: Default::default(), live_tabs_cache: Default::default(),
            holds_quiet_cache: Default::default(), holds_busy_cache: Default::default(),
            poll_guard: std::cell::Cell::new(PollGuard::Idle),
            ui_tracked: rune::Tracked::new(()),
            ui_digest: std::cell::Cell::new(0),
        };
        st.ui_digest.set(suppression::ui_visible_digest(&st));
        st
    }
}

/// Whether legacy local `browser_*` MCP tools must be suppressed on `server_key` / `session_id`:
/// per-session when `session_id` is known (only attached/reconnecting/`BrowserGrant::Held`
/// sessions), falling back to fail-closed server suppression when `session_id` is `None`.
pub fn is_mcp_browser_suppressed(app: &App, server_key: &ServerKey, session_id: Option<&str>) -> bool {
    if !app.live() {
        return false;
    }
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let _ = &*st.ui_tracked;
    match session_id {
        Some(sid) => session_suppressed(app, st, server_key, sid),
        None => server_suppressed(st, server_key),
    }
}

/// Returns the owning `ServerKey` of any session tracked in `BROWSER_RPC` (including background
/// remote-server sessions not currently active in the window).
pub fn server_for_session(app: &App, session_id: &str) -> Option<ServerKey> {
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let _ = &*st.ui_tracked;
    st.sessions.keys().find(|(_, sid)| sid == session_id).map(|(k, _)| k.clone())
}

use self::workers::{clear_base_connected, is_base_connected, mark_base_connected};

/// Called when `/api/event` drops (`Incoming::StreamDown`). Strictly edge-triggered on `true ->
/// false` transitions so initial offline states (`None`) and repeated retry ticks (`Some(false)`)
/// do not churn state or logs; arms the remote tunnel grace window BEFORE pruning offscreen
/// attachments so pruning's `sync_remote_tunnels` preserves the surviving tunnel's grace window.
pub fn on_sse_disconnected(app: &mut App, server_key: &ServerKey) {
    if app.kernel.slots.untracked(&BROWSER_RPC).sse_connected.get(server_key).copied() != Some(true) {
        return;
    }
    if let Some(srv) = resolve_server(app, server_key)
        && !crate::servers::runtime::other_server_uses_base(app, server_key, &srv.base)
    {
        clear_base_connected(&srv.base);
    }
    app.kernel.slots.get_mut(&BROWSER_RPC).sse_connected.insert(server_key.clone(), false);
    tunnel::suspend_server_tunnels(app, server_key);
    comes_back::prune_offscreen(app, server_key);
    drain_start_waiters(app);
}

fn collect_and_apply_session_effects(
    app: &mut App,
    server_key: &ServerKey,
    pred: impl Fn(&SessionAttachment) -> bool,
    make_event: impl Fn() -> AttachEvent,
) {
    let now = Instant::now();
    let mut pending_effects = Vec::new();
    {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        for ((k, sid), att) in &mut st.sessions {
            if k == server_key && pred(att) {
                let effs = att.attach.step(make_event(), now);
                if !effs.is_empty() {
                    pending_effects.push(((k.clone(), sid.clone()), effs));
                }
            }
        }
    }
    apply_batch_effects(app, pending_effects, None);
    maybe_start_capability_probe(app);
    sync_mcp_suppression(app);
}

/// Called when `/api/event` opens or reconnects (`Incoming::Opened` / `Incoming::Reconnected`).
pub fn on_sse_connected(app: &mut App, server_key: &ServerKey) {
    let srv = resolve_server(app, server_key);
    if let Some(s) = &srv {
        mark_base_connected(&s.base);
    }
    if app.kernel.slots.untracked(&BROWSER_RPC).sse_connected.contains_key(server_key) {
        comes_back::prune_offscreen(app, server_key);
    }
    {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        let was_connected = st.sse_connected.insert(server_key.clone(), true).is_some();
        let invalidate = was_connected
            || st.server_verdicts.get(server_key).is_some_and(|(prev_srv, _, v)| {
                matches!(v, ServerRpcVerdict::TransientError)
                    || srv.as_ref().is_some_and(|s| s.endpoint_key() != prev_srv.endpoint_key())
            });
        if invalidate {
            st.probe_gen = st.probe_gen.saturating_add(1);
            st.server_verdicts.remove(server_key);
        }
    }
    if !app.browser_rpc_enabled() {
        return;
    }
    collect_and_apply_session_effects(
        app,
        server_key,
        |att| srv.as_ref().is_none_or(|s| same_handle(&att.server, s)),
        || AttachEvent::ServerConnected,
    );
}

/// Called when the server emits `plugin.updated` (`PRE-08` `#63500`): clears any cached server
/// capability verdict and immediately re-probes `Unavailable` / `Unsupported` / `Backoff`
/// attachments (or the server itself when no session is open) on `server_key`.
pub fn on_plugin_updated(app: &mut App, server_key: &ServerKey) {
    {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        st.probe_gen = st.probe_gen.saturating_add(1);
        st.server_verdicts.remove(server_key);
    }
    if !app.browser_rpc_enabled() {
        return;
    }
    collect_and_apply_session_effects(app, server_key, |_| true, || AttachEvent::PluginUpdated);
}

/// Routes an SSE `rpc.experimental.browser.control` frame to the owning attachment in O(1) via `EventRouter`.
pub fn on_control_event(app: &mut App, server_key: &ServerKey, data: &Value) {
    if !app.browser_rpc_enabled() {
        return;
    }
    let Some(conn_id) = data.get("connectionID").and_then(Value::as_str) else { return };
    let target = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        st.router
            .lookup_connection(server_key, conn_id)
            .filter(|owner| {
                st.sessions.get(&owner.key).is_some_and(|att| {
                    att.generation == owner.generation && att.attach.connection_id() == Some(conn_id)
                })
            })
            .cloned()
    };
    let Some(owner) = target else {
        return;
    };
    let now = Instant::now();
    let mut pending_effects = Vec::new();
    {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        if let Some(att) = st.sessions.get_mut(&owner.key)
            && att.generation == owner.generation
            && att.attach.connection_id() == Some(conn_id)
        {
            let frame = decode_control(conn_id, data);
            let effs = att.attach.step(AttachEvent::Control { frame }, now);
            let next_conn = att.attach.connection_id().map(str::to_owned);
            let generation = att.generation;
            st.router.sync_connection(&owner.key, generation, next_conn.as_deref());
            if !effs.is_empty() {
                pending_effects.push((owner.key, effs));
            }
        }
    }
    if !pending_effects.is_empty() {
        apply_batch_effects(app, pending_effects, None);
    } else {
        app.kernel.slots.untracked(&BROWSER_RPC).sync_ui_tracked();
    }
}

/// Called when `session.created`, `session.moved`, or `session.deleted` arrives over SSE.
pub fn on_session_lifecycle(app: &mut App, server_key: &ServerKey, ty: &str, session_id: &str) {
    if !app.browser_rpc_enabled() {
        return;
    }
    let event = match ty {
        "session.created" => AttachEvent::SessionCreated,
        "session.moved" => AttachEvent::SessionMoved,
        "session.deleted" => AttachEvent::Dispose,
        _ => return,
    };
    let key = (server_key.clone(), session_id.to_owned());
    if ty == "session.deleted" {
        let has_cold = {
            let st = app.kernel.slots.untracked(&BROWSER_RPC);
            st.preserved_wire_tabs.contains_key(&key)
                || st.preserved_captures.contains_key(&key)
                || st.routed_sessions.contains(&key)
                || st.agent_tabs.is_deferred(&key)
        };
        if has_cold {
            let st = app.kernel.slots.get_mut(&BROWSER_RPC);
            st.routed_sessions.remove(&key);
            st.preserved_wire_tabs.remove(&key);
            st.agent_tabs.unmark_deferred(&key);
            if let Some(old) = st.preserved_captures.remove(&key) {
                session::offload_preserved(old);
            }
        }
    }
    if !app.kernel.slots.untracked(&BROWSER_RPC).sessions.contains_key(&key) {
        return;
    }
    let now = Instant::now();
    let effs = {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        let Some(att) = st.sessions.get_mut(&key) else { return };
        att.attach.step(event, now)
    };
    let had_effects = !effs.is_empty();
    if had_effects {
        apply_batch_effects(app, vec![(key.clone(), effs)], None);
    }
    let deleted = ty == "session.deleted";
    if deleted {
        let removed = {
            let st = app.kernel.slots.get_mut(&BROWSER_RPC);
            st.routed_sessions.remove(&key);
            st.preserved_wire_tabs.remove(&key);
            if let Some(old) = st.preserved_captures.remove(&key) {
                session::offload_preserved(old);
            }
            st.remove_session(&key)
        };
        if let Some(mut att) = removed {
            att.dispose_cleanup(app);
        }
    }
    if !had_effects || deleted {
        app.kernel.slots.untracked(&BROWSER_RPC).sync_ui_tracked();
    }
}

fn min_wake(cur: &mut Option<Instant>, next: Instant) {
    *cur = Some((*cur).map_or(next, |c| c.min(next)));
}

fn finish_poll_wake(app: &App, st: &BrowserRpcState, now: Instant, earliest: Option<Instant>, needs_rearm_wake: bool, tx: &mut Tx) {
    let combined = [earliest, idle_prune::next_wake(st), st.tunnels.next_wake()].into_iter().flatten().min();
    let mut wake = st.wake.get();
    if let Some(delay) = wake.step(now, combined) {
        tx.wake_after(delay);
    }
    st.wake.set(wake);
    if needs_rearm_wake {
        let host = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        if host.message_waker().is_some() {
            host.rearm_message_waker();
        } else if let Some(w) = st.waker.as_ref() {
            w();
        }
    }
}

/// Main per-frame poll wired into `stage::REACT_PANELS` right after `browser.poll`.
/// Returns `true` strictly when UI-visible RPC ownership/suppression (`ui_digest`), side-panel
/// tabs (`pending_close_tabs` / previews / tab commands), or browser dialog state actually
/// changed, preventing internal RPC heartbeats/attaches/prunes from forcing `CommitWhy::POLL`.
/// Releases `ReconcileScratch` buffers on active/maintenance/rest memory sweeps.
pub(crate) fn trim_reconcile_scratch(app: &App) {
    if let Some(st) = app.kernel.slots.try_untracked(&BROWSER_RPC) {
        st.reconcile_scratch.borrow_mut().trim_to_rest();
    }
}

pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let mut now_opt = None;
    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        if st.reconcile_scratch.borrow().has_pending_idle_trim() {
            let t = Instant::now();
            now_opt = Some(t);
            st.reconcile_scratch.borrow_mut().maybe_trim_idle(t);
        }
    }
    let host_dormant = {
        let h = &rune::Tracked::untracked(&app.workspace_panes.browser).host;
        !h.engine_state_flags().0 && h.tabs().is_empty()
    };
    if stamp::is_dormant_poll(app, now_opt, host_dormant) {
        return false;
    }
    if !app.live() || !app.browser_rpc_enabled() {
        return comes_back::deactivate_if_active(app);
    }
    let started = now_opt.unwrap_or_else(Instant::now);
    let now = started;
    let pre_ui_ver = rune::Tracked::version(&app.kernel.slots.untracked(&BROWSER_RPC).ui_tracked);
    let pre_browser_ver = super::poll_fast::effective_browser_cell(app);
    let pre_side_ver = app.kernel.slots.version(&crate::panels::SIDE);
    let mut rpc_mutated = false;
    let mut ui_changed = false;
    let has_waker = rune::Tracked::untracked(&app.workspace_panes.browser).host.message_waker().is_some()
        || app.kernel.slots.untracked(&BROWSER_RPC).waker.is_some();

    // 1. Drain worker messages under count + wall-time budgets (one-by-one, zero unbounded drain).
    let router::WorkerDrain {
        changed: worker_changed,
        yielded: mut needs_rearm_wake,
        pending_effects,
        fetched_commands,
    } = router::drain_worker_msgs(app, started, has_waker);
    rpc_mutated |= worker_changed;
    apply_batch_effects(app, pending_effects, None);

    // 2. Reconcile open sessions across all live servers (active and parked), and enforce any
    //    expired SSE-disconnect grace deadlines on remote tunnels.
    rpc_mutated |= reconcile_sessions(app, now);
    if app.kernel.slots.untracked(&BROWSER_RPC).tunnels.next_wake().is_some_and(|due| now >= due) {
        tunnel::sync_remote_tunnels(app);
    }

    // 3. Route bounded CDP event slices directly to registered tab owners (O(E), not O(E × A)).
    let cdp_out = router::dispatch_cdp_events(app, started, has_waker);
    needs_rearm_wake |= cdp_out.yielded;
    if cdp_out.unblocked_ui_cdp {
        // Wake the next tick so `browser.poll` drains the unblocked CDP response without forcing
        // a premature no-op root view commit on this tick.
        if let Some(w) = app.kernel.slots.untracked(&BROWSER_RPC).waker.as_ref() {
            w();
        } else {
            tx.wake_after(std::time::Duration::ZERO);
        }
    }

    rpc_mutated |= session::sync_all_renderer_epochs(app);
    // 3b. Periodic idle pruning of offscreen, text-only attachments (15 s sweep, >= 30 s idle, cap 2).
    rpc_mutated |= idle_prune::poll(app, now);

    // 4. Start newly fetched commands & step in-flight commands without blocking the UI thread.
    let pre = stamp::step4_pre(app);
    let tabs_stamp = stamp::tabs_sync_stamp(app, pre.rpc_ver);
    let tabs_synced_before = app.kernel.slots.untracked(&BROWSER_RPC).tabs_sync_stamp.get() == Some(tabs_stamp);
    if fetched_commands.is_empty() {
        let quiet_earliest = stamp::step4_quiet(app, app.kernel.slots.untracked(&BROWSER_RPC), now, pre.rpc_ver, tabs_stamp);
        if let Some(earliest) = quiet_earliest {
            if agent_tabs::drain_deferred_if_due(app, tx) { rpc_mutated = true; let _ = reconcile_sessions(app, now); }
            let st = app.kernel.slots.untracked(&BROWSER_RPC);
            let digest_changed = rpc_mutated && st.sync_ui_tracked();
            let ui_dirty = digest_changed
                || rune::Tracked::version(&st.ui_tracked) != pre_ui_ver
                || super::poll_fast::effective_browser_cell(app) != pre_browser_ver
                || app.kernel.slots.version(&crate::panels::SIDE) != pre_side_ver;
            finish_poll_wake(app, st, now, earliest, needs_rearm_wake, tx);
            return ui_dirty;
        }
    }
    let mut step4_mutated_state = !fetched_commands.is_empty();
    let mut released_pin = false;
    let mut tick_effects = Vec::new();
    let mut earliest_wake: Option<Instant> = None;
    let poll_guard_effect = {
        let mut scope = PollScope::enter(app);
        {
            let app = scope.app();
            let (mut sessions, mut preserved_captures, mut holds, mut dirty_sync, mut ref_counter, waker) = {
                let st = app.kernel.slots.get_mut(&BROWSER_RPC);
                (
                    std::mem::take(&mut st.sessions),
                    std::mem::take(&mut st.preserved_captures),
                    std::mem::take(&mut st.holds),
                    std::mem::take(&mut st.router.dirty_sync_sessions),
                    st.ref_counter,
                    st.waker.clone(),
                )
            };
            for (key, conn_id, req_id, res) in fetched_commands {
                if let Some(att) = sessions.get_mut(&key) {
                    let was_pinned = comes_back::has_attachment_pin(app, att);
                    att.fetch_aborts.remove(&req_id);
                    match res {
                        Ok(cmd) => {
                            ui_changed |= exec::start_command(att, app, conn_id, req_id, cmd, now, waker.clone(), tx);
                        }
                        Err(err) => match err.into_kind() {
                            RpcCallErrorKind::InvalidInput(msg) => {
                                if att.attach.is_request_in_flight(&conn_id, &req_id) {
                                    att.enqueue_result(
                                        &conn_id,
                                        req_id.clone(),
                                        Outcome::fail(failure_code::UNSUPPORTED, msg),
                                    );
                                    let _ = att.attach.step(AttachEvent::CommandFinished { request_id: req_id }, now);
                                }
                            }
                            _ => {
                                let _ = att.attach.step(AttachEvent::CommandFinished { request_id: req_id }, now);
                            }
                        },
                    }
                    dirty_sync.insert(key);
                    if was_pinned && !comes_back::has_attachment_pin(app, att) { released_pin = true; }
                }
            }

            let synced_epoch = rune::Tracked::untracked(&app.workspace_panes.browser).host.renderer_epoch();
            for (key, att) in &mut sessions {
                let was_pinned = comes_back::has_attachment_pin(app, att);
                let mut att_mutated = dirty_sync.contains(key) || att.sync_renderer_epoch_to(app, synced_epoch);
                if !att.bootstrap_frame_reqs.is_empty() && att.drain_bootstrap_frames(app) {
                    min_wake(&mut earliest_wake, now + std::time::Duration::from_millis(25));
                }
                if agent_tabs::drain_pending_close_tabs(att, app, tx) { ui_changed = true; att_mutated = true; }
                if !att.active_commands.is_empty() {
                    let (dialog_mutated, cmd_wake) = exec::poll_commands(att, app, now, &mut ref_counter, waker.clone(), tx);
                    ui_changed |= dialog_mutated;
                    att_mutated = true;
                    if let Some(w) = cmd_wake { min_wake(&mut earliest_wake, w); }
                }
                if att.pending_previews.has_queued() {
                    let prev_changed = pending_previews::flush(att, app, tx);
                    ui_changed |= prev_changed;
                    att_mutated |= prev_changed;
                }
                if (att.trace_recording.is_some() || !att.cpu_started.is_empty())
                    && let Some(w) = exec::profile::poll_auto_stops(att, app, now)
                {
                    min_wake(&mut earliest_wake, w);
                }
                step4_mutated_state |= att_mutated;
                // Sync tab inventory changes ONLY when global tab/strip inputs changed or THIS session mutated.
                if att.attach.is_attached() && (!tabs_synced_before || att_mutated) {
                    let (inv, hash) = att.sync_tabs(app);
                    if app.workspace_panes.browser.host.engine_agent_tools() {
                        let to_boot: Vec<u64> = att.host_to_wire.keys().copied().filter(|hid| !att.cdp_bootstrapped.contains(hid)).collect();
                        for hid in to_boot { att.ensure_tab_cdp(app, hid); }
                    }
                    let effs = att.attach.step(AttachEvent::StateChanged { hash }, now);
                    if effs.iter().any(|e| matches!(e, AttachEffect::SendState { .. }))
                        && let Some(cid) = att.attach.connection_id().map(str::to_owned)
                    {
                        att.enqueue_state(&cid, inv, hash);
                    }
                }
                // Step attachment deadline / backoff timers and arm any replacement deadline.
                if let Some(deadline) = att.attach.next_deadline() {
                    if now >= deadline {
                        step4_mutated_state = true;
                        let effs = att.attach.step(AttachEvent::Tick, now);
                        if !effs.is_empty() { tick_effects.push((key.clone(), effs)); }
                        if let Some(next) = att.attach.next_deadline() { min_wake(&mut earliest_wake, next); }
                    } else {
                        min_wake(&mut earliest_wake, deadline);
                    }
                }
                if was_pinned && !comes_back::has_attachment_pin(app, att) {
                    step4_mutated_state = true;
                    released_pin = true;
                }
            }

            let has_captures = sessions.values().any(|a| !a.captures.is_empty()) || !preserved_captures.is_empty();
            if has_captures {
                let active_server = crate::servers::runtime::active(app).clone();
                let active_root = app.active_session_id().map(|sid| app.panel_root(sid).to_owned());
                if session::prune_idle_captures(&mut sessions, &mut preserved_captures, |srv, sid| {
                    if *srv == active_server {
                        active_root.as_deref() == Some(app.panel_root(sid)) || app.session_busy(sid) || app.subtree_busy(sid)
                    } else {
                        session_running_on(app, srv, sid)
                    }
                }) {
                    step4_mutated_state = true;
                }
            }
            if let Some(w) = holds.sync(app, &mut sessions, now) { min_wake(&mut earliest_wake, w); }
            let st = app.kernel.slots.get_mut(&BROWSER_RPC);
            st.sessions = sessions;
            st.preserved_captures = preserved_captures;
            st.holds = holds;
            st.ref_counter = ref_counter;
            st.last_renderer_epoch = synced_epoch;
        }
        scope.finish()
    };
    let had_tick_effects = !tick_effects.is_empty();
    apply_batch_effects(app, tick_effects, Some(tx));
    if agent_tabs::drain_deferred_if_due(app, tx) { ui_changed = true; released_pin = true; step4_mutated_state = true; }
    if matches!(poll_guard_effect, PollGuardEffect::RunDeferredReconcile) {
        step4_mutated_state = true;
        comes_back::on_browser_plugin_changed(app);
    } else if released_pin {
        step4_mutated_state = true;
        let _ = reconcile_sessions(app, now);
    }
    if app.live() && app.browser_rpc_enabled() {
        stamp::finish_step4(app, pre, step4_mutated_state, had_tick_effects);
    } else {
        earliest_wake = None;
    }
    let browser_changed = super::poll_fast::effective_browser_cell(app) != pre_browser_ver;
    let side_changed = app.kernel.slots.version(&crate::panels::SIDE) != pre_side_ver;
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let digest_changed = st.sync_ui_tracked();
    let ui_dirty = ui_changed
        || browser_changed
        || side_changed
        || digest_changed
        || rune::Tracked::version(&st.ui_tracked) != pre_ui_ver;
    finish_poll_wake(app, st, now, earliest_wake, needs_rearm_wake, tx);
    ui_dirty
}

pub(super) fn live_server_clone(app: &App) -> Option<Server> {
    match &*app.source {
        Source::Live { server, .. } => Some(server.clone()),
        Source::Fixture => None,
    }
}

impl BrowserRpcState {
    /// Bumps `ui_tracked` only when UI-visible RPC ownership or suppression state actually changed,
    /// returning `true` when `ui_digest` moved.
    pub(super) fn sync_ui_tracked(&self) -> bool {
        let next = suppression::ui_visible_digest(self);
        if self.ui_digest.get() != next {
            self.ui_digest.set(next);
            rune::Tracked::touch(&self.ui_tracked);
            true
        } else {
            false
        }
    }

    /// Removes a session attachment and immediately unregisters all of its tab, trace, and
    /// connection subscriptions from `EventRouter`.
    fn remove_session(&mut self, key: &router::SessionKey) -> Option<SessionAttachment> {
        let old = self.sessions.remove(key)?;
        self.router.unregister_session(key, old.host_to_wire.keys().copied());
        Some(old)
    }

    /// Approximate `(captures, diagnostics)` heap bytes retained across all live and preserved sessions.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> (usize, usize) {
        let mut captures = 0usize;
        let mut diagnostics = 0usize;
        for att in self.sessions.values() {
            captures = captures.saturating_add(session::captures_estimated_bytes(&att.captures));
            for diag in att.diagnostics.values() {
                diagnostics = diagnostics.saturating_add(diag.estimated_bytes());
            }
        }
        for preserved in self.preserved_captures.values() {
            captures = captures.saturating_add(session::captures_estimated_bytes(&preserved.captures));
        }
        (captures, diagnostics)
    }

    /// Approximate heap bytes retained by reusable reconcile scratch buffers.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn reconcile_scratch_bytes(&self) -> usize {
        self.reconcile_scratch.borrow().retained_bytes()
    }

    /// Whether any attached session matching `(server, sid)` holds a wire tab matching `pred`.
    pub(super) fn has_wire_tab_for(&self, server: &ServerKey, sid: &str, pred: impl Fn(u64) -> bool) -> bool {
        self.sessions.iter().any(|((k, s), att)| {
            k == server && s == sid && !att.host_to_wire.is_empty() && att.host_to_wire.keys().copied().any(&pred)
        })
    }

    /// Order-independent `(xor, count)` summary of busy attached sessions holding at least one
    /// wire tab matching `pred`, mirroring `exec::wake::is_tab_or_session_busy`.
    pub(super) fn busy_wire_summary(&self, app: &App, pred: impl Fn(u64) -> bool) -> (u64, u32) {
        if !stamp::session_summary(self, app.kernel.slots.version(&BROWSER_RPC)).any_wire_tabs {
            return (0, 0);
        }
        let active_srv = crate::servers::runtime::active(app);
        let (mut xor, mut cnt) = (0u64, 0u32);
        for ((srv, key_sid), att) in &self.sessions {
            if !att.host_to_wire.is_empty()
                && att.host_to_wire.keys().copied().any(&pred)
                && (reconcile::session_busy_on(app, srv, &att.session_id) || (srv != active_srv && reconcile::parked_session_busy(app, srv, &att.session_id)))
            {
                xor ^= stamp::hash_pair(srv.as_str(), key_sid.as_str());
                cnt = cnt.wrapping_add(1);
            }
        }
        (xor, cnt)
    }
}

fn session_directory(app: &App, sid: &str, fallback: &str) -> String {
    if let Some(info) = app.session(sid)
        && !info.directory.is_empty()
    {
        return info.directory.clone();
    }
    // Wait until the session's real directory is known (`prompt-gate.ts:10`: `session.location !== undefined`)
    // instead of attaching under `$HOME` before `Incoming::Sessions` arrives.
    fallback.to_owned()
}
