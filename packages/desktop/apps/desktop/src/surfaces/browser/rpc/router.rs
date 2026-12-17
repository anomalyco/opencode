//! Subscription-driven event routing and bounded batching for `experimental.browser` v4 RPC.
//!
//! Replaces `O(E × A)` full-session scans on every CDP event, OOPIF bootstrap, SSE control frame,
//! hold probe, and hibernation hook with `O(1)` tab-owner and connection-ID dispatch while
//! enforcing session-generation checks, explicit global subscribers, and count + wall-time slice
//! budgets with single wake re-arming.

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use opencode_kit::browser_rpc::{AttachEffect, AttachEvent, Command, RpcCallError};
use opencode_kit::servers::ServerKey;
use rune::time::Instant;

use super::session::SessionAttachment;
use super::{BROWSER_RPC, ServerRpcVerdict, WorkerMsg};
use crate::App;

pub(super) type SessionKey = (ServerKey, String);

/// Bounded per-poll queue caps so bursts never stall typing or paint frames.
pub(super) const MAX_WORKER_MSGS_PER_POLL: usize = 64;
pub(super) const MAX_CDP_EVENTS_PER_POLL: usize = 64;
pub(super) const RPC_SLICE_BUDGET: Duration = Duration::from_millis(3);
/// Elevated caps while `cdp_events` is at or above `CDP_EVENTS_HIGH_WATER` (1,024) so bursts
/// drain below high-water before the 2,048-event ring can evict frame-lifecycle events.
const HIGH_WATER_MAX_CDP_EVENTS: usize = 256;
const HIGH_WATER_SLICE_BUDGET: Duration = Duration::from_millis(8);

/// Explicit batching and wake re-arm state machine for bounded `browser_rpc` drains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DispatchBatchState {
    Running { processed: usize },
    Drained,
    YieldedPendingWake,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DispatchBatchEvent {
    Handled,
    Empty,
    BudgetHit { more_pending: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DispatchBatchEffect {
    Continue,
    Stop,
    RearmWakeOnce,
}

pub(super) fn step_dispatch_batch(
    state: &mut DispatchBatchState,
    event: DispatchBatchEvent,
) -> DispatchBatchEffect {
    match (*state, event) {
        (DispatchBatchState::Running { processed }, DispatchBatchEvent::Handled) => {
            *state = DispatchBatchState::Running { processed: processed.saturating_add(1) };
            DispatchBatchEffect::Continue
        }
        (DispatchBatchState::Running { .. }, DispatchBatchEvent::Empty) => {
            *state = DispatchBatchState::Drained;
            DispatchBatchEffect::Stop
        }
        (DispatchBatchState::Running { .. }, DispatchBatchEvent::BudgetHit { more_pending: true }) => {
            *state = DispatchBatchState::YieldedPendingWake;
            DispatchBatchEffect::RearmWakeOnce
        }
        (DispatchBatchState::Running { .. }, DispatchBatchEvent::BudgetHit { more_pending: false }) => {
            *state = DispatchBatchState::Drained;
            DispatchBatchEffect::Stop
        }
        (DispatchBatchState::Drained | DispatchBatchState::YieldedPendingWake, _) => {
            DispatchBatchEffect::Stop
        }
    }
}

/// Registered owner of a browser tab or connection, bound to the attachment's monotonic
/// `generation` so a replaced or disposed attachment can never receive stale events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TabOwner {
    pub key: SessionKey,
    pub generation: u64,
}

/// Inline small-set of registered owners for one `host_id` (zero heap allocation for the
/// single-owner common case while remaining exact if two servers share a session ID).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum TabSubscribers {
    #[default]
    None,
    One(TabOwner),
    Many(Vec<TabOwner>),
}

impl TabSubscribers {
    #[inline]
    fn as_slice(&self) -> &[TabOwner] {
        match self {
            Self::None => &[],
            Self::One(owner) => std::slice::from_ref(owner),
            Self::Many(list) => list.as_slice(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }

    fn insert(&mut self, owner: TabOwner) {
        match self {
            Self::None => *self = Self::One(owner),
            Self::One(cur) if cur.key == owner.key => cur.generation = owner.generation,
            Self::One(_) => {
                let Self::One(prev) = std::mem::take(self) else { return };
                *self = Self::Many(vec![prev, owner]);
            }
            Self::Many(list) => {
                if let Some(cur) = list.iter_mut().find(|o| o.key == owner.key) {
                    cur.generation = owner.generation;
                } else {
                    list.push(owner);
                }
            }
        }
    }

    fn remove_key(&mut self, key: &SessionKey) {
        match self {
            Self::None => {}
            Self::One(cur) if cur.key == *key => *self = Self::None,
            Self::One(_) => {}
            Self::Many(list) => {
                list.retain(|o| o.key != *key);
                if list.is_empty() {
                    *self = Self::None;
                } else if list.len() == 1 {
                    let only = list.remove(0);
                    *self = Self::One(only);
                }
            }
        }
    }
}

/// Explicit global subscribers for browser-wide operations not strictly scoped to a single
/// tab's ordinary lifecycle (e.g., Chromium's single app-wide tracing controller).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GlobalSubscriber {
    Trace { host_id: u64, owner: TabOwner },
}

/// Subscription registry owned by `BrowserRpcState`.
#[derive(Default)]
pub(super) struct EventRouter {
    tab_owners: HashMap<u64, TabSubscribers>,
    global_subs: Vec<GlobalSubscriber>,
    conn_to_session: HashMap<String, TabOwner>,
    session_to_conn: HashMap<SessionKey, String>,
    /// Sessions whose wire tab generation/state changed via CDP events (e.g. `main_nav`) and need
    /// a targeted `sync_tabs` without rescanning every other attached session.
    pub(super) dirty_sync_sessions: BTreeSet<SessionKey>,
    /// Last logged `BrowserHost::cdp_events_dropped()` counter so ring evictions are recorded once.
    pub(super) last_logged_cdp_drops: u64,
}

impl EventRouter {
    pub(super) fn register_tab(&mut self, host_id: u64, owner: TabOwner) {
        self.tab_owners.entry(host_id).or_default().insert(owner);
    }

    pub(super) fn unregister_tab(&mut self, host_id: u64, key: &SessionKey) {
        let remove_entry = if let Some(subs) = self.tab_owners.get_mut(&host_id) {
            subs.remove_key(key);
            subs.is_empty()
        } else {
            false
        };
        if remove_entry {
            self.tab_owners.remove(&host_id);
            if self.tab_owners.is_empty() && self.tab_owners.capacity() > 64 {
                self.tab_owners.shrink_to(0);
            }
        }
    }

    #[inline]
    pub(super) fn owners_of(&self, host_id: u64) -> &[TabOwner] {
        self.tab_owners.get(&host_id).map_or(&[], TabSubscribers::as_slice)
    }

    #[inline]
    pub(super) fn first_owner(&self, host_id: u64) -> Option<&TabOwner> {
        self.owners_of(host_id).first()
    }

    pub(super) fn set_trace_subscriber(&mut self, host_id: u64, owner: TabOwner) {
        self.global_subs.retain(|s| !matches!(s, GlobalSubscriber::Trace { .. }));
        self.global_subs.push(GlobalSubscriber::Trace { host_id, owner });
    }

    pub(super) fn clear_trace_subscriber(&mut self, host_id: u64) {
        self.global_subs
            .retain(|s| !matches!(s, GlobalSubscriber::Trace { host_id: h, .. } if *h == host_id));
    }

    pub(super) fn trace_subscriber(&self, host_id: u64) -> Option<&TabOwner> {
        self.global_subs.iter().find_map(|s| match s {
            GlobalSubscriber::Trace { host_id: h, owner } if *h == host_id => Some(owner),
            _ => None,
        })
    }

    /// Synchronizes a session's active `connection_id` in the O(1) control-frame lookup table.
    pub(super) fn sync_connection(
        &mut self,
        key: &SessionKey,
        generation: u64,
        conn_id: Option<&str>,
    ) {
        match (self.session_to_conn.get(key).map(String::as_str), conn_id) {
            (Some(prev), Some(next)) if prev == next => {
                if let Some(cur) = self.conn_to_session.get_mut(next) {
                    cur.generation = generation;
                }
            }
            (None, None) => {}
            (prev_opt, next_opt) => {
                if let Some(prev) = prev_opt.map(str::to_owned) {
                    self.conn_to_session.remove(&prev);
                }
                if let Some(next) = next_opt {
                    self.session_to_conn.insert(key.clone(), next.to_owned());
                    self.conn_to_session
                        .insert(next.to_owned(), TabOwner { key: key.clone(), generation });
                } else {
                    self.session_to_conn.remove(key);
                    if self.conn_to_session.is_empty() && self.conn_to_session.capacity() > 64 {
                        self.conn_to_session.shrink_to(0);
                    }
                    if self.session_to_conn.is_empty() && self.session_to_conn.capacity() > 64 {
                        self.session_to_conn.shrink_to(0);
                    }
                }
            }
        }
    }

    #[inline]
    pub(super) fn lookup_connection(&self, server_key: &ServerKey, conn_id: &str) -> Option<&TabOwner> {
        self.conn_to_session.get(conn_id).filter(|o| o.key.0 == *server_key)
    }

    pub(super) fn mark_sync_dirty(&mut self, key: SessionKey) {
        self.dirty_sync_sessions.insert(key);
    }

    pub(super) fn unregister_session(
        &mut self,
        key: &SessionKey,
        host_ids: impl IntoIterator<Item = u64>,
    ) {
        for hid in host_ids {
            self.unregister_tab(hid, key);
        }
        self.global_subs
            .retain(|s| !matches!(s, GlobalSubscriber::Trace { owner, .. } if owner.key == *key));
        self.sync_connection(key, 0, None);
        self.dirty_sync_sessions.remove(key);
    }

    pub(super) fn clear(&mut self) {
        self.tab_owners.clear();
        self.tab_owners.shrink_to(0);
        self.global_subs.clear();
        self.global_subs.shrink_to(0);
        self.conn_to_session.clear();
        self.conn_to_session.shrink_to(0);
        self.session_to_conn.clear();
        self.session_to_conn.shrink_to(0);
        self.dirty_sync_sessions.clear();
    }
}

fn pop_cdp_event_absorbed(app: &mut App) -> Option<browser_pane::CdpEvent> {
    let pre_ver = rune::Tracked::version(&app.workspace_panes.browser);
    let ev = app.workspace_panes.browser.host.pop_cdp_event();
    super::super::poll_fast::absorb_cdp_only_bump(
        app,
        pre_ver,
        rune::Tracked::version(&app.workspace_panes.browser),
    );
    ev
}

fn deliver_to_attachment(
    att: &mut SessionAttachment,
    ev: &browser_pane::CdpEvent,
    live_engine: bool,
    oopif_enables: &mut Vec<(u64, String)>,
    oopif_detaches: &mut Vec<(u64, String)>,
) -> bool {
    if let Some(diag) = att.diagnostics.get_mut(&ev.tab_id) {
        diag.ingest_cdp_event(&ev.method, &ev.params, ev.session_id.as_deref());
    }
    if !live_engine {
        return false;
    }
    let mut main_nav = false;
    if let Some(fr) = att.frames.get_mut(&ev.tab_id) {
        let eff = fr.ingest_cdp_event(&ev.method, &ev.params, ev.session_id.as_deref());
        for child_sid in eff.enable_sessions {
            oopif_enables.push((ev.tab_id, child_sid));
        }
        for ext_sid in eff.detach_sessions {
            oopif_detaches.push((ev.tab_id, ext_sid));
        }
        main_nav = eff.main_navigated;
    }
    let mut bumped = false;
    if main_nav && att.host_to_wire.contains_key(&ev.tab_id) {
        att.bump_generation(ev.tab_id);
        bumped = true;
    }
    if ev.method == "Input.dragIntercepted"
        && let Some(data) = ev.params.get("data")
    {
        super::exec::ingest_drag_intercepted(att, ev.tab_id, data.clone());
    }
    super::exec::profile::ingest_cdp_event(att, ev);
    bumped
}

pub(super) struct CdpDispatchOutcome {
    /// More CDP events remain queued; caller must re-arm its existing waker once.
    pub yielded: bool,
    /// Draining CDP events unblocked a ready `CdpResponse` while a UI waiter (`devtools`,
    /// `comment`, or `EMBEDS.pending_cdp`) is listening and needs a frame commit.
    pub unblocked_ui_cdp: bool,
}

/// Drains a bounded count + wall-time slice of `BrowserHost::cdp_events` and routes each event
/// directly to its registered tab owner(s) and explicit global trace subscriber in O(1) per event
/// (`O(E)` instead of `O(E × A)`). Scales limits under high-water pressure (`>= 1,024` queued) so
/// bursts drain below high-water before the 2,048-event ring evicts frame-lifecycle events.
pub(super) fn dispatch_cdp_events(app: &mut App, started: Instant, has_waker: bool) -> CdpDispatchOutcome {
    let dropped_now = rune::Tracked::untracked(&app.workspace_panes.browser).host.cdp_events_dropped();
    if dropped_now > app.kernel.slots.untracked(&BROWSER_RPC).router.last_logged_cdp_drops {
        let delta = dropped_now - app.kernel.slots.untracked(&BROWSER_RPC).router.last_logged_cdp_drops;
        app.kernel.slots.get_mut(&BROWSER_RPC).router.last_logged_cdp_drops = dropped_now;
        super::diag_log::log_page_event(
            app.persists(),
            "warn",
            "cdp event ring evicted oldest events under burst",
            None,
            serde_json::json!({ "droppedDelta": delta, "droppedTotal": dropped_now }),
        );
    }
    if !rune::Tracked::untracked(&app.workspace_panes.browser).host.has_cdp_events() {
        return CdpDispatchOutcome { yielded: false, unblocked_ui_cdp: false };
    }
    if app.kernel.slots.untracked(&BROWSER_RPC).sessions.is_empty() {
        let pre_ver = rune::Tracked::version(&app.workspace_panes.browser);
        app.workspace_panes.browser.host.clear_cdp_events();
        super::super::poll_fast::absorb_cdp_only_bump(
            app,
            pre_ver,
            rune::Tracked::version(&app.workspace_panes.browser),
        );
        return CdpDispatchOutcome {
            yielded: false,
            unblocked_ui_cdp: has_unblocked_ui_cdp_waiters(app),
        };
    }
    let pre_cdp_rpc_ver = app.kernel.slots.version(&BROWSER_RPC);
    let live_engine = rune::Tracked::untracked(&app.workspace_panes.browser).host.has_live_sidecar();
    let mut oopif_enables: Vec<(u64, String)> = Vec::new();
    let mut oopif_detaches: Vec<(u64, String)> = Vec::new();
    let mut any_dirty_sync = false;
    let mut batch = DispatchBatchState::Running { processed: 0 };
    let mut yielded = false;
    let mut popped_any = false;
    loop {
        if let DispatchBatchState::Running { processed } = batch
            && has_waker
            && processed > 0
        {
            let queued = rune::Tracked::untracked(&app.workspace_panes.browser).host.cdp_events_len();
            let high_water = queued >= browser_pane::BrowserHost::CDP_EVENTS_HIGH_WATER;
            let count_cap = if high_water { HIGH_WATER_MAX_CDP_EVENTS } else { MAX_CDP_EVENTS_PER_POLL };
            let time_cap = if high_water { HIGH_WATER_SLICE_BUDGET } else { RPC_SLICE_BUDGET };
            if processed >= count_cap || started.elapsed() >= time_cap {
                let more_pending = queued > 0;
                yielded = step_dispatch_batch(&mut batch, DispatchBatchEvent::BudgetHit { more_pending })
                    == DispatchBatchEffect::RearmWakeOnce;
                break;
            }
        }
        let Some(ev) = pop_cdp_event_absorbed(app) else {
            let _ = step_dispatch_batch(&mut batch, DispatchBatchEvent::Empty);
            break;
        };
        popped_any = true;
        let is_trace_ev = matches!(
            ev.method.as_str(),
            "Tracing.dataCollected" | "Tracing.tracingComplete"
        );
        let has_target = {
            let st = app.kernel.slots.untracked(&BROWSER_RPC);
            !st.router.owners_of(ev.tab_id).is_empty()
                || (is_trace_ev && st.router.trace_subscriber(ev.tab_id).is_some())
        };
        if has_target {
            let st = app.kernel.slots.get_mut(&BROWSER_RPC);
            let mut dirty_keys: Vec<SessionKey> = Vec::new();
            let owners = st.router.owners_of(ev.tab_id);
            for owner in owners {
                if let Some(att) = st.sessions.get_mut(&owner.key)
                    && att.generation == owner.generation
                    && deliver_to_attachment(att, &ev, live_engine, &mut oopif_enables, &mut oopif_detaches)
                {
                    dirty_keys.push(owner.key.clone());
                }
            }
            if live_engine
                && is_trace_ev
                && let Some(trace_owner) = st.router.trace_subscriber(ev.tab_id)
                && !owners.iter().any(|o| o.key == trace_owner.key && o.generation == trace_owner.generation)
                && let Some(att) = st.sessions.get_mut(&trace_owner.key)
                && att.generation == trace_owner.generation
            {
                super::exec::profile::ingest_cdp_event(att, &ev);
            }
            if !dirty_keys.is_empty() {
                any_dirty_sync = true;
                for k in dirty_keys {
                    st.router.mark_sync_dirty(k);
                }
            }
        }
        let _ = step_dispatch_batch(&mut batch, DispatchBatchEvent::Handled);
    }

    if (!oopif_enables.is_empty() || !oopif_detaches.is_empty())
        && rune::Tracked::untracked(&app.workspace_panes.browser).host.engine_agent_tools()
    {
        let host = &mut app.workspace_panes.browser.host;
        let engine_auth = host.engine_frame_authority();
        if !engine_auth {
            for (tab_id, ext_sid) in oopif_detaches {
                drop(host.send_typed_cdp(
                    tab_id,
                    "Target.detachFromTarget",
                    serde_json::json!({ "sessionId": ext_sid }),
                    None,
                ));
            }
        }
        let mut oopif_frame_reqs: Vec<(u64, u64, String)> = Vec::new();
        let auto_attach =
            serde_json::json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true });
        for (tab_id, child_sid) in oopif_enables {
            if !engine_auth {
                drop(host.send_typed_cdp(tab_id, "Page.enable", serde_json::json!({}), Some(child_sid.clone())));
                drop(host.send_typed_cdp(
                    tab_id,
                    "Target.setAutoAttach",
                    auto_attach.clone(),
                    Some(child_sid.clone()),
                ));
            }
            drop(host.send_typed_cdp(tab_id, "Runtime.enable", serde_json::json!({}), Some(child_sid.clone())));
            // An OOPIF's console and requests, as official enables them per session (`diagnostics.ts:231-238`).
            drop(host.send_typed_cdp(tab_id, "Log.enable", serde_json::json!({}), Some(child_sid.clone())));
            let net = serde_json::json!({
                "maxTotalBufferSize": 5_242_880,
                "maxResourceBufferSize": 1_048_576,
                "maxPostDataSize": 20_000,
            });
            drop(host.send_typed_cdp(tab_id, "Network.enable", net, Some(child_sid.clone())));
            if let Ok(req_id) = host.send_typed_cdp(
                tab_id,
                "Page.getFrameTree",
                serde_json::json!({}),
                Some(child_sid.clone()),
            ) {
                oopif_frame_reqs.push((tab_id, req_id, child_sid));
            }
        }
        if !oopif_frame_reqs.is_empty() {
            any_dirty_sync = true;
            let st = app.kernel.slots.get_mut(&BROWSER_RPC);
            for (tab_id, req_id, child_sid) in oopif_frame_reqs {
                if let Some(owner) = st.router.first_owner(tab_id)
                    && let Some(att) = st.sessions.get_mut(&owner.key)
                    && att.generation == owner.generation
                    && att.host_to_wire.contains_key(&tab_id)
                {
                    att.bootstrap_frame_reqs.push((tab_id, req_id, Some(child_sid)));
                }
            }
        }
    }

    super::stamp::carry_forward_cdp_rpc_ver(
        app,
        pre_cdp_rpc_ver,
        app.kernel.slots.version(&BROWSER_RPC),
        !any_dirty_sync,
    );
    let unblocked_ui_cdp = popped_any && has_unblocked_ui_cdp_waiters(app);
    CdpDispatchOutcome { yielded, unblocked_ui_cdp }
}

fn has_unblocked_ui_cdp_waiters(app: &App) -> bool {
    let b = rune::Tracked::untracked(&app.workspace_panes.browser);
    (!b.devtools.is_empty()
        || !matches!(b.overlay.state, super::super::comment::Overlay::Idle)
        || !app
            .kernel
            .slots
            .untracked(&crate::plugin_host::native::embeds::EMBEDS)
            .pending_cdp
            .is_empty())
        && b.host.has_ready_cdp_responses()
}

pub(super) type FetchedCommand = (SessionKey, String, String, Result<Command, RpcCallError>);

pub(super) struct WorkerDrain {
    pub changed: bool,
    pub yielded: bool,
    pub pending_effects: Vec<(SessionKey, Vec<AttachEffect>)>,
    pub fetched_commands: Vec<FetchedCommand>,
}

/// Drains a bounded count + wall-time slice of worker completions one-by-one without draining
/// unbounded bursts ahead of budget, peeking at most one message into `held_worker_msg` when
/// yielding so the existing waker re-arms once only if work truly remains.
pub(super) fn drain_worker_msgs(app: &mut App, started: Instant, has_waker: bool) -> WorkerDrain {
    let mut changed = false;
    let mut yielded = false;
    let mut pending_effects = Vec::new();
    let mut fetched_commands = Vec::new();
    let mut batch = DispatchBatchState::Running { processed: 0 };
    loop {
        if let DispatchBatchState::Running { processed } = batch
            && has_waker
            && processed > 0
            && (processed >= MAX_WORKER_MSGS_PER_POLL || started.elapsed() >= RPC_SLICE_BUDGET)
        {
            let more_pending = {
                let st = app.kernel.slots.untracked(&BROWSER_RPC);
                if st.held_worker_msg.is_some() {
                    true
                } else if let Ok(next) = st.worker_rx.try_recv() {
                    app.kernel.slots.get_mut(&BROWSER_RPC).held_worker_msg = Some(next);
                    true
                } else {
                    false
                }
            };
            yielded = step_dispatch_batch(&mut batch, DispatchBatchEvent::BudgetHit { more_pending })
                == DispatchBatchEffect::RearmWakeOnce;
            break;
        }
        let next_msg = {
            if app.kernel.slots.untracked(&BROWSER_RPC).held_worker_msg.is_some() {
                app.kernel.slots.get_mut(&BROWSER_RPC).held_worker_msg.take()
            } else {
                app.kernel.slots.untracked(&BROWSER_RPC).worker_rx.try_recv().ok()
            }
        };
        let Some(msg) = next_msg else {
            let _ = step_dispatch_batch(&mut batch, DispatchBatchEvent::Empty);
            break;
        };
        changed = true;
        match msg {
            WorkerMsg::AttachEnded { server_key, session_id, generation, attempt, outcome } => {
                let key = (server_key, session_id);
                let st = app.kernel.slots.get_mut(&BROWSER_RPC);
                if let Some(att) = st.sessions.get_mut(&key)
                    && att.generation == generation
                {
                    if att.attach_abort.as_ref().is_some_and(|(a, _)| *a == attempt) {
                        att.attach_abort = None;
                    }
                    let effs = att.attach.step(AttachEvent::AttachEnded { attempt, outcome }, started);
                    if !att.attach.is_attached() {
                        att.stop_outbound();
                    }
                    let next_conn = att.attach.connection_id().map(str::to_owned);
                    st.router.sync_connection(&key, generation, next_conn.as_deref());
                    if !effs.is_empty() {
                        pending_effects.push((key, effs));
                    }
                }
            }
            WorkerMsg::PluginsListed { server_key, session_id, generation, attempt, any } => {
                let key = (server_key, session_id);
                let st = app.kernel.slots.get_mut(&BROWSER_RPC);
                if let Some(att) = st.sessions.get_mut(&key)
                    && att.generation == generation
                {
                    let effs = att.attach.step(AttachEvent::PluginsListed { attempt, any }, started);
                    if !effs.is_empty() {
                        pending_effects.push((key, effs));
                    }
                }
            }
            WorkerMsg::StreamActivated { server_key, session_id, attempt } => {
                let key = (server_key, session_id);
                let st = app.kernel.slots.get_mut(&BROWSER_RPC);
                if let Some(att) = st.sessions.get_mut(&key) {
                    let _ = att.attach.step(AttachEvent::StreamActivated { attempt }, started);
                }
            }
            WorkerMsg::StreamEnded { server_key, session_id, attempt, replaced, reason } => {
                let key = (server_key, session_id);
                let st = app.kernel.slots.get_mut(&BROWSER_RPC);
                if let Some(att) = st.sessions.get_mut(&key) {
                    let effs = att.attach.step(AttachEvent::StreamEnded { attempt, replaced, reason }, started);
                    if !att.attach.is_attached() {
                        att.stop_outbound();
                    }
                    let next_conn = att.attach.connection_id().map(str::to_owned);
                    let generation = att.generation;
                    st.router.sync_connection(&key, generation, next_conn.as_deref());
                    if !effs.is_empty() {
                        pending_effects.push((key, effs));
                    }
                }
            }
            WorkerMsg::CommandFetched { server_key, session_id, connection_id, request_id, result } => {
                fetched_commands.push(((server_key, session_id), connection_id, request_id, result));
            }
            WorkerMsg::ProbeEnded { server_key, server, generation, supported } => {
                let st = app.kernel.slots.get_mut(&BROWSER_RPC);
                if st
                    .server_verdicts
                    .get(&server_key)
                    .is_some_and(|(_, g, v)| *g == generation && matches!(v, ServerRpcVerdict::Probing))
                {
                    let verdict = match supported {
                        Some(true) => ServerRpcVerdict::Supported,
                        Some(false) => ServerRpcVerdict::LegacyAllowed,
                        None => ServerRpcVerdict::TransientError,
                    };
                    st.server_verdicts.insert(server_key, (server, generation, verdict));
                }
            }
        }
        let _ = step_dispatch_batch(&mut batch, DispatchBatchEvent::Handled);
    }
    WorkerDrain { changed, yielded, pending_effects, fetched_commands }
}
