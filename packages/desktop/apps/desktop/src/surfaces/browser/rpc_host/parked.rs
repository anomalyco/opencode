//! Active- and parked-server session, activity, and lineage queries backing [`super::BrowserRpcHost`].

use std::collections::{HashMap, HashSet};

use opencode_kit::model::{BrowserGrant, Inbox, Pending, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::Tracked;
use rustc_hash::FxHashSet;

use crate::App;

use super::super::host::DeferredSubagentReadiness;

const MAX_ANCESTOR_DEPTH: usize = 32;
const SESSION_INDEX_THRESHOLD: usize = 16;

/// Matches `App::inbox_busy` so parked `Delivery::Queue` items and synthetic waiting notices do
/// not pin idle offscreen `browser-rpc-attach` threads.
#[inline]
fn inbox_has_work(inbox: &Inbox) -> bool {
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

fn is_subagent_here(app: &App, sid: &str) -> bool {
    let parent = match App::session_untracked(app, sid) {
        Some(info) => info.parent.as_deref(),
        None => crate::session_state::known_parent_here(app, sid),
    };
    parent.is_some_and(|p| !p.is_empty() && p != sid)
}

pub(super) fn active_has_no_in_flight_work(app: &App) -> bool {
    Tracked::untracked(&app.running).is_empty()
        && Tracked::untracked(&app.pending).is_empty()
        && Tracked::untracked(&app.requests).is_empty()
        && !Tracked::untracked(&app.inboxes).values().any(inbox_has_work)
}

pub(super) fn active_work_queues_empty(app: &App) -> bool {
    Tracked::untracked(&app.running).is_empty()
        && Tracked::untracked(&app.inboxes).is_empty()
        && Tracked::untracked(&app.pending).is_empty()
        && Tracked::untracked(&app.requests).is_empty()
}

pub(super) fn is_child_session_on(app: &App, server: &ServerKey, sid: &str) -> bool {
    if *server == *crate::servers::runtime::active(app) {
        return is_subagent_here(app, sid);
    }
    let from_sessions =
        crate::servers::runtime::with_parked_session_data(app, server, |sessions, _| {
            sessions
                .iter()
                .find(|info| info.id == sid)
                .map(|info| info.parent.as_deref().is_some_and(|p| !p.is_empty() && p != sid))
        })
        .flatten();
    from_sessions.unwrap_or_else(|| {
        Tracked::untracked(&app.services.session_states)
            .parent(server.as_str(), sid)
            .is_some_and(|p| !p.is_empty() && p != sid)
    })
}

pub(super) fn session_active_or_unsynced_on(
    app: &App,
    server: &ServerKey,
    sid: &str,
    parked_sse_ready: bool,
) -> bool {
    let starting = Tracked::untracked(&app.queue.starts).has(sid);
    if *server == *crate::servers::runtime::active(app) {
        if !Tracked::untracked(&app.stops).active_sync.synced() {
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
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server,
        |synced, running, inboxes, pending, requests| {
            !synced || session_has_activity(sid, starting, running, inboxes, pending, requests)
        },
    )
    .unwrap_or(true)
}

pub(super) fn parked_session_known(app: &App, server: &ServerKey, sid: &str) -> bool {
    crate::servers::runtime::with_parked_session_data(app, server, |sessions, _| {
        sessions.iter().any(|s| s.id == sid)
    })
    .unwrap_or(false)
}

pub(super) fn parked_server_synced(app: &App, server: &ServerKey) -> bool {
    crate::servers::runtime::with_parked_browser_rpc_data(app, server, |s, _, _, _, _| s)
        .unwrap_or(false)
}

pub(super) fn subagent_chain_here(app: &App, start_sid: &str) -> Vec<String> {
    let mut chain = Vec::new();
    for cur in app.ancestors(start_sid) {
        if !is_subagent_here(app, cur) {
            break;
        }
        chain.push(cur.to_owned());
    }
    chain
}

pub(super) fn session_self_active_here(app: &App, sid: &str) -> bool {
    session_has_activity(
        sid,
        Tracked::untracked(&app.queue.starts).has(sid),
        Tracked::untracked(&app.running),
        Tracked::untracked(&app.inboxes),
        Tracked::untracked(&app.pending),
        Tracked::untracked(&app.requests),
    )
}

pub(super) fn subtree_active_here(app: &App, sid: &str) -> bool {
    if Tracked::untracked(&app.queue.starts).has(sid) {
        return true;
    }
    let in_subtree = |x: &str| x == sid || app.descends(x, sid);
    Tracked::untracked(&app.running).iter().any(|x| in_subtree(x))
        || Tracked::untracked(&app.inboxes)
            .iter()
            .any(|(x, inbox)| inbox_has_work(inbox) && in_subtree(x))
        || Tracked::untracked(&app.pending).iter().any(|p| in_subtree(p.session()))
        || Tracked::untracked(&app.requests).iter().any(|(x, _)| in_subtree(x))
}

/// Resolves `cur`'s parent from `sessions` (first entry wins), falling back to `states` only when
/// `cur` is absent from `sessions` (`None`, never `Some(None)`). Lazily builds a transient SipHash
/// index when `allow_index` is set and `sessions.len() > SESSION_INDEX_THRESHOLD`.
fn parked_session_parent<'a>(
    sessions: &'a [SessionInfo],
    parent_index: &mut Option<HashMap<&'a str, Option<&'a str>>>,
    allow_index: bool,
    states: &'a crate::session_state::States,
    srv: &str,
    cur: &str,
) -> Option<&'a str> {
    let from_sessions = if let Some(index) = parent_index.as_ref() {
        index.get(cur).copied()
    } else if allow_index && sessions.len() > SESSION_INDEX_THRESHOLD {
        let mut index = HashMap::with_capacity(sessions.len());
        for info in sessions {
            index.entry(info.id.as_str()).or_insert(info.parent.as_deref());
        }
        let found = index.get(cur).copied();
        *parent_index = Some(index);
        found
    } else {
        sessions
            .iter()
            .find(|s| s.id == cur)
            .map(|info| info.parent.as_deref())
    };
    match from_sessions {
        Some(parent) => parent,
        None => states.parent(srv, cur),
    }
}

pub(super) fn parked_subagent_deferred_readiness(
    app: &App,
    server: &ServerKey,
    sid: &str,
) -> DeferredSubagentReadiness {
    if Tracked::untracked(&app.queue.starts).has(sid) {
        return DeferredSubagentReadiness::Drop;
    }
    let active_ids: Option<Vec<String>> = crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server,
        |synced, running, inboxes, pending, requests| {
            if !synced {
                return None;
            }
            let mut ids = Vec::new();
            for x in running {
                ids.push(x.clone());
            }
            for (x, inbox) in inboxes {
                if inbox_has_work(inbox) {
                    ids.push(x.clone());
                }
            }
            for p in pending {
                ids.push(p.session().to_owned());
            }
            for (x, _) in requests {
                ids.push(x.clone());
            }
            Some(ids)
        },
    )
    .flatten();
    let Some(active_ids) = active_ids else {
        return DeferredSubagentReadiness::Wait;
    };
    if active_ids.iter().any(|x| x == sid) {
        return DeferredSubagentReadiness::Drop;
    }
    let states = Tracked::untracked(&app.services.session_states);
    let srv = server.as_str();
    crate::servers::runtime::with_parked_session_data(app, server, |sessions, _| {
        let is_child = match sessions.iter().find(|s| s.id == sid) {
            Some(info) => Some(info.parent.as_deref().is_some_and(|p| !p.is_empty() && p != sid)),
            None => states
                .parent(srv, sid)
                .map(|p| !p.is_empty() && p != sid)
                .or_else(|| (!sessions.is_empty()).then_some(false)),
        };
        let Some(is_child) = is_child else {
            return DeferredSubagentReadiness::Wait;
        };
        if !is_child {
            return DeferredSubagentReadiness::Drop;
        }
        let multi_active = active_ids.len() > 1;
        let mut parent_index = None;
        let descendant_active = active_ids.iter().any(|start| {
            let mut cur = start.as_str();
            for hop in 0..MAX_ANCESTOR_DEPTH {
                let parent = parked_session_parent(
                    sessions,
                    &mut parent_index,
                    multi_active || hop > 0,
                    states,
                    srv,
                    cur,
                );
                let Some(p) = parent.filter(|p| !p.is_empty() && *p != cur) else {
                    return false;
                };
                if p == sid {
                    return true;
                }
                cur = p;
            }
            false
        });
        if descendant_active {
            DeferredSubagentReadiness::Wait
        } else {
            DeferredSubagentReadiness::Ready
        }
    })
    .unwrap_or(DeferredSubagentReadiness::Wait)
}

pub(super) fn session_directory_on(app: &App, server: &ServerKey, sid: &str) -> Option<String> {
    if *server == *crate::servers::runtime::active(app) {
        return App::session(app, sid)
            .filter(|info| !info.directory.is_empty())
            .map(|info| info.directory.clone());
    }
    crate::servers::runtime::with_parked_session_data(app, server, |sessions, _| {
        sessions
            .iter()
            .find(|info| info.id == sid && !info.directory.is_empty())
            .map(|info| info.directory.clone())
    })
    .flatten()
}

pub(super) fn session_running_on(app: &App, server: &ServerKey, sid: &str) -> bool {
    if *server == *crate::servers::runtime::active(app) {
        app.running.contains(sid)
    } else {
        crate::servers::runtime::with_parked_session_data(app, server, |_, running| {
            running.contains(sid)
        })
        .unwrap_or(false)
    }
}

pub(super) fn session_browser_grant_on(
    app: &App,
    server: &ServerKey,
    sid: &str,
) -> Option<BrowserGrant> {
    if *server == *crate::servers::runtime::active(app) {
        App::session(app, sid).map(|info| info.browser)
    } else {
        crate::servers::runtime::with_parked_session_data(app, server, |sessions, _| {
            sessions.iter().find(|info| info.id == sid).map(|info| info.browser)
        })
        .flatten()
    }
}

pub(super) fn session_root_on(app: &App, server: &ServerKey, sid: &str) -> String {
    if *server == *crate::servers::runtime::active(app) {
        return App::panel_root(app, sid).to_owned();
    }
    let has_tab =
        |id: &str| app.tabs.iter().any(|t| !t.is_draft() && t.server == *server && t.id == id);
    if has_tab(sid) {
        return sid.to_owned();
    }
    let root = crate::servers::runtime::with_parked_session_data(app, server, |sessions, _| {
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

pub(super) fn parked_session_busy(app: &App, server: &ServerKey, sid: &str) -> bool {
    if Tracked::untracked(&app.queue.starts).has(sid) {
        return true;
    }
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server,
        |_, running, inboxes, pending, requests| {
            running.contains(sid)
                || inboxes.get(sid).is_some_and(inbox_has_work)
                || pending.iter().any(|p| p.session() == sid)
                || requests.iter().any(|(s, _)| s == sid)
        },
    )
    .unwrap_or(false)
}

pub(super) fn session_or_subtree_busy_on(app: &App, server: &ServerKey, sid: &str) -> bool {
    if *server == *crate::servers::runtime::active(app) {
        return App::session_busy(app, sid) || App::subtree_busy(app, sid);
    }
    if parked_session_busy(app, server, sid) {
        return true;
    }
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server,
        |_, running, inboxes, pending, _| {
            let descends = |x: &str| {
                x != sid && crate::session_state::ancestors_any_on(app, server, x, |a| a == sid)
            };
            if running.iter().any(|x| descends(x))
                || inboxes.iter().any(|(x, inbox)| inbox_has_work(inbox) && descends(x))
            {
                return true;
            }
            let is_perm = |p: &Pending| matches!(p, Pending::Permission { .. });
            pending.iter().any(is_perm) && {
                let root = crate::session_state::tab_root_of(app, server, sid);
                pending.iter().any(|p| {
                    is_perm(p) && crate::session_state::tab_root_of(app, server, p.session()) == root
                })
            }
        },
    )
    .unwrap_or(false)
}

pub(super) fn parked_busy_ancestors(
    app: &App,
    server: &ServerKey,
    starting_sids: &[&str],
) -> FxHashSet<String> {
    let mut seeds: FxHashSet<String> = starting_sids.iter().map(|&s| s.to_owned()).collect();
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        server,
        |synced, running, inboxes, pending, requests| {
            if !synced {
                return;
            }
            for sid in running {
                seeds.insert(sid.clone());
            }
            for (sid, inbox) in inboxes {
                if inbox_has_work(inbox) {
                    seeds.insert(sid.clone());
                }
            }
            for p in pending {
                seeds.insert(p.session().to_owned());
            }
            for (sid, _) in requests {
                seeds.insert(sid.clone());
            }
        },
    );
    let mut ancestors: FxHashSet<String> = FxHashSet::default();
    if seeds.is_empty() {
        return ancestors;
    }
    crate::servers::runtime::with_parked_session_data(app, server, |sessions, _| {
        for seed in &seeds {
            let mut cur = seed.as_str();
            for _ in 0..MAX_ANCESTOR_DEPTH {
                let Some(parent) = sessions
                    .iter()
                    .find(|s| s.id == cur)
                    .and_then(|s| s.parent.as_deref())
                    .filter(|p| !p.is_empty() && *p != cur)
                else {
                    break;
                };
                if !ancestors.insert(parent.to_owned()) {
                    break;
                }
                cur = parent;
            }
        }
    });
    ancestors
}

pub(super) fn clear_held_browser_grants_on_active(app: &mut App, session_ids: &[&str]) {
    let clear_indices: Vec<usize> = session_ids
        .iter()
        .filter_map(|sid| app.session_index(sid))
        .filter(|&idx| Tracked::untracked(&app.sessions)[idx].browser == BrowserGrant::Held)
        .collect();
    if !clear_indices.is_empty() {
        let cell_id = Tracked::id(&app.sessions);
        let before = Tracked::version(&app.sessions);
        let sessions = &mut *app.sessions;
        for idx in clear_indices {
            sessions[idx].browser = BrowserGrant::Free;
        }
        let after = Tracked::version(&app.sessions);
        crate::session_cost::record_non_cost_lineage_bump(app, cell_id, before, after);
        crate::windows::peer::touch(app);
    }
}
