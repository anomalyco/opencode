use rune::Tracked;
use rune::time::Instant;

use super::super::hold::RpcWake;
use super::super::idle_prune::IdleSweepState;
use super::super::reconcile::session_running_on;
use super::super::session::is_idle_evictable;
use super::super::{BROWSER_RPC, BrowserRpcState};
use super::{
    HoldsBusyCache, HoldsBusyKey, HoldsQuietStamp, Step4Pre, TabsSyncStamp, cell, hash_str,
    reconcile_stamp, session_summary,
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

/// O(1) dormant fast exit at the top of `browser_rpc::poll`: returns `true` when zero sessions
/// are attached, worker/CDP queues are empty, no holds/wakes/dirty syncs exist, and reconcile /
/// probe inputs are unchanged since the last settled poll.
pub(in super::super) fn is_dormant_poll(app: &mut App) -> bool {
    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        if !st.sessions.is_empty()
            || !st.holds.is_empty()
            || !st.start_waiters.is_empty()
            || !st.router.dirty_sync_sessions.is_empty()
            || st.held_worker_msg.is_some()
            || st.wake.get() != RpcWake::Idle
            || st.idle_sweep.get() != IdleSweepState::Idle
            || st.tunnels.next_wake().is_some()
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
