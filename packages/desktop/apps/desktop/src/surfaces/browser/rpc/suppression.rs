//! Legacy `rune_mcp` `browser_*` suppression and one-shot local RPC capability probing.

use std::collections::{BTreeMap, BTreeSet};

use opencode_kit::browser_rpc::{AttachState, BlockReason, LocationRef};
use opencode_kit::client::Server;
use opencode_kit::model::BrowserGrant;
use opencode_kit::servers::ServerKey;

use super::{BROWSER_RPC, BrowserRpcState, ServerRpcVerdict, WorkerMsg, live_server_clone};
use crate::App;

/// Whether legacy local `browser_*` MCP tools must be refused for one specific session on
/// `server_key`: true while this window's attachment is active / replaced / in short transient
/// reconnect, or while the server reports `BrowserGrant::Held` (this window or another desktop).
/// Unattached sessions (unopened tabs, subagents, failed attaches) return `false` so they fall
/// back to legacy `browser_*` instead of getting zero browser tools.
pub(super) fn session_suppressed(
    app: &App,
    st: &BrowserRpcState,
    server_key: &ServerKey,
    session_id: &str,
) -> bool {
    if st
        .sessions
        .iter()
        .any(|((k, sid), att)| k == server_key && sid == session_id && att.attach.suppresses_local_mcp())
    {
        return true;
    }
    if super::reconcile::session_browser_grant_on(app, server_key, session_id) == Some(BrowserGrant::Held) {
        return true;
    }
    false
}

/// Order-deterministic digest of every `BrowserRpcState` field read by UI-facing helpers
/// (`server_for_session` and `is_mcp_browser_suppressed`), so `ui_tracked` bumps only when
/// UI-visible session ownership or suppression state actually changes.
pub(super) fn ui_visible_digest(st: &BrowserRpcState) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    st.sessions.len().hash(&mut h);
    for ((k, sid), att) in &st.sessions {
        k.hash(&mut h);
        sid.hash(&mut h);
        att.attach.suppresses_local_mcp().hash(&mut h);
        let server_class: u8 = match att.attach.state {
            AttachState::Attached { .. }
            | AttachState::Blocked {
                reason: BlockReason::Replaced | BlockReason::Missing,
            } => 2,
            AttachState::Unsupported | AttachState::Unavailable => 1,
            _ => 0,
        };
        server_class.hash(&mut h);
    }
    st.server_verdicts.len().hash(&mut h);
    for (k, (_, _, v)) in &st.server_verdicts {
        k.hash(&mut h);
        matches!(v, ServerRpcVerdict::LegacyAllowed).hash(&mut h);
    }
    h.finish()
}

/// Fail-closed server-level suppression fallback used only for unscoped callers (`session_id == None`).
pub(super) fn server_suppressed(st: &BrowserRpcState, server_key: &ServerKey) -> bool {
    let mut any_proven_legacy = false;
    for ((k, _), att) in &st.sessions {
        if k != server_key {
            continue;
        }
        if matches!(
            att.attach.state,
            AttachState::Attached { .. }
                | AttachState::Blocked {
                    reason: BlockReason::Replaced | BlockReason::Missing,
                }
        ) {
            return true;
        }
        if matches!(att.attach.state, AttachState::Unsupported | AttachState::Unavailable) {
            any_proven_legacy = true;
        }
    }
    if any_proven_legacy {
        return false;
    }
    !matches!(
        st.server_verdicts.get(server_key),
        Some((_, _, ServerRpcVerdict::LegacyAllowed))
    )
}

/// Runs a one-shot non-mutating capability probe (`POST /api/rpc/experimental.browser/state {}`)
/// on the active same-machine local server when there is no cached verdict yet (Home, Draft,
/// restored/background tabs, or slow SSE before any session attaches).
pub(super) fn maybe_start_capability_probe(app: &mut App) {
    if !app.live() || !app.browser_rpc_enabled() {
        return;
    }
    let Some(server) = live_server_clone(app) else {
        return;
    };
    let active_server = crate::servers::runtime::active(app).clone();
    if !(active_server.is_sidecar() && server.is_local()) {
        return;
    }
    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let already_have = st
            .server_verdicts
            .get(&active_server)
            .is_some_and(|(prev, _, _)| prev.endpoint_key() == server.endpoint_key());
        if already_have {
            return;
        }
        let any_session_active = st.sessions.iter().any(|((k, _), att)| {
            *k == active_server
                && !matches!(att.attach.state, AttachState::Idle | AttachState::Closed)
        });
        if any_session_active {
            return;
        }
    }
    // Probe the server's already-booted default directory (or active draft directory), never
    // `app.projects.first()`, so a server-wide capability check never boots an unopened project.
    let draft = matches!(*app.route, crate::Route::Draft(_))
        .then(|| app.draft_dir())
        .filter(|d| !d.is_empty());
    let probe_dir = crate::start_location::server_directory(app)
        .filter(|d| !d.is_empty())
        .or(draft)
        .unwrap_or(&app.default_dir)
        .to_owned();
    let (worker_tx, waker, generation) = {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        st.probe_gen = st.probe_gen.saturating_add(1);
        let generation = st.probe_gen;
        st.server_verdicts
            .insert(active_server.clone(), (server.clone(), generation, ServerRpcVerdict::Probing));
        st.sync_ui_tracked();
        (st.worker_tx.clone(), st.waker.clone(), generation)
    };
    let location = LocationRef::new(probe_dir, None);
    let tx_err = worker_tx.clone();
    let wake_err = waker.clone();
    let key_err = active_server.clone();
    let srv_err = server.clone();
    if rune::task::spawn("browser-rpc-probe", move || {
        let supported = server.browser_rpc_probe(&location);
        drop(worker_tx.send(WorkerMsg::ProbeEnded {
            server_key: active_server,
            server,
            generation,
            supported,
        }));
        if let Some(w) = waker {
            w();
        }
    })
    .is_err()
    {
        drop(tx_err.send(WorkerMsg::ProbeEnded {
            server_key: key_err,
            server: srv_err,
            generation,
            supported: None,
        }));
        if let Some(w) = wake_err {
            w();
        }
    }
}

pub(super) fn sync_mcp_suppression(app: &mut App) {
    let (verdict_updates, suppressed_updates, next_suppressed) = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let mut session_proofs: BTreeMap<&ServerKey, (&Server, bool)> = BTreeMap::new();
        let mut suppressed_count = 0usize;
        for ((k, _), att) in &st.sessions {
            match att.attach.state {
                AttachState::Attached { .. }
                | AttachState::Blocked {
                    reason: BlockReason::Replaced | BlockReason::Missing,
                } => {
                    session_proofs.insert(k, (&att.server, true));
                }
                AttachState::Unsupported | AttachState::Unavailable => {
                    session_proofs.entry(k).or_insert((&att.server, false));
                }
                _ => {}
            }
            if att.attach.suppresses_local_mcp() {
                suppressed_count += 1;
            }
        }
        let mut verdict_updates: Vec<(ServerKey, Server, ServerRpcVerdict)> = Vec::new();
        for (k, (srv, supported)) in session_proofs {
            let next = if supported { ServerRpcVerdict::Supported } else { ServerRpcVerdict::LegacyAllowed };
            let needs_update = st
                .server_verdicts
                .get(k)
                .is_none_or(|(prev, _, v)| *v != next || prev.endpoint_key() != srv.endpoint_key());
            if needs_update {
                verdict_updates.push((k.clone(), srv.clone(), next));
            }
        }
        let prev_suppressed_count: usize = st.mcp_suppressed.values().map(|(_, s)| s.len()).sum();
        let suppressed_same = suppressed_count == prev_suppressed_count
            && st.sessions.iter().all(|((k, sid), att)| {
                if !att.attach.suppresses_local_mcp() {
                    return true;
                }
                st.mcp_suppressed
                    .get(k)
                    .is_some_and(|(prev_srv, prev_s)| {
                        prev_srv.endpoint_key() == att.server.endpoint_key() && prev_s.contains(sid)
                    })
            });
        if verdict_updates.is_empty() && suppressed_same {
            st.sync_ui_tracked();
            return;
        }
        let (suppressed_updates, next_suppressed) = if suppressed_same {
            (Vec::new(), None)
        } else {
            let mut current: BTreeMap<ServerKey, (Server, BTreeSet<String>)> = BTreeMap::new();
            for ((k, sid), att) in &st.sessions {
                if att.attach.suppresses_local_mcp() {
                    current
                        .entry(k.clone())
                        .or_insert_with(|| (att.server.clone(), BTreeSet::new()))
                        .1
                        .insert(sid.clone());
                }
            }
            let mut updates: Vec<(Server, BTreeSet<String>)> = Vec::new();
            for (k, (srv, sessions)) in &current {
                match st.mcp_suppressed.get(k) {
                    Some((prev_srv, _)) if prev_srv.endpoint_key() != srv.endpoint_key() => {
                        updates.push((prev_srv.clone(), BTreeSet::new()));
                        updates.push((srv.clone(), sessions.clone()));
                    }
                    Some((_, prev_s)) if prev_s == sessions => {}
                    _ => updates.push((srv.clone(), sessions.clone())),
                }
            }
            for (k, (srv, _)) in &st.mcp_suppressed {
                if !current.contains_key(k) {
                    updates.push((srv.clone(), BTreeSet::new()));
                }
            }
            (updates, Some(current))
        };
        (verdict_updates, suppressed_updates, next_suppressed)
    };
    let window_id = app.kernel.slots.untracked(&crate::rune_mcp::RUNE_MCP).window_id();
    let st = app.kernel.slots.get_mut(&BROWSER_RPC);
    for (k, srv, next) in verdict_updates {
        st.probe_gen = st.probe_gen.saturating_add(1);
        let g = st.probe_gen;
        st.server_verdicts.insert(k, (srv, g, next));
    }
    if let Some(current) = next_suppressed {
        st.mcp_suppressed = current;
    }
    st.sync_ui_tracked();
    for (srv, sessions) in suppressed_updates {
        crate::rune_mcp::set_browser_rpc_attached_sessions(window_id, &srv, sessions);
    }
}
