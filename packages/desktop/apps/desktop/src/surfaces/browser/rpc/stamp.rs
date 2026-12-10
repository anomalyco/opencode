//! Read-only version stamps and O(1) idle checks for `browser_rpc::poll` and
//! `reconcile_sessions`, so unchanged frames do zero allocations, zero SipHash passes, zero
//! `O(sessions)` map scans, and zero `get_mut(&BROWSER_RPC)` writes.

use rune::Tracked;
use rune::time::Instant;

use super::reconcile::session_running_on;
use super::session::{MAX_GLOBAL_IDLE_CAPTURE_BYTES, is_idle_evictable};
use super::workers::connected_bases_version;
use super::{BROWSER_RPC, BrowserRpcState};
use crate::App;

/// Bit in [`ReconcileStamp::flags`] tracking `app.stops.active_sync.synced()`.
const FLAG_ACTIVE_SYNC: u8 = 1 << 4;

#[inline]
fn cell<T>(t: &Tracked<T>) -> (u64, u64) {
    (Tracked::id(t), Tracked::version(t))
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn fold_bytes(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[inline]
pub(super) fn hash_str(s: &str) -> u64 {
    mix64(fold_bytes(0xcbf2_9ce4_8422_2325, s.as_bytes()))
}

#[inline]
pub(super) fn hash_pair(a: &str, b: &str) -> u64 {
    let h = fold_bytes(0xcbf2_9ce4_8422_2325, a.as_bytes());
    mix64(fold_bytes(h ^ 0xff, b.as_bytes()))
}

const SUMMARY_IMMEDIATE_WORK: u8 = 1 << 0;
const SUMMARY_ANY_ATTACHED: u8 = 1 << 1;
const SUMMARY_ANY_AGENT_TAB: u8 = 1 << 2;
const SUMMARY_ANY_REMOTE: u8 = 1 << 3;
const SUMMARY_CAPTURES_OVER_CAP: u8 = 1 << 4;

/// Cached O(1) summary of `BrowserRpcState::sessions` keyed by `BROWSER_RPC` slot version,
/// eliminating per-frame `O(sessions)` scans in `reconcile_stamp`, `step4_quiet`, and
/// `busy_wire_summary`.
#[derive(Clone, Copy)]
pub(super) struct SessionSummary {
    pub(super) earliest_deadline: Option<Instant>,
    pub(super) any_wire_tabs: bool,
    flags: u8,
}

impl SessionSummary {
    #[inline]
    const fn has_immediate_work(self) -> bool { self.flags & SUMMARY_IMMEDIATE_WORK != 0 }
    #[inline]
    const fn any_attached(self) -> bool { self.flags & SUMMARY_ANY_ATTACHED != 0 }
    #[inline]
    const fn any_agent_tab(self) -> bool { self.flags & SUMMARY_ANY_AGENT_TAB != 0 }
    #[inline]
    const fn any_remote(self) -> bool { self.flags & SUMMARY_ANY_REMOTE != 0 }
    #[inline]
    const fn captures_over_cap(self) -> bool { self.flags & SUMMARY_CAPTURES_OVER_CAP != 0 }
}

pub(super) fn session_summary(st: &BrowserRpcState, rpc_ver: u64) -> SessionSummary {
    if let Some((ver, cached)) = st.session_summary.get()
        && ver == rpc_ver
    {
        return cached;
    }
    let mut flags = 0u8;
    let mut any_wire_tabs = false;
    let mut capture_bytes: usize = 0;
    let mut earliest_deadline: Option<Instant> = None;
    for ((k, _), att) in &st.sessions {
        if !(k.is_sidecar() && att.server.is_local()) {
            flags |= SUMMARY_ANY_REMOTE;
        }
        if !att.host_to_wire.is_empty() {
            any_wire_tabs = true;
        }
        if att.attach.is_attached() {
            flags |= SUMMARY_ANY_ATTACHED;
        }
        if att.agent_tab_id.is_some() {
            flags |= SUMMARY_ANY_AGENT_TAB;
        }
        if !att.bootstrap_frame_reqs.is_empty()
            || !att.pending_close_tabs.is_empty()
            || !att.active_commands.is_empty()
            || att.pending_previews.has_queued()
            || !att.hold_touched.is_empty()
            || !att.heap_chunks.is_empty()
            || att.trace_recording.as_ref().is_some_and(|r| r.auto_stopped.is_none())
            || att.cpu_started.values().any(|r| r.auto_stopped.is_none())
        {
            flags |= SUMMARY_IMMEDIATE_WORK;
        }
        if let Some(deadline) = att.attach.next_deadline() {
            earliest_deadline = Some(earliest_deadline.map_or(deadline, |cur| cur.min(deadline)));
        }
        capture_bytes = capture_bytes.saturating_add(super::session::payload_bytes(&att.captures));
    }
    for preserved in st.preserved_captures.values() {
        capture_bytes = capture_bytes.saturating_add(super::session::payload_bytes(&preserved.captures));
    }
    if capture_bytes > MAX_GLOBAL_IDLE_CAPTURE_BYTES {
        flags |= SUMMARY_CAPTURES_OVER_CAP;
    }
    let summary = SessionSummary { earliest_deadline, any_wire_tabs, flags };
    st.session_summary.set(Some((rpc_ver, summary)));
    summary
}

/// Exact tracked/flag input snapshot covering `reconcile_sessions` and its trailing helpers
/// (`maybe_start_capability_probe`, `sync_mcp_suppression`, `sync_remote_tunnels`,
/// `drain_start_waiters`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ReconcileStamp {
    pub(super) rpc_ver: u64,
    source: (u64, u64),
    checkout: (u64, u64),
    starts: (u64, u64),
    tabs: (u64, u64),
    route: (u64, u64),
    sessions: (u64, u64),
    running: (u64, u64),
    inboxes: (u64, u64),
    pending: (u64, u64),
    requests: (u64, u64),
    launch: (u64, u64),
    rune_mcp_ver: u64,
    default_dir_ver: u64,
    browser_remote_ver: u64,
    live_browser_tabs: (u64, u32),
    outbound_results_ver: u64,
    connected_bases_ver: u64,
    server_runtime_ver: u64,
    parked_stamp: u64,
    pending_side_effects_ver: u64,
    flags: u8,
}

impl ReconcileStamp {
    #[inline]
    pub(super) fn parked_unchanged(&self, cur: &Self) -> bool {
        self.parked_stamp == cur.parked_stamp && self.checkout == cur.checkout
    }

    #[inline]
    pub(super) fn probe_inputs_changed(&self, cur: &Self) -> bool {
        self.rpc_ver != cur.rpc_ver
            || self.source != cur.source
            || self.checkout != cur.checkout
            || self.tabs != cur.tabs
            || self.route != cur.route
            || self.default_dir_ver != cur.default_dir_ver
            || self.server_runtime_ver != cur.server_runtime_ver
            || self.launch != cur.launch
    }

    #[inline]
    pub(super) fn suppression_inputs_changed(&self, cur: &Self) -> bool {
        self.rpc_ver != cur.rpc_ver || self.rune_mcp_ver != cur.rune_mcp_ver
    }

    #[inline]
    pub(super) fn tunnel_inputs_changed(&self, cur: &Self) -> bool {
        self.rpc_ver != cur.rpc_ver
            || self.browser_remote_ver != cur.browser_remote_ver
            || self.flags != cur.flags
    }

    #[inline]
    pub(super) fn idle_prune_inputs_changed(&self, cur: &Self, defer_routed: bool) -> bool {
        self.rpc_ver != cur.rpc_ver
            || self.checkout != cur.checkout
            || (!defer_routed && self.route != cur.route)
            || self.tabs != cur.tabs
            || self.sessions != cur.sessions
            || self.starts != cur.starts
            || self.running != cur.running
            || self.inboxes != cur.inboxes
            || self.pending != cur.pending
            || self.requests != cur.requests
            || self.live_browser_tabs != cur.live_browser_tabs
            || self.browser_remote_ver != cur.browser_remote_ver
            || self.outbound_results_ver != cur.outbound_results_ver
            || self.parked_stamp != cur.parked_stamp
            || (!defer_routed && self.pending_side_effects_ver != cur.pending_side_effects_ver)
            || (self.flags ^ cur.flags) & FLAG_ACTIVE_SYNC != 0
    }
}

/// Exact tracked/flag input snapshot covering `SessionAttachment::sync_tabs`,
/// `active_browser_tab_for_session` (`panel_root`), `ensure_tab_cdp`, and
/// `AttachEvent::StateChanged` for attached sessions in step 4 of `poll`.
///
/// Omits `app.route` (never read by `sync_tabs`) so held-key tab switching never forces step-4
/// churn, and gates `panel_root` inputs (`checkout`, `tabs`, `sessions`, `launch`) on
/// `any_wire_tabs` so text-only tabs pay zero `sync_tabs` churn on SSE metadata writes while
/// sessions with live wire browser tabs keep subagent `focused_tab_id` exact.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TabsSyncStamp {
    rpc_ver: u64,
    browser: (u64, u64),
    side_ver: u64,
    checkout: (u64, u64),
    tabs: (u64, u64),
    sessions: (u64, u64),
    launch: (u64, u64),
    agent_tools: bool,
}

/// Non-transcript inputs read by `holds_transcript_busy` for active-server agent-tab sessions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct HoldsBusyKey {
    pub(super) rpc_ver: u64,
    browser: (u64, u64),
    checkout: (u64, u64),
    source: (u64, u64),
    stops: (u64, u64),
    running: (u64, u64),
    inboxes: (u64, u64),
    starts: (u64, u64),
    unsent: (u64, u64),
}

/// Cached narrow busy-session summary for `holds_transcript_busy` keyed by [`HoldsBusyKey`] and
/// `app.transcripts` `(cell_id, version)`.
#[derive(Clone, Copy)]
pub(super) struct HoldsBusyCache {
    pub(super) key: HoldsBusyKey,
    pub(super) transcripts: (u64, u64),
    pub(super) has_active_agent: bool,
    pub(super) busy: (u64, u32),
}

/// Input snapshot gating `RpcHoldManager::quiet_wake` to O(1) on quiet frames even while an agent
/// tab is open or in its 30 s unthrottle cooldown. Uses narrow per-held-session
/// `holds_transcript_busy` (not coarse `app.transcripts`) so unrelated streaming token deltas
/// never bust `step4_quiet`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct HoldsQuietStamp {
    pub(super) busy_key: HoldsBusyKey,
    transcript_busy: (u64, u32),
    parked_stamp: u64,
}

/// Pre-step-4 tracked versions used to verify neither `browser` nor `panels::SIDE` moved while
/// iterating session attachments.
#[derive(Clone, Copy)]
pub(super) struct Step4Pre {
    pub(super) rpc_ver: u64,
    browser_ver: u64,
    side_ver: u64,
}

pub(super) fn step4_pre(app: &App) -> Step4Pre {
    Step4Pre {
        rpc_ver: app.kernel.slots.version(&BROWSER_RPC),
        browser_ver: super::super::poll_fast::effective_browser_cell(app).1,
        side_ver: crate::panels::structural_version(app).1,
    }
}

/// Advances `reconcile_stamp`, `tabs_sync_stamp`, and (when `pure_cdp` added zero OOPIF
/// bootstrap requests or dirty sessions) `session_summary`, `holds_quiet_cache`, and
/// `holds_busy_cache` across step 3 CDP ingestion so ordinary console/network traffic stays O(1)
/// on quiet frames.
pub(super) fn carry_forward_cdp_rpc_ver(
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
pub(super) fn finish_step4(app: &App, pre: Step4Pre, mutated_state: bool, had_tick_effects: bool) {
    let post_rpc_ver = app.kernel.slots.version(&BROWSER_RPC);
    let settled = pre.browser_ver == super::super::poll_fast::effective_browser_cell(app).1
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

/// Order-independent `(xor, count)` of sessions owning at least one live non-private browser tab,
/// cached by `app.workspace_panes.browser` version (O(1) on quiet frames, zero SipHash on ticks)
/// while still avoiding invalidating `ReconcileStamp` on CEF frame paints, URL edits, or title ticks.
fn live_browser_tabs_stamp(app: &App, st: &BrowserRpcState) -> (u64, u32) {
    let browser_cell = super::super::poll_fast::effective_browser_cell(app);
    if let Some((ver, cached)) = st.live_tabs_cache.get()
        && ver == browser_cell
    {
        return cached;
    }
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let out = if browser.session_tabs.is_empty() {
        (0, 0)
    } else {
        let (mut xor, mut count) = (0u64, 0u32);
        for (sid, ids) in &browser.session_tabs {
            if super::comes_back::has_live_non_private_tab(browser, ids) {
                xor ^= hash_str(sid);
                count = count.wrapping_add(1);
            }
        }
        (xor, count)
    };
    st.live_tabs_cache.set(Some((browser_cell, out)));
    out
}

pub(super) fn reconcile_stamp(app: &App, st: &BrowserRpcState) -> ReconcileStamp {
    let rpc_ver = app.kernel.slots.version(&BROWSER_RPC);
    let host = &Tracked::untracked(&app.workspace_panes.browser).host;
    let any_remote = session_summary(st, rpc_ver).any_remote();
    let flags = u8::from(host.engine_caps_known())
        | (u8::from(host.engine_remote_proxy()) << 1)
        | (u8::from(host.message_waker().is_some()) << 2)
        | (u8::from(app.persists()) << 3)
        | if Tracked::untracked(&app.stops).active_sync.synced() { FLAG_ACTIVE_SYNC } else { 0 };
    ReconcileStamp {
        rpc_ver,
        source: cell(&app.source),
        checkout: cell(app.checkout.tracked()),
        starts: cell(&app.queue.starts),
        tabs: cell(&app.tabs),
        route: cell(&app.route),
        sessions: crate::session_cost::sessions_structural_version(app),
        running: cell(&app.running),
        inboxes: cell(&app.inboxes),
        pending: cell(&app.pending),
        requests: cell(&app.requests),
        launch: cell(&app.launch),
        rune_mcp_ver: app.kernel.slots.version(&crate::rune_mcp::RUNE_MCP),
        default_dir_ver: Tracked::version(&app.default_dir),
        browser_remote_ver: if any_remote { super::super::poll_fast::effective_browser_cell(app).1 } else { 0 },
        live_browser_tabs: live_browser_tabs_stamp(app, st),
        outbound_results_ver: super::session::outbound_results_version(),
        connected_bases_ver: connected_bases_version(),
        server_runtime_ver: crate::servers::runtime::version(),
        parked_stamp: app.checkout.parked_browser_rpc_stamp(),
        pending_side_effects_ver: app.kernel.slots.version(&crate::session::meta::open::PENDING_SIDE_EFFECTS),
        flags,
    }
}

pub(super) fn tabs_sync_stamp(app: &App, rpc_ver: u64) -> TabsSyncStamp {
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
        browser: super::super::poll_fast::effective_browser_cell(app),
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
pub(super) fn step4_quiet(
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

/// O(1) dormant fast exit at the top of `browser_rpc::poll`: returns `true` when zero sessions
/// are attached, worker/CDP queues are empty, no holds/wakes/dirty syncs exist, and reconcile /
/// probe inputs are unchanged since the last settled poll.
pub(super) fn is_dormant_poll(app: &mut App) -> bool {
    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        if !st.sessions.is_empty()
            || !st.holds.is_empty()
            || !st.start_waiters.is_empty()
            || !st.router.dirty_sync_sessions.is_empty()
            || st.held_worker_msg.is_some()
            || st.wake.get() != super::hold::RpcWake::Idle
            || st.idle_sweep.get() != super::idle_prune::IdleSweepState::Idle
        {
            return false;
        }
        let host = &Tracked::untracked(&app.workspace_panes.browser).host;
        if host.has_cdp_events() || host.cdp_events_dropped() > st.router.last_logged_cdp_drops {
            return false;
        }
    }
    if let Ok(msg) = app.kernel.slots.untracked(&BROWSER_RPC).worker_rx.try_recv() {
        app.kernel.slots.get_mut(&BROWSER_RPC).held_worker_msg = Some(msg);
        return false;
    }
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    if !app.live() || app.browser_unsupported() {
        return st.reconcile_stamp.get().is_none();
    }
    let Some(prev) = st.reconcile_stamp.get() else {
        return false;
    };
    let cur = reconcile_stamp(app, st);
    if prev != cur {
        return false;
    }
    st.preserved_captures.is_empty() || !session_summary(st, cur.rpc_ver).captures_over_cap()
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SessionSummary>() <= 24);
    assert!(std::mem::size_of::<TabsSyncStamp>() <= 104);
    assert!(std::mem::size_of::<Step4Pre>() <= 24);
};
