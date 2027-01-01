//! In-memory open-session, root-mapping, & `preferInApp` sync tracker for the `/in-app` relay
//! WebSocket.
//!
//! Merges the open Desktop sessions (including subagents of open roots) and their `sid -> root_sid`
//! map across all registered windows, filters to valid session IDs (`1..=128` bytes of
//! `[A-Za-z0-9_.:-]`), and emits `sessions.sync` only when the merged
//! `(preferInApp, sessions, roots)` snapshot actually changes.

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// Matches `browse`'s `OpenCode-Browser-Session` validator (`1..=128` bytes, `[A-Za-z0-9_.:-]`).
#[inline]
pub fn is_valid_session_id(sid: &str) -> bool {
    !sid.is_empty()
        && sid.len() <= 128
        && sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

/// Merged, sorted `(preferInApp, sessions)` snapshot (`sessionId -> rootScopeId`) sent on `hello`
/// and `sessions.sync`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SessionSyncSnapshot {
    pub prefer_in_app: bool,
    pub sessions: BTreeMap<String, String>,
}

impl SessionSyncSnapshot {
    pub fn to_params(&self) -> Value {
        json!({
            "preferInApp": self.prefer_in_app,
            "sessions": self.sessions,
        })
    }
}

pub(super) struct SessionSyncTracker {
    prefer_in_app: bool,
    per_window: BTreeMap<u64, BTreeMap<String, String>>,
    last_sent: Option<SessionSyncSnapshot>,
}

impl Default for SessionSyncTracker {
    fn default() -> Self {
        Self {
            prefer_in_app: true,
            per_window: BTreeMap::new(),
            last_sent: None,
        }
    }
}

impl SessionSyncTracker {
    pub fn set_window(
        &mut self,
        window_id: u64,
        prefer_in_app: bool,
        entries: Vec<(String, String)>,
    ) {
        self.prefer_in_app = prefer_in_app;
        let mut map = BTreeMap::new();
        for (sid, root) in entries {
            if is_valid_session_id(&sid) && is_valid_session_id(&root) {
                map.insert(sid, root);
            }
        }
        self.per_window.insert(window_id, map);
    }

    pub fn remove_window(&mut self, window_id: u64) {
        self.per_window.remove(&window_id);
    }

    pub fn merged(&self) -> SessionSyncSnapshot {
        let mut sessions = BTreeMap::new();
        for map in self.per_window.values() {
            for (sid, root) in map {
                sessions.entry(sid.clone()).or_insert_with(|| root.clone());
            }
        }
        SessionSyncSnapshot {
            prefer_in_app: self.prefer_in_app,
            sessions,
        }
    }

    /// Captures the current snapshot for `hello.params` and records it as `last_sent` so any
    /// update arriving during the handshake is pushed via `sessions.sync` right after `relay.ready`.
    pub fn take_for_hello(&mut self) -> SessionSyncSnapshot {
        let snap = self.merged();
        self.last_sent = Some(snap.clone());
        snap
    }

    /// Returns the merged snapshot if it differs from the last one sent on the current socket.
    pub fn take_if_changed(&mut self) -> Option<SessionSyncSnapshot> {
        let snap = self.merged();
        if self.last_sent.as_ref() == Some(&snap) {
            return None;
        }
        self.last_sent = Some(snap.clone());
        Some(snap)
    }

    pub fn on_disconnected(&mut self) {
        self.last_sent = None;
    }
}
