//! Which sessions attach their browser besides the one on screen, and when a session another
//! window took comes back to this one (`packages/gui-plugins/src/browser/{model,prompt-gate}.ts`,
//! opencode#65969).

mod candidates;

use std::collections::BTreeMap;

use opencode_kit::browser_rpc::{AttachEffect, AttachEvent, AttachMachine, AttachState, BlockReason};
use opencode_kit::model::BrowserGrant;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;
use rustc_hash::FxHashSet;

use super::effects::{PollGuardEffect, PollGuardEvent, step_poll_guard_cell};
use super::reconcile::{session_browser_grant_on, session_root_on, session_running_on};
use super::session::SessionAttachment;
use super::super::host::{BrowserPane, BrowserRpcHost};
use super::{BrowserRpcState, apply_batch_effects};

pub(super) use candidates::{is_child_session_on, keep_subagents, subagent_busy_or_unsynced, unopened};

type Key = (ServerKey, String);

/// Cap on cold offscreen sessions whose hibernated browser-tab `host_id -> tab_<uuid>` IDs are
/// stashed across idle pruning so lazy re-attach restores identical wire IDs.
const MAX_PRESERVED_WIRE_SESSIONS: usize = 64;

/// Whether `t` is a non-private browser tab backed by an active (live, hidden, frozen, or waking)
/// engine tab — excluding `TabResidency::Hibernated` and non-engine placeholder tabs so
/// hibernated disk-restored tabs do not pin offscreen `browser-rpc-attach` threads.
#[inline]
pub(super) fn is_active_engine_non_private_tab(t: &browser_pane::BrowserTab) -> bool {
    !matches!(t.context, browser_pane::ContextKind::Private)
        && t.has_engine_tab()
        && !t.residency().is_hibernated()
}

/// Whether any tab ID in `ids` refers to an active-engine (non-hibernated) non-private browser tab
/// in `browser.host`.
#[inline]
pub(super) fn has_live_non_private_tab(browser: &BrowserPane, ids: &[u64]) -> bool {
    ids.iter()
        .copied()
        .any(|id| browser.host.tab(id).is_some_and(is_active_engine_non_private_tab))
}

/// Whether `sid` currently owns at least one active-engine (non-hibernated) non-private browser
/// tab in `BrowserHost`. Live, hidden, frozen, and waking CEF tabs stay permanently pinned.
pub(super) fn has_active_engine_browser_tab(app: &dyn BrowserRpcHost, server: &ServerKey, sid: &str) -> bool {
    let browser = app.browser_untracked();
    browser
        .tabs_for(server, sid)
        .is_some_and(|ids| has_live_non_private_tab(browser, ids))
}

fn has_active_engine_wire_tab(app: &dyn BrowserRpcHost, att: &SessionAttachment) -> bool {
    if att.host_to_wire.is_empty() {
        return false;
    }
    let browser = app.browser_untracked();
    att.host_to_wire
        .keys()
        .copied()
        .any(|id| browser.host.tab(id).is_some_and(is_active_engine_non_private_tab))
}

fn has_active_work(att: &SessionAttachment) -> bool {
    !att.active_commands.is_empty()
        || !att.fetch_aborts.is_empty()
        || !att.pending_close_tabs.is_empty()
        || att.trace_recording.is_some()
        || !att.cpu_started.is_empty()
        || !att.heap_chunks.is_empty()
}

/// Whether `att` owns active-engine browser tabs (when attached — stale `host_to_wire` on detached
/// `Backoff`/`Replaced` entries and hibernated-only tabs do not pin), queued non-HTML previews,
/// pending outbound command results, or active work. Cold desktop captures are stashed in
/// `BrowserRpcState::preserved_captures` across idle pruning instead of pinning an OS thread.
pub(super) fn has_attachment_pin(app: &dyn BrowserRpcHost, att: &SessionAttachment) -> bool {
    (att.attach.is_attached() && has_active_engine_wire_tab(app, att))
        || att.pending_previews.has_queued()
        || att.has_pending_outbound()
        || has_active_work(att)
}

/// Whether `server_key` has a live SSE stream, matching `reconcile_sessions` (`st.sse_connected`
/// or shared `CONNECTED_BASES` for parked servers / sibling windows on the same base URL).
pub(super) fn is_sse_ready(app: &dyn BrowserRpcHost, st: &BrowserRpcState, server_key: &ServerKey) -> bool {
    st.sse_connected.get(server_key).copied().unwrap_or(false)
        || super::reconcile::resolve_server(app, server_key)
            .is_some_and(|srv| super::workers::is_base_connected(&srv.base))
}

/// Stashes `host_id -> tab_<uuid>` mappings for still-open non-private tabs of `key` when its
/// attachment is pruned so lazy re-attach restores identical wire IDs.
pub(super) fn stash_preserved_wire_tabs(
    st: &mut BrowserRpcState,
    browser: &BrowserPane,
    key: Key,
    att: &SessionAttachment,
) {
    if att.host_to_wire.is_empty() && att.restored_wire_tabs.is_empty() {
        return;
    }
    let Some(sids) = browser.session_tabs.get(&key) else {
        st.preserved_wire_tabs.remove(&key);
        return;
    };
    let mut kept = BTreeMap::new();
    for (&hid, wid) in att.restored_wire_tabs.iter().chain(att.host_to_wire.iter()) {
        if sids.contains(&hid)
            && browser
                .host
                .tab(hid)
                .is_some_and(|t| !matches!(t.context, browser_pane::ContextKind::Private))
        {
            kept.insert(hid, wid.clone());
        }
    }
    if kept.is_empty() {
        st.preserved_wire_tabs.remove(&key);
        return;
    }
    st.preserved_wire_tabs.insert(key, kept);
    while st.preserved_wire_tabs.len() > MAX_PRESERVED_WIRE_SESSIONS {
        let _ = st.preserved_wire_tabs.pop_first();
    }
}

/// True if any preserved wire-tab entry references a closed (or now-private) browser tab.
pub(super) fn has_stale_preserved_wire_tabs(
    st: &BrowserRpcState,
    browser: &BrowserPane,
) -> bool {
    st.preserved_wire_tabs.iter().any(|(key, tabs)| {
        browser.session_tabs.get(key).is_none_or(|sids| {
            tabs.keys().any(|hid| {
                !sids.contains(hid)
                    || browser
                        .host
                        .tab(*hid)
                        .is_none_or(|t| matches!(t.context, browser_pane::ContextKind::Private))
            })
        })
    })
}

/// Drops preserved wire-tab entries whose individual browser tabs were closed, while retaining
/// background subagents and transiently unlisted servers whose browser tabs remain open.
pub(super) fn prune_preserved_wire_tabs(
    st: &mut BrowserRpcState,
    browser: &BrowserPane,
) {
    st.preserved_wire_tabs.retain(|key, tabs| {
        let Some(sids) = browser.session_tabs.get(key) else {
            return false;
        };
        tabs.retain(|hid, _| {
            sids.contains(hid)
                && browser
                    .host
                    .tab(*hid)
                    .is_some_and(|t| !matches!(t.context, browser_pane::ContextKind::Private))
        });
        !tabs.is_empty()
    });
}

/// The sessions another window took and has let go since: the server revoked the grant that
/// window's attachment held, as when it closed (`model.ts` `session.released`).
pub(super) fn released(app: &dyn BrowserRpcHost) -> Vec<Key> {
    app.rpc_untracked()
        .sessions
        .iter()
        .filter(|(_, att)| matches!(att.attach.state, AttachState::Blocked { reason: BlockReason::Replaced }))
        .filter(|(k, _)| session_browser_grant_on(app, &k.0, &k.1) == Some(BrowserGrant::Free))
        .map(|(k, _)| k.clone())
        .collect()
}

/// What an open session's attachment does at this poll: it attaches when it has not, and one
/// another window took comes back when the person came to it here (`came`) or that window let
/// it go (`released`): never on focus, a press, a key or an agent's action, which would fail
/// the commands an agent has in flight in the window that holds it.
pub(super) fn wake(attach: &mut AttachMachine, came: bool, released: bool, now: Instant) -> Vec<AttachEffect> {
    let mut effects = attach.step(AttachEvent::EnsureAttached, now);
    if came {
        effects.extend(attach.step(AttachEvent::Take, now));
    }
    if released {
        effects.extend(attach.step(AttachEvent::Released, now));
    }
    effects
}

/// The session on screen changed: the one the person came to, if any (`model.ts`
/// `session.routed`, whose wake takes).
pub(super) fn came_on_screen(st: &mut BrowserRpcState, routed_now: Option<&Key>) -> Option<Key> {
    if st.on_screen.as_ref() == routed_now {
        return None;
    }
    st.on_screen = routed_now.cloned();
    st.on_screen.clone()
}

/// The person sends a prompt to `session_id` from this window, or opens its browser here: the
/// session's browser is this window's, so one another window took comes back and a suspended
/// attachment resumes (`model.ts` `ready`, `open`). Never called for focus, a press, a key or
/// an agent's action.
pub fn person_came(app: &mut dyn BrowserRpcHost, session_id: &str) {
    if !app.is_live() || !app.browser_rpc_enabled() {
        return;
    }
    let now = Instant::now();
    let active = app.active_server().clone();
    let target = (active, session_id.to_owned());
    let key = {
        let st = app.rpc_untracked();
        let found = if st.sessions.contains_key(&target) {
            Some(target)
        } else {
            st.sessions.keys().find(|(_, sid)| sid == session_id).cloned()
        };
        found.filter(|k| {
            st.sessions.get(k).is_some_and(|att| {
                !matches!(att.attach.state, AttachState::Suspended { .. }) || is_sse_ready(app, st, &k.0)
            })
        })
    };
    let Some(key) = key else { return };
    let effects = {
        let st = app.rpc_mut();
        let Some(att) = st.sessions.get_mut(&key) else { return };
        att.attach.step(AttachEvent::Take, now)
    };
    if !effects.is_empty() {
        let batch = vec![(key, effects)];
        apply_batch_effects(app, batch, None);
    } else {
        app.rpc_untracked().sync_ui_tracked();
    }
}

/// Wakes a `Suspended` attachment on an explicit user or agent edge without stealing
/// `Blocked::Replaced` from another window (`model.ts` `session.wake`, `takes: false`).
pub(super) fn wake_suspended(app: &mut dyn BrowserRpcHost, server_key: &ServerKey, session_id: &str) {
    if !app.is_live() || !app.browser_rpc_enabled() {
        return;
    }
    let should_wake = {
        let st = app.rpc_untracked();
        st.sessions
            .iter()
            .find(|((k, sid), _)| k == server_key && sid.as_str() == session_id)
            .is_some_and(|(_, att)| matches!(att.attach.state, AttachState::Suspended { .. }))
            && is_sse_ready(app, st, server_key)
    };
    if !should_wake {
        return;
    }
    let key = (server_key.clone(), session_id.to_owned());
    let now = Instant::now();
    let effects = {
        let st = app.rpc_mut();
        let Some(att) = st.sessions.get_mut(&key) else { return };
        att.attach.step(AttachEvent::Wake, now)
    };
    if !effects.is_empty() {
        apply_batch_effects(app, vec![(key, effects)], None);
    }
}

/// Wakes the owning root session's `Suspended` attachment when the person selects, focuses, or
/// reloads browser tab `host_id`, without stealing `Blocked::Replaced` from another window.
pub fn wake_tab_suspended(app: &mut dyn BrowserRpcHost, host_id: u64) {
    if !app.is_live() || !app.browser_rpc_enabled() {
        return;
    }
    let target = {
        let st = app.rpc_untracked();
        if !st.sessions.values().any(|att| matches!(att.attach.state, AttachState::Suspended { .. })) {
            return;
        }
        app.browser_untracked()
            .session_tabs
            .iter()
            .find(|(_, ids)| ids.contains(&host_id))
            .map(|((srv, owner), _)| (srv.clone(), session_root_on(app, srv, owner)))
    };
    if let Some((srv, root_sid)) = target {
        wake_suspended(app, &srv, &root_sid);
    }
}

/// How disposing local attachment state handles the cached `SessionInfo.browser` grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GrantOnDispose {
    /// SSE dropped/reconnected or location shut down: optimistically clear non-blocked active-server
    /// `Held` grants to `Free` locally so reconnect/resume does not wait on stale cached grants.
    ResetToFree,
    /// Connected steady-state idle pruning: leave `SessionInfo.browser` untouched so the server's
    /// `session.permissions` stream remains authoritative and a locally blocked (`RemoteUnproxied`)
    /// entry can never clear another desktop's live `Held` grant.
    PreserveServerHeld,
}

pub(super) fn dispose_keys(app: &mut dyn BrowserRpcHost, drop_keys: Vec<Key>, grant: GrantOnDispose) {
    if drop_keys.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut disposed = Vec::new();
    {
        let (browser, st) = app.browser_untracked_and_rpc_mut();
        for key in drop_keys {
            st.routed_sessions.remove(&key);
            if let Some(mut old) = st.remove_session(&key) {
                stash_preserved_wire_tabs(st, browser, key.clone(), &old);
                super::session::stash_preserved(&mut st.preserved_captures, browser, key, &mut old);
                let blocked = matches!(old.attach.state, AttachState::Blocked { .. });
                let _ = old.attach.step(AttachEvent::Dispose, now);
                disposed.push((old, blocked));
            }
        }
        st.reconcile_stamp.set(None);
    }
    if disposed.is_empty() {
        return;
    }
    if grant == GrantOnDispose::ResetToFree {
        reset_disposed_active_grants(app, &disposed);
    }
    for (mut old, _) in disposed {
        old.dispose_cleanup(app);
    }
    super::suppression::sync_mcp_suppression(app);
    super::tunnel::sync_remote_tunnels(app);
}

/// Drops genuinely idle text-only off-screen attachments on `server_key` across SSE
/// drops/reconnects so hidden tabs do not fire `browser/attach` herds during restart drains or
/// cold Location recovery; visible tabs, running sessions, attachments owning browser tabs or
/// captures, and active recordings/commands stay attached, while pruned tabs re-attach lazily on
/// focus or authoritative background execution (`unopened`).
pub(super) fn prune_offscreen(app: &mut dyn BrowserRpcHost, server_key: &ServerKey) {
    let mut visible: FxHashSet<String> = app.other_windows_shown_on(server_key).into_iter().collect();
    if let Some((server, id)) = app.routed_session()
        && server == server_key
    {
        visible.insert(id.to_owned());
        visible.insert(session_root_on(app, server_key, id));
    }
    let active_srv = app.active_server();
    let st = app.rpc_untracked();
    let drop_keys: Vec<Key> = st
        .sessions
        .iter()
        .filter(|((k, sid), att)| {
            let root = session_root_on(app, server_key, sid);
            let busy = super::reconcile::session_busy_on(app, server_key, sid)
                || (k != active_srv && super::reconcile::parked_session_busy(app, k, sid));
            k == server_key
                && !visible.contains(sid.as_str())
                && !visible.contains(&root)
                && !busy
                && !st.start_waiters.iter().any(|w| w.matches(k, sid))
                && !st.tunnels.owns_session(k, sid, att.attach.connection_id())
                && !has_attachment_pin(app, att)
                && !has_active_engine_browser_tab(app, k, sid)
        })
        .map(|(k, _)| k.clone())
        .collect();
    dispose_keys(app, drop_keys, GrantOnDispose::ResetToFree);
}

/// The server evicted `directory` (`location.shutdown`): drop idle, off-screen attachments in
/// that folder so their backoff timers do not immediately re-boot the evicted location. Returning
/// to the tab or waking it in the background re-attaches via `reconcile_sessions`.
pub fn on_location_shutdown(app: &mut dyn BrowserRpcHost, server_key: &ServerKey, directory: &str) {
    if directory.is_empty() {
        return;
    }
    let dir_key = opencode_servers::home::same_directory_key(directory);
    let routed = app.routed_session().filter(|(server, _)| *server == server_key).map(|(_, id)| id);
    let active_on_server = app.active_server() == server_key;
    let drop_keys: Vec<Key> = app.rpc_untracked()
        .sessions
        .iter()
        .filter(|((k, sid), att)| {
            let busy = if active_on_server {
                app.family_busy(sid)
            } else {
                session_running_on(app, server_key, sid)
                    || super::reconcile::parked_session_busy(app, server_key, sid)
            };
            k == server_key
                && opencode_servers::home::same_directory_key(&att.location.directory) == dir_key
                && routed != Some(sid.as_str())
                && !busy
                && !has_active_work(att)
                && !has_attachment_pin(app, att)
                && !has_active_engine_browser_tab(app, k, sid)
        })
        .map(|(k, _)| k.clone())
        .collect();
    dispose_keys(app, drop_keys, GrantOnDispose::ResetToFree);
}

fn reset_disposed_active_grants(app: &mut dyn BrowserRpcHost, disposed: &[(SessionAttachment, bool)]) {
    let active_srv = app.active_server();
    let sids: Vec<&str> = disposed
        .iter()
        .filter(|(old, blocked)| !*blocked && old.server_key == *active_srv)
        .map(|(old, _)| old.session_id.as_str())
        .collect();
    if !sids.is_empty() {
        app.clear_held_browser_grants_on_active(&sids);
    }
}

/// Tears down all active browser RPC attachments, held HTTP attach streams, remote tunnels,
/// prompt-gate waiters, tab unthrottle holds, capability verdicts, and MCP suppression when
/// `!app.is_live() || !app.browser_rpc_enabled()` (e.g., Browser plugin disabled in Settings).
/// Preserves `sse_connected` so toggling the Browser plugin back on resumes cleanly without
/// requiring a restart.
pub(super) fn deactivate_if_active(app: &mut dyn BrowserRpcHost) -> bool {
    super::express::clear(app);
    super::stamp::clear_browser_rpc_peeked_worker_msgs(app);
    let needs_clear = {
        let st = app.rpc_untracked();
        while st.worker_rx.try_recv().is_ok() {}
        st.held_worker_msg.is_some()
            || st.poll_guard.get().has_deferred_reconcile()
            || !st.start_waiters.is_empty()
            || !st.sessions.is_empty()
            || !st.routed_sessions.is_empty()
            || !st.preserved_wire_tabs.is_empty()
            || !st.preserved_captures.is_empty()
            || st.on_screen.is_some()
            || !st.created_starts.is_empty()
            || !st.router.dirty_sync_sessions.is_empty()
            || !st.server_verdicts.is_empty()
            || !st.mcp_suppressed.is_empty()
            || !st.holds.is_empty()
            || !st.tunnels.is_empty()
            || st.wake.get() != super::hold::RpcWake::Idle
            || st.idle_sweep.get() != super::idle_prune::IdleSweepState::Idle
            || st.reconcile_stamp.get().is_some()
            || st.tabs_sync_stamp.get().is_some()
            || st.agent_tabs.has_deferred()
    };
    if !needs_clear {
        return false;
    }
    let pre_ui_ver = rune::Tracked::version(&app.rpc_untracked().ui_tracked);
    super::start_gate::release_start_waiters(app);
    let now = Instant::now();
    let mut disposed = Vec::new();
    let mut holds = {
        let st = app.rpc_mut();
        let (worker_tx, worker_rx) = std::sync::mpsc::channel();
        st.worker_tx = worker_tx;
        st.worker_rx = worker_rx;
        st.held_worker_msg = None;
        let _ = step_poll_guard_cell(&st.poll_guard, PollGuardEvent::ClearDeferred);
        st.routed_sessions.clear();
        st.preserved_wire_tabs.clear();
        super::session::offload_all_preserved(std::mem::take(&mut st.preserved_captures));
        st.on_screen = None;
        st.created_starts.clear();
        st.router.clear();
        if !st.server_verdicts.is_empty() {
            st.server_verdicts.clear();
            st.probe_gen = st.probe_gen.saturating_add(1);
        }
        for (_, mut old) in std::mem::take(&mut st.sessions) {
            let blocked = matches!(old.attach.state, AttachState::Blocked { .. });
            let _ = old.attach.step(AttachEvent::Dispose, now);
            disposed.push((old, blocked));
        }
        st.wake.set(super::hold::RpcWake::Idle);
        st.reconcile_stamp.set(None);
        st.tabs_sync_stamp.set(None);
        st.session_summary.set(None);
        st.live_tabs_cache.set(None);
        st.holds_quiet_cache.set(None);
        st.holds_busy_cache.set(None);
        st.reconcile_scratch.borrow_mut().trim_to_rest();
        super::idle_prune::reset(st);
        std::mem::take(&mut st.holds)
    };
    holds.clear(app);
    reset_disposed_active_grants(app, &disposed);
    for (mut old, _) in disposed {
        old.dispose_cleanup(app);
    }
    app.rpc_mut().agent_tabs.clear_deferred();
    super::suppression::sync_mcp_suppression(app);
    super::tunnel::sync_remote_tunnels(app);
    let st = app.rpc_untracked();
    st.sync_ui_tracked() || rune::Tracked::version(&st.ui_tracked) != pre_ui_ver
}

/// Syncs browser RPC immediately after the built-in `browser` plugin's enabled or loaded state
/// changes (Settings toggle, sibling-window sync, or post-stage-B record load).
pub fn on_browser_plugin_changed(app: &mut dyn BrowserRpcHost) {
    let Some(st) = app.try_rpc_untracked() else {
        return;
    };
    if matches!(
        step_poll_guard_cell(&st.poll_guard, PollGuardEvent::DeferReconcile),
        PollGuardEffect::Deferred
    ) {
        return;
    }
    if !app.is_live() || !app.browser_rpc_enabled() {
        let _ = deactivate_if_active(app);
        return;
    }
    let _ = super::reconcile::reconcile_sessions(app, Instant::now());
    app.rpc_untracked().sync_ui_tracked();
}
