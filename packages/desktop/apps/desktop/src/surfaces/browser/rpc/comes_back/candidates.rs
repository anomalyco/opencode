//! Root-only background session eligibility for `experimental.browser` v4 attachments.
//!
//! Child/sub-agent sessions (`parent.is_some()`) are never admitted to browser RPC attachments,
//! matching official behavior where child grants are not attached while user-owned browser tabs
//! remain preserved independently.

use std::collections::BTreeMap;

use opencode_kit::model::BrowserGrant;
use opencode_kit::servers::ServerKey;

use super::super::reconcile::{session_browser_grant_on, session_running_on};
use super::super::super::host::BrowserRpcHost;
use super::Key;

/// Whether `sid` on `server_key` is known to be a child/sub-agent session (`parent.is_some()`).
/// Checks both session metadata and `session_states` so child sessions are recognized even before
/// full session metadata hydrates.
pub(in super::super) fn is_child_session_on(
    app: &dyn BrowserRpcHost,
    server_key: &ServerKey,
    sid: &str,
) -> bool {
    app.is_child_session_on(server_key, sid)
}

pub(in super::super) fn subagent_busy_or_unsynced(
    app: &dyn BrowserRpcHost,
    key: &Key,
    parked_sse_ready: bool,
) -> bool {
    app.session_active_or_unsynced_on(&key.0, &key.1, parked_sse_ready)
}

/// Preserves transiently unhydrated parked non-child attachments across cross-server switches while
/// never admitting any child/sub-agent session (`parent.is_some()`).
pub(in super::super) fn keep_subagents(app: &dyn BrowserRpcHost, open_dirs: &mut BTreeMap<Key, String>) {
    let active_srv = app.active_server();
    let st = app.rpc_untracked();
    for (key, att) in &st.sessions {
        if open_dirs.contains_key(key)
            || key.0 == *active_srv
            || att.location.directory.is_empty()
            || is_child_session_on(app, &key.0, &key.1)
            || !open_dirs.keys().any(|(srv, _)| *srv == key.0)
        {
            continue;
        }
        let known_in_parked = app.parked_session_known(&key.0, &key.1);
        if !known_in_parked {
            open_dirs.insert(key.clone(), att.location.directory.clone());
        }
    }
}

/// Open root sessions that run although nobody has opened them in this window since the app
/// started, and so attach as the routed one does (`prompt-gate.ts` `attachesUnopened`). Child
/// sessions (`parent.is_some()`) are never admitted.
pub(in super::super) fn unopened(app: &dyn BrowserRpcHost, open_dirs: &BTreeMap<Key, String>) -> Vec<Key> {
    let active_srv = app.active_server();
    let active_synced = app.active_sync_synced();
    let routed = &app.rpc_untracked().routed_sessions;
    open_dirs
        .keys()
        .filter(|k| {
            let synced = if k.0 == *active_srv {
                active_synced
            } else {
                app.parked_server_synced(&k.0)
            };
            !routed.contains(*k)
                && synced
                && !is_child_session_on(app, &k.0, &k.1)
                && session_running_on(app, &k.0, &k.1)
                && session_browser_grant_on(app, &k.0, &k.1) == Some(BrowserGrant::Free)
        })
        .cloned()
        .collect()
}
