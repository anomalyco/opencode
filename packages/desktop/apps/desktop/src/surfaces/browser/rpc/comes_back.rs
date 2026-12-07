//! Which sessions attach their browser besides the one on screen, and when a session another
//! window took comes back to this one (`packages/gui-plugins/src/browser/{model,prompt-gate}.ts`,
//! opencode#65969).

use std::collections::BTreeMap;

use opencode_kit::browser_rpc::{AttachEffect, AttachEvent, AttachMachine, AttachState, BlockReason};
use opencode_kit::model::BrowserGrant;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;

use super::reconcile::{session_browser_grant_on, session_directory_for, session_root_on, session_running_on};
use super::{BROWSER_RPC, BrowserRpcState, apply_batch_effects};
use crate::App;

type Key = (ServerKey, String);

/// A subagent routed before stays attached while its root's tab does across both active and parked
/// servers: official keeps a tab's refs, the routed child's too, until the tab closes
/// (`host-apis.tsx` `sessions`).
pub(super) fn keep_subagents(app: &App, open_dirs: &mut BTreeMap<Key, String>) {
    let kept: Vec<Key> = app
        .kernel
        .slots
        .untracked(&BROWSER_RPC)
        .routed_sessions
        .iter()
        .filter(|k| !open_dirs.contains_key(*k))
        .cloned()
        .collect();
    for key in kept {
        let root = session_root_on(app, &key.0, &key.1);
        if root != key.1 && open_dirs.contains_key(&(key.0.clone(), root)) {
            let fallback = app
                .kernel
                .slots
                .untracked(&BROWSER_RPC)
                .sessions
                .get(&key)
                .map_or("", |att| att.location.directory.as_str());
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
    let routed = &app.kernel.slots.untracked(&BROWSER_RPC).routed_sessions;
    open_dirs
        .keys()
        .filter(|k| {
            !routed.contains(*k)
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
    }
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
                && att.active_commands.is_empty()
        })
        .map(|(k, _)| k.clone())
        .collect();
    if drop_keys.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut disposed = Vec::new();
    {
        let st = app.kernel.slots.get_mut(&BROWSER_RPC);
        for key in drop_keys {
            st.routed_sessions.remove(&key);
            if let Some(mut old) = st.sessions.remove(&key) {
                let _ = old.attach.step(AttachEvent::Dispose, now);
                disposed.push(old);
            }
        }
    }
    if disposed.is_empty() {
        return;
    }
    for mut old in disposed {
        old.dispose_cleanup(app);
    }
    super::suppression::sync_mcp_suppression(app);
    super::tunnel::sync_remote_tunnels(app);
}
