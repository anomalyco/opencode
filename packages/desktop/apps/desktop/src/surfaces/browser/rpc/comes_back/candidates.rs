//! Select background sessions that need a browser attachment under an open root tab.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use opencode_kit::model::{BrowserGrant, Inbox, Pending};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::FxHashMap;

use super::super::reconcile::{
    session_browser_grant_on, session_directory_for, session_root_on, session_running_on,
};
use super::super::{BROWSER_RPC, BrowserRpcState};
use super::{Key, MAX_ANCESTOR_DEPTH, has_active_engine_browser_tab, has_attachment_pin, is_sse_ready};
use crate::App;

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
pub(in super::super) fn inbox_has_work(inbox: &Inbox) -> bool {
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

pub(in super::super) fn subagent_busy_or_unsynced(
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
pub(in super::super) fn keep_subagents(app: &App, open_dirs: &mut BTreeMap<Key, String>) {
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
        } else if key.0 != *active_srv
            && open_dirs.keys().any(|(srv, _)| *srv == key.0)
            && let Some(att) = st.sessions.get(&key)
            && !att.location.directory.is_empty()
        {
            // Parked server's vault can be transiently checked out by another window or not yet
            // hydrated during cross-server switches: keep the live subagent attachment instead of
            // disposing it while its parent chain cannot be resolved.
            let known_in_parked = crate::servers::runtime::with_parked_session_data(
                app,
                &key.0,
                |sessions, _| sessions.iter().any(|s| s.id == key.1),
            )
            .unwrap_or(false);
            if !known_in_parked {
                open_dirs.insert(key, att.location.directory.clone());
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
pub(in super::super) fn unopened(app: &App, open_dirs: &BTreeMap<Key, String>) -> Vec<Key> {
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
