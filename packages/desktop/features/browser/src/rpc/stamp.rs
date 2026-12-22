//! Read-only version stamps and O(1) idle checks for `browser_rpc::poll` and
//! `reconcile_sessions`, so unchanged frames do zero allocations, zero SipHash passes, zero
//! `O(sessions)` map scans, and zero `get_mut(&BROWSER_RPC)` writes.

mod poll;

use rune::time::Instant;

use super::session::{MAX_ACTIVE_DIAGNOSTICS_BYTES, MAX_GLOBAL_IDLE_CAPTURE_BYTES};
use super::super::host::BrowserRpcHost;
use super::workers::connected_bases_version;
use super::BrowserRpcState;

pub use poll::{cert_epochs, is_quiet_settled_poll, next_due_clock};
pub(super) use poll::{
    carry_forward_cdp_rpc_ver, clear_browser_rpc_on_screen_for_deferred_route,
    clear_browser_rpc_peeked_worker_msgs, finish_step4, is_dormant_poll, route_defer_eligible,
    step4_pre, step4_quiet, tabs_sync_stamp,
};

/// Bit in [`ReconcileStamp::flags`] tracking `active_sync_synced`.
const FLAG_ACTIVE_SYNC: u8 = 1 << 4;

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
const SUMMARY_DIAGNOSTICS_OVER_CAP: u8 = 1 << 5;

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
    #[inline]
    const fn diagnostics_over_cap(self) -> bool { self.flags & SUMMARY_DIAGNOSTICS_OVER_CAP != 0 }
    #[inline]
    fn set_diagnostics_over_cap(&mut self, over: bool) {
        if over {
            self.flags |= SUMMARY_DIAGNOSTICS_OVER_CAP;
        } else {
            self.flags &= !SUMMARY_DIAGNOSTICS_OVER_CAP;
        }
    }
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
    let mut diag_bytes: usize = 0;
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
        for diag in att.diagnostics.values() {
            diag_bytes = diag_bytes.saturating_add(diag.estimated_bytes());
        }
    }
    for preserved in st.preserved_captures.values() {
        capture_bytes = capture_bytes.saturating_add(super::session::payload_bytes(&preserved.captures));
    }
    if capture_bytes > MAX_GLOBAL_IDLE_CAPTURE_BYTES {
        flags |= SUMMARY_CAPTURES_OVER_CAP;
    }
    if diag_bytes > MAX_ACTIVE_DIAGNOSTICS_BYTES {
        flags |= SUMMARY_DIAGNOSTICS_OVER_CAP;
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
    active_server_hash: u64,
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

/// Order-independent `(xor, count)` of sessions owning at least one live non-private browser tab,
/// cached by `app.workspace_panes.browser` version (O(1) on quiet frames, zero SipHash on ticks)
/// while still avoiding invalidating `ReconcileStamp` on CEF frame paints, URL edits, or title ticks.
fn live_browser_tabs_stamp(app: &dyn BrowserRpcHost, st: &BrowserRpcState) -> (u64, u32) {
    let browser_cell = app.effective_browser_cell();
    if let Some((ver, cached)) = st.live_tabs_cache.get()
        && ver == browser_cell
    {
        return cached;
    }
    let browser = app.browser_untracked();
    let out = if browser.session_tabs.is_empty() {
        (0, 0)
    } else {
        let (mut xor, mut count) = (0u64, 0u32);
        for ((srv, sid), ids) in &browser.session_tabs {
            if super::comes_back::has_live_non_private_tab(browser, ids) {
                xor ^= hash_pair(srv.as_str(), sid.as_str());
                count = count.wrapping_add(1);
            }
        }
        (xor, count)
    };
    st.live_tabs_cache.set(Some((browser_cell, out)));
    out
}

pub(super) fn reconcile_stamp(app: &dyn BrowserRpcHost, st: &BrowserRpcState) -> ReconcileStamp {
    let rpc_ver = app.rpc_cell().1;
    let host = &app.browser_untracked().host;
    let any_remote = session_summary(st, rpc_ver).any_remote();
    let hs = app.rpc_reconcile_host_stamp();
    let flags = u8::from(host.engine_caps_known())
        | (u8::from(host.engine_remote_proxy()) << 1)
        | (u8::from(host.message_waker().is_some()) << 2)
        | (u8::from(app.persists()) << 3)
        | if hs.active_synced { FLAG_ACTIVE_SYNC } else { 0 };
    ReconcileStamp {
        rpc_ver,
        active_server_hash: hash_str(app.active_server().as_str()),
        source: hs.source,
        checkout: hs.checkout,
        starts: hs.starts,
        tabs: hs.tabs,
        route: hs.route,
        sessions: hs.sessions,
        running: hs.running,
        inboxes: hs.inboxes,
        pending: hs.pending,
        requests: hs.requests,
        launch: hs.launch,
        rune_mcp_ver: hs.rune_mcp_ver,
        default_dir_ver: hs.default_dir_ver,
        browser_remote_ver: if any_remote { app.effective_browser_cell().1 } else { 0 },
        live_browser_tabs: live_browser_tabs_stamp(app, st),
        outbound_results_ver: super::session::outbound_results_version(),
        connected_bases_ver: connected_bases_version(),
        server_runtime_ver: hs.server_runtime_ver,
        parked_stamp: hs.parked_stamp,
        pending_side_effects_ver: hs.pending_side_effects_ver,
        flags,
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SessionSummary>() <= 24);
    assert!(std::mem::size_of::<TabsSyncStamp>() <= 104);
    assert!(std::mem::size_of::<Step4Pre>() <= 24);
};
