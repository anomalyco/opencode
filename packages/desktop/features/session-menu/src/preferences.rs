//! Per-session preferences the Recent sidebar sets (`shell/state/session-preferences.ts`):
//! Hide takes a session out of Recent, Mute stops its notifications and its unread dot. Kept in
//! `opencode.global.dat`'s `session.preferences` as Desktop keeps it, `{ hidden, muted }`, each a
//! list of `${server}\u{0}${sessionID}` keys (`recentSessionKey`), so a session hidden or muted in
//! either app is in the other. Windows share the set; a deleted session's entries go.

use std::cell::RefCell;

use opencode_kit::servers::ServerKey;
use serde_json::{Value, json};

use crate::host::SessionMenuHost;

pub const NAMESPACE: &str = "opencode.global.dat";
pub const KEY: &str = "session.preferences";

const SEP: char = '\u{0}';

/// Encodes `(server, id)` into Desktop's `recentSessionKey` (`${server}\u{0}${sessionID}`).
pub fn session_key(server: &str, id: &str) -> String {
    format!("{server}{SEP}{id}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Hidden,
    Muted,
}

#[derive(Default, PartialEq, Eq)]
struct Prefs {
    hidden: Vec<String>,
    muted: Vec<String>,
}

impl Prefs {
    fn from_json(v: &Value) -> Prefs {
        let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        Prefs { hidden: list("hidden"), muted: list("muted") }
    }

    fn to_json(&self) -> Value {
        json!({ "hidden": self.hidden, "muted": self.muted })
    }

    fn apply(&mut self, kind: Kind, k: &str, on: bool) -> bool {
        let list = match kind {
            Kind::Hidden => &mut self.hidden,
            Kind::Muted => &mut self.muted,
        };
        if list.iter().any(|x| x == k) == on {
            return false;
        }
        if on {
            list.push(k.to_owned());
        } else {
            list.retain(|x| x != k);
        }
        true
    }
}

/// Desktop's `persisted(...)` with its `ready` promise, hydrated immediately from the in-memory
/// boot packet (`opencode.global.dat`) and reconciled once full SQLite storage is ready.
#[derive(Default)]
enum State {
    #[default]
    Waiting,
    Booted { prefs: Prefs, generation: u64 },
    BootedDirty { prefs: Prefs, generation: u64 },
    Ready { prefs: Prefs, generation: u64 },
}

enum Event<'a> {
    HydrateBoot(Prefs),
    HydrateReady(Prefs),
    Set(Kind, &'a str, bool),
}

impl State {
    /// The value to store when it changed.
    fn step(&mut self, event: Event<'_>) -> Option<Value> {
        match (std::mem::take(self), event) {
            (Self::Waiting, Event::HydrateBoot(prefs)) => {
                *self = Self::Booted { prefs, generation: 1 };
            }
            (Self::Waiting, Event::HydrateReady(prefs)) => {
                *self = Self::Ready { prefs, generation: 1 };
            }
            (Self::Booted { prefs, generation }, Event::HydrateReady(stored)) => {
                let generation = if stored == prefs { generation } else { generation + 1 };
                *self = Self::Ready { prefs: stored, generation };
            }
            (Self::BootedDirty { prefs, generation }, Event::HydrateReady(_)) => {
                *self = Self::Ready { prefs, generation };
            }
            (Self::Booted { mut prefs, generation }, Event::Set(kind, k, on)) => {
                if prefs.apply(kind, k, on) {
                    let value = prefs.to_json();
                    *self = Self::BootedDirty { prefs, generation: generation + 1 };
                    return Some(value);
                }
                *self = Self::Booted { prefs, generation };
            }
            (Self::BootedDirty { mut prefs, mut generation }, Event::Set(kind, k, on)) => {
                let out = prefs.apply(kind, k, on).then(|| {
                    generation += 1;
                    prefs.to_json()
                });
                *self = Self::BootedDirty { prefs, generation };
                return out;
            }
            (Self::Ready { mut prefs, mut generation }, Event::Set(kind, k, on)) => {
                let out = prefs.apply(kind, k, on).then(|| {
                    generation += 1;
                    prefs.to_json()
                });
                *self = Self::Ready { prefs, generation };
                return out;
            }
            (state, _) => {
                *self = state;
            }
        }
        None
    }

    fn generation(&self) -> Option<u64> {
        match self {
            Self::Waiting => None,
            Self::Booted { generation, .. } | Self::BootedDirty { generation, .. } | Self::Ready { generation, .. } => Some(*generation),
        }
    }

    fn has(&self, kind: Kind, k: &str) -> bool {
        match self {
            Self::Waiting => false,
            Self::Booted { prefs, .. } | Self::BootedDirty { prefs, .. } | Self::Ready { prefs, .. } => match kind {
                Kind::Hidden => prefs.hidden.iter().any(|x| x == k),
                Kind::Muted => prefs.muted.iter().any(|x| x == k),
            },
        }
    }
}

thread_local! {
    static PREFS: RefCell<State> = const { RefCell::new(State::Waiting) };
}

fn read_prefs(host: &dyn SessionMenuHost) -> Prefs {
    host.storage_read_json(NAMESPACE, KEY).map(|v| Prefs::from_json(&v)).unwrap_or_default()
}

/// Hydrates per-session preferences from the boot packet immediately and reconciles once full
/// storage is ready; `true` when this window has a change to draw.
pub fn poll(host: &mut dyn SessionMenuHost) -> bool {
    let storage_ready = host.storage_ready();
    let boot_readable = storage_ready || host.storage_boot_readable();
    let next = PREFS.with_borrow_mut(|state| {
        if storage_ready && !matches!(state, State::Ready { .. }) {
            let prefs = if matches!(state, State::BootedDirty { .. }) {
                Prefs::default()
            } else {
                read_prefs(host)
            };
            state.step(Event::HydrateReady(prefs));
        } else if boot_readable && matches!(state, State::Waiting) {
            state.step(Event::HydrateBoot(read_prefs(host)));
        }
        state.generation()
    });
    let Some(generation) = next else {
        return false;
    };
    if host.menus().preferences_generation == generation {
        return false;
    }
    host.menus_mut().preferences_generation = generation;
    true
}

pub fn hidden(server: &ServerKey, id: &str) -> bool {
    PREFS.with_borrow(|state| state.has(Kind::Hidden, &session_key(server.as_str(), id)))
}

pub fn muted(server: &ServerKey, id: &str) -> bool {
    PREFS.with_borrow(|state| state.has(Kind::Muted, &session_key(server.as_str(), id)))
}

/// A fixture can start before persistent storage is hydrated. Seed its in-memory
/// preference through the normal transitions, without writing to the user's store.
pub fn scene_muted(server: &ServerKey, id: &str) {
    PREFS.with_borrow_mut(|state| {
        state.step(Event::HydrateReady(Prefs::default()));
        state.step(Event::Set(Kind::Muted, &session_key(server.as_str(), id), true));
    });
}

/// Notifications skip a session muted itself or through its root (`host-apis.tsx`'s notify,
/// `notification.tsx`'s requests).
pub fn silenced(host: &dyn SessionMenuHost, server: &ServerKey, id: &str) -> bool {
    muted(server, id) || muted(server, host.root_of(id))
}

pub fn update(host: &mut dyn SessionMenuHost, kind: Kind, server: &ServerKey, id: &str, on: bool) {
    poll(host);
    let k = session_key(server.as_str(), id);
    if let Some(value) = PREFS.with_borrow_mut(|state| state.step(Event::Set(kind, &k, on))) {
        host.storage_write_json(NAMESPACE, KEY, &value);
        poll(host);
        host.touch_peers();
    }
}

/// A deleted session's preferences go (`forget`).
pub fn forget(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    update(host, Kind::Hidden, server, id, false);
    update(host, Kind::Muted, server, id, false);
}
