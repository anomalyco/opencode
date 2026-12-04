//! Per-session preferences the Recent sidebar sets (`shell/state/session-preferences.ts`):
//! Hide takes a session out of Recent, Mute stops its notifications and its unread dot. Kept in
//! `opencode.global.dat`'s `session.preferences` as Desktop keeps it, `{ hidden, muted }`, each a
//! list of `${server}\u{0}${sessionID}` keys (`recentSessionKey`), so a session hidden or muted in
//! either app is in the other. Windows share the set; a deleted session's entries go.

use std::cell::RefCell;
use std::collections::BTreeMap;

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
    /// `sessionKey -> activity_ms` for New navigation's Hide until reply (`opencode#67795`).
    hidden_until_reply: BTreeMap<String, i64>,
}

impl Prefs {
    fn from_json(v: &Value) -> Prefs {
        let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        let hidden_until_reply = v["hiddenUntilReply"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, val)| Some((k.clone(), val.as_i64()?)))
            .collect();
        Prefs { hidden: list("hidden"), muted: list("muted"), hidden_until_reply }
    }

    fn to_json(&self) -> Value {
        json!({
            "hidden": self.hidden,
            "muted": self.muted,
            "hiddenUntilReply": self.hidden_until_reply,
        })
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

    fn hide_until_reply(&mut self, k: &str, at: i64) -> bool {
        if self.hidden_until_reply.get(k) == Some(&at) {
            return false;
        }
        self.hidden_until_reply.insert(k.to_owned(), at);
        true
    }

    fn show_again(&mut self, k: &str) -> bool {
        self.hidden_until_reply.remove(k).is_some()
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
    HideUntilReply(&'a str, i64),
    ShowAgain(&'a str),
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
            (Self::Booted { mut prefs, generation }, Event::HideUntilReply(k, at)) => {
                if prefs.hide_until_reply(k, at) {
                    let value = prefs.to_json();
                    *self = Self::BootedDirty { prefs, generation: generation + 1 };
                    return Some(value);
                }
                *self = Self::Booted { prefs, generation };
            }
            (Self::BootedDirty { mut prefs, mut generation }, Event::HideUntilReply(k, at)) => {
                let out = prefs.hide_until_reply(k, at).then(|| {
                    generation += 1;
                    prefs.to_json()
                });
                *self = Self::BootedDirty { prefs, generation };
                return out;
            }
            (Self::Ready { mut prefs, mut generation }, Event::HideUntilReply(k, at)) => {
                let out = prefs.hide_until_reply(k, at).then(|| {
                    generation += 1;
                    prefs.to_json()
                });
                *self = Self::Ready { prefs, generation };
                return out;
            }
            (Self::Booted { mut prefs, generation }, Event::ShowAgain(k)) => {
                if prefs.show_again(k) {
                    let value = prefs.to_json();
                    *self = Self::BootedDirty { prefs, generation: generation + 1 };
                    return Some(value);
                }
                *self = Self::Booted { prefs, generation };
            }
            (Self::BootedDirty { mut prefs, mut generation }, Event::ShowAgain(k)) => {
                let out = prefs.show_again(k).then(|| {
                    generation += 1;
                    prefs.to_json()
                });
                *self = Self::BootedDirty { prefs, generation };
                return out;
            }
            (Self::Ready { mut prefs, mut generation }, Event::ShowAgain(k)) => {
                let out = prefs.show_again(k).then(|| {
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

    fn has(&self, kind: Kind, server: &str, id: &str) -> bool {
        let eq = |x: &String| x.strip_prefix(server).and_then(|r| r.strip_prefix(SEP)) == Some(id);
        match self {
            Self::Waiting => false,
            Self::Booted { prefs, .. } | Self::BootedDirty { prefs, .. } | Self::Ready { prefs, .. } => match kind {
                Kind::Hidden => prefs.hidden.iter().any(eq),
                Kind::Muted => prefs.muted.iter().any(eq),
            },
        }
    }

    fn hidden_at(&self, server: &str, id: &str) -> Option<i64> {
        match self {
            Self::Waiting => None,
            Self::Booted { prefs, .. } | Self::BootedDirty { prefs, .. } | Self::Ready { prefs, .. } => {
                if prefs.hidden_until_reply.is_empty() {
                    return None;
                }
                prefs
                    .hidden_until_reply
                    .iter()
                    .find(|(k, _)| k.strip_prefix(server).and_then(|r| r.strip_prefix(SEP)) == Some(id))
                    .map(|(_, &at)| at)
            }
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
    PREFS.with_borrow(|state| state.has(Kind::Hidden, server.as_str(), id))
}

pub fn muted(server: &ServerKey, id: &str) -> bool {
    PREFS.with_borrow(|state| state.has(Kind::Muted, server.as_str(), id))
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

/// Monotonic preference generation for in-process view caches.
pub fn current_generation() -> u64 {
    PREFS.with_borrow(|state| state.generation().unwrap_or(0))
}

/// Fast O(1) check whether any session currently carries a `hiddenUntilReply` mark.
pub fn has_hidden_until_reply() -> bool {
    PREFS.with_borrow(|state| match state {
        State::Waiting => false,
        State::Booted { prefs, .. } | State::BootedDirty { prefs, .. } | State::Ready { prefs, .. } => {
            !prefs.hidden_until_reply.is_empty()
        }
    })
}

/// Timestamp (ms) at which `(server, id)` was hidden until reply, if any (`opencode#67795`).
pub fn hidden_at(server: &ServerKey, id: &str) -> Option<i64> {
    PREFS.with_borrow(|state| state.hidden_at(server.as_str(), id))
}

/// Hides `(server, id)` until its next reply after `activity_ms` (`hideUntilReply`, `opencode#67795`).
pub fn hide_until_reply(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str, activity_ms: i64) {
    poll(host);
    let k = session_key(server.as_str(), id);
    if let Some(value) = PREFS.with_borrow_mut(|state| state.step(Event::HideUntilReply(&k, activity_ms))) {
        host.storage_write_json(NAMESPACE, KEY, &value);
        poll(host);
        host.touch_peers();
    }
}

/// Clears any Hide-until-reply mark on `(server, id)` (`showAgain`, `opencode#67795`).
pub fn show_again(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    poll(host);
    let k = session_key(server.as_str(), id);
    if let Some(value) = PREFS.with_borrow_mut(|state| state.step(Event::ShowAgain(&k))) {
        host.storage_write_json(NAMESPACE, KEY, &value);
        poll(host);
        host.touch_peers();
    }
}

/// A deleted session's preferences go (`forget`).
pub fn forget(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    update(host, Kind::Hidden, server, id, false);
    update(host, Kind::Muted, server, id, false);
    show_again(host, server, id);
}
