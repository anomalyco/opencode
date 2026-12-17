use std::cell::RefCell;

use rune::Tracked;
use rune::time::Instant;

use opencode_kit::browser_rpc::{AttachState, BlockReason};
use opencode_kit::model::BrowserGrant;

use super::super::effects::PollGuard;
use super::super::hold::RpcWake;
use super::super::idle_prune::IdleSweepState;
use super::super::reconcile::session_running_on;
use super::super::session::is_idle_evictable;
use super::super::{BROWSER_RPC, BrowserRpcState, WorkerMsg};
use super::{
    HoldsBusyCache, HoldsBusyKey, HoldsQuietStamp, ReconcileStamp, Step4Pre, TabsSyncStamp, cell,
    hash_str, reconcile_stamp, session_summary,
};
use crate::App;
use crate::surfaces::browser::poll_fast::effective_browser_cell;

pub(in super::super) fn step4_pre(app: &App) -> Step4Pre {
    Step4Pre {
        rpc_ver: app.kernel.slots.version(&BROWSER_RPC),
        browser_ver: effective_browser_cell(app).1,
        side_ver: crate::panels::structural_version(app).1,
    }
}

/// Advances `reconcile_stamp`, `tabs_sync_stamp`, and (when `pure_cdp` added zero OOPIF
/// bootstrap requests or dirty sessions) `session_summary`, `holds_quiet_cache`, and
/// `holds_busy_cache` across step 3 CDP ingestion so ordinary console/network traffic stays O(1)
/// on quiet frames.
pub(in super::super) fn carry_forward_cdp_rpc_ver(
    app: &App,
    pre_rpc_ver: u64,
    post_rpc_ver: u64,
    pure_cdp: bool,
) {
    if pre_rpc_ver == post_rpc_ver {
        return;
    }
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    if let Some(mut rs) = st.reconcile_stamp.get()
        && rs.rpc_ver == pre_rpc_ver
    {
        rs.rpc_ver = post_rpc_ver;
        st.reconcile_stamp.set(Some(rs));
    }
    if let Some(mut ts) = st.tabs_sync_stamp.get()
        && ts.rpc_ver == pre_rpc_ver
    {
        ts.rpc_ver = post_rpc_ver;
        st.tabs_sync_stamp.set(Some(ts));
    }
    if pure_cdp {
        if let Some((ver, summary)) = st.session_summary.get()
            && ver == pre_rpc_ver
        {
            st.session_summary.set(Some((post_rpc_ver, summary)));
        }
        if let Some((mut hs, wake)) = st.holds_quiet_cache.get()
            && hs.busy_key.rpc_ver == pre_rpc_ver
        {
            hs.busy_key.rpc_ver = post_rpc_ver;
            st.holds_quiet_cache.set(Some((hs, wake)));
        }
        if let Some(mut cache) = st.holds_busy_cache.get()
            && cache.key.rpc_ver == pre_rpc_ver
        {
            cache.key.rpc_ver = post_rpc_ver;
            st.holds_busy_cache.set(Some(cache));
        }
    }
}

/// Records `tabs_sync_stamp` only when neither `browser` nor `panels::SIDE` moved during step 4
/// (otherwise clears it to `None` so one more settle pass runs next frame), and carries forward
/// `reconcile_stamp.rpc_ver` on pure tab-inventory syncs to avoid step 2 <-> step 4 ping-pong.
pub(in super::super) fn finish_step4(app: &App, pre: Step4Pre, mutated_state: bool, had_tick_effects: bool) {
    if !app.live() || !app.browser_rpc_enabled() {
        return;
    }
    let post_rpc_ver = app.kernel.slots.version(&BROWSER_RPC);
    let settled = pre.browser_ver == effective_browser_cell(app).1
        && pre.side_ver == crate::panels::structural_version(app).1;
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    if !mutated_state
        && !had_tick_effects
        && settled
        && let Some(mut rs) = st.reconcile_stamp.get()
        && rs.rpc_ver == pre.rpc_ver
    {
        rs.rpc_ver = post_rpc_ver;
        st.reconcile_stamp.set(Some(rs));
    }
    st.tabs_sync_stamp.set(settled.then(|| tabs_sync_stamp(app, post_rpc_ver)));
}

pub(in super::super) fn tabs_sync_stamp(app: &App, rpc_ver: u64) -> TabsSyncStamp {
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let (checkout, tabs, sessions, launch) = if session_summary(st, rpc_ver).any_wire_tabs {
        (
            cell(app.checkout.tracked()),
            cell(&app.tabs),
            crate::session_cost::sessions_structural_version(app),
            cell(&app.launch),
        )
    } else {
        ((0, 0), (0, 0), (0, 0), (0, 0))
    };
    TabsSyncStamp {
        rpc_ver,
        browser: effective_browser_cell(app),
        side_ver: crate::panels::structural_version(app).1,
        checkout,
        tabs,
        sessions,
        launch,
        agent_tools: Tracked::untracked(&app.workspace_panes.browser).host.engine_agent_tools(),
    }
}

/// Narrow order-independent `(xor, count)` of busy active-server sessions that currently own a
/// live `agent_tab_id`, mirroring `poll_fast::transcript_busy_hash` via `app.transcript_edits`
/// so foreground streaming token deltas on unrelated sessions (or on an already-busy held
/// session) never bust `HoldsQuietStamp`.
fn holds_transcript_busy(
    app: &App,
    st: &BrowserRpcState,
    busy_key: HoldsBusyKey,
    any_agent_tab: bool,
) -> (u64, u32) {
    if !any_agent_tab {
        return (0, 0);
    }
    let transcripts_cell = cell(&app.transcripts);
    if let Some(prev) = st.holds_busy_cache.get()
        && prev.key == busy_key
    {
        if prev.transcripts == transcripts_cell {
            return prev.busy;
        }
        if !prev.has_active_agent {
            st.holds_busy_cache.set(Some(HoldsBusyCache { transcripts: transcripts_cell, ..prev }));
            return prev.busy;
        }
        if prev.transcripts.0 == transcripts_cell.0
            && let Some(ids) = app.transcript_edits.edited_sessions(
                transcripts_cell.0,
                prev.transcripts.1,
                transcripts_cell.1,
            )
        {
            let active_srv = crate::servers::runtime::active(app);
            let touches_agent = st.sessions.iter().any(|((srv, ksid), att)| {
                att.agent_tab_id.is_some()
                    && srv == active_srv
                    && ids.contains(&ksid.as_str())
            });
            if !touches_agent {
                st.holds_busy_cache.set(Some(HoldsBusyCache { transcripts: transcripts_cell, ..prev }));
                return prev.busy;
            }
        }
    }
    let active_srv = crate::servers::runtime::active(app);
    let host = &Tracked::untracked(&app.workspace_panes.browser).host;
    let mut has_active_agent = false;
    let (mut xor, mut cnt) = (0u64, 0u32);
    for ((srv, sid), att) in &st.sessions {
        if srv == active_srv
            && let Some(wid) = att.agent_tab_id.as_deref()
            && let Some(&hid) = att.wire_to_host.get(wid)
            && host.tab(hid).is_some()
        {
            has_active_agent = true;
            if app.session_busy(sid) {
                xor ^= hash_str(sid);
                cnt = cnt.wrapping_add(1);
            }
        }
    }
    let busy = (xor, cnt);
    st.holds_busy_cache.set(Some(HoldsBusyCache {
        key: busy_key,
        transcripts: transcripts_cell,
        has_active_agent,
        busy,
    }));
    busy
}

/// Returns `Some(earliest_wake)` when step 4 of `poll` has zero pending work and can skip taking
/// `get_mut(&BROWSER_RPC)`; returns `None` when step 4 must run. O(1) on quiet frames.
pub(in super::super) fn step4_quiet(
    app: &App,
    st: &BrowserRpcState,
    now: Instant,
    rpc_ver: u64,
    tabs_stamp: TabsSyncStamp,
) -> Option<Option<Instant>> {
    if !st.router.dirty_sync_sessions.is_empty() {
        return None;
    }
    let summary = session_summary(st, rpc_ver);
    let tabs_synced = st.tabs_sync_stamp.get() == Some(tabs_stamp);
    if summary.has_immediate_work()
        || (summary.any_attached() && !tabs_synced)
        || summary.earliest_deadline.is_some_and(|d| now >= d)
    {
        return None;
    }
    let mut earliest_wake = summary.earliest_deadline;
    if summary.captures_over_cap() {
        let active_server = crate::servers::runtime::active(app);
        let active_root = app.active_session_id().map(|sid| app.panel_root(sid));
        let is_protected = |srv: &opencode_kit::servers::ServerKey, sid: &str| {
            if srv == active_server {
                active_root == Some(app.panel_root(sid)) || app.session_busy(sid) || app.subtree_busy(sid)
            } else {
                session_running_on(app, srv, sid)
            }
        };
        let any_evictable = st
            .preserved_captures
            .iter()
            .any(|((srv, sid), e)| !e.captures.is_empty() && !is_protected(srv, sid))
            || st
                .sessions
                .iter()
                .any(|((srv, sid), att)| is_idle_evictable(att) && !is_protected(srv, sid));
        if any_evictable {
            return None;
        }
    }
    if !st.holds.is_empty() || summary.any_agent_tab() {
        let busy_key = HoldsBusyKey {
            rpc_ver,
            browser: tabs_stamp.browser,
            checkout: cell(app.checkout.tracked()),
            source: cell(&app.source),
            stops: cell(&app.stops),
            running: cell(&app.running),
            inboxes: cell(&app.inboxes),
            starts: cell(&app.queue.starts),
            unsent: cell(&app.unsent),
        };
        let hs = HoldsQuietStamp {
            busy_key,
            transcript_busy: holds_transcript_busy(app, st, busy_key, summary.any_agent_tab()),
            parked_stamp: app.checkout.parked_browser_rpc_stamp(),
        };
        let hold_wake = if let Some((prev_hs, prev_wake)) = st.holds_quiet_cache.get()
            && prev_hs == hs
            && prev_wake.is_none_or(|w| now < w)
        {
            prev_wake
        } else {
            let Some(w) = st.holds.quiet_wake(app, &st.sessions, now) else {
                st.holds_quiet_cache.set(None);
                return None;
            };
            st.holds_quiet_cache.set(Some((hs, w)));
            w
        };
        if let Some(w) = hold_wake {
            earliest_wake = Some(earliest_wake.map_or(w, |cur| cur.min(w)));
        }
    }
    Some(earliest_wake)
}

thread_local! {
    /// Non-consuming worker-channel peek stash keyed by `BROWSER_RPC` slot `cell_id` so
    /// immutable `&App` cadence probes never drop a `WorkerMsg` received from `worker_rx`.
    static PEEKED_WORKER_MSGS: RefCell<Vec<(u64, WorkerMsg)>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn has_peeked_worker_msg(cell_id: u64) -> bool {
    PEEKED_WORKER_MSGS.with(|buf| buf.borrow().iter().any(|(id, _)| *id == cell_id))
}

fn push_peeked_worker_msg(cell_id: u64, msg: WorkerMsg) {
    PEEKED_WORKER_MSGS.with(|buf| buf.borrow_mut().push((cell_id, msg)));
}

fn take_peeked_worker_msg(cell_id: u64) -> Option<WorkerMsg> {
    PEEKED_WORKER_MSGS.with(|buf| {
        let mut list = buf.borrow_mut();
        let pos = list.iter().position(|(id, _)| *id == cell_id)?;
        Some(list.remove(pos).1)
    })
}

fn clear_peeked_worker_msgs(cell_id: u64) {
    PEEKED_WORKER_MSGS.with(|buf| buf.borrow_mut().retain(|(id, _)| *id != cell_id));
}

/// Shared eligibility predicate for deferring browser-RPC route reconciliation while
/// `PendingRouteSideEffects::{Armed, ArmedImmediate}` is armed. Rejects starting or running
/// sessions, browser/preserved tabs, server-reported `BrowserGrant::Held` grants,
/// `Idle` / `Blocked::{Replaced, RemoteUnproxied}` attachments, and pinned or wire-tab-owning
/// attachments so held grants and `AttachEvent::Take` takeovers never defer.
pub(in super::super) fn route_defer_eligible(
    app: &App,
    st: &BrowserRpcState,
    rk: &opencode_kit::servers::ServerKey,
    id: &str,
) -> bool {
    if Tracked::untracked(&app.queue.starts).has(id)
        || !crate::session::meta::open::is_side_effects_armed(app, rk, id)
        || super::super::comes_back::has_active_engine_browser_tab(app, rk, id)
        || session_running_on(app, rk, id)
        || super::super::reconcile::session_browser_grant_on(app, rk, id)
            == Some(BrowserGrant::Held)
    {
        return false;
    }
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    if browser.tabs_for(rk, id).is_some_and(|ids| !ids.is_empty())
        || st.preserved_wire_tabs.keys().any(|(srv, sid)| srv == rk && sid == id)
    {
        return false;
    }
    if let Some((_, att)) = st.sessions.iter().find(|((srv, sid), _)| srv == rk && sid == id) {
        return !matches!(
            att.attach.state,
            AttachState::Idle
                | AttachState::Blocked {
                    reason: BlockReason::Replaced | BlockReason::RemoteUnproxied,
                }
        ) && att.host_to_wire.is_empty()
            && !super::super::comes_back::has_attachment_pin(app, att);
    }
    true
}

impl ReconcileStamp {
    /// True only when the active server genuinely swapped (excluding same-server `checkout`
    /// snapshot bumps from `workspace/servers/snap.rs`).
    #[inline]
    fn server_swapped(&self, cur: &Self) -> bool {
        self.active_server_hash != cur.active_server_hash && self.source.0 != cur.source.0
    }

    /// True when only `route`, `pending_side_effects_ver`, and (strictly on a verified active
    /// server swap) the swapped per-server checkout fields moved between `self` and `cur`.
    #[inline]
    pub(in super::super) fn only_route_and_side_effects_changed(&self, cur: &Self) -> bool {
        let mut normalized = *self;
        normalized.route = cur.route;
        normalized.pending_side_effects_ver = cur.pending_side_effects_ver;
        if self.server_swapped(cur) {
            normalized.active_server_hash = cur.active_server_hash;
            normalized.checkout = cur.checkout;
            normalized.source = cur.source;
            normalized.sessions = cur.sessions;
            normalized.running = cur.running;
            normalized.inboxes = cur.inboxes;
            normalized.pending = cur.pending;
            normalized.requests = cur.requests;
            normalized.stops = cur.stops;
            normalized.parked_stamp = cur.parked_stamp;
            normalized.flags = (normalized.flags & !super::FLAG_ACTIVE_SYNC)
                | (cur.flags & super::FLAG_ACTIVE_SYNC);
        }
        normalized == *cur
    }

    /// True while `PendingRouteSideEffects::{Armed, ArmedImmediate}` targets an eligible text-only
    /// session (including across a verified server swap when all servers are idle), preserving
    /// immediate reconciliation for browser tabs, held grants, `Blocked::Replaced` takeovers, and
    /// concurrent background activity.
    pub(in super::super) fn is_deferring_text_route_reconcile(
        &self,
        app: &App,
        st: &BrowserRpcState,
        cur: &Self,
    ) -> bool {
        if !st.start_waiters.is_empty() || !self.only_route_and_side_effects_changed(cur) {
            return false;
        }
        let crate::Route::Session { server: rk, id } = Tracked::untracked(&app.route) else {
            return false;
        };
        if !route_defer_eligible(app, st, rk, id) {
            return false;
        }
        if self.server_swapped(cur)
            && (!Tracked::untracked(&app.running).is_empty()
                || !Tracked::untracked(&app.pending).is_empty()
                || !Tracked::untracked(&app.requests).is_empty()
                || Tracked::untracked(&app.inboxes)
                    .keys()
                    .any(|sid| crate::session::meta::status::inbox_active_for_untracked(app, sid))
                || app.checkout.has_parked_active_work(app)
                || st.sessions.values().any(|att| {
                    matches!(att.attach.state, AttachState::Blocked { reason: BlockReason::Replaced })
                }))
        {
            return false;
        }
        true
    }
}

/// Shared O(1) quiet-settled verification (excluding `worker_rx.try_recv()`). When
/// `browser_dormant` is `true` (certified by `tick_cadence::browser::BrowserDormancy`:
/// `!connected && host.tabs().is_empty()` with clean `status_seq` and `host_inbox_mail_seq`),
/// skips duplicate `host.quiet_snapshot()` / `try_recv()` calls and computes `Instant::now()`
/// lazily only when a live deadline exists.
fn is_settled_core(app: &App, mut now: Option<Instant>, browser_dormant: bool) -> bool {
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let cell_id = app.kernel.slots.cell_id(&BROWSER_RPC);
    if has_peeked_worker_msg(cell_id)
        || st.held_worker_msg.is_some()
        || st.poll_guard.get() != PollGuard::Idle
        || !st.start_waiters.is_empty()
        || !st.router.dirty_sync_sessions.is_empty()
    {
        return false;
    }
    if !app.live() || !app.browser_rpc_enabled() {
        return st.sessions.is_empty()
            && st.holds.is_empty()
            && st.server_verdicts.is_empty()
            && st.mcp_suppressed.is_empty()
            && st.routed_sessions.is_empty()
            && st.preserved_wire_tabs.is_empty()
            && st.preserved_captures.is_empty()
            && st.on_screen.is_none()
            && st.created_starts.is_empty()
            && st.wake.get() == RpcWake::Idle
            && st.idle_sweep.get() == IdleSweepState::Idle
            && st.tunnels.is_empty()
            && st.reconcile_stamp.get().is_none()
            && st.tabs_sync_stamp.get().is_none();
    }
    let host = &Tracked::untracked(&app.workspace_panes.browser).host;
    if host.has_cdp_events()
        || host.cdp_events_dropped() > st.router.last_logged_cdp_drops
        || host.renderer_epoch() != st.last_renderer_epoch
    {
        return false;
    }
    let mut clock = || *now.get_or_insert_with(Instant::now);
    if !browser_dormant {
        let (host_quiet, _, _) = host.quiet_snapshot(clock());
        if !host_quiet {
            return false;
        }
    }
    let Some(prev_rec) = st.reconcile_stamp.get() else {
        return false;
    };
    let cur_rec = reconcile_stamp(app, st);
    if prev_rec != cur_rec
        && (st.on_screen.is_some()
            || !prev_rec.is_deferring_text_route_reconcile(app, st, &cur_rec))
    {
        return false;
    }
    let tunnel_wake = st.tunnels.next_wake();
    if tunnel_wake.is_some_and(|d| clock() >= d) {
        return false;
    }
    let idle_wake = match st.idle_sweep.get() {
        IdleSweepState::Idle if st.sessions.is_empty() => None,
        IdleSweepState::Idle => return false,
        IdleSweepState::Armed { .. } if st.sessions.is_empty() => return false,
        IdleSweepState::Armed { next_at, wake_at } => {
            let t = clock();
            if t >= next_at || wake_at.is_some_and(|w| t >= w) {
                return false;
            }
            wake_at
        }
    };
    // Fast path when zero sessions and zero holds exist (zero `Instant::now()` calls on dormant ticks).
    if st.sessions.is_empty() && st.holds.is_empty() {
        let summary = session_summary(st, cur_rec.rpc_ver);
        if summary.has_immediate_work() || summary.captures_over_cap() {
            return false;
        }
        return match tunnel_wake {
            None => st.wake.get() == RpcWake::Idle,
            Some(at) => st.wake.get().covers(clock(), Some(at)),
        };
    }
    // Off-thread HTTP/WS futures (`Connecting`, `Loading`, `fetch_aborts`, outbound results) wake
    // via `worker_rx` + `waker()`, `OUTBOUND_RESULTS_VER`, and `earliest_deadline` armed in
    // `RpcWake`, so frames stay settled while those futures wait.
    let t = clock();
    let tabs_stamp = tabs_sync_stamp(app, cur_rec.rpc_ver);
    let Some(earliest_wake) = step4_quiet(app, st, t, cur_rec.rpc_ver, tabs_stamp) else {
        return false;
    };
    let combined = [earliest_wake, idle_wake, tunnel_wake].into_iter().flatten().min();
    st.wake.get().covers(t, combined)
}

/// O(1) quiet-settled probe for `tick_cadence` (`SKIP_BROWSER_RPC_QUIET`): succeeds even when
/// `!st.sessions.is_empty()` if every stamp, queue, hold, and armed deadline is settled.
pub(in super::super) fn is_quiet_settled_poll(app: &App, now: Option<Instant>, browser_dormant: bool) -> bool {
    if !is_settled_core(app, now, browser_dormant) {
        return false;
    }
    let cell_id = app.kernel.slots.cell_id(&BROWSER_RPC);
    if let Ok(msg) = app.kernel.slots.untracked(&BROWSER_RPC).worker_rx.try_recv() {
        push_peeked_worker_msg(cell_id, msg);
        return false;
    }
    true
}

/// O(1) dormant/settled fast exit at the top of `browser_rpc::poll`: delivers any worker message
/// peeked during cadence selection, and exits immediately whenever `is_settled_core` and
/// `worker_rx` confirm zero pending work even with open sessions attached.
pub(in super::super) fn is_dormant_poll(
    app: &mut App,
    now: Option<Instant>,
    browser_dormant: bool,
) -> bool {
    let cell_id = app.kernel.slots.cell_id(&BROWSER_RPC);
    if let Some(msg) = take_peeked_worker_msg(cell_id) {
        if app.kernel.slots.untracked(&BROWSER_RPC).held_worker_msg.is_none() {
            app.kernel.slots.get_mut(&BROWSER_RPC).held_worker_msg = Some(msg);
        } else {
            push_peeked_worker_msg(cell_id, msg);
        }
        return false;
    }
    if !is_settled_core(app, now, browser_dormant) {
        return false;
    }
    if let Ok(msg) = app.kernel.slots.untracked(&BROWSER_RPC).worker_rx.try_recv() {
        app.kernel.slots.get_mut(&BROWSER_RPC).held_worker_msg = Some(msg);
        return false;
    }
    true
}

impl App {
    /// Crate-visible bridge for `tick_cadence` to query [`is_quiet_settled_poll`] without
    /// widening `surfaces::browser::rpc::stamp`'s module visibility.
    #[inline]
    pub(crate) fn is_browser_rpc_quiet_settled(&self, browser_dormant: bool) -> bool {
        is_quiet_settled_poll(self, None, browser_dormant)
    }

    /// Lock-free non-tracked `BROWSER_RPC` epochs (`connected_bases_ver`, `outbound_results_ver`
    /// plus a pending-worker-message bit) read by `CadenceCleanCert` so off-thread completions
    /// invalidate cached quiet certificates in 0 ms without dropping messages.
    #[inline]
    pub(crate) fn browser_rpc_cert_epochs(&self) -> (u64, u64) {
        let mut worker_pending = 0u64;
        if let Some(st) = self.kernel.slots.try_untracked(&BROWSER_RPC) {
            let cell_id = self.kernel.slots.cell_id(&BROWSER_RPC);
            if st.held_worker_msg.is_some() || has_peeked_worker_msg(cell_id) {
                worker_pending = 1;
            } else if let Ok(msg) = st.worker_rx.try_recv() {
                push_peeked_worker_msg(cell_id, msg);
                worker_pending = 1;
            }
        }
        (
            super::super::workers::connected_bases_version(),
            super::super::session::outbound_results_version() ^ (worker_pending << 63),
        )
    }

    /// Earliest window-clock deadline (`f64`, or `f64::INFINITY` when zero timers are armed) for
    /// `BROWSER_RPC`, or `None` if an armed deadline is imminent (`<= 1 ms`).
    pub(crate) fn browser_rpc_next_due_clock(&self, now_clock: f64) -> Option<f64> {
        let Some(st) = self.kernel.slots.try_untracked(&BROWSER_RPC) else {
            return Some(f64::INFINITY);
        };
        let wake_due = st.wake.get().next_due();
        let idle_due = match st.idle_sweep.get() {
            IdleSweepState::Idle => None,
            IdleSweepState::Armed { next_at, wake_at } => {
                Some(wake_at.map_or(next_at, |w| next_at.min(w)))
            }
        };
        let earliest = [wake_due, idle_due, st.tunnels.next_wake()].into_iter().flatten().min();
        match earliest {
            None => Some(f64::INFINITY),
            Some(due) => {
                let rem = due.saturating_duration_since(Instant::now()).as_secs_f64();
                (rem > 1e-3).then_some(now_clock + rem)
            }
        }
    }

    /// Drops any worker message buffered by cadence probing when this window disposes `BROWSER_RPC`.
    #[inline]
    pub(in super::super) fn clear_browser_rpc_peeked_worker_msgs(&self) {
        clear_peeked_worker_msgs(self.kernel.slots.cell_id(&BROWSER_RPC));
    }

    /// Clears `BROWSER_RPC.on_screen` when leaving a previous session for a deferred text-only
    /// route so returning to the previous session (`A -> B -> A`) still fires `came_on_screen` /
    /// `AttachEvent::Take`, carrying forward `rpc_ver` on cached stamps while keeping `route`
    /// stale until navigation settles.
    pub(in super::super) fn clear_browser_rpc_on_screen_for_deferred_route(&mut self) {
        if self.kernel.slots.untracked(&BROWSER_RPC).on_screen.is_none() {
            return;
        }
        let pre_ver = self.kernel.slots.version(&BROWSER_RPC);
        self.kernel.slots.get_mut(&BROWSER_RPC).on_screen = None;
        let post_ver = self.kernel.slots.version(&BROWSER_RPC);
        carry_forward_cdp_rpc_ver(self, pre_ver, post_ver, true);
    }
}
