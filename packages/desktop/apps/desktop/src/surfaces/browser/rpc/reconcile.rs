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
use rustc_hash::{FxHashMap, FxHashSet};

use super::session::SessionAttachment;
use super::start_gate::{drain_start_waiters, release_start_waiters};
use super::suppression::{maybe_start_capability_probe, sync_mcp_suppression};
use super::workers::{clear_base_connected, is_base_connected};
use super::{BROWSER_RPC, apply_batch_effects, comes_back, stamp, tunnel};
use crate::{App, Route};

pub(super) type Key = (ServerKey, String);

const SCRATCH_IDLE_TRIM_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// Reusable scratch buffers kept inside `BrowserRpcState` so steady multi-tab reconciles avoid
/// allocating fresh 40-entry `BTreeMap`s and cloning hundreds of `String`s per reconcile.
#[derive(Default)]
pub(super) struct ReconcileScratch {
    open_dirs: BTreeMap<Key, String>,
    /// Cached `(Server, sse_ready)` per unique `ServerKey` for one reconcile pass (avoids locking
    /// `CONNECTED_BASES` per session inside multi-tab loops).
    resolved_servers: FxHashMap<ServerKey, Option<(Server, bool)>>,
    wanted: FxHashMap<Key, (String, Server, bool)>,
    existing_keys: Vec<Key>,
    probe_key: Option<Key>,
    last_used: Option<Instant>,
}

impl ReconcileScratch {
    pub(super) fn trim_to_rest(&mut self) {
        self.open_dirs.clear();
        self.resolved_servers.clear(); self.resolved_servers.shrink_to(4);
        self.wanted.clear(); self.wanted.shrink_to(8);
        self.existing_keys.clear(); self.existing_keys.shrink_to(8);
        self.probe_key = None;
        self.last_used = None;
    }

    #[inline]
    pub(super) fn has_pending_idle_trim(&self) -> bool { self.last_used.is_some() }

    pub(super) fn maybe_trim_idle(&mut self, now: Instant) {
        if let Some(at) = self.last_used && now.saturating_duration_since(at) >= SCRATCH_IDLE_TRIM_AFTER {
            self.trim_to_rest();
        }
    }

    #[cfg(feature = "perf-monitor")]
    pub(super) fn retained_bytes(&self) -> usize {
        use std::mem::size_of;
        let mut total = self.open_dirs.len().saturating_mul(size_of::<(Key, String)>() + 16)
            .saturating_add(self.resolved_servers.capacity().saturating_mul(size_of::<(ServerKey, Option<(Server, bool)>)>() + 1))
            .saturating_add(self.wanted.capacity().saturating_mul(size_of::<(Key, (String, Server, bool))>() + 1))
            .saturating_add(self.existing_keys.capacity().saturating_mul(size_of::<Key>()));
        for ((_, sid), dir) in &self.open_dirs {
            total = total.saturating_add(sid.capacity()).saturating_add(dir.capacity());
        }
        total.saturating_add(self.probe_key.as_ref().map_or(0, |(_, sid)| sid.capacity()))
    }

    fn finish_reconcile(&mut self, now: Instant) {
        self.last_used = Some(now);
        self.resolved_servers.clear();
        if self.resolved_servers.capacity() > 16 { self.resolved_servers.shrink_to(8); }
        let target = self.open_dirs.len().max(16);
        let cap_limit = target.saturating_mul(2);
        self.wanted.clear();
        if self.wanted.capacity() > cap_limit { self.wanted.shrink_to(target); }
        self.existing_keys.clear();
        if self.existing_keys.capacity() > cap_limit { self.existing_keys.shrink_to(target); }
        if let Some((_, sid)) = &mut self.probe_key && sid.capacity() > 128 { *sid = String::new(); }
    }
}

#[inline]
fn set_str_in_place(dst: &mut String, src: &str) {
    if dst.as_str() != src {
        dst.clear();
        dst.push_str(src);
    }
}

fn update_tab_dir(
    app: &App,
    active_srv: &ServerKey,
    parked_unchanged: bool,
    key: &Key,
    t: &crate::tabs::Tab,
    out: &mut String,
) -> bool {
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let prev = st.sessions.get(key).map_or("", |att| att.location.directory.as_str());
    let fallback = if !t.directory.is_empty() { t.directory.as_str() } else { prev };
    if t.server == *active_srv {
        let dir = app
            .session_untracked(&t.id)
            .map(|info| info.directory.as_str())
            .filter(|d| !d.is_empty())
            .unwrap_or(fallback);
        if dir.is_empty() {
            return false;
        }
        set_str_in_place(out, dir);
        return true;
    }
    if !fallback.is_empty()
        && ((parked_unchanged && !prev.is_empty())
            || (!st.routed_sessions.contains(key) && !session_running_on(app, &t.server, &t.id)))
    {
        let chosen = if !prev.is_empty() { prev } else { fallback };
        if chosen.is_empty() {
            return false;
        }
        set_str_in_place(out, chosen);
        return true;
    }
    let dir = session_directory_for(app, &t.server, &t.id, fallback);
    if dir.is_empty() {
        return false;
    }
    set_str_in_place(out, &dir);
    true
}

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
pub(in super::super) fn session_busy_on(app: &App, server_key: &ServerKey, sid: &str) -> bool {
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
    match root {
        Some(r) if r != sid && has_tab(&r) => r,
        _ => sid.to_owned(),
    }
}

/// Whether `sid` on a parked (non-active) `server_key` currently has active execution, queued
/// steering/compaction work, pending permissions/questions, or in-flight requests.
pub(in super::super) fn parked_session_busy(app: &App, server_key: &ServerKey, sid: &str) -> bool {
    let starting = Tracked::untracked(&app.queue.starts).has(sid);
    if starting {
        return true;
    }
    let last_idle = crate::servers::runtime::with_parked_session_data(app, server_key, |sessions, _| {
        sessions.iter().find(|s| s.id == sid).and_then(|s| s.idle.get())
    })
    .flatten();
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server_key,
        |_, running, inboxes, pending, requests| {
            let running_here = running.contains(sid);
            running_here
                || inboxes
                    .get(sid)
                    .is_some_and(|inbox| comes_back::inbox_has_work(inbox, running_here, starting, last_idle))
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

/// Preserves live attachments across cross-server tab switches when the session owns active-engine browser tabs, has an attachment pin,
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
    let starts = Tracked::untracked(&app.queue.starts);
    for (key, att) in &st.sessions {
        if open_dirs.contains_key(key)
            || att.location.directory.is_empty()
            || comes_back::is_child_session_on(app, &key.0, &key.1, active_srv)
        {
            continue;
        }
        if starts.has(&key.1) && !st.created_starts.contains(key) {
            continue;
        }
        let owns_remote_tunnel = remote_servers_with_tabs.contains(key.0.as_str())
            && st.tunnels.owns_session(&key.0, &key.1, att.attach.connection_id());
        let parked_busy = key.0 != *active_srv && parked_session_busy(app, &key.0, &key.1);
        let keep = comes_back::has_active_engine_browser_tab(app, &key.0, &key.1)
            || comes_back::has_attachment_pin(app, att)
            || owns_remote_tunnel
            || parked_busy;
        if keep {
            open_dirs.insert(key.clone(), att.location.directory.clone());
        }
    }
}

/// Reconciles `BROWSER_RPC.sessions` against open session tabs and the active route across ALL
/// live servers (active and parked), preserving parked attachments across cross-server switches
/// while cleanly disposing closed tabs, signed-out/removed servers, and replaced server handles.
pub(super) fn reconcile_sessions(app: &mut App, now: Instant) -> bool {
    if !app.live() || !app.browser_rpc_enabled() {
        return comes_back::deactivate_if_active(app);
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
    let defer_route = prev_stamp.is_some_and(|prev| {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        prev.is_deferring_text_route_reconcile(app, st, &cur_stamp)
            || (matches!(Tracked::untracked(&app.route), Route::Draft(_))
                && st.start_waiters.is_empty()
                && prev.only_route_and_side_effects_changed(&cur_stamp)
                && crate::session::meta::open::is_route_side_effects_armed(app)
                && Tracked::untracked(&app.running).is_empty()
                && Tracked::untracked(&app.pending).is_empty()
                && Tracked::untracked(&app.requests).is_empty()
                && !Tracked::untracked(&app.inboxes).keys().any(|sid| app.inbox_active_for(sid))
                && !app.checkout.has_parked_active_work()
                && !st.sessions.values().any(|att| matches!(att.attach.state, AttachState::Blocked { reason: BlockReason::Replaced })))
    });
    if defer_route {
        app.clear_browser_rpc_on_screen_for_deferred_route();
        return false;
    }
    // Skip new-session starts until `POST /api/session` returns (`created_starts`).
    let stale_starts = app.kernel.slots.untracked(&BROWSER_RPC).created_starts.iter().any(|(_, sid)| !app.queue.starts.has(sid));
    if stale_starts {
        app.kernel.slots.get_mut(&BROWSER_RPC).created_starts.retain(|(_, sid)| app.queue.starts.has(sid));
    }
    let pending_create = |srv: &ServerKey, sid: &str| {
        app.queue.starts.has(sid)
            && !app.kernel.slots.untracked(&BROWSER_RPC).created_starts.iter().any(|(k, id)| k == srv && id == sid)
    };
    let prev_dir = |key: &Key| -> &str {
        app.kernel.slots.untracked(&BROWSER_RPC).sessions.get(key).map_or("", |att| att.location.directory.as_str())
    };
    let active_srv = crate::servers::runtime::active(app);
    let zero_browser_state = {
        let b = Tracked::untracked(&app.workspace_panes.browser);
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        !b.host.engine_state_flags().0
            && b.host.tabs().is_empty()
            && b.session_tabs.is_empty()
            && st.preserved_captures.is_empty()
            && st.preserved_wire_tabs.is_empty()
    };
    let active_idle = zero_browser_state
        && Tracked::untracked(&app.running).is_empty()
        && Tracked::untracked(&app.inboxes).is_empty()
        && Tracked::untracked(&app.pending).is_empty()
        && Tracked::untracked(&app.requests).is_empty();
    let no_parked = crate::servers::runtime::parked_count(app) == 0;
    let no_busy_or_parked = active_idle && no_parked;
    // Dormant fast exit: skip multi-tab FxHashMap/BTreeMap and CONNECTED_BASES mutex work when
    // zero browser tabs, preserved captures, engine connections, attachments, or BrowserGrants exist.
    let dormant_unrouted = no_busy_or_parked && {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let route_inactive = match Tracked::untracked(&app.route) {
            Route::Session { server: rk, id } => {
                pending_create(rk, id) || crate::session::meta::open::is_side_effects_armed(app, rk, id)
            }
            _ => true,
        };
        route_inactive
            && st.sessions.is_empty()
            && st.routed_sessions.is_empty()
            && st.start_waiters.is_empty()
            && st.on_screen.is_none()
            && !Tracked::untracked(&app.sessions).iter().any(|info| info.browser == BrowserGrant::Held)
    };
    if dormant_unrouted {
        let mut changed = false;
        if prev_stamp.is_none_or(|p| p.probe_inputs_changed(&cur_stamp)) { maybe_start_capability_probe(app); }
        if prev_stamp.is_none_or(|p| p.suppression_inputs_changed(&cur_stamp)) { sync_mcp_suppression(app); }
        if prev_stamp.is_none_or(|p| p.tunnel_inputs_changed(&cur_stamp)) { tunnel::sync_remote_tunnels(app); }
        if prev_stamp.is_none_or(|p| p.idle_prune_inputs_changed(&cur_stamp, true)) { changed |= super::idle_prune::sync_on_reconcile(app, now); }
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let next = if app.kernel.slots.version(&BROWSER_RPC) != cur_stamp.rpc_ver { stamp::reconcile_stamp(app, st) } else { cur_stamp };
        st.reconcile_stamp.set(Some(next));
        return changed;
    }
    let parked_unchanged = prev_stamp.is_some_and(|p| p.parked_unchanged(&cur_stamp));
    let parked_idle = no_parked || (parked_unchanged && !app.checkout.has_parked_active_work());
    let sparse_text_only = active_idle && parked_idle && {
        let tabs = Tracked::untracked(&app.tabs);
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let has_tab = |k: &Key| tabs.iter().any(|t| !t.is_draft() && t.server == k.0 && t.id == k.1);
        let route_has_tab = match Tracked::untracked(&app.route) {
            Route::Session { server: rk, id } => {
                tabs.iter().any(|t| !t.is_draft() && t.server == *rk && t.id == *id)
            }
            _ => true,
        };
        route_has_tab && st.sessions.keys().all(has_tab) && st.routed_sessions.iter().all(has_tab)
    };
    let mut scratch = std::mem::take(
        &mut *app.kernel.slots.untracked(&BROWSER_RPC).reconcile_scratch.borrow_mut(),
    );
    if sparse_text_only {
        let tabs = Tracked::untracked(&app.tabs);
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        scratch.open_dirs.clear();
        let mut insert_tab = |key: &Key| {
            if scratch.open_dirs.contains_key(key) || comes_back::is_child_session_on(app, &key.0, &key.1, active_srv) { return; }
            if let Some(t) = tabs.iter().find(|t| !t.is_draft() && t.server == key.0 && t.id == key.1 && !pending_create(&t.server, &t.id)) {
                let mut dir = String::new();
                if update_tab_dir(app, active_srv, parked_unchanged, key, t, &mut dir) {
                    scratch.open_dirs.insert(key.clone(), dir);
                }
            }
        };
        for key in &st.routed_sessions {
            insert_tab(key);
        }
        // Include the newly routed tab before resolving `routed_now` so restored tabs whose
        // session metadata has not yet loaded retain their saved `Tab.directory` fallback.
        if let Route::Session { server: rk, id } = Tracked::untracked(&app.route)
            && !pending_create(rk, id)
        {
            insert_tab(&(rk.clone(), id.clone()));
        }
    } else {
        let tabs = Tracked::untracked(&app.tabs);
        let mut tab_idx_by_key: FxHashMap<(&ServerKey, &str), usize> =
            FxHashMap::with_capacity_and_hasher(tabs.len(), Default::default());
        for (i, t) in tabs.iter().enumerate() {
            if !t.is_draft() && !pending_create(&t.server, &t.id) && !comes_back::is_child_session_on(app, &t.server, &t.id, active_srv) {
                tab_idx_by_key.insert((&t.server, t.id.as_str()), i);
            }
        }
        scratch.open_dirs.retain(|key, dir| {
            let Some(&idx) = tab_idx_by_key.get(&(&key.0, key.1.as_str())) else { return false };
            update_tab_dir(app, active_srv, parked_unchanged, key, &tabs[idx], dir)
        });
        let probe = scratch.probe_key.get_or_insert_with(|| (active_srv.clone(), String::new()));
        for t in tabs.iter() {
            if t.is_draft() || pending_create(&t.server, &t.id) || comes_back::is_child_session_on(app, &t.server, &t.id, active_srv) { continue; }
            if probe.0 != t.server { probe.0.clone_from(&t.server); }
            probe.1.clear();
            probe.1.push_str(&t.id);
            if scratch.open_dirs.contains_key(probe) { continue; }
            let mut dir = String::new();
            if update_tab_dir(app, active_srv, parked_unchanged, probe, t, &mut dir) {
                scratch.open_dirs.insert((t.server.clone(), t.id.clone()), dir);
            }
        }
    }
    let mut routed_now: Option<Key> = None;
    let mut defer_routed = false;
    if let Route::Session { server: rk, id } = &*app.route
        && !pending_create(rk, id)
        && !comes_back::is_child_session_on(app, rk, id, active_srv)
    {
        let key = (rk.clone(), id.clone());
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        defer_routed = !st.sessions.contains_key(&key) && stamp::route_defer_eligible(app, st, rk, id);
        if !defer_routed {
            let dir = session_directory_for(app, rk, id, prev_dir(&key));
            if !dir.is_empty() {
                if let Some(existing) = scratch.open_dirs.get_mut(&key) {
                    set_str_in_place(existing, &dir);
                } else {
                    scratch.open_dirs.insert(key.clone(), dir);
                }
                routed_now = Some(key);
            } else if scratch.open_dirs.contains_key(&key) {
                routed_now = Some(key);
            }
        }
    }

    if !sparse_text_only {
        comes_back::keep_subagents(app, &mut scratch.open_dirs);
    }
    preserve_live_sessions(app, active_srv, &mut scratch.open_dirs);
    scratch.open_dirs.retain(|k, _| !comes_back::is_child_session_on(app, &k.0, &k.1, active_srv));
    if routed_now.is_none()
        && !defer_routed
        && let Route::Session { server: rk, id } = &*app.route
        && !pending_create(rk, id)
        && !comes_back::is_child_session_on(app, rk, id, active_srv)
    {
        let key = (rk.clone(), id.clone());
        if scratch.open_dirs.contains_key(&key) { routed_now = Some(key); }
    }
    let unopened = if sparse_text_only { Vec::new() } else { comes_back::unopened(app, &scratch.open_dirs) };
    let released = comes_back::released(app);
    scratch.resolved_servers.clear();
    {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        for (srv_key, _) in scratch.open_dirs.keys() {
            if !scratch.resolved_servers.contains_key(srv_key) {
                let resolved = resolve_server(app, srv_key).map(|srv| {
                    let sse_ready = st.sse_connected.get(srv_key).copied().unwrap_or(false)
                        || is_base_connected(&srv.base);
                    (srv, sse_ready)
                });
                scratch.resolved_servers.insert(srv_key.clone(), resolved);
            }
        }
    }
    let tabs_untracked = Tracked::untracked(&app.tabs);
    let has_open_tab = |k: &Key| tabs_untracked.iter().any(|t| !t.is_draft() && t.server == k.0 && t.id == k.1);
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    let host = &browser.host;
    let (engine_known, engine_remote_proxy) = (host.engine_caps_known(), host.engine_remote_proxy());
    let needs_mut = {
        let st = app.kernel.slots.untracked(&BROWSER_RPC);
        let screen_changed = st.on_screen.as_ref() != routed_now.as_ref();
        let routed_changed = routed_now.as_ref().is_some_and(|k| !st.routed_sessions.contains(k))
            || !unopened.is_empty()
            || st.routed_sessions.iter().any(|k| comes_back::is_child_session_on(app, &k.0, &k.1, active_srv) || (!scratch.open_dirs.contains_key(k) && !has_open_tab(k)));
        let stale_preserved = (!st.preserved_wire_tabs.is_empty()
            && comes_back::has_stale_preserved_wire_tabs(st, browser))
            || (!st.preserved_captures.is_empty()
                && super::session::has_stale_preserved(&st.preserved_captures, browser));
        let mut sessions_changed = false;
        if !screen_changed && !routed_changed && !stale_preserved {
            let mut wanted_count = 0usize;
            for (k, dir) in &scratch.open_dirs {
                if !st.routed_sessions.contains(k) { continue; }
                let Some(Some((srv, sse_ready))) = scratch.resolved_servers.get(&k.0) else { continue };
                wanted_count += 1;
                let Some(att) = st.sessions.get(k) else { sessions_changed = true; break };
                if !same_handle(&att.server, srv) || att.location.directory != *dir {
                    sessions_changed = true;
                    break;
                }
                let same_machine = k.0.is_sidecar() && srv.is_local();
                if !same_machine && engine_known && !engine_remote_proxy {
                    if !matches!(att.attach.state, AttachState::Blocked { reason: BlockReason::RemoteUnproxied }) {
                        sessions_changed = true;
                        break;
                    }
                } else if *sse_ready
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
        let child_routed: Vec<Key> = app.kernel.slots.untracked(&BROWSER_RPC).routed_sessions.iter()
            .filter(|k| comes_back::is_child_session_on(app, &k.0, &k.1, active_srv)).cloned().collect();
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        let tabs_ref = Tracked::untracked(&app.tabs);
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        let came = comes_back::came_on_screen(st, routed_now.as_ref());
        st.routed_sessions.extend(routed_now.into_iter().chain(unopened));
        st.routed_sessions.retain(|k| {
            !child_routed.contains(k)
                && (scratch.open_dirs.contains_key(k)
                    || tabs_ref.iter().any(|t| !t.is_draft() && t.server == k.0 && t.id == k.1))
        });
        comes_back::prune_preserved_wire_tabs(st, browser);
        super::session::prune_preserved(&mut st.preserved_captures, browser);
        scratch.wanted.clear();
        for (k, dir) in &scratch.open_dirs {
            if st.routed_sessions.contains(k)
                && let Some(Some((srv, sse_ready))) = scratch.resolved_servers.get(&k.0)
            {
                scratch.wanted.insert(k.clone(), (dir.clone(), srv.clone(), *sse_ready));
            }
        }
        scratch.existing_keys.clear();
        scratch.existing_keys.extend(st.sessions.keys().cloned());
        for key in scratch.existing_keys.drain(..) {
            let keep = scratch
                .wanted
                .get(&key)
                .is_some_and(|(_, srv, _)| st.sessions.get(&key).is_some_and(|att| same_handle(&att.server, srv)));
            if !keep
                && let Some(mut old) = st.remove_session(&key)
            {
                comes_back::stash_preserved_wire_tabs(st, browser, key.clone(), &old);
                let handle_replaced = scratch
                    .wanted
                    .get(&key)
                    .is_some_and(|(_, next_srv, _)| !same_handle(&old.server, next_srv));
                if handle_replaced {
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
        for (key, (dir, srv, sse_ready)) in scratch.wanted.drain() {
            let same_machine = key.0.is_sidecar() && srv.is_local();
            let waker = st.waker.clone();
            let att = match st.sessions.entry(key.clone()) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => {
                    changed = true;
                    st.next_diag_scope = st.next_diag_scope.saturating_add(1);
                    let mut att = SessionAttachment::new(key.0.clone(), key.1.clone(), LocationRef::new(dir.clone(), None), srv.clone(), st.next_diag_scope, waker);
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
    scratch.finish_reconcile(now);
    *app.kernel.slots.untracked(&BROWSER_RPC).reconcile_scratch.borrow_mut() = scratch;
    for mut old in disposed { old.dispose_cleanup(app); }
    apply_batch_effects(app, pending_effects, None);
    if needs_mut || prev_stamp.is_none_or(|p| p.probe_inputs_changed(&cur_stamp)) { maybe_start_capability_probe(app); }
    if needs_mut || prev_stamp.is_none_or(|p| p.suppression_inputs_changed(&cur_stamp)) { sync_mcp_suppression(app); }
    if needs_mut || prev_stamp.is_none_or(|p| p.tunnel_inputs_changed(&cur_stamp)) { tunnel::sync_remote_tunnels(app); }
    if needs_mut || !app.kernel.slots.untracked(&BROWSER_RPC).start_waiters.is_empty() { drain_start_waiters(app); }
    if needs_mut || prev_stamp.is_none_or(|p| p.idle_prune_inputs_changed(&cur_stamp, defer_routed)) { changed |= super::idle_prune::sync_on_reconcile(app, now); }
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
        if st.sessions.is_empty() {
            st.reconcile_scratch.borrow_mut().trim_to_rest();
        }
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
        st.agent_tabs.clear();
        for (_, mut old) in std::mem::take(&mut st.sessions) {
            let _ = old.attach.step(AttachEvent::Dispose, now);
            disposed.push(old);
        }
        st.reconcile_stamp.set(None);
        st.tabs_sync_stamp.set(None);
        st.reconcile_scratch.borrow_mut().trim_to_rest();
        super::idle_prune::reset(st);
    }
    for mut old in disposed {
        old.dispose_cleanup(app);
    }
    sync_mcp_suppression(app);
    tunnel::sync_remote_tunnels(app);
}
