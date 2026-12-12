//! Multi-server reconciliation and lifecycle disposal for `experimental.browser` v4 attachments
//! (`packages/app/src/runtime/plugin/host-apis.tsx` `sessions`,
//! `packages/gui-plugins/src/browser/model.ts` `session.presence`).
//!
//! Keeps attachments alive for every active route, browser-owning tab, and active/busy session across
//! active and parked servers, while idle text-only offscreen tabs are pruned after 30 s or LRU-capped (`idle_prune`)
//! and lazily re-attached on focus or background resume; binds each attachment across
//! both the checked-out server and every parked server in the window, binding each attachment to
//! its own [`Server`] handle (never substituting `active_server`'s handle for a parked server).

use std::collections::{BTreeMap, btree_map::Entry};

use opencode_kit::browser_rpc::{AttachEvent, AttachState, BlockReason, LocationRef};
use opencode_kit::client::Server;
use opencode_kit::model::BrowserGrant;
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rune::time::Instant;
use rustc_hash::FxHashSet;

use super::session::SessionAttachment;
use super::start_gate::{drain_start_waiters, release_start_waiters};
use super::suppression::{maybe_start_capability_probe, sync_mcp_suppression};
use super::workers::{clear_base_connected, is_base_connected};
use super::{BROWSER_RPC, apply_batch_effects, comes_back, stamp, tunnel};
use crate::{App, Route};

pub(super) type Key = (ServerKey, String);

/// True when two [`Server`] handles share the same base URL, auth header, and locality flag.
#[inline]
pub(super) fn same_handle(a: &Server, b: &Server) -> bool {
    a.same_target(b) && a.is_local() == b.is_local()
}

/// Resolves `key`'s own live [`Server`] handle across checked-out and parked halves (never
/// substituting `active_server`). Returns `None` when signed out, removed, in fixture mode, or
/// when a non-sidecar server is `Phase::Unlisted` (offline `.invalid` placeholder).
pub(super) fn resolve_server(app: &App, key: &ServerKey) -> Option<Server> {
    if !key.is_sidecar()
        && matches!(
            Tracked::untracked(&app.launch).phase(key.as_str()),
            Some(crate::launch::Phase::Unlisted)
        )
    {
        return None;
    }
    crate::servers::runtime::live_server_for_key(app, key)
}

/// Resolves `sid`'s known workspace directory on `server_key` (active or parked), falling back to
/// `fallback` so we never attach under `$HOME` before `Incoming::Sessions` arrives.
pub(super) fn session_directory_for(app: &App, server_key: &ServerKey, sid: &str, fallback: &str) -> String {
    if *server_key == *crate::servers::runtime::active(app) {
        if let Some(info) = app.session(sid)
            && !info.directory.is_empty()
        {
            return info.directory.clone();
        }
        return fallback.to_owned();
    }
    crate::servers::runtime::with_parked_session_data(app, server_key, |sessions, _| {
        sessions
            .iter()
            .find(|info| info.id == sid && !info.directory.is_empty())
            .map(|info| info.directory.clone())
    })
    .flatten()
    .unwrap_or_else(|| fallback.to_owned())
}

/// Whether `sid` is currently in `server_key`'s `running` set (active or parked).
pub(super) fn session_running_on(app: &App, server_key: &ServerKey, sid: &str) -> bool {
    if *server_key == *crate::servers::runtime::active(app) {
        app.running.contains(sid)
    } else {
        crate::servers::runtime::with_parked_session_data(app, server_key, |_, running| running.contains(sid))
            .unwrap_or(false)
    }
}

/// Whether `sid` on `server_key` is currently busy (full `App::session_busy` on the checked-out
/// server; parked server's `running` set otherwise).
pub(super) fn session_busy_on(app: &App, server_key: &ServerKey, sid: &str) -> bool {
    if *server_key == *crate::servers::runtime::active(app) {
        app.session_busy(sid)
    } else {
        session_running_on(app, server_key, sid)
    }
}

/// Returns `sid`'s server-reported [`BrowserGrant`] on `server_key` (active or parked).
pub(super) fn session_browser_grant_on(app: &App, server_key: &ServerKey, sid: &str) -> Option<BrowserGrant> {
    if *server_key == *crate::servers::runtime::active(app) {
        app.session(sid).map(|info| info.browser)
    } else {
        crate::servers::runtime::with_parked_session_data(app, server_key, |sessions, _| {
            sessions.iter().find(|info| info.id == sid).map(|info| info.browser)
        })
        .flatten()
    }
}

/// Root session ID for `sid` on `server_key` when that root has an open non-draft tab on
/// `server_key` (mirrors `App::panel_root` for both checked-out and parked servers).
pub(super) fn session_root_on(app: &App, server_key: &ServerKey, sid: &str) -> String {
    if *server_key == *crate::servers::runtime::active(app) {
        return app.panel_root(sid).to_owned();
    }
    let has_tab = |id: &str| app.tabs.iter().any(|t| !t.is_draft() && t.server == *server_key && t.id == id);
    if has_tab(sid) {
        return sid.to_owned();
    }
    let root = crate::servers::runtime::with_parked_session_data(app, server_key, |sessions, _| {
        let mut cur = sid;
        for _ in 0..64 {
            let Some(parent) = sessions
                .iter()
                .find(|s| s.id == cur)
                .and_then(|s| s.parent.as_deref())
                .filter(|p| !p.is_empty() && *p != cur)
            else {
                break;
            };
            cur = parent;
        }
        cur.to_owned()
    });
    let inbox_layout = Tracked::untracked(&app.layout).motion.target() == crate::layout_state::TabLayout::Inbox;
    match root {
        Some(r) if r != sid && (has_tab(&r) || inbox_layout) => r,
        _ => sid.to_owned(),
    }
}

/// Whether `sid` on a parked (non-active) `server_key` currently has active execution, queued
/// steering/compaction work, pending permissions/questions, or in-flight requests.
pub(super) fn parked_session_busy(app: &App, server_key: &ServerKey, sid: &str) -> bool {
    if Tracked::untracked(&app.queue.starts).has(sid) {
        return true;
    }
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server_key,
        |_, running, inboxes, pending, requests| {
            running.contains(sid)
                || inboxes.get(sid).is_some_and(comes_back::inbox_has_work)
                || pending.iter().any(|p| p.session() == sid)
                || requests.iter().any(|(s, _)| s == sid)
        },
    )
    .unwrap_or(false)
}

/// Whether any live `BROWSER_RPC` attachment currently has in-flight commands, fetches, outbound
/// results, queued previews, active profiling, or an active attach/load handshake (used by
/// `keep_awake` to hold a system-only keep-awake / App Nap assertion until work settles to idle).
pub(crate) fn has_active_rpc_work(app: &App) -> bool {
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    st.sessions.values().any(|att| {
        matches!(att.attach.state, AttachState::Connecting { .. } | AttachState::Loading { .. })
            || !att.active_commands.is_empty()
            || !att.fetch_aborts.is_empty()
            || !att.pending_close_tabs.is_empty()
            || att.pending_previews.has_queued()
            || att.has_pending_outbound()
            || att.trace_recording.as_ref().is_some_and(|r| r.auto_stopped.is_none())
            || att.cpu_started.values().any(|r| r.auto_stopped.is_none())
            || !att.heap_chunks.is_empty()
    })
}

/// Preserves live attachments across cross-server tab switches and non-tabbed layouts (e.g.
/// `TabLayout::Inbox`) when the session owns active-engine browser tabs, has an attachment pin,
/// owns a remote server's active tunnel, or is busy on a parked server. Signed-out, unlisted, or
/// removed servers still dispose cleanly once `resolve_server` returns `None`.
fn preserve_live_sessions(app: &App, active_srv: &ServerKey, open_dirs: &mut BTreeMap<Key, String>) {
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    if st.sessions.is_empty() {
        return;
    }
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let mut remote_servers_with_tabs: FxHashSet<&str> = FxHashSet::default();
    for t in browser.host.tabs() {
        if let browser_pane::ContextKind::RemoteServer { server_id, .. } = &t.context
            && t.has_engine_tab()
            && !t.residency().is_hibernated()
        {
            remote_servers_with_tabs.insert(server_id.as_str());
        }
    }
    let inbox_layout = Tracked::untracked(&app.layout).motion.target() == crate::layout_state::TabLayout::Inbox;
    let starts = Tracked::untracked(&app.queue.starts);
    for (key, att) in &st.sessions {
        if open_dirs.contains_key(key) || att.location.directory.is_empty() {
            continue;
        }
        if starts.has(&key.1) && !st.created_starts.contains(key) {
            continue;
        }
        let owns_remote_tunnel = remote_servers_with_tabs.contains(key.0.as_str())
            && st.tunnels.owns_session(&key.0, &key.1, att.attach.connection_id());
        let parked_busy = key.0 != *active_srv && parked_session_busy(app, &key.0, &key.1);
        let keep = comes_back::has_active_engine_browser_tab(app, &key.1)
            || comes_back::has_attachment_pin(app, att)
            || owns_remote_tunnel
            || parked_busy
            || (inbox_layout && st.routed_sessions.contains(key));
        if keep {
            open_dirs.insert(key.clone(), att.location.directory.clone());
        }
    }
}

/// Reconciles `BROWSER_RPC.sessions` against open session tabs and the active route across ALL
/// live servers (active and parked), preserving parked attachments across cross-server switches
/// while cleanly disposing closed tabs, signed-out/removed servers, and replaced server handles.
pub(super) fn reconcile_sessions(app: &mut App, now: Instant) -> bool {
    if !app.live() || app.browser_unsupported() {
        app.kernel.slots.untracked(&BROWSER_RPC).reconcile_stamp.set(None);
        return false;
    }
    let (cur_stamp, prev_stamp) = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let cur = stamp::reconcile_stamp(app, st);
        let prev = st.reconcile_stamp.get();
        if prev == Some(cur) {
            return false;
        }
        (cur, prev)
    };
    if let Some(prev) = prev_stamp
        && prev.is_deferring_text_route_reconcile(
            app,
            app.kernel.slots.untracked(&BROWSER_RPC),
            &cur_stamp,
        )
    {
        app.clear_browser_rpc_on_screen_for_deferred_route();
        return false;
    }
    // Skip new-session starts until `POST /api/session` returns (`created_starts`).
    let stale_starts = app
        .kernel
        .slots
        .untracked(&BROWSER_RPC)
        .created_starts
        .iter()
        .any(|(_, sid)| !app.queue.starts.has(sid));
    if stale_starts {
        app.kernel
            .slots
            .get_mut(&BROWSER_RPC)
            .created_starts
            .retain(|(_, sid)| app.queue.starts.has(sid));
    }
    let pending_create = |srv: &ServerKey, sid: &str| {
        app.queue.starts.has(sid)
            && !app
                .kernel
                .slots
                .untracked(&BROWSER_RPC)
                .created_starts
                .iter()
                .any(|(k, id)| k == srv && id == sid)
    };
    let prev_dir = |key: &Key| -> &str {
        app.kernel
            .slots
            .untracked(&BROWSER_RPC)
            .sessions
            .get(key)
            .map_or("", |att| att.location.directory.as_str())
    };
    let active_srv = crate::servers::runtime::active(app);
    let parked_unchanged = prev_stamp.is_some_and(|p| p.parked_unchanged(&cur_stamp));
    let mut open_dirs: BTreeMap<Key, String> = BTreeMap::new();
    for t in &app.tabs {
        if !t.is_draft() && !pending_create(&t.server, &t.id) {
            let key = (t.server.clone(), t.id.clone());
            let prev = prev_dir(&key);
            let fallback = if !t.directory.is_empty() { t.directory.as_str() } else { prev };
            let dir = if t.server != *active_srv
                && !fallback.is_empty()
                && ((parked_unchanged && !prev.is_empty())
                    || (!app.kernel.slots.untracked(&BROWSER_RPC).routed_sessions.contains(&key)
                        && !session_running_on(app, &t.server, &t.id)))
            {
                if !prev.is_empty() { prev.to_owned() } else { fallback.to_owned() }
            } else {
                session_directory_for(app, &t.server, &t.id, fallback)
            };
            if !dir.is_empty() {
                open_dirs.insert(key, dir);
            }
        }
    }
    let mut routed_now: Option<Key> = None;
    let mut defer_routed = false;
    if let Route::Session { server: rk, id } = &*app.route
        && !pending_create(rk, id)
    {
        let key = (rk.clone(), id.clone());
        let already_active = app
            .kernel
            .slots
            .untracked(&BROWSER_RPC)
            .sessions
            .get(&key)
            .is_some_and(|att| {
                !matches!(att.attach.state, AttachState::Blocked { reason: BlockReason::Replaced })
            });
        defer_routed = crate::session::meta::open::is_side_effects_armed(app, rk, id)
            && !already_active
            && !comes_back::has_active_engine_browser_tab(app, id);
        if !defer_routed {
            let dir = session_directory_for(app, rk, id, prev_dir(&key));
            if !dir.is_empty() {
                open_dirs.insert(key.clone(), dir);
                routed_now = Some(key);
            } else if open_dirs.contains_key(&key) {
                routed_now = Some(key);
            }
        }
    }

    comes_back::keep_subagents(app, &mut open_dirs);
    preserve_live_sessions(app, active_srv, &mut open_dirs);
    if routed_now.is_none()
        && !defer_routed
        && let Route::Session { server: rk, id } = &*app.route
        && !pending_create(rk, id)
    {
        let key = (rk.clone(), id.clone());
        if open_dirs.contains_key(&key) {
            routed_now = Some(key);
        }
    }
    let (unopened, released) = (comes_back::unopened(app, &open_dirs), comes_back::released(app));
    let mut resolved_servers: BTreeMap<ServerKey, Option<Server>> = BTreeMap::new();
    for (srv_key, _) in open_dirs.keys() {
        resolved_servers
            .entry(srv_key.clone())
            .or_insert_with(|| resolve_server(app, srv_key));
    }
    let open_tab_keys: BTreeMap<Key, ()> = app
        .tabs
        .iter()
        .filter(|t| !t.is_draft())
        .map(|t| ((t.server.clone(), t.id.clone()), ()))
        .collect();
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let host = &browser.host;
    let engine_known = host.engine_caps_known();
    let engine_remote_proxy = host.engine_remote_proxy();
    let needs_mut = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let screen_changed = st.on_screen.as_ref() != routed_now.as_ref();
        let routed_changed = routed_now.as_ref().is_some_and(|k| !st.routed_sessions.contains(k))
            || !unopened.is_empty()
            || st
                .routed_sessions
                .iter()
                .any(|k| !open_dirs.contains_key(k) && !open_tab_keys.contains_key(k));
        let stale_preserved = (!st.preserved_wire_tabs.is_empty()
            && comes_back::has_stale_preserved_wire_tabs(st, browser))
            || (!st.preserved_captures.is_empty()
                && super::session::has_stale_preserved(&st.preserved_captures, browser));
        let mut sessions_changed = false;
        if !screen_changed && !routed_changed && !stale_preserved {
            let mut wanted_count = 0usize;
            for (k, dir) in &open_dirs {
                if !st.routed_sessions.contains(k) {
                    continue;
                }
                let Some(Some(srv)) = resolved_servers.get(&k.0) else {
                    continue;
                };
                wanted_count += 1;
                let Some(att) = st.sessions.get(k) else {
                    sessions_changed = true;
                    break;
                };
                if !same_handle(&att.server, srv) || att.location.directory != *dir {
                    sessions_changed = true;
                    break;
                }
                let same_machine = k.0.is_sidecar() && srv.is_local();
                let sse_ready = st.sse_connected.get(&k.0).copied().unwrap_or(false)
                    || is_base_connected(&srv.base);
                if !same_machine && engine_known && !engine_remote_proxy {
                    if !matches!(att.attach.state, AttachState::Blocked { reason: BlockReason::RemoteUnproxied }) {
                        sessions_changed = true;
                        break;
                    }
                } else if sse_ready
                    && (released.contains(k)
                        || matches!(
                            att.attach.state,
                            AttachState::Idle | AttachState::Blocked { reason: BlockReason::RemoteUnproxied }
                        ))
                {
                    sessions_changed = true;
                    break;
                }
            }
            sessions_changed |= wanted_count != st.sessions.len();
        }
        screen_changed || routed_changed || sessions_changed || stale_preserved
    };
    let mut changed = false;
    let mut pending_effects = Vec::new();
    let mut disposed = Vec::new();
    if needs_mut {
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        let came = comes_back::came_on_screen(st, routed_now.as_ref());
        st.routed_sessions.extend(routed_now.into_iter().chain(unopened));
        st.routed_sessions
            .retain(|k| open_dirs.contains_key(k) || open_tab_keys.contains_key(k));
        comes_back::prune_preserved_wire_tabs(st, browser);
        super::session::prune_preserved(&mut st.preserved_captures, browser);
        let wanted: BTreeMap<Key, (String, Server)> = open_dirs
            .into_iter()
            .filter(|(k, _)| st.routed_sessions.contains(k))
            .filter_map(|(k, dir)| {
                let srv = resolved_servers.get(&k.0)?.clone()?;
                Some((k, (dir, srv)))
            })
            .collect();
        let existing_keys: Vec<Key> = st.sessions.keys().cloned().collect();
        for key in existing_keys {
            let keep = wanted
                .get(&key)
                .is_some_and(|(_, srv)| st.sessions.get(&key).is_some_and(|att| same_handle(&att.server, srv)));
            if !keep
                && let Some(mut old) = st.remove_session(&key)
            {
                comes_back::stash_preserved_wire_tabs(st, browser, key.clone(), &old);
                let handle_replaced = wanted
                    .get(&key)
                    .is_some_and(|(_, next_srv)| !same_handle(&old.server, next_srv));
                if handle_replaced {
                    // Never preserve desktop captures across changed server URLs or credentials;
                    // drop stashed entries for this server and let `dispose_cleanup` offload `old`.
                    super::session::drop_server_from_preserved(&mut st.preserved_captures, &key.0);
                    st.probe_gen = st.probe_gen.saturating_add(1);
                    st.server_verdicts.remove(&key.0);
                } else {
                    super::session::stash_preserved(&mut st.preserved_captures, browser, key.clone(), &mut old);
                }
                let _ = old.attach.step(AttachEvent::Dispose, now);
                disposed.push(old);
                changed = true;
            }
        }
        for (key, (dir, srv)) in wanted {
            let same_machine = key.0.is_sidecar() && srv.is_local();
            let sse_ready = st.sse_connected.get(&key.0).copied().unwrap_or(false)
                || is_base_connected(&srv.base);
            let waker = st.waker.clone();
            let att = match st.sessions.entry(key.clone()) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => {
                    changed = true;
                    st.next_diag_scope = st.next_diag_scope.saturating_add(1);
                    let mut att = SessionAttachment::new(
                        key.0.clone(),
                        key.1.clone(),
                        LocationRef::new(dir.clone(), None),
                        srv.clone(),
                        st.next_diag_scope,
                        waker,
                    );
                    if let Some(preserved) = st.preserved_wire_tabs.remove(&key) {
                        att.seed_preserved_wire_tabs(preserved);
                    }
                    if let Some(preserved) = st.preserved_captures.remove(&key) {
                        if preserved.endpoint_key == srv.endpoint_key() {
                            att.seed_preserved_captures(preserved);
                        } else {
                            super::session::offload_preserved(preserved);
                        }
                    }
                    e.insert(att)
                }
            };
            if att.location.directory != dir {
                att.location.directory = dir;
                let effs = att.attach.step(AttachEvent::SessionMoved, now);
                if !effs.is_empty() {
                    pending_effects.push((key.clone(), effs));
                }
            }
            if !same_machine && engine_known && !engine_remote_proxy {
                // Fail-closed security rule: never attach to remote servers when the running
                // engine lacks `Ready.remote_proxy` confinement.
                let effs = att.attach.step(AttachEvent::RequireRemoteProxy, now);
                if !effs.is_empty() {
                    pending_effects.push((key, effs));
                }
            } else if sse_ready {
                let effs = comes_back::wake(
                    &mut att.attach,
                    came.as_ref() == Some(&key),
                    released.contains(&key),
                    now,
                );
                if !effs.is_empty() {
                    pending_effects.push((key, effs));
                }
            }
        }
    }
    for mut old in disposed {
        old.dispose_cleanup(app);
    }
    apply_batch_effects(app, pending_effects, None);
    if needs_mut || prev_stamp.is_none_or(|p| p.probe_inputs_changed(&cur_stamp)) {
        maybe_start_capability_probe(app);
    }
    if needs_mut || prev_stamp.is_none_or(|p| p.suppression_inputs_changed(&cur_stamp)) {
        sync_mcp_suppression(app);
    }
    if needs_mut || prev_stamp.is_none_or(|p| p.tunnel_inputs_changed(&cur_stamp)) {
        tunnel::sync_remote_tunnels(app);
    }
    if needs_mut || !app.kernel.slots.untracked(&BROWSER_RPC).start_waiters.is_empty() {
        drain_start_waiters(app);
    }
    if needs_mut || prev_stamp.is_none_or(|p| p.idle_prune_inputs_changed(&cur_stamp, defer_routed)) {
        changed |= super::idle_prune::sync_on_reconcile(app, now);
    }
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let next_stamp = if needs_mut || app.kernel.slots.version(&BROWSER_RPC) != cur_stamp.rpc_ver {
        stamp::reconcile_stamp(app, st)
    } else {
        cur_stamp
    };
    st.reconcile_stamp.set(Some(next_stamp));
    changed
}

/// Disposes all browser RPC attachments, cached capability verdict, SSE readiness, and remote
/// tunnel for `server_key` when `servers::runtime::refit` removes, signs out, or replaces its
/// connection (URL, auth, or controller attempt change). Preserves `routed_sessions` so open tabs
/// re-attach against the new handle once the server comes back.
pub fn on_server_replaced(app: &mut App, server_key: &ServerKey, old_base: &str) {
    if !old_base.is_empty() && !crate::servers::runtime::other_server_uses_base(app, server_key, old_base) {
        clear_base_connected(old_base);
    }
    let has_state = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        st.sessions.keys().any(|(k, _)| k == server_key)
            || st.preserved_captures.keys().any(|(k, _)| k == server_key)
            || st.sse_connected.contains_key(server_key)
            || st.server_verdicts.contains_key(server_key)
            || st.mcp_suppressed.contains_key(server_key)
            || st.tunnels.has_server(server_key)
            || !st.start_waiters.is_empty()
    };
    if !has_state {
        app.kernel.slots.untracked(&BROWSER_RPC).reconcile_stamp.set(None);
        return;
    }
    let now = Instant::now();
    let mut disposed = Vec::new();
    {
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        st.sse_connected.remove(server_key);
        if st.server_verdicts.remove(server_key).is_some() {
            st.probe_gen = st.probe_gen.saturating_add(1);
        }
        super::session::drop_server_from_preserved(&mut st.preserved_captures, server_key);
        let drop_keys: Vec<Key> = st.sessions.keys().filter(|(k, _)| k == server_key).cloned().collect();
        for key in drop_keys {
            if let Some(mut old) = st.remove_session(&key) {
                comes_back::stash_preserved_wire_tabs(st, browser, key, &old);
                let _ = old.attach.step(AttachEvent::Dispose, now);
                disposed.push(old);
            }
        }
        st.reconcile_stamp.set(None);
    }
    for mut old in disposed {
        old.dispose_cleanup(app);
    }
    sync_mcp_suppression(app);
    tunnel::sync_remote_tunnels(app);
    drain_start_waiters(app);
}

/// Disposes every attachment (active and parked), releases prompt-gate waiters, closes remote
/// tunnels, and clears MCP suppression when the window closes.
pub fn dispose_all(app: &mut App) {
    app.clear_browser_rpc_peeked_worker_msgs();
    release_start_waiters(app);
    let now = Instant::now();
    let mut disposed = Vec::new();
    {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        st.routed_sessions.clear();
        st.preserved_wire_tabs.clear();
        super::session::offload_all_preserved(std::mem::take(&mut st.preserved_captures));
        st.on_screen = None;
        st.created_starts.clear();
        st.router.clear();
        for (_, mut old) in std::mem::take(&mut st.sessions) {
            let _ = old.attach.step(AttachEvent::Dispose, now);
            disposed.push(old);
        }
        st.reconcile_stamp.set(None);
        st.tabs_sync_stamp.set(None);
        super::idle_prune::reset(st);
    }
    for mut old in disposed {
        old.dispose_cleanup(app);
    }
    sync_mcp_suppression(app);
    tunnel::sync_remote_tunnels(app);
}
