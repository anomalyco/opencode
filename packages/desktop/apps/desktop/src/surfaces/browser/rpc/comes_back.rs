//! Which sessions attach their browser besides the one on screen, and when a session another
//! window took comes back to this one (`packages/gui-plugins/src/browser/{model,prompt-gate}.ts`,
//! opencode#65969).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use opencode_kit::browser_rpc::{AttachEffect, AttachEvent, AttachMachine, AttachState, BlockReason};
use opencode_kit::model::{BrowserGrant, Inbox, Pending};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rune::time::Instant;
use rustc_hash::{FxHashMap, FxHashSet};

use super::reconcile::{session_browser_grant_on, session_directory_for, session_root_on, session_running_on};
use super::session::SessionAttachment;
use super::{BROWSER_RPC, BrowserRpcState, apply_batch_effects};
use crate::App;

type Key = (ServerKey, String);

/// Depth cap when walking intermediate subagent ancestors of a running/busy child session.
pub(super) const MAX_ANCESTOR_DEPTH: usize = 32;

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
pub(super) fn has_live_non_private_tab(browser: &crate::surfaces::browser::BrowserPane, ids: &[u64]) -> bool {
    ids.iter()
        .copied()
        .any(|id| browser.host.tab(id).is_some_and(is_active_engine_non_private_tab))
}

/// Whether `sid` currently owns at least one active-engine (non-hibernated) non-private browser
/// tab in `BrowserHost`. Live, hidden, frozen, and waking CEF tabs stay permanently pinned.
pub(super) fn has_active_engine_browser_tab(app: &App, sid: &str) -> bool {
    let browser = Tracked::untracked(&app.workspace_panes.browser);
    browser
        .session_tabs
        .get(sid)
        .is_some_and(|ids| has_live_non_private_tab(browser, ids))
}

fn has_active_engine_wire_tab(app: &App, att: &SessionAttachment) -> bool {
    if att.host_to_wire.is_empty() {
        return false;
    }
    let browser = Tracked::untracked(&app.workspace_panes.browser);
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
pub(super) fn has_attachment_pin(app: &App, att: &SessionAttachment) -> bool {
    (att.attach.is_attached() && has_active_engine_wire_tab(app, att))
        || att.pending_previews.has_queued()
        || att.has_pending_outbound()
        || has_active_work(att)
}

/// Whether `server_key` has a live SSE stream, matching `reconcile_sessions` (`st.sse_connected`
/// or shared `CONNECTED_BASES` for parked servers / sibling windows on the same base URL).
pub(super) fn is_sse_ready(app: &App, st: &BrowserRpcState, server_key: &ServerKey) -> bool {
    st.sse_connected.get(server_key).copied().unwrap_or(false)
        || super::reconcile::resolve_server(app, server_key)
            .is_some_and(|srv| super::workers::is_base_connected(&srv.base))
}

/// Stashes `host_id -> tab_<uuid>` mappings for still-open non-private tabs of `key` when its
/// attachment is pruned so lazy re-attach restores identical wire IDs.
pub(super) fn stash_preserved_wire_tabs(
    st: &mut BrowserRpcState,
    browser: &crate::surfaces::browser::BrowserPane,
    key: Key,
    att: &SessionAttachment,
) {
    if att.host_to_wire.is_empty() && att.restored_wire_tabs.is_empty() {
        return;
    }
    let Some(sids) = browser.session_tabs.get(&key.1) else {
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
    browser: &crate::surfaces::browser::BrowserPane,
) -> bool {
    st.preserved_wire_tabs.iter().any(|(key, tabs)| {
        browser.session_tabs.get(&key.1).is_none_or(|sids| {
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
    browser: &crate::surfaces::browser::BrowserPane,
) {
    st.preserved_wire_tabs.retain(|key, tabs| {
        let Some(sids) = browser.session_tabs.get(&key.1) else {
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

#[inline]
fn is_readonly_subagent_agent(agent: &str) -> bool {
    matches!(agent, "explore" | "title" | "compaction" | "summary")
}

/// Built-in non-browser read-only subagents (`explore`, `title`, `compaction`, `summary`) are
/// skipped during background auto-attach (`keep_subagents` / `unopened`), while explicit user
/// navigation (`app.route`) still attaches immediately.
fn is_readonly_subagent(app: &App, server_key: &ServerKey, sid: &str, active_srv: &ServerKey) -> bool {
    if *server_key == *active_srv {
        app.session_untracked(sid)
            .is_some_and(|info| info.parent.is_some() && is_readonly_subagent_agent(info.agent.as_str()))
    } else {
        crate::servers::runtime::with_parked_session_data(app, server_key, |sessions, _| {
            sessions
                .iter()
                .find(|info| info.id == sid)
                .is_some_and(|info| info.parent.is_some() && is_readonly_subagent_agent(info.agent.as_str()))
        })
        .unwrap_or(false)
    }
}

/// Matches `App::inbox_busy` so parked `Delivery::Queue` items and synthetic waiting notices do
/// not pin idle offscreen `browser-rpc-attach` threads.
#[inline]
pub(super) fn inbox_has_work(inbox: &Inbox) -> bool {
    inbox.steering().next().is_some() || inbox.compaction.is_some()
}

fn session_has_activity(
    sid: &str,
    starting: bool,
    running: &HashSet<String>,
    inboxes: &HashMap<String, Inbox>,
    pending: &[Pending],
    requests: &HashSet<(String, String)>,
) -> bool {
    starting
        || running.contains(sid)
        || inboxes.get(sid).is_some_and(inbox_has_work)
        || pending.iter().any(|p| p.session() == sid)
        || requests.iter().any(|(s, _)| s == sid)
}

fn push_server_busy_seeds(
    srv: &ServerKey,
    running: &HashSet<String>,
    inboxes: &HashMap<String, Inbox>,
    pending: &[Pending],
    requests: &HashSet<(String, String)>,
    seeds: &mut BTreeSet<Key>,
) {
    for sid in running {
        seeds.insert((srv.clone(), sid.clone()));
    }
    for (sid, inbox) in inboxes {
        if inbox_has_work(inbox) {
            seeds.insert((srv.clone(), sid.clone()));
        }
    }
    for p in pending {
        seeds.insert((srv.clone(), p.session().to_owned()));
    }
    for (sid, _) in requests {
        seeds.insert((srv.clone(), sid.clone()));
    }
}

pub(super) fn subagent_busy_or_unsynced(
    app: &App,
    key: &Key,
    active_srv: &ServerKey,
    active_synced: bool,
    parked_sse_ready: bool,
) -> bool {
    let sid = key.1.as_str();
    let starting = Tracked::untracked(&app.queue.starts).has(sid);
    if key.0 == *active_srv {
        if !active_synced {
            return true;
        }
        return session_has_activity(
            sid,
            starting,
            Tracked::untracked(&app.running),
            Tracked::untracked(&app.inboxes),
            Tracked::untracked(&app.pending),
            Tracked::untracked(&app.requests),
        );
    }
    if !parked_sse_ready {
        return true;
    }
    // Mirror active server 1:1 on parked servers; keep (`true`) when vault is unavailable or unsynced.
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        &key.0,
        |synced, running, inboxes, pending, requests| {
            !synced || session_has_activity(sid, starting, running, inboxes, pending, requests)
        },
    )
    .unwrap_or(true)
}

/// Whether a non-open-tab subagent already in `routed_sessions` should stay attached.
///
/// Official `packages/app/src/runtime/plugin/host-apis.tsx` (`sessions`) keeps every visited
/// subagent ref alive until its owning shell tab closes. Intentionally deviates here: because
/// `keep_subagents` also attaches running background subagents via `unopened`, keeping finished
/// text-only subagents indefinitely leaks one `browser-rpc-attach` OS thread and held TCP socket
/// per completed subagent until root tab close. Releasing idle subagents with zero live browser
/// tabs, captures, queued previews, pending outbound results, or active RPC work avoids the
/// unbounded leak; sibling windows own their own `BROWSER_RPC` slot, and a released subagent
/// re-attaches lazily when opened (`app.route`) or resumed (`running`).
fn should_keep_subagent(
    app: &App,
    st: &BrowserRpcState,
    key: &Key,
    active_srv: &ServerKey,
    active_synced: bool,
    parked_sse_ready: bool,
) -> bool {
    if matches!(
        Tracked::untracked(&app.route),
        crate::Route::Session { server, id } if *server == key.0 && *id == key.1
    ) {
        return true;
    }
    if subagent_busy_or_unsynced(app, key, active_srv, active_synced, parked_sse_ready) {
        return true;
    }
    if has_active_engine_browser_tab(app, &key.1) {
        return true;
    }
    st.sessions.get(key).is_some_and(|att| has_attachment_pin(app, att))
}

fn walk_ancestors<'a>(seed: &str, root: &str, parent_of: impl Fn(&str) -> Option<&'a str>) -> Vec<String> {
    let mut visited: Vec<String> = vec![seed.to_owned()];
    let mut cur = seed.to_owned();
    let mut ancestors = Vec::new();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(parent) = parent_of(&cur).filter(|p| !p.is_empty() && *p != cur) else {
            break;
        };
        if parent == root || visited.iter().any(|v| v == parent) {
            break;
        }
        visited.push(parent.to_owned());
        ancestors.push(parent.to_owned());
        cur = parent.to_owned();
    }
    ancestors
}

/// Walks intermediate subagent ancestors (`root -> parent -> child`, cycle-safe, capped at
/// [`MAX_ANCESTOR_DEPTH`]) of every running/busy descendant under an open root tab so active
/// ancestor chains stay attached without pinning idle sibling subagents.
fn collect_busy_ancestors(
    app: &App,
    st: &BrowserRpcState,
    active_srv: &ServerKey,
    open_dirs: &BTreeMap<Key, String>,
    busy_seeds: &BTreeSet<Key>,
    candidates: &mut BTreeSet<Key>,
) {
    for seed in busy_seeds {
        let root = session_root_on(app, &seed.0, &seed.1);
        if root == seed.1 || !open_dirs.contains_key(&(seed.0.clone(), root.clone())) {
            continue;
        }
        let ancestors = if seed.0 == *active_srv {
            walk_ancestors(&seed.1, &root, |id| app.session(id).and_then(|s| s.parent.as_deref()))
        } else {
            crate::servers::runtime::with_parked_session_data(app, &seed.0, |sessions, _| {
                walk_ancestors(&seed.1, &root, |id| {
                    sessions.iter().find(|s| s.id == id).and_then(|s| s.parent.as_deref())
                })
            })
            .unwrap_or_default()
        };
        for anc in ancestors {
            let key = (seed.0.clone(), anc);
            if !open_dirs.contains_key(&key) && st.routed_sessions.contains(&key) {
                candidates.insert(key);
            }
        }
    }
}

/// Active or browser-owning subagents under an open root tab stay candidate-eligible across both
/// active and parked servers, while completed text-only subagents are released once idle.
pub(super) fn keep_subagents(app: &App, open_dirs: &mut BTreeMap<Key, String>) {
    let active_srv = crate::servers::runtime::active(app);
    let active_synced = Tracked::untracked(&app.stops).active_sync.synced();
    let starts = Tracked::untracked(&app.queue.starts);
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    let mut sse_cache: FxHashMap<ServerKey, bool> = FxHashMap::default();
    let mut parked_sse_ready = |srv: &ServerKey| -> bool {
        if srv == active_srv {
            return true;
        }
        *sse_cache.entry(srv.clone()).or_insert_with(|| is_sse_ready(app, st, srv))
    };
    let mut candidates: BTreeSet<Key> = st
        .routed_sessions
        .iter()
        .filter(|k| {
            !open_dirs.contains_key(*k)
                && should_keep_subagent(app, st, k, active_srv, active_synced, parked_sse_ready(&k.0))
        })
        .cloned()
        .collect();
    // If `app.route` is a pruned subagent whose `SessionInfo.directory` is empty, add it so it
    // inherits its open root tab's directory (never racing `POST /api/session` creation).
    if let crate::Route::Session { server, id } = Tracked::untracked(&app.route) {
        let key = (server.clone(), id.clone());
        let pending_create = starts.has(id) && !st.created_starts.contains(&key);
        if !pending_create && !open_dirs.contains_key(&key) {
            candidates.insert(key);
        }
    }
    let mut busy_seeds: BTreeSet<Key> = BTreeSet::new();
    for k in &st.routed_sessions {
        if starts.has(&k.1) {
            busy_seeds.insert(k.clone());
        }
    }
    if active_synced {
        let running = Tracked::untracked(&app.running);
        for sid in running {
            if is_readonly_subagent(app, active_srv, sid, active_srv) {
                continue;
            }
            let key = (active_srv.clone(), sid.clone());
            if !open_dirs.contains_key(&key) {
                candidates.insert(key);
            }
        }
        push_server_busy_seeds(
            active_srv,
            running,
            Tracked::untracked(&app.inboxes),
            Tracked::untracked(&app.pending),
            Tracked::untracked(&app.requests),
            &mut busy_seeds,
        );
    }
    let parked_srvs: BTreeSet<ServerKey> = open_dirs
        .keys()
        .filter(|(srv, _)| srv != active_srv && parked_sse_ready(srv))
        .map(|(srv, _)| srv.clone())
        .collect();
    for srv in &parked_srvs {
        let mut parked_running = Vec::new();
        crate::servers::runtime::with_parked_browser_rpc_data(
            app,
            srv,
            |synced, running, inboxes, pending, requests| {
                if !synced {
                    return;
                }
                for sid in running {
                    if !open_dirs.contains_key(&(srv.clone(), sid.clone())) {
                        parked_running.push(sid.clone());
                    }
                }
                push_server_busy_seeds(srv, running, inboxes, pending, requests, &mut busy_seeds);
            },
        );
        for sid in parked_running {
            if !is_readonly_subagent(app, srv, &sid, active_srv) {
                candidates.insert((srv.clone(), sid));
            }
        }
    }
    if !busy_seeds.is_empty() {
        collect_busy_ancestors(app, st, active_srv, open_dirs, &busy_seeds, &mut candidates);
    }
    for key in candidates {
        let root = session_root_on(app, &key.0, &key.1);
        if root != key.1 && open_dirs.contains_key(&(key.0.clone(), root.clone())) {
            let fallback = st.sessions.get(&key).map_or_else(
                || open_dirs.get(&(key.0.clone(), root)).map_or("", String::as_str),
                |att| att.location.directory.as_str(),
            );
            let dir = session_directory_for(app, &key.0, &key.1, fallback);
            if !dir.is_empty() {
                open_dirs.insert(key, dir);
            }
        }
    }
}

/// The open sessions that run although nobody has opened them in this window since the app
/// started, and so attach as the routed one does (`prompt-gate.ts` `attachesUnopened`): one the
/// server resumed, or that an automation, a finished job or a subagent woke, would run every
/// step without the browser tools until someone opened its tab. A session that holds the grant
/// has a pane already, this window's or another's, and keeps it: a window that only lists a tab
/// must not take the pane from the one that shows it. Details not read yet say nothing about a
/// grant, so the session waits for them.
pub(super) fn unopened(app: &App, open_dirs: &BTreeMap<Key, String>) -> Vec<Key> {
    let active_srv = crate::servers::runtime::active(app);
    let active_synced = Tracked::untracked(&app.stops).active_sync.synced();
    let routed = &app.kernel.slots.untracked(&BROWSER_RPC).routed_sessions;
    open_dirs
        .keys()
        .filter(|k| {
            let synced = if k.0 == *active_srv {
                active_synced
            } else {
                crate::servers::runtime::with_parked_browser_rpc_data(app, &k.0, |s, _, _, _, _| s)
                    .unwrap_or(false)
            };
            !routed.contains(*k)
                && synced
                && !is_readonly_subagent(app, &k.0, &k.1, active_srv)
                && session_running_on(app, &k.0, &k.1)
                && session_browser_grant_on(app, &k.0, &k.1) == Some(BrowserGrant::Free)
        })
        .cloned()
        .collect()
}

/// The sessions another window took and has let go since: the server revoked the grant that
/// window's attachment held, as when it closed (`model.ts` `session.released`).
pub(super) fn released(app: &App) -> Vec<Key> {
    app.kernel
        .slots
        .untracked(&BROWSER_RPC)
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
/// session's browser is this window's, so one another window took comes back (`model.ts`
/// `ready`, `open`). Never called for focus, a press, a key or an agent's action.
pub fn person_came(app: &mut App, session_id: &str) {
    let now = Instant::now();
    let active = crate::servers::runtime::active(app).clone();
    let st = app.kernel.slots.get_mut(&BROWSER_RPC);
    let target = (active, session_id.to_owned());
    let found = if st.sessions.contains_key(&target) {
        Some(target)
    } else {
        st.sessions.keys().find(|(_, sid)| sid == session_id).cloned()
    };
    let Some(key) = found else { return };
    let Some(att) = st.sessions.get_mut(&key) else { return };
    let effects = att.attach.step(AttachEvent::Take, now);
    if !effects.is_empty() {
        let batch = vec![(key.clone(), effects)];
        apply_batch_effects(app, batch, None);
    } else {
        st.sync_ui_tracked();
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

pub(super) fn dispose_keys(app: &mut App, drop_keys: Vec<Key>, grant: GrantOnDispose) {
    if drop_keys.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut disposed = Vec::new();
    {
        let browser = Tracked::untracked(&app.workspace_panes.browser);
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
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
        let active_srv = crate::servers::runtime::active(app).clone();
        let clear_indices: Vec<usize> = disposed
            .iter()
            .filter(|(old, blocked)| !*blocked && old.server_key == active_srv)
            .filter_map(|(old, _)| app.session_index(&old.session_id))
            .filter(|&idx| rune::Tracked::untracked(&app.sessions)[idx].browser == BrowserGrant::Held)
            .collect();
        if !clear_indices.is_empty() {
            let cell_id = rune::Tracked::id(&app.sessions);
            let before = rune::Tracked::version(&app.sessions);
            let sessions = &mut *app.sessions;
            for idx in clear_indices {
                sessions[idx].browser = BrowserGrant::Free;
            }
            let after = rune::Tracked::version(&app.sessions);
            crate::session_cost::record_non_cost_lineage_bump(app, cell_id, before, after);
            crate::windows::peer::touch(app);
        }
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
pub(super) fn prune_offscreen(app: &mut App, server_key: &ServerKey) {
    let mut visible: FxHashSet<String> = crate::windows::other_windows_shown(&app.window.id, server_key)
        .into_iter()
        .collect();
    if let crate::Route::Session { server, id } = &*app.route
        && server == server_key
    {
        visible.insert(id.clone());
        visible.insert(session_root_on(app, server_key, id));
    }
    let drop_keys: Vec<Key> = app
        .kernel
        .slots
        .untracked(&BROWSER_RPC)
        .sessions
        .iter()
        .filter(|((k, sid), att)| {
            let root = session_root_on(app, server_key, sid);
            k == server_key
                && !visible.contains(sid.as_str())
                && !visible.contains(&root)
                && !session_running_on(app, server_key, sid)
                && !has_attachment_pin(app, att)
                && !has_active_engine_browser_tab(app, sid)
        })
        .map(|(k, _)| k.clone())
        .collect();
    dispose_keys(app, drop_keys, GrantOnDispose::ResetToFree);
}

/// The server evicted `directory` (`location.shutdown`): drop idle, off-screen attachments in
/// that folder so their backoff timers do not immediately re-boot the evicted location. Returning
/// to the tab or waking it in the background re-attaches via `reconcile_sessions`.
pub fn on_location_shutdown(app: &mut App, server_key: &ServerKey, directory: &str) {
    if directory.is_empty() {
        return;
    }
    let dir_key = opencode_servers::home::same_directory_key(directory);
    let routed = match &*app.route {
        crate::Route::Session { server, id } if server == server_key => Some(id.as_str()),
        _ => None,
    };
    let active_on_server = crate::servers::runtime::active(app) == server_key;
    let drop_keys: Vec<Key> = app
        .kernel
        .slots
        .untracked(&BROWSER_RPC)
        .sessions
        .iter()
        .filter(|((k, sid), att)| {
            k == server_key
                && opencode_servers::home::same_directory_key(&att.location.directory) == dir_key
                && routed != Some(sid.as_str())
                && !(active_on_server && app.family_busy(sid))
                && !has_active_work(att)
        })
        .map(|(k, _)| k.clone())
        .collect();
    dispose_keys(app, drop_keys, GrantOnDispose::ResetToFree);
}
