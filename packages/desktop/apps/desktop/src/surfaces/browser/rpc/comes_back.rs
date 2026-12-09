//! Which sessions attach their browser besides the one on screen, and when a session another
//! window took comes back to this one (`packages/gui-plugins/src/browser/{model,prompt-gate}.ts`,
//! opencode#65969).

use std::collections::BTreeMap;

use opencode_kit::browser_rpc::{AttachEffect, AttachEvent, AttachMachine, AttachState, BlockReason};
use opencode_kit::model::BrowserGrant;
use opencode_kit::servers::ServerKey;
use rune::time::Instant;

use super::reconcile::{session_browser_grant_on, session_directory_for, session_root_on, session_running_on};
use super::session::SessionAttachment;
use super::{BROWSER_RPC, BrowserRpcState, apply_batch_effects};
use crate::App;

type Key = (ServerKey, String);

fn has_active_work(att: &SessionAttachment) -> bool {
    !att.active_commands.is_empty()
        || att.trace_recording.is_some()
        || !att.cpu_started.is_empty()
        || !att.heap_chunks.is_empty()
}

/// A subagent routed before (or currently running under an open tab) stays candidate-eligible
/// while its root's tab is open across both active and parked servers (`host-apis.tsx` `sessions`).
pub(super) fn keep_subagents(app: &App, open_dirs: &mut BTreeMap<Key, String>) {
    let mut candidates: Vec<Key> = app
        .kernel
        .slots
        .untracked(&BROWSER_RPC)
        .routed_sessions
        .iter()
        .filter(|k| !open_dirs.contains_key(*k))
        .cloned()
        .collect();
    if rune::Tracked::untracked(&app.stops).active_sync.synced() {
        let active_srv = crate::servers::runtime::active(app);
        for sid in rune::Tracked::untracked(&app.running) {
            let key = (active_srv.clone(), sid.clone());
            if !open_dirs.contains_key(&key) && !candidates.contains(&key) {
                candidates.push(key);
            }
        }
    }
    for key in candidates {
        let root = session_root_on(app, &key.0, &key.1);
        if root != key.1 && open_dirs.contains_key(&(key.0.clone(), root.clone())) {
            let fallback = app
                .kernel
                .slots
                .untracked(&BROWSER_RPC)
                .sessions
                .get(&key)
                .map_or_else(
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
    let active_synced = rune::Tracked::untracked(&app.stops).active_sync.synced();
    let routed = &app.kernel.slots.untracked(&BROWSER_RPC).routed_sessions;
    open_dirs
        .keys()
        .filter(|k| {
            !routed.contains(*k)
                && (k.0 != *active_srv || active_synced)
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

fn dispose_keys(app: &mut App, drop_keys: Vec<Key>) {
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
                let replaced = matches!(
                    old.attach.state,
                    AttachState::Blocked { reason: BlockReason::Replaced }
                );
                let _ = old.attach.step(AttachEvent::Dispose, now);
                disposed.push((old, replaced));
            }
        }
        st.reconcile_stamp.set(None);
    }
    if disposed.is_empty() {
        return;
    }
    let active_srv = crate::servers::runtime::active(app).clone();
    let clear_indices: Vec<usize> = disposed
        .iter()
        .filter(|(old, replaced)| !*replaced && old.server_key == active_srv)
        .filter_map(|(old, _)| app.session_index(&old.session_id))
        .filter(|&idx| rune::Tracked::untracked(&app.sessions)[idx].browser == BrowserGrant::Held)
        .collect();
    if !clear_indices.is_empty() {
        let sessions = &mut *app.sessions;
        for idx in clear_indices {
            sessions[idx].browser = BrowserGrant::Free;
        }
        crate::windows::peer::touch(app);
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
    let mut visible: std::collections::HashSet<String> = crate::windows::other_windows_shown(&app.window.id, server_key)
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
                && att.host_to_wire.is_empty()
                && att.captures.is_empty()
                && !has_active_work(att)
        })
        .map(|(k, _)| k.clone())
        .collect();
    dispose_keys(app, drop_keys);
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
    dispose_keys(app, drop_keys);
}
