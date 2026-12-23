//! Per-session preferences the Recent sidebar sets (`shell/state/session-preferences.ts`):
//! Hide takes a session out of Recent, Mute stops its notifications and its unread dot. The server
//! keeps mutes (`experimental.mute`), and this is the app's copy: a mute set here goes to the server,
//! and what the server says lands here (`session::meta::marks`). Kept in
//! `opencode.global.dat`'s `session.preferences` as Desktop keeps it, `{ hidden, muted }`, each a
//! list of `${server}\u{0}${sessionID}` keys (`recentSessionKey`), so a session hidden or muted in
//! either app is in the other. Windows share the set; a deleted session's entries go.

use std::cell::RefCell;
use std::collections::BTreeMap;

use opencode_kit::client::Write;
use opencode_kit::model::SessionMute;
use opencode_kit::servers::ServerKey;
use opencode_platform::wall::wall_ms;
use opencode_sidebar::Hide;
use serde_json::{Value, json};

use crate::Menus;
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
    /// `sessionKey -> active_ms` (last idle) for New navigation's Hide until reply (`opencode#67795`).
    hidden_until_reply: BTreeMap<String, i64>,
    /// `sessionKey -> ms`: hidden for a while, until that time.
    hidden_until: BTreeMap<String, i64>,
    /// `sessionKey -> ms`: muted until that time. Only a server says so.
    muted_until: BTreeMap<String, i64>,
    /// Servers that have been sent the mutes and unread marks this app kept before they could.
    shared: Vec<String>,
}

impl Prefs {
    fn from_json(v: &Value) -> Prefs {
        let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
        let times = |k: &str| v[k].as_object().into_iter().flatten().filter_map(|(k, val)| Some((k.clone(), val.as_i64()?))).collect();
        Prefs { hidden: list("hidden"), muted: list("muted"), hidden_until_reply: times("hiddenUntilReply"), hidden_until: times("hiddenUntil"), muted_until: times("mutedUntil"), shared: list("sharedServers") }
    }

    fn to_json(&self) -> Value {
        json!({
            "hidden": self.hidden,
            "muted": self.muted,
            "hiddenUntilReply": self.hidden_until_reply,
            "hiddenUntil": self.hidden_until,
            "mutedUntil": self.muted_until,
            "sharedServers": self.shared,
        })
    }

    fn apply(&mut self, kind: Kind, k: &str, on: bool) -> bool {
        let timed = kind == Kind::Muted && self.muted_until.remove(k).is_some();
        let list = match kind {
            Kind::Hidden => &mut self.hidden,
            Kind::Muted => &mut self.muted,
        };
        if list.iter().any(|x| x == k) == on {
            return timed;
        }
        if on {
            list.push(k.to_owned());
        } else {
            list.retain(|x| x != k);
        }
        true
    }

    fn mute_until(&mut self, k: &str, until: i64) -> bool {
        if self.muted_until.get(k) == Some(&until) {
            return false;
        }
        self.muted.retain(|x| x != k);
        self.muted_until.insert(k.to_owned(), until);
        true
    }

    fn share(&mut self, server: &str) -> bool {
        if self.shared.iter().any(|x| x == server) {
            return false;
        }
        self.shared.push(server.to_owned());
        true
    }

    fn hide_until_reply(&mut self, k: &str, at: i64) -> bool {
        if self.hidden_until_reply.get(k) == Some(&at) {
            return false;
        }
        self.hidden_until_reply.insert(k.to_owned(), at);
        true
    }

    fn hide_until(&mut self, k: &str, until: i64) -> bool {
        if self.hidden_until.get(k) == Some(&until) {
            return false;
        }
        self.hidden_until.insert(k.to_owned(), until);
        true
    }

    fn show_expired(&mut self, now: i64) -> bool {
        let before = self.hidden_until.len();
        self.hidden_until.retain(|_, until| *until > now);
        self.hidden_until.len() != before
    }

    fn show_again(&mut self, k: &str) -> bool {
        let reply = self.hidden_until_reply.remove(k).is_some();
        let timed = self.hidden_until.remove(k).is_some();
        reply || timed
    }

    /// How each hidden session on `server` is hidden. One hidden in two ways is so for the longest.
    fn hides(&self, server: &str) -> BTreeMap<String, Hide> {
        let id = |k: &str| k.strip_prefix(server)?.strip_prefix(SEP).map(str::to_owned);
        let mut hides = BTreeMap::new();
        hides.extend(self.hidden_until_reply.iter().filter_map(|(k, &since)| Some((id(k)?, Hide::Reply(since)))));
        hides.extend(self.hidden_until.iter().filter_map(|(k, &until)| Some((id(k)?, Hide::Until(until)))));
        hides.extend(self.hidden.iter().filter_map(|k| Some((id(k)?, Hide::Forever))));
        hides
    }

    /// Hides exactly `hides` on `server`.
    fn set_hides(&mut self, server: &str, hides: &BTreeMap<String, Hide>) -> bool {
        if self.hides(server) == *hides {
            return false;
        }
        let elsewhere = |k: &String| !k.strip_prefix(server).is_some_and(|rest| rest.starts_with(SEP));
        self.hidden.retain(elsewhere);
        self.hidden_until.retain(|k, _| elsewhere(k));
        self.hidden_until_reply.retain(|k, _| elsewhere(k));
        for (id, hide) in hides {
            let k = session_key(server, id);
            match *hide {
                Hide::Forever => self.hidden.push(k),
                Hide::Until(until) => {
                    self.hidden_until.insert(k, until);
                }
                Hide::Reply(since) => {
                    self.hidden_until_reply.insert(k, since);
                }
            }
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
    MuteUntil(&'a str, i64),
    Shared(&'a str),
    HideUntilReply(&'a str, i64),
    HideUntil(&'a str, i64),
    ShowAgain(&'a str),
    ShowExpired(i64),
    Hides(&'a str, &'a BTreeMap<String, Hide>),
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
            (
                state @ (Self::Booted { .. } | Self::BootedDirty { .. } | Self::Ready { .. }),
                ev @ (Event::Set(..) | Event::MuteUntil(..) | Event::Shared(_) | Event::HideUntilReply(..) | Event::HideUntil(..) | Event::ShowAgain(..) | Event::ShowExpired(..) | Event::Hides(..)),
            ) => {
                let (mut prefs, mut generation, booted) = match state {
                    Self::Booted { prefs, generation } => (prefs, generation, Some(true)),
                    Self::BootedDirty { prefs, generation } => (prefs, generation, Some(false)),
                    Self::Ready { prefs, generation } => (prefs, generation, None),
                    Self::Waiting => unreachable!(),
                };
                let changed = match ev {
                    Event::Set(kind, k, on) => prefs.apply(kind, k, on),
                    Event::MuteUntil(k, until) => prefs.mute_until(k, until),
                    Event::Shared(server) => prefs.share(server),
                    Event::HideUntilReply(k, at) => prefs.hide_until_reply(k, at),
                    Event::HideUntil(k, until) => prefs.hide_until(k, until),
                    Event::ShowAgain(k) => prefs.show_again(k),
                    Event::ShowExpired(now) => prefs.show_expired(now),
                    Event::Hides(server, hides) => prefs.set_hides(server, hides),
                    Event::HydrateBoot(_) | Event::HydrateReady(_) => unreachable!(),
                };
                let out = changed.then(|| {
                    generation += 1;
                    prefs.to_json()
                });
                *self = match booted {
                    Some(true) if changed => Self::BootedDirty { prefs, generation },
                    Some(true) => Self::Booted { prefs, generation },
                    Some(false) => Self::BootedDirty { prefs, generation },
                    None => Self::Ready { prefs, generation },
                };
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
        self.time_mark(server, id, |p| &p.hidden_until_reply)
    }

    fn time_mark(&self, server: &str, id: &str, map: impl Fn(&Prefs) -> &BTreeMap<String, i64>) -> Option<i64> {
        match self {
            Self::Waiting => None,
            Self::Booted { prefs, .. } | Self::BootedDirty { prefs, .. } | Self::Ready { prefs, .. } => {
                let map = map(prefs);
                if map.is_empty() {
                    return None;
                }
                map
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

/// Host side effects requested by the host-free mutation helpers outside the `PREFS` borrow.
pub enum StoreOp<'a> {
    Poll,
    /// Tells `server` that session `id` is muted, or no longer.
    SendMute { server: &'a ServerKey, id: &'a str, on: bool },
    Write { namespace: &'static str, key: &'static str, value: &'a Value },
    TouchPeers,
}

fn ready_generation() -> Option<u64> {
    PREFS.with_borrow(|state| match state {
        State::Ready { generation, .. } => Some(*generation),
        _ => None,
    })
}

fn parse_prefs(value: Option<Value>) -> Prefs {
    value.map(|v| Prefs::from_json(&v)).unwrap_or_default()
}

enum Hydrate {
    None(Option<u64>),
    PromoteDirty,
    ReadBoot,
    ReadReady,
}

fn apply_hydrate(event: Event<'_>) -> Option<u64> {
    PREFS.with_borrow_mut(|state| {
        state.step(event);
        state.generation()
    })
}

fn mutate_with(event: Event<'_>, on_op: &mut dyn FnMut(StoreOp<'_>)) -> bool {
    on_op(StoreOp::Poll);
    let Some(value) = PREFS.with_borrow_mut(|state| state.step(event)) else {
        return false;
    };
    on_op(StoreOp::Write { namespace: NAMESPACE, key: KEY, value: &value });
    on_op(StoreOp::Poll);
    on_op(StoreOp::TouchPeers);
    true
}

fn dispatch_host(host: &mut dyn SessionMenuHost, op: StoreOp<'_>) {
    match op {
        StoreOp::Poll => {
            poll(host);
        }
        StoreOp::Write { namespace, key, value } => host.storage_write_json(namespace, key, value),
        StoreOp::TouchPeers => host.touch_peers(),
        StoreOp::SendMute { server, id, on } => {
            let mut refused = false;
            host.with_server(server, &mut |host| {
                let write = Write::Mute { session: id.to_owned(), on };
                if marks_shared(server) {
                    refused = !host.write_server(write);
                } else {
                    host.write_server_quiet(write);
                }
            });
            if refused {
                mute_failed(host, server, id, on);
            }
        }
    }
}

/// Writes `generation` as the observed preferences hydration generation on `menus`.
pub fn set_generation(menus: &mut Menus, generation: u64) {
    menus.preferences_generation = generation;
}

/// Host-free preferences hydration that loads from the boot packet immediately and reconciles
/// once full storage is ready; advances `*generation` and returns `true` when it changes.
pub fn poll_with(
    generation: &mut u64,
    storage_ready: bool,
    boot_readable: bool,
    read_json: &mut dyn FnMut(&str, &str) -> Option<Value>,
) -> bool {
    let action = PREFS.with_borrow(|state| match state {
        State::BootedDirty { .. } if storage_ready => Hydrate::PromoteDirty,
        State::Waiting | State::Booted { .. } if storage_ready => Hydrate::ReadReady,
        State::Waiting if boot_readable => Hydrate::ReadBoot,
        _ => Hydrate::None(state.generation()),
    });
    // Drop the `PREFS` borrow before invoking `read_json` so re-entrant readers (such as `muted`,
    // `hidden`, or `current_generation`) never hit a `RefCell` borrow panic; `State::step`
    // preserves any re-entrant transition to `BootedDirty` or `Ready`.
    let next = match action {
        Hydrate::None(next) => next,
        Hydrate::PromoteDirty => apply_hydrate(Event::HydrateReady(Prefs::default())),
        Hydrate::ReadBoot => {
            apply_hydrate(Event::HydrateBoot(parse_prefs(read_json(NAMESPACE, KEY))))
        }
        Hydrate::ReadReady => {
            apply_hydrate(Event::HydrateReady(parse_prefs(read_json(NAMESPACE, KEY))))
        }
    };
    let Some(next) = next else {
        return false;
    };
    if *generation == next {
        return false;
    }
    *generation = next;
    true
}

/// Hydrates per-session preferences from the boot packet immediately and reconciles once full
/// storage is ready; `true` when this window has a change to draw.
pub fn poll(host: &mut dyn SessionMenuHost) -> bool {
    if let Some(generation) = ready_generation() {
        if host.menus().preferences_generation == generation {
            return false;
        }
        set_generation(host.menus_mut(), generation);
        return true;
    }
    let storage_ready = host.storage_ready();
    let boot_readable = storage_ready || host.storage_boot_readable();
    let mut generation = host.menus().preferences_generation;
    let changed = poll_with(
        &mut generation,
        storage_ready,
        boot_readable,
        &mut |namespace: &str, key: &str| host.storage_read_json(namespace, key),
    );
    if !changed {
        return false;
    }
    set_generation(host.menus_mut(), generation);
    true
}

pub fn hidden(server: &ServerKey, id: &str) -> bool {
    PREFS.with_borrow(|state| state.has(Kind::Hidden, server.as_str(), id))
}

pub fn muted(server: &ServerKey, id: &str) -> bool {
    PREFS.with_borrow(|state| {
        state.has(Kind::Muted, server.as_str(), id)
            || state.time_mark(server.as_str(), id, |p| &p.muted_until).is_some_and(|until| until > wall_ms())
    })
}

/// The sessions on `server` muted until someone unmutes them.
pub fn muted_ids(server: &ServerKey) -> Vec<String> {
    PREFS.with_borrow(|state| match state {
        State::Waiting => Vec::new(),
        State::Booted { prefs, .. } | State::BootedDirty { prefs, .. } | State::Ready { prefs, .. } => prefs
            .muted
            .iter()
            .filter_map(|k| k.strip_prefix(server.as_str())?.strip_prefix(SEP))
            .map(str::to_owned)
            .collect(),
    })
}

/// Whether `server` has the mutes and unread marks this app kept before it could.
pub fn marks_shared(server: &ServerKey) -> bool {
    PREFS.with_borrow(|state| match state {
        State::Waiting => false,
        State::Booted { prefs, .. } | State::BootedDirty { prefs, .. } | State::Ready { prefs, .. } => {
            prefs.shared.iter().any(|x| x == server.as_str())
        }
    })
}

/// Notes that `server` has them now, without a [`SessionMenuHost`].
pub fn set_marks_shared_with(server: &ServerKey, on_op: &mut dyn FnMut(StoreOp<'_>)) {
    mutate_with(Event::Shared(server.as_str()), on_op);
}

/// Notes that `server` has them now.
pub fn set_marks_shared(host: &mut dyn SessionMenuHost, server: &ServerKey) {
    set_marks_shared_with(server, &mut |op| dispatch_host(host, op));
}

/// Keeps what `server` said of session `id`'s mute without a [`SessionMenuHost`], invoking `on_op`
/// only outside the `PREFS` `RefCell` borrow; `true` when it changed.
pub fn mute_landed_with(
    server: &ServerKey,
    id: &str,
    mute: SessionMute,
    until: Option<i64>,
    on_op: &mut dyn FnMut(StoreOp<'_>),
) -> bool {
    let k = session_key(server.as_str(), id);
    let event = match (mute, until) {
        (SessionMute::Unknown, _) => return false,
        (SessionMute::Off, _) => Event::Set(Kind::Muted, &k, false),
        (SessionMute::On, None) => Event::Set(Kind::Muted, &k, true),
        (SessionMute::On, Some(until)) => Event::MuteUntil(&k, until),
    };
    mutate_with(event, on_op)
}

/// Keeps what `server` said of session `id`'s mute; `true` when it changed.
pub fn mute_landed(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str, mute: SessionMute, until: Option<i64>) -> bool {
    mute_landed_with(server, id, mute, until, &mut |op| dispatch_host(host, op))
}

/// The server didn't take `id`'s mute (`on`) or unmute: it shows as it was. One from before mutes
/// has nothing to say of them, and this app's own stays.
pub fn mute_failed(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str, on: bool) {
    if !marks_shared(server) {
        return;
    }
    mute_landed(host, server, id, if on { SessionMute::Off } else { SessionMute::On }, None);
}

/// Notifications skip a session muted itself or through its root (`host-apis.tsx`'s notify,
/// `notification.tsx`'s requests).
pub fn silenced(host: &dyn SessionMenuHost, server: &ServerKey, id: &str) -> bool {
    muted(server, id) || muted(server, host.root_of(id))
}

/// Sets or clears a preference mark for `(server, id)`, a mute on the server too, without a
/// [`SessionMenuHost`], invoking `on_op` only outside the `PREFS` `RefCell` borrow.
pub fn update_with(
    kind: Kind,
    server: &ServerKey,
    id: &str,
    on: bool,
    on_op: &mut dyn FnMut(StoreOp<'_>),
) {
    let k = session_key(server.as_str(), id);
    if mutate_with(Event::Set(kind, &k, on), on_op) && kind == Kind::Muted {
        on_op(StoreOp::SendMute { server, id, on });
    }
}

pub fn update(host: &mut dyn SessionMenuHost, kind: Kind, server: &ServerKey, id: &str, on: bool) {
    update_with(kind, server, id, on, &mut |op| dispatch_host(host, op));
}

/// Approximate heap bytes retained by the UI-thread per-session preferences cache.
pub fn estimated_bytes() -> usize {
    PREFS.with(|cell| {
        let Ok(state) = cell.try_borrow() else {
            return 0;
        };
        let prefs = match &*state {
            State::Waiting => return 0,
            State::Booted { prefs, .. }
            | State::BootedDirty { prefs, .. }
            | State::Ready { prefs, .. } => prefs,
        };
        let mut total = prefs
            .hidden
            .capacity()
            .saturating_mul(size_of::<String>())
            .saturating_add(prefs.muted.capacity().saturating_mul(size_of::<String>()))
            .saturating_add(
                prefs
                    .hidden_until_reply
                    .len()
                    .saturating_mul(size_of::<(String, i64)>().saturating_mul(2)),
            );
        for k in &prefs.hidden {
            total = total.saturating_add(k.capacity());
        }
        for k in &prefs.muted {
            total = total.saturating_add(k.capacity());
        }
        for k in prefs.hidden_until_reply.keys().chain(prefs.muted_until.keys()) {
            total = total.saturating_add(k.capacity());
        }
        total
    })
}

/// Monotonic preference generation for in-process view caches.
pub fn current_generation() -> u64 {
    PREFS.with_borrow(|state| state.generation().unwrap_or(0))
}

/// Fast O(1) check whether any session currently carries any hide mark (forever, timed, or until reply).
pub fn has_hidden() -> bool {
    PREFS.with_borrow(|state| match state {
        State::Waiting => false,
        State::Booted { prefs, .. } | State::BootedDirty { prefs, .. } | State::Ready { prefs, .. } => {
            !prefs.hidden.is_empty() || !prefs.hidden_until.is_empty() || !prefs.hidden_until_reply.is_empty()
        }
    })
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

/// Activity timestamp (last idle, ms) at which `(server, id)` was hidden until reply, if any (`opencode#67795`).
pub fn hidden_at(server: &ServerKey, id: &str) -> Option<i64> {
    PREFS.with_borrow(|state| state.hidden_at(server.as_str(), id))
}

/// Hides `(server, id)` until its next reply after `active_ms` without a [`SessionMenuHost`],
/// invoking `on_op` only outside the `PREFS` `RefCell` borrow.
pub fn hide_until_reply_with(
    server: &ServerKey,
    id: &str,
    active_ms: i64,
    on_op: &mut dyn FnMut(StoreOp<'_>),
) {
    let k = session_key(server.as_str(), id);
    mutate_with(Event::HideUntilReply(&k, active_ms), on_op);
}

/// Hides `(server, id)` until its next reply after `active_ms` (`hideUntilReply`, `opencode#67795`).
pub fn hide_until_reply(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str, active_ms: i64) {
    hide_until_reply_with(server, id, active_ms, &mut |op| dispatch_host(host, op));
}

/// The time (ms) `(server, id)` is hidden until, if it was hidden for a while.
pub fn hidden_until(server: &ServerKey, id: &str) -> Option<i64> {
    PREFS.with_borrow(|state| state.time_mark(server.as_str(), id, |p| &p.hidden_until))
}

/// Hides `(server, id)` until `until_ms` without a [`SessionMenuHost`], invoking `on_op` only
/// outside the `PREFS` `RefCell` borrow.
pub fn hide_until_with(
    server: &ServerKey,
    id: &str,
    until_ms: i64,
    on_op: &mut dyn FnMut(StoreOp<'_>),
) {
    let k = session_key(server.as_str(), id);
    mutate_with(Event::HideUntil(&k, until_ms), on_op);
}

/// Hides `(server, id)` until `until_ms`.
pub fn hide_until(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str, until_ms: i64) {
    hide_until_with(server, id, until_ms, &mut |op| dispatch_host(host, op));
}

/// Clears any Hide-until-reply or timed hide mark on `(server, id)` without a [`SessionMenuHost`],
/// invoking `on_op` only outside the `PREFS` `RefCell` borrow.
pub fn show_again_with(server: &ServerKey, id: &str, on_op: &mut dyn FnMut(StoreOp<'_>)) {
    let k = session_key(server.as_str(), id);
    mutate_with(Event::ShowAgain(&k), on_op);
}

/// Clears any Hide-until-reply or timed hide mark on `(server, id)` (`showAgain`, `opencode#67795`).
pub fn show_again(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    show_again_with(server, id, &mut |op| dispatch_host(host, op));
}

/// Whether a timed hide has run out by `now_ms`, its session not yet shown again.
pub fn timed_hide_due(now_ms: i64) -> bool {
    PREFS.with_borrow(|state| match state {
        State::Waiting => false,
        State::Booted { prefs, .. } | State::BootedDirty { prefs, .. } | State::Ready { prefs, .. } => {
            prefs.hidden_until.values().any(|&until| until <= now_ms)
        }
    })
}

/// Clears every timed hide that has run out by `now_ms` without a [`SessionMenuHost`], invoking
/// `on_op` only outside the `PREFS` `RefCell` borrow; returns `true` when any expired.
pub fn show_expired_with(now_ms: i64, on_op: &mut dyn FnMut(StoreOp<'_>)) -> bool {
    mutate_with(Event::ShowExpired(now_ms), on_op)
}

/// Clears every timed hide that has run out by `now_ms`, so its session shows again; `true` when
/// one had.
pub fn show_expired(host: &mut dyn SessionMenuHost, now_ms: i64) -> bool {
    show_expired_with(now_ms, &mut |op| dispatch_host(host, op))
}

/// How each hidden session on `server` is hidden, by ID.
pub fn hides(server: &ServerKey) -> BTreeMap<String, Hide> {
    PREFS.with_borrow(|state| match state {
        State::Waiting => BTreeMap::new(),
        State::Booted { prefs, .. } | State::BootedDirty { prefs, .. } | State::Ready { prefs, .. } => prefs.hides(server.as_str()),
    })
}

/// Hides exactly `hides` on `server`, as its shared sidebar says, without a [`SessionMenuHost`];
/// `true` when that changed something.
pub fn hides_landed_with(server: &ServerKey, hides: &BTreeMap<String, Hide>, on_op: &mut dyn FnMut(StoreOp<'_>)) -> bool {
    mutate_with(Event::Hides(server.as_str(), hides), on_op)
}

/// Hides exactly `hides` on `server`, as its shared sidebar says; `true` when that changed
/// something.
pub fn hides_landed(host: &mut dyn SessionMenuHost, server: &ServerKey, hides: &BTreeMap<String, Hide>) -> bool {
    hides_landed_with(server, hides, &mut |op| dispatch_host(host, op))
}

/// Clears a deleted session's preferences without a [`SessionMenuHost`], invoking `on_op` only
/// outside the `PREFS` `RefCell` borrow.
pub fn forget_with(server: &ServerKey, id: &str, on_op: &mut dyn FnMut(StoreOp<'_>)) {
    update_with(Kind::Hidden, server, id, false, on_op);
    mute_landed_with(server, id, SessionMute::Off, None, on_op);
    show_again_with(server, id, on_op);
}

/// A deleted session's preferences go (`forget`).
pub fn forget(host: &mut dyn SessionMenuHost, server: &ServerKey, id: &str) {
    forget_with(server, id, &mut |op| dispatch_host(host, op));
}
