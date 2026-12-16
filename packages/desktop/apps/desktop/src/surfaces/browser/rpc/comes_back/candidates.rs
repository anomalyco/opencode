//! Root-only background session eligibility for `experimental.browser` v4 attachments.
//!
//! Child/sub-agent sessions (`parent.is_some()`) are never admitted to browser RPC attachments,
//! matching official behavior where child grants are not attached while user-owned browser tabs
//! remain preserved independently.

use std::collections::{BTreeMap, HashMap, HashSet};

use opencode_kit::model::{BrowserGrant, Inbox, Pending};
use opencode_kit::servers::ServerKey;
use rune::Tracked;

use super::super::reconcile::{session_browser_grant_on, session_running_on};
use super::super::BROWSER_RPC;
use super::Key;
use crate::App;

/// Whether `sid` on `server_key` is known to be a child/sub-agent session (`parent.is_some()`).
/// Checks both session metadata and `session_states` so child sessions are recognized even before
/// full session metadata hydrates.
pub(in super::super) fn is_child_session_on(
    app: &App,
    server_key: &ServerKey,
    sid: &str,
    active_srv: &ServerKey,
) -> bool {
    if *server_key == *active_srv {
        let parent = match app.session_untracked(sid) {
            Some(info) => info.parent.as_deref(),
            None => crate::session_state::known_parent_here(app, sid),
        };
        return parent.is_some_and(|p| !p.is_empty() && p != sid);
    }
    let from_sessions = crate::servers::runtime::with_parked_session_data(app, server_key, |sessions, _| {
        sessions
            .iter()
            .find(|info| info.id == sid)
            .map(|info| info.parent.as_deref().is_some_and(|p| !p.is_empty() && p != sid))
    })
    .flatten();
    from_sessions.unwrap_or_else(|| {
        Tracked::untracked(&app.services.session_states)
            .parent(server_key.as_str(), sid)
            .is_some_and(|p| !p.is_empty() && p != sid)
    })
}

/// Matches `App::inbox_busy` / `App::inbox_active_for`: parked `Delivery::Queue` items and
/// synthetic waiting notices do not count, and steers or compactions stranded at or before the
/// last idle boundary do not pin idle offscreen `browser-rpc-attach` threads.
#[inline]
pub(in super::super) fn inbox_has_work(
    inbox: &Inbox,
    running: bool,
    starting: bool,
    last_idle: Option<i64>,
) -> bool {
    opencode_kit::model::inbox_active_for(Some(inbox), running, starting, false, last_idle)
}

fn session_has_activity(
    sid: &str,
    starting: bool,
    running: &HashSet<String>,
    inboxes: &HashMap<String, Inbox>,
    pending: &[Pending],
    requests: &HashSet<(String, String)>,
    last_idle: Option<i64>,
) -> bool {
    let running = running.contains(sid);
    starting
        || running
        || inboxes
            .get(sid)
            .is_some_and(|inbox| inbox_has_work(inbox, running, starting, last_idle))
        || pending.iter().any(|p| p.session() == sid)
        || requests.iter().any(|(s, _)| s == sid)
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
            app.session_untracked(sid).and_then(|s| s.idle.get()),
        );
    }
    if !parked_sse_ready {
        return true;
    }
    let last_idle = crate::servers::runtime::with_parked_session_data(app, &key.0, |sessions, _| {
        sessions.iter().find(|s| s.id == sid).and_then(|s| s.idle.get())
    })
    .flatten();
    // Mirror active server 1:1 on parked servers; keep (`true`) when vault is unavailable or unsynced.
    crate::servers::runtime::with_parked_browser_rpc_data(
        app,
        &key.0,
        |synced, running, inboxes, pending, requests| {
            !synced || session_has_activity(sid, starting, running, inboxes, pending, requests, last_idle)
        },
    )
    .unwrap_or(true)
}

/// Preserves transiently unhydrated parked non-child attachments across cross-server switches while
/// never admitting any child/sub-agent session (`parent.is_some()`).
pub(in super::super) fn keep_subagents(app: &App, open_dirs: &mut BTreeMap<Key, String>) {
    let active_srv = crate::servers::runtime::active(app);
    let st = app.kernel.slots.untracked(&BROWSER_RPC);
    for (key, att) in &st.sessions {
        if open_dirs.contains_key(key)
            || key.0 == *active_srv
            || att.location.directory.is_empty()
            || is_child_session_on(app, &key.0, &key.1, active_srv)
            || !open_dirs.keys().any(|(srv, _)| *srv == key.0)
        {
            continue;
        }
        let known_in_parked = crate::servers::runtime::with_parked_session_data(
            app,
            &key.0,
            |sessions, _| sessions.iter().any(|s| s.id == key.1),
        )
        .unwrap_or(false);
        if !known_in_parked {
            open_dirs.insert(key.clone(), att.location.directory.clone());
        }
    }
}

/// Open root sessions that run although nobody has opened them in this window since the app
/// started, and so attach as the routed one does (`prompt-gate.ts` `attachesUnopened`). Child
/// sessions (`parent.is_some()`) are never admitted.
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
                && !is_child_session_on(app, &k.0, &k.1, active_srv)
                && session_running_on(app, &k.0, &k.1)
                && session_browser_grant_on(app, &k.0, &k.1) == Some(BrowserGrant::Free)
        })
        .cloned()
        .collect()
}
