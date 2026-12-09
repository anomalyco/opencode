//! Read-only version stamps and idle checks for `browser_rpc::poll` and `reconcile_sessions`, so
//! unchanged frames do zero allocations and zero `get_mut(&BROWSER_RPC)` writes.

use rune::Tracked;
use rune::time::Instant;

use super::workers::connected_bases_version;
use super::{BROWSER_RPC, BrowserRpcState};
use crate::App;

use super::reconcile::session_running_on;
use super::session::{MAX_GLOBAL_IDLE_CAPTURE_BYTES, is_idle_evictable};

#[inline]
fn cell<T>(t: &Tracked<T>) -> (u64, u64) {
    (Tracked::id(t), Tracked::version(t))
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
    flags: u8,
}

/// Exact tracked/flag input snapshot covering `SessionAttachment::sync_tabs`, `ensure_tab_cdp`,
/// and `AttachEvent::StateChanged` for attached sessions in step 4 of `poll`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TabsSyncStamp {
    rpc_ver: u64,
    browser: (u64, u64),
    side_ver: u64,
    checkout: (u64, u64),
    tabs: (u64, u64),
    route: (u64, u64),
    sessions: (u64, u64),
    launch: (u64, u64),
    agent_tools: bool,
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
        browser_ver: Tracked::version(&app.workspace_panes.browser),
        side_ver: crate::panels::structural_version(app).1,
    }
}

/// Records `tabs_sync_stamp` only when neither `browser` nor `panels::SIDE` moved during step 4
/// (otherwise clears it to `None` so one more settle pass runs next frame), and carries forward
/// `reconcile_stamp.rpc_ver` on pure tab-inventory syncs to avoid step 2 <-> step 4 ping-pong.
pub(super) fn finish_step4(app: &App, pre: Step4Pre, mutated_state: bool, had_tick_effects: bool) {
    let post_rpc_ver = app.kernel.slots.version(&BROWSER_RPC);
    let settled = pre.browser_ver == Tracked::version(&app.workspace_panes.browser)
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
/// avoiding invalidating `ReconcileStamp` on CEF frame paints, URL edits, or title ticks.
fn live_browser_tabs_stamp(app: &App) -> (u64, u32) {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    if browser.session_tabs.is_empty() {
        return (0, 0);
    }
    use std::hash::{Hash, Hasher};
    let (mut xor, mut count) = (0u64, 0u32);
    for (sid, ids) in &browser.session_tabs {
        if super::comes_back::has_live_non_private_tab(browser, ids) {
            let mut h = std::hash::DefaultHasher::new();
            sid.hash(&mut h);
            xor ^= h.finish();
            count = count.wrapping_add(1);
        }
    }
    (xor, count)
}

pub(super) fn reconcile_stamp(app: &App, st: &BrowserRpcState) -> ReconcileStamp {
    let host = &Tracked::untracked(&app.workspace_panes.browser).host;
    let any_remote = st.sessions.iter().any(|((k, _), att)| !(k.is_sidecar() && att.server.is_local()));
    let flags = u8::from(host.engine_caps_known())
        | (u8::from(host.engine_remote_proxy()) << 1)
        | (u8::from(host.message_waker().is_some()) << 2)
        | (u8::from(app.persists()) << 3)
        | (u8::from(Tracked::untracked(&app.stops).active_sync.synced()) << 4);
    ReconcileStamp {
        rpc_ver: app.kernel.slots.version(&BROWSER_RPC),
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
        browser_remote_ver: if any_remote { Tracked::version(&app.workspace_panes.browser) } else { 0 },
        live_browser_tabs: live_browser_tabs_stamp(app),
        outbound_results_ver: super::session::outbound_results_version(),
        connected_bases_ver: connected_bases_version(),
        server_runtime_ver: crate::servers::runtime::version(),
        parked_stamp: app.checkout.parked_browser_rpc_stamp(),
        flags,
    }
}

pub(super) fn tabs_sync_stamp(app: &App, rpc_ver: u64) -> TabsSyncStamp {
    TabsSyncStamp {
        rpc_ver,
        browser: cell(&app.workspace_panes.browser),
        side_ver: crate::panels::structural_version(app).1,
        checkout: cell(app.checkout.tracked()),
        tabs: cell(&app.tabs),
        route: cell(&app.route),
        sessions: crate::session_cost::sessions_structural_version(app),
        launch: cell(&app.launch),
        agent_tools: Tracked::untracked(&app.workspace_panes.browser).host.engine_agent_tools(),
    }
}

/// Returns `Some(earliest_wake)` when step 4 of `poll` has zero pending work and can skip taking
/// `get_mut(&BROWSER_RPC)`; returns `None` when step 4 must run.
pub(super) fn step4_quiet(app: &App, st: &BrowserRpcState, now: Instant, tabs_stamp: TabsSyncStamp) -> Option<Option<Instant>> {
    let tabs_synced = st.tabs_sync_stamp.get() == Some(tabs_stamp);
    let mut earliest_wake: Option<Instant> = None;
    let mut capture_bytes: usize = 0;
    for att in st.sessions.values() {
        if !att.bootstrap_frame_reqs.is_empty()
            || !att.pending_close_tabs.is_empty()
            || !att.active_commands.is_empty()
            || att.pending_previews.has_queued()
            || !att.hold_touched.is_empty()
            || !att.heap_chunks.is_empty()
            || att.trace_recording.as_ref().is_some_and(|r| r.auto_stopped.is_none())
            || att.cpu_started.values().any(|r| r.auto_stopped.is_none())
            || (att.attach.is_attached() && !tabs_synced)
        {
            return None;
        }
        if let Some(deadline) = att.attach.next_deadline() {
            if now >= deadline {
                return None;
            }
            earliest_wake = Some(earliest_wake.map_or(deadline, |cur| cur.min(deadline)));
        }
        for list in att.captures.values() {
            for c in list {
                capture_bytes = capture_bytes.saturating_add(c.bytes.len());
            }
        }
    }
    if capture_bytes > MAX_GLOBAL_IDLE_CAPTURE_BYTES {
        let active_server = crate::servers::runtime::active(app);
        let active_root = app.active_session_id().map(|sid| app.panel_root(sid));
        let any_evictable = st.sessions.iter().any(|((srv, sid), att)| {
            if !is_idle_evictable(att) {
                return false;
            }
            let protected = if srv == active_server {
                active_root == Some(app.panel_root(sid)) || app.session_busy(sid) || app.subtree_busy(sid)
            } else {
                session_running_on(app, srv, sid)
            };
            !protected
        });
        if any_evictable {
            return None;
        }
    }
    if let Some(hold_wake) = st.holds.quiet_wake(app, &st.sessions, now)? {
        earliest_wake = Some(earliest_wake.map_or(hold_wake, |cur| cur.min(hold_wake)));
    }
    Some(earliest_wake)
}
