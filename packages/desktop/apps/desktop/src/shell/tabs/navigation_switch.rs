//! Consolidated navigation's switch between Tabs and List
//! (`packages/app/src/shell/tabs/navigation-switch.ts`, #64668).
//!
//! List still opens sessions as tabs, so switching to List snapshots the tabs that were open.
//! Switching back to Tabs restores any snapshotted session tabs that closed and closes tabs opened
//! during List, while always keeping the currently viewed session.

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use rune::Tx;
use rustc_hash::FxHashSet;
use serde_json::{Value, json};

use crate::App;
use crate::settings::Navigation;
use crate::tabs::Tab;

pub static NAV_SWITCH: Slot<NavSwitchState> = Slot::new();

const GLOBAL: &str = "opencode.global.dat";
const KEY: &str = "navigation.list-snapshot";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListSnapshot {
    pub keys: Vec<String>,
    pub sessions: Vec<(ServerKey, String)>,
}

impl ListSnapshot {
    pub fn to_json(&self) -> Value {
        json!({
            "keys": self.keys,
            "sessions": self.sessions.iter().map(|(server, id)| json!({
                "server": server.as_str(),
                "sessionId": id,
            })).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(v: &Value) -> Self {
        if !v.is_object() {
            return Self::default();
        }
        let keys = v["keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect();
        let sessions = v["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| Some((ServerKey::new(entry["server"].as_str()?), entry["sessionId"].as_str()?.to_owned())))
            .collect();
        Self { keys, sessions }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavSwitchState {
    Unreconciled { snapshot: ListSnapshot },
    Tabs,
    List { snapshot: ListSnapshot },
}

impl Default for NavSwitchState {
    fn default() -> Self {
        Self::Unreconciled { snapshot: ListSnapshot::default() }
    }
}

fn save(s: &App, snap: &ListSnapshot) {
    if s.persists() {
        crate::storage::set_json(GLOBAL, KEY, &snap.to_json());
    }
}

fn capture_tabs(s: &App) -> ListSnapshot {
    ListSnapshot {
        keys: s.tabs.iter().map(|t| t.key().encode()).collect(),
        sessions: s
            .tabs
            .iter()
            .filter(|t| !t.is_draft())
            .map(|t| (t.server.clone(), t.id.clone()))
            .collect(),
    }
}

/// Restores any saved `navigation.list-snapshot` at window launch; [`sync`] reconciles it once
/// tabs and live persistence are ready.
pub fn restore(s: &mut App) {
    let snapshot = crate::storage::json(GLOBAL, KEY).map(|v| ListSnapshot::from_json(&v)).unwrap_or_default();
    *s.kernel.slots.get_mut(&NAV_SWITCH) = NavSwitchState::Unreconciled { snapshot };
}

/// Reconciles `navigation.list-snapshot` at launch and whenever `Settings::navigation()` transitions.
pub fn sync(s: &mut App, tx: &mut Tx) {
    let next = s.settings.navigation();
    let settled = matches!(
        (s.kernel.slots.untracked(&NAV_SWITCH), next),
        (NavSwitchState::Tabs, Navigation::Tabs) | (NavSwitchState::List { .. }, Navigation::List)
    );
    if settled {
        return;
    }
    let prev = std::mem::replace(s.kernel.slots.get_mut(&NAV_SWITCH), NavSwitchState::Tabs);
    match (prev, next) {
        (NavSwitchState::Unreconciled { snapshot }, Navigation::List) if !snapshot.keys.is_empty() => {
            *s.kernel.slots.get_mut(&NAV_SWITCH) = NavSwitchState::List { snapshot };
        }
        (NavSwitchState::Unreconciled { .. } | NavSwitchState::Tabs, Navigation::List) => {
            let snap = capture_tabs(s);
            *s.kernel.slots.get_mut(&NAV_SWITCH) = NavSwitchState::List { snapshot: snap.clone() };
            save(s, &snap);
        }
        (NavSwitchState::List { .. }, Navigation::List) | (NavSwitchState::Tabs, Navigation::Tabs) => {}
        (NavSwitchState::Unreconciled { snapshot }, Navigation::Tabs) => {
            if !snapshot.keys.is_empty() && !s.window.fresh {
                save(s, &ListSnapshot::default());
            }
        }
        (NavSwitchState::List { snapshot }, Navigation::Tabs) => {
            if !snapshot.keys.is_empty() {
                restore_tabs(s, &snapshot, tx);
                save(s, &ListSnapshot::default());
            }
        }
    }
}

fn restore_tabs(s: &mut App, snap: &ListSnapshot, tx: &mut Tx) {
    let kept: FxHashSet<&str> = snap.keys.iter().map(String::as_str).collect();
    let current_uid = s.current_tab();
    let current_key = current_uid.as_deref().and_then(|u| s.tab(u)).map(|t| t.key().encode());
    let mut open: FxHashSet<String> = FxHashSet::with_capacity_and_hasher(s.tabs.len() + snap.sessions.len(), Default::default());
    open.extend(s.tabs.iter().map(|t| t.key().encode()));

    for (server, session_id) in &snap.sessions {
        let key = opencode_kit::servers::TabKey::session(server.clone(), session_id.clone()).encode();
        if open.contains(&key) {
            continue;
        }
        // One active-server check and one session lookup for both fields.
        let (title, dir) = if server == crate::servers::runtime::active(s) {
            s.session(session_id).map(|i| (i.title.to_string(), i.directory.clone())).unwrap_or_default()
        } else {
            (String::new(), String::new())
        };
        s.tabs.push(Tab {
            id: session_id.clone(),
            kind: crate::tabs::TabKind::Session,
            server: server.clone(),
            title,
            directory: dir,
        });
        open.insert(key);
    }

    let to_close: Vec<String> = s
        .tabs
        .iter()
        .filter(|t| {
            let key = t.key().encode();
            !kept.contains(key.as_str()) && current_key.as_deref() != Some(key.as_str())
        })
        .map(Tab::uid)
        .collect();
    let has_keep = current_uid.is_some() || s.tabs.iter().any(|t| kept.contains(t.key().encode().as_str()));
    if !to_close.is_empty() && has_keep {
        for uid in to_close {
            s.close_tab(&uid, tx);
        }
    } else {
        s.save_tabs();
    }
}
