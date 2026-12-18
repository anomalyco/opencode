//! Server UI feature flags (`GET /api/experimental/flag?location[directory]=...`,
//! `packages/client/src/solid/data.ts:147-173,237-265`, `packages/client/test/solid-flag.test.ts`).
//!
//! Explicit per-`(server, canonical_dir)` state machine:
//! `Pending -> Loaded(map) | Retry { due, attempt, previous }`, plus `Dormant(map)` after
//! `location.shutdown` (kept until `config.updated` or opening the location again from
//! elsewhere; never woken by reconnect or by staying on it). Directory keys normalize Windows
//! separators/drive-letter case and alias requested paths (and the server's default location) to
//! the server-returned canonical `location.directory`. Each fetch carries a request id; a reply
//! whose id no longer matches a pending entry is stale and ignored.

use std::borrow::{Borrow, Cow};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use opencode_kit::client::{FlagsOutcome, Request};
use opencode_kit::servers::ServerKey;

use crate::{App, Route, Source};

/// Per-window resolved server UI feature flags, stored in `opencode_kernel::StateSlots`.
pub(crate) static FLAGS: opencode_kernel::Slot<LocationFlags> = opencode_kernel::Slot::new();

/// Backoff bounds, in seconds of the app clock.
const BASE_RETRY: f64 = 2.0;
const MAX_RETRY: f64 = 30.0;

type Flags = BTreeMap<String, bool>;

#[derive(Clone, Debug, PartialEq)]
enum FlagEntry {
    /// Request `req` is in flight. `shut` lists canonical directories shut down meanwhile, so
    /// a reply that resolves to one of them (an alias not learned yet) lands dormant.
    Pending { req: u64, attempt: u8, previous: Option<Flags>, shut: Vec<String> },
    Loaded(Flags),
    /// Invalidated by `location.shutdown`; keeps last values (if any) without refetching on reconnect.
    Dormant(Option<Flags>),
    /// Server answered 404 `LocationNotFoundError`; parked until reopened or `ServerReconnected`.
    Missing(Option<Flags>),
    /// Transient transport/5xx/malformed error; retried at app clock time `due`.
    Retry { due: f64, attempt: u8, previous: Option<Flags> },
}

impl FlagEntry {
    fn map(&self) -> Option<&Flags> {
        match self {
            FlagEntry::Loaded(m) => Some(m),
            FlagEntry::Dormant(m) | FlagEntry::Missing(m) => m.as_ref(),
            FlagEntry::Pending { previous, .. } | FlagEntry::Retry { previous, .. } => previous.as_ref(),
        }
    }

    fn take_previous(self) -> Option<Flags> {
        match self {
            FlagEntry::Loaded(m) => Some(m),
            FlagEntry::Pending { previous, .. } | FlagEntry::Retry { previous, .. } | FlagEntry::Dormant(previous) | FlagEntry::Missing(previous) => previous,
        }
    }
}

/// `directory` is `None` only for the server's default location before its canonical dir is known.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key { server: ServerKey, directory: Option<String> }

/// Borrowed lookup traits for `entries` and `aliases` (avoiding clones on read-only queries).
trait KeyRef { fn parts(&self) -> (&str, Option<&str>); }
impl KeyRef for Key { fn parts(&self) -> (&str, Option<&str>) { (self.server.as_str(), self.directory.as_deref()) } }
impl KeyRef for (&str, Option<&str>) { fn parts(&self) -> (&str, Option<&str>) { *self } }
impl Hash for Key { fn hash<H: Hasher>(&self, s: &mut H) { self.parts().hash(s); } }
impl<'a> Borrow<dyn KeyRef + 'a> for Key { fn borrow(&self) -> &(dyn KeyRef + 'a) { self } }
impl PartialEq for dyn KeyRef + '_ { fn eq(&self, o: &Self) -> bool { self.parts() == o.parts() } }
impl Eq for dyn KeyRef + '_ {}
impl Hash for dyn KeyRef + '_ { fn hash<H: Hasher>(&self, s: &mut H) { self.parts().hash(s); } }
trait PairRef { fn parts(&self) -> (&str, &str); }
impl PairRef for (ServerKey, String) { fn parts(&self) -> (&str, &str) { (self.0.as_str(), self.1.as_str()) } }
impl PairRef for (&str, &str) { fn parts(&self) -> (&str, &str) { *self } }
impl<'a> Borrow<dyn PairRef + 'a> for (ServerKey, String) { fn borrow(&self) -> &(dyn PairRef + 'a) { self } }
impl PartialEq for dyn PairRef + '_ { fn eq(&self, o: &Self) -> bool { self.parts() == o.parts() } }
impl Eq for dyn PairRef + '_ {}
impl Hash for dyn PairRef + '_ { fn hash<H: Hasher>(&self, s: &mut H) { self.parts().hash(s); } }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FlagsPollStamp {
    source: (u64, u64),
    checkout: (u64, u64),
    route: (u64, u64),
    tabs: (u64, u64),
    sessions_lineage: (u64, u64),
    default_dir: (u64, u64),
    flags_slot: (u64, u64),
    settings_open: bool,
}

#[derive(Clone, Copy, Debug)]
struct FlagsPollCache {
    stamp: FlagsPollStamp,
    retry_due: Option<f64>,
}

#[derive(Default)]
pub(crate) struct LocationFlags {
    entries: HashMap<Key, FlagEntry>,
    /// Maps normalized requested directory -> normalized canonical `location.directory`.
    aliases: HashMap<(ServerKey, String), String>,
    /// Each server's default location (a fetch without a directory), once it answered.
    defaults: HashMap<ServerKey, String>,
    /// Preserves raw directory string to send back to the server on refresh.
    raw_dirs: HashMap<Key, String>,
    /// The location each server's window shows, so reopening a dormant one wakes it. Absent while
    /// the window shows no location (Home, Automations).
    shown: HashMap<ServerKey, Key>,
    /// The id the next fetch carries.
    next_req: u64,
    /// Untracked O(1) short-circuit cache for [`poll`].
    poll_stamp: std::cell::Cell<Option<FlagsPollCache>>,
}

impl LocationFlags {
    fn alias(&self, server: &ServerKey, norm: &str) -> Option<&str> {
        if self.aliases.is_empty() { return None; }
        let key = (server.as_str(), norm);
        self.aliases.get(&key as &dyn PairRef).map(String::as_str)
    }
    fn resolve_dir<'a>(&'a self, server: &ServerKey, dir: Option<&'a str>) -> Option<Cow<'a, str>> {
        match dir.and_then(normalize_dir) {
            Some(norm) => { let canon = self.alias(server, &norm); Some(canon.map_or(norm, Cow::Borrowed)) }
            None => self.defaults.get(server).map(|d| Cow::Borrowed(d.as_str())),
        }
    }
    fn resolve_key(&self, server: &ServerKey, dir: Option<&str>) -> Key {
        Key { server: server.clone(), directory: self.resolve_dir(server, dir).map(Cow::into_owned) }
    }
    fn entry(&self, server: &ServerKey, dir: Option<&str>) -> Option<&FlagEntry> {
        if self.entries.is_empty() { return None; }
        let directory = self.resolve_dir(server, dir);
        let key = (server.as_str(), directory.as_deref());
        self.entries.get(&key as &dyn KeyRef)
    }

    fn fetch(&mut self, key: Key, dir: Option<String>, attempt: u8, previous: Option<Flags>, shut: Vec<String>) -> Effect {
        let req = self.next_req;
        self.next_req += 1;
        self.entries.insert(key, FlagEntry::Pending { req, attempt, previous, shut });
        Effect::Fetch { req, dir }
    }

    fn refresh(&mut self, key: Key) -> Effect {
        let (previous, shut) = match self.entries.remove(&key) {
            Some(FlagEntry::Pending { previous, shut, .. }) => (previous, shut),
            other => (other.and_then(FlagEntry::take_previous), Vec::new()),
        };
        let dir = self.raw_dirs.get(&key).cloned().or_else(|| key.directory.clone());
        self.fetch(key, dir, 0, previous, shut)
    }

    fn keys(&self, server: &ServerKey, pick: impl Fn(&FlagEntry) -> bool) -> Vec<Key> {
        self.entries.iter().filter(|(k, v)| k.server == *server && pick(v)).map(|(k, _)| k.clone()).collect()
    }

    fn any(&self, server: &ServerKey, pick: impl Fn(&FlagEntry) -> bool) -> bool {
        self.entries.iter().any(|(k, v)| k.server == *server && pick(v))
    }

    fn retry_due(&self, server: &ServerKey, raw_dir: Option<&str>) -> Option<f64> {
        match self.entry(server, raw_dir) { Some(FlagEntry::Retry { due, .. }) => Some(*due), _ => None }
    }

    /// What `Event::Ensure` would do, without changing anything.
    fn plan(&self, server: &ServerKey, raw_dir: Option<&str>, now: f64) -> (Key, bool, Plan) {
        let key = self.resolve_key(server, raw_dir);
        let reopened = self.shown.get(server) != Some(&key);
        let plan = match self.entries.get(&key) {
            None => Plan::Fetch(0),
            Some(FlagEntry::Retry { due, attempt, .. }) if now >= *due => Plan::Fetch(*attempt),
            Some(FlagEntry::Retry { due, .. }) if reopened => Plan::Wake(*due),
            Some(FlagEntry::Dormant(_) | FlagEntry::Missing(_)) if reopened => Plan::Fetch(0),
            Some(_) => Plan::Nothing,
        };
        (key, reopened, plan)
    }

    /// What `Event::EnsureDefault` would do for `server`'s default location, without touching `shown`.
    fn plan_default(&self, server: &ServerKey, now: f64) -> (Key, Plan) {
        let key = self.resolve_key(server, None);
        let plan = match self.entries.get(&key) {
            None => Plan::Fetch(0),
            Some(FlagEntry::Retry { due, attempt, .. }) if now >= *due => Plan::Fetch(*attempt),
            Some(FlagEntry::Dormant(_)) => Plan::Fetch(0),
            Some(_) => Plan::Nothing,
        };
        (key, plan)
    }

    /// Whether `event` would change anything, so callers only take the tracked slot then.
    fn touches(&self, event: &Event, now: f64) -> bool {
        let pending = |e: &FlagEntry| matches!(e, FlagEntry::Pending { .. });
        let active = |e: &FlagEntry| !matches!(e, FlagEntry::Dormant(_) | FlagEntry::Missing(_));
        match event {
            Event::Ensure { server, raw_dir, .. } => {
                let (_, reopened, plan) = self.plan(server, raw_dir.as_deref(), now);
                reopened || plan != Plan::Nothing
            }
            Event::EnsureDefault(server) => self.plan_default(server, now).1 != Plan::Nothing,
            Event::Hidden(server) => self.shown.contains_key(server),
            Event::Answered { .. } => true,
            Event::ConfigUpdated { server, raw_dir: Some(raw) } => self.entry(server, Some(raw)).is_some() || self.any(server, pending),
            Event::ConfigUpdated { server, raw_dir: None } | Event::ConnectionReplaced(server) => self.any(server, active),
            Event::ServerReconnected(server) => self.shown.contains_key(server) || self.any(server, active),
            Event::LocationShutdown { server, raw_dir } => self.entry(server, Some(raw_dir)).is_some() || self.any(server, pending),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Plan {
    Nothing,
    Fetch(u8),
    Wake(f64),
}

enum Event {
    Ensure { server: ServerKey, raw_dir: Option<String> },
    /// Ensures `server`'s default-location flags are loaded without changing `shown`.
    EnsureDefault(ServerKey),
    /// The window shows no location on `server` (Home, Automations, a tab not known yet).
    Hidden(ServerKey),
    Answered { server: ServerKey, req: u64, raw_dir: Option<String>, outcome: FlagsOutcome },
    ConfigUpdated { server: ServerKey, raw_dir: Option<String> },
    LocationShutdown { server: ServerKey, raw_dir: String },
    ServerReconnected(ServerKey),
    /// The server's connection was replaced: replies to its in-flight fetches went to the old inbox.
    ConnectionReplaced(ServerKey),
}

#[derive(Debug, PartialEq)]
enum Effect {
    Fetch { req: u64, dir: Option<String> },
    WakeAt(f64),
}

fn retry_delay(attempt: u8) -> f64 {
    let shift = i32::from(attempt.saturating_sub(1).min(4));
    (BASE_RETRY * 2f64.powi(shift)).min(MAX_RETRY)
}

fn step(state: &mut LocationFlags, event: Event, now: f64) -> Vec<Effect> {
    match event {
        Event::Ensure { server, raw_dir } => {
            let (key, _, plan) = state.plan(&server, raw_dir.as_deref(), now);
            state.shown.insert(server, key.clone());
            match plan {
                Plan::Nothing => Vec::new(),
                Plan::Wake(due) => vec![Effect::WakeAt(due)],
                Plan::Fetch(attempt) => {
                    let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
                    if let Some(raw) = &raw_dir {
                        state.raw_dirs.entry(key.clone()).or_insert_with(|| raw.clone());
                    }
                    let dir = raw_dir.or_else(|| state.raw_dirs.get(&key).cloned());
                    vec![state.fetch(key, dir, attempt, previous, Vec::new())]
                }
            }
        }
        Event::EnsureDefault(server) => {
            let (key, plan) = state.plan_default(&server, now);
            match plan {
                Plan::Nothing => Vec::new(),
                Plan::Wake(due) => vec![Effect::WakeAt(due)],
                Plan::Fetch(attempt) => {
                    let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
                    vec![state.fetch(key, None, attempt, previous, Vec::new())]
                }
            }
        }
        Event::Hidden(server) => {
            state.shown.remove(&server);
            Vec::new()
        }
        Event::Answered { server, req, raw_dir, outcome } => {
            let Some(req_key) = state
                .entries
                .iter()
                .find(|(k, v)| k.server == server && matches!(v, FlagEntry::Pending { req: r, .. } if *r == req))
                .map(|(k, _)| k.clone())
            else {
                // Superseded by a newer fetch, or shut down while in flight (dormant until reopened).
                return Vec::new();
            };
            let Some(FlagEntry::Pending { attempt, previous, shut, .. }) = state.entries.remove(&req_key) else {
                return Vec::new();
            };
            match outcome {
                FlagsOutcome::Loaded { canonical, flags } => {
                    let canon_norm = canonical.as_deref().and_then(normalize_dir).map(Cow::into_owned);
                    let store_key = match &canon_norm {
                        Some(c) => Key { server: server.clone(), directory: Some(c.clone()) },
                        None => req_key.clone(),
                    };
                    if store_key != req_key {
                        if let Some(c) = &canon_norm {
                            match &req_key.directory {
                                Some(r) => state.aliases.insert((server.clone(), r.clone()), c.clone()),
                                None => state.defaults.insert(server.clone(), c.clone()),
                            };
                        }
                        state.raw_dirs.remove(&req_key);
                        if state.shown.get(&server) == Some(&req_key) {
                            state.shown.insert(server.clone(), store_key.clone());
                        }
                    }
                    if let Some(raw) = canonical.or(raw_dir) {
                        state.raw_dirs.insert(store_key.clone(), raw);
                    }
                    let shut_down = canon_norm.as_ref().is_some_and(|c| shut.contains(c));
                    let entry = match state.entries.remove(&store_key) {
                        Some(FlagEntry::Dormant(kept)) => FlagEntry::Dormant(kept.or(previous)),
                        other if shut_down => FlagEntry::Dormant(other.and_then(FlagEntry::take_previous).or(previous)),
                        _ => FlagEntry::Loaded(flags),
                    };
                    state.entries.insert(store_key, entry);
                    Vec::new()
                }
                FlagsOutcome::Unsupported => { state.entries.insert(req_key, FlagEntry::Loaded(BTreeMap::new())); Vec::new() }
                FlagsOutcome::LocationNotFound => { state.entries.insert(req_key, FlagEntry::Missing(previous)); Vec::new() }
                FlagsOutcome::Failed => {
                    let attempt = attempt.saturating_add(1);
                    let due = now + retry_delay(attempt);
                    state.entries.insert(req_key, FlagEntry::Retry { due, attempt, previous });
                    vec![Effect::WakeAt(due)]
                }
            }
        }
        Event::ConfigUpdated { server, raw_dir: Some(raw) } => {
            // Only locations this window tracks (a dormant one is tracked, so it wakes), plus fetches
            // in flight, which may be aliases of it and may have read the old config.
            let key = state.resolve_key(&server, Some(&raw));
            let mut keys = state.keys(&server, |e| matches!(e, FlagEntry::Pending { .. }));
            if state.entries.contains_key(&key) && !keys.contains(&key) {
                state.raw_dirs.entry(key.clone()).or_insert(raw);
                keys.push(key);
            }
            keys.into_iter().map(|key| state.refresh(key)).collect()
        }
        Event::ConfigUpdated { server, raw_dir: None } => {
            // Refetch active entries, keeping their last values meanwhile; Dormant entries stay
            // untouched so an evicted location is not booted again (`solid-flag.test.ts:95-113`).
            let keys = state.keys(&server, |e| !matches!(e, FlagEntry::Dormant(_) | FlagEntry::Missing(_)));
            keys.into_iter().map(|key| state.refresh(key)).collect()
        }
        Event::ServerReconnected(server) => {
            // After a server restart/reconnect, refresh the currently shown location (even if
            // previously parked `Dormant`) and park off-screen locations into `Dormant` so
            // background tab directories do not boot cold server Locations.
            let shown = state.shown.get(&server).cloned();
            let mut effects = Vec::new();
            for key in state.keys(&server, |e| !matches!(e, FlagEntry::Dormant(_) | FlagEntry::Missing(_))) {
                if shown.as_ref() != Some(&key)
                    && let Some(entry) = state.entries.remove(&key)
                {
                    state.entries.insert(key, FlagEntry::Dormant(entry.take_previous()));
                }
            }
            if let Some(key) = shown {
                if let Some(FlagEntry::Pending { shut, .. }) = state.entries.get_mut(&key) {
                    shut.clear();
                }
                effects.push(state.refresh(key));
            }
            effects
        }
        Event::LocationShutdown { server, raw_dir } => {
            let key = state.resolve_key(&server, Some(&raw_dir));
            if let Some(entry) = state.entries.remove(&key) {
                state.entries.insert(key, FlagEntry::Dormant(entry.take_previous()));
            } else if let Some(dir) = key.directory {
                for entry in state.entries.iter_mut().filter(|(k, _)| k.server == server).map(|(_, v)| v) {
                    if let FlagEntry::Pending { shut, .. } = entry
                        && !shut.contains(&dir)
                    {
                        shut.push(dir.clone());
                    }
                }
            }
            Vec::new()
        }
        Event::ConnectionReplaced(server) => {
            for key in state.keys(&server, |e| !matches!(e, FlagEntry::Dormant(_) | FlagEntry::Missing(_))) {
                let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
                state.entries.insert(key, FlagEntry::Retry { due: now, attempt: 0, previous });
            }
            Vec::new()
        }
    }
}

fn trim_slashes(t: &str) -> &str {
    let s = t.trim_end_matches('/');
    if s.is_empty() { "/" } else if s.len() == 2 && t.len() > 2 && s.as_bytes()[1] == b':' { &t[..3] } else { s }
}
/// Normalizes a location directory path for cross-platform key equality (Windows drive letter
/// casing, `\\` vs `/`, and trailing slash removal except for filesystem roots).
fn normalize_dir(dir: &str) -> Option<Cow<'_, str>> {
    let trimmed = dir.trim();
    let b = trimmed.as_bytes();
    if b.is_empty() { return None; }
    let upper = b.len() >= 2 && b[0].is_ascii_uppercase() && b[1] == b':';
    let slash = trimmed.contains('\\');
    if !upper && !slash { return Some(Cow::Borrowed(trim_slashes(trimmed))); }
    let mut s = if slash { trimmed.replace('\\', "/") } else { trimmed.to_owned() };
    if upper { s[..1].make_ascii_lowercase(); }
    let keep = trim_slashes(&s).len();
    s.truncate(keep);
    Some(Cow::Owned(s))
}

/// Steps the store for `event`, taking the tracked slot only when something changes, and sends
/// the resulting fetches and wakes.
fn apply(s: &mut App, event: Event, tx: Option<&mut rune::Tx>) {
    let now = *s.clock;
    if !s.kernel.slots.untracked(&FLAGS).touches(&event, now) {
        return;
    }
    let effects = step(s.kernel.slots.get_mut(&FLAGS), event, now);
    let requests = match &*s.source {
        Source::Live { requests: Some(r), .. } => Some(r.clone()),
        _ => None,
    };
    let mut tx = tx;
    for effect in effects {
        match effect {
            Effect::Fetch { req, dir } => {
                if let Some(r) = &requests {
                    r.send(Request::Flags { directory: dir, req }).ok();
                }
            }
            Effect::WakeAt(due) => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_at(due);
                }
            }
        }
    }
}

/// Polls flag loading (and backoff retries) for the routed location on the active live server.
pub(crate) fn poll(s: &mut App, tx: &mut rune::Tx) -> bool {
    if !matches!(rune::Tracked::untracked(&s.source), Source::Live { requests: Some(_), .. }) {
        return false;
    }
    let settings_open = s.settings_open();
    let stamp = FlagsPollStamp {
        source: (rune::Tracked::id(&s.source), rune::Tracked::version(&s.source)),
        checkout: (rune::Tracked::id(s.checkout.tracked()), rune::Tracked::version(s.checkout.tracked())),
        route: (rune::Tracked::id(&s.route), rune::Tracked::version(&s.route)),
        tabs: (rune::Tracked::id(&s.tabs), rune::Tracked::version(&s.tabs)),
        sessions_lineage: crate::session_cost::sessions_lineage_version(s),
        default_dir: (rune::Tracked::id(&s.default_dir), rune::Tracked::version(&s.default_dir)),
        flags_slot: (s.kernel.slots.cell_id(&FLAGS), s.kernel.slots.version(&FLAGS)),
        settings_open,
    };
    let now = *s.clock;
    if let Some(cached) = s.kernel.slots.untracked(&FLAGS).poll_stamp.get()
        && cached.stamp == stamp
        && cached.retry_due.is_none_or(|due| now < due)
    {
        return false;
    }
    let finish = |s: &App, mut stamp: FlagsPollStamp, check_shown: bool| {
        let store = s.kernel.slots.untracked(&FLAGS);
        let srv = crate::servers::runtime::active(s);
        let default_due = store.retry_due(srv, None);
        let shown_due = check_shown
            .then(|| store.shown.get(srv))
            .flatten()
            .and_then(|k| match store.entries.get(k) {
                Some(FlagEntry::Retry { due, .. }) => Some(*due),
                _ => None,
            });
        let retry_due = match (default_due, shown_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        stamp.flags_slot = (s.kernel.slots.cell_id(&FLAGS), s.kernel.slots.version(&FLAGS));
        store.poll_stamp.set(Some(FlagsPollCache { stamp, retry_due }));
    };
    let server = crate::servers::runtime::active(s).clone();
    // New session needs the server default's no_project flag in every tab layout.
    apply(s, Event::EnsureDefault(server.clone()), Some(tx));
    if settings_open {
        // Settings > Secrets is gated on the server's default-location `env_secrets` flag.
        apply(s, Event::Ensure { server, raw_dir: None }, Some(tx));
        finish(s, stamp, false);
        return false;
    }
    let raw_dir = match &*s.route {
        Route::Session { id, server: routed } => {
            if !crate::servers::runtime::same_peer_key(routed, &server) {
                finish(s, stamp, false);
                return false;
            }
            match s.session_untracked(id) {
                Some(info) => Some((!info.directory.is_empty()).then(|| info.directory.clone())),
                None => s.route_session_dir(&server, id).map(|d| Some(d.to_owned())),
            }
        }
        Route::Draft(id) => {
            let d = match s.tabs.iter().find(|t| t.is_draft() && t.id == *id) {
                Some(t) if !crate::servers::runtime::same_peer_key(&t.server, &server) => {
                    finish(s, stamp, false);
                    return false;
                }
                Some(t) => t.directory.as_str(),
                None => s.draft_dir(),
            };
            (!d.is_empty()).then(|| Some(d.to_owned()))
        }
        Route::Home | Route::Automations => None,
    };
    let event = match raw_dir {
        Some(raw_dir) => Event::Ensure { server, raw_dir },
        None => Event::Hidden(server),
    };
    apply(s, event, Some(tx));
    finish(s, stamp, true);
    false
}

/// Records reply `req` to a `Request::Flags` for the active server, arming the retry wake on failure.
pub(crate) fn answered(s: &mut App, req: u64, directory: Option<String>, outcome: FlagsOutcome, tx: &mut rune::Tx) {
    let server = crate::servers::runtime::active(s).clone();
    apply(s, Event::Answered { server, req, raw_dir: directory, outcome }, Some(tx));
}

/// Handles `config.updated` and `location.shutdown` SSE events (`packages/client/src/solid/data.ts:147-173`).
pub(crate) fn on_sse_event(s: &mut App, ty: &str, data: &serde_json::Value) -> bool {
    if !matches!(ty, "config.updated" | "location.shutdown") {
        return false;
    }
    let loc = data["eventLocation"]["directory"].as_str().filter(|d| !d.is_empty()).map(str::to_owned);
    let server = crate::servers::runtime::active(s).clone();
    let event = match (ty, loc) {
        ("config.updated", raw_dir) => Event::ConfigUpdated { server, raw_dir },
        (_, Some(raw_dir)) => Event::LocationShutdown { server, raw_dir },
        (_, None) => return false,
    };
    apply(s, event, None);
    false
}

/// Refetches the active server's flags after a reconnect, keeping last values meanwhile (skipping dormant ones).
pub(crate) fn reset_server(s: &mut App) {
    let server = crate::servers::runtime::active(s).clone();
    apply(s, Event::ServerReconnected(server), None);
}

/// `server`'s connection was replaced: its non-dormant entries retry at once, keeping their values.
pub(crate) fn connection_replaced(s: &mut App, server: &ServerKey) {
    apply(s, Event::ConnectionReplaced(server.clone()), None);
}

/// Sets a feature flag directly for stories and headless verification scenes.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_fixture(s: &mut App, directory: Option<String>, name: &str, enabled: bool) {
    let server = crate::servers::runtime::active(s).clone();
    let store = s.kernel.slots.get_mut(&FLAGS);
    let key = store.resolve_key(&server, directory.as_deref());
    match store.entries.get_mut(&key) {
        Some(FlagEntry::Loaded(map)) => {
            map.insert(name.to_owned(), enabled);
        }
        _ => {
            let mut map = BTreeMap::new();
            map.insert(name.to_owned(), enabled);
            store.entries.insert(key, FlagEntry::Loaded(map));
        }
    }
}

/// Reads boolean flag `name` for `session`'s directory on the active server (`false` if unset).
/// Before the session loads its tab's directory stands in; with neither known it reads `false`
/// rather than the default location's flags.
fn session_flag_map<'a>(s: &'a App, session: &str, tracked: bool) -> Option<&'a BTreeMap<String, bool>> {
    let store = if tracked { s.kernel.slots.get(&FLAGS) } else { s.kernel.slots.untracked(&FLAGS) };
    if store.entries.is_empty() { return None; }
    let server = crate::servers::runtime::active(s);
    let directory = match s.session_untracked(session) {
        Some(info) => (!info.directory.is_empty()).then_some(info.directory.as_str()),
        None => Some(s.route_session_dir(server, session)?),
    };
    store.entry(server, directory).and_then(FlagEntry::map)
}

pub(crate) fn flag(s: &App, session: &str, name: &str) -> bool {
    session_flag_map(s, session, true).and_then(|m| m.get(name).copied()).unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn mcp_apps(s: &App, session: &str) -> bool { flag(s, session, "mcp_apps") }

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn mcp_apps_disabled(s: &App, session: &str) -> bool {
    session_flag_map(s, session, false).is_some_and(|m| m.get("mcp_apps").copied() != Some(true))
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn set_cached_server_flag(s: &mut App, server: &ServerKey, name: &str, enabled: bool) {
    let store = s.kernel.slots.get_mut(&FLAGS);
    let key = store.resolve_key(server, None);
    if let Some(FlagEntry::Loaded(map)) = store.entries.get_mut(&key) { map.insert(name.to_owned(), enabled); }
}

/// The server's `full_codemode` flag (`packages/app/src/session/timeline/message-timeline.tsx:126`).
pub(crate) fn full_codemode(s: &App, session: &str) -> bool {
    flag(s, session, "full_codemode")
}

/// State of boolean flag `name` at `server`'s default location: `None` while loading,
/// `Some(enabled)` once loaded (matches `createEnvSecretsEnabled` / `flags.list() !== undefined`).
pub(crate) fn server_flag_state(s: &App, server: &ServerKey, name: &str) -> Option<bool> {
    Some(s.kernel.slots.get(&FLAGS).entry(server, None).and_then(FlagEntry::map)?.get(name).copied().unwrap_or(false))
}

/// Whether any listed server (or the active server) reports boolean flag `name` at its default
/// location (`createSidebarMultiSelectEnabled`, `sidebar-selection.tsx:167-175`).
pub(crate) fn any_server_flag(s: &App, name: &str) -> bool {
    let store = s.kernel.slots.get(&FLAGS);
    if store.entries.is_empty() { return false; }
    let check = |srv: &ServerKey| store.entry(srv, None).and_then(FlagEntry::map).and_then(|m| m.get(name).copied()).unwrap_or(false);
    check(crate::servers::runtime::active(s)) || crate::servers::registry::list(s).iter().any(|e| check(&e.key()))
}

impl LocationFlags {
    fn live_key_sets(
        &self,
        keep_servers: &[ServerKey],
        live_dirs: &[(ServerKey, String)],
    ) -> (HashSet<Key>, HashSet<(ServerKey, String)>) {
        let mut live_keys = HashSet::with_capacity(live_dirs.len() + self.defaults.len() + self.shown.len());
        let mut live_norms = HashSet::with_capacity(live_dirs.len());
        for (srv, raw) in live_dirs {
            if !keep_servers.contains(srv) {
                continue;
            }
            if let Some(norm) = normalize_dir(raw) {
                live_norms.insert((srv.clone(), norm.into_owned()));
            }
            live_keys.insert(self.resolve_key(srv, Some(raw)));
        }
        for (srv, canon) in &self.defaults {
            if keep_servers.contains(srv) {
                live_keys.insert(Key { server: srv.clone(), directory: Some(canon.clone()) });
            }
        }
        for (srv, key) in &self.shown {
            if keep_servers.contains(srv) {
                live_keys.insert(key.clone());
            }
        }
        (live_keys, live_norms)
    }

    fn has_prunable(&self, keep_servers: &[ServerKey], live_dirs: &[(ServerKey, String)]) -> bool {
        let slack = |len: usize, cap: usize| (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2);
        if slack(self.entries.len(), self.entries.capacity())
            || slack(self.aliases.len(), self.aliases.capacity())
            || slack(self.defaults.len(), self.defaults.capacity())
            || slack(self.raw_dirs.len(), self.raw_dirs.capacity())
            || slack(self.shown.len(), self.shown.capacity())
        {
            return true;
        }
        if self.shown.keys().any(|srv| !keep_servers.contains(srv))
            || self.defaults.keys().any(|srv| !keep_servers.contains(srv))
        {
            return true;
        }
        let (live_keys, live_norms) = self.live_key_sets(keep_servers, live_dirs);
        let kept_entry = |k: &Key, e: &FlagEntry| {
            keep_servers.contains(&k.server)
                && (k.directory.is_none() || live_keys.contains(k) || matches!(e, FlagEntry::Pending { .. }))
        };
        self.entries.iter().any(|(k, e)| !kept_entry(k, e))
            || self.raw_dirs.keys().any(|k| !self.entries.get(k).is_some_and(|e| kept_entry(k, e)))
            || self.aliases.iter().any(|((srv, req), canon)| {
                if !keep_servers.contains(srv) {
                    return true;
                }
                if live_norms.contains(&(srv.clone(), req.clone())) {
                    return false;
                }
                let target = Key { server: srv.clone(), directory: Some(canon.clone()) };
                !self.entries.get(&target).is_some_and(|e| kept_entry(&target, e))
            })
    }

    fn prune_dead(&mut self, keep_servers: &[ServerKey], live_dirs: &[(ServerKey, String)]) -> bool {
        let (live_keys, live_norms) = self.live_key_sets(keep_servers, live_dirs);
        let before = self.entries.len() + self.aliases.len() + self.defaults.len() + self.raw_dirs.len() + self.shown.len();
        self.shown.retain(|srv, _| keep_servers.contains(srv));
        self.defaults.retain(|srv, _| keep_servers.contains(srv));
        self.entries.retain(|k, e| {
            keep_servers.contains(&k.server)
                && (k.directory.is_none() || live_keys.contains(k) || matches!(e, FlagEntry::Pending { .. }))
        });
        self.raw_dirs.retain(|k, _| self.entries.contains_key(k));
        self.aliases.retain(|(srv, req), canon| {
            keep_servers.contains(srv)
                && (live_norms.contains(&(srv.clone(), req.clone()))
                    || self.entries.contains_key(&Key { server: srv.clone(), directory: Some(canon.clone()) }))
        });
        shrink_flag_map(&mut self.entries);
        shrink_flag_map(&mut self.aliases);
        shrink_flag_map(&mut self.defaults);
        shrink_flag_map(&mut self.raw_dirs);
        shrink_flag_map(&mut self.shown);
        let after = self.entries.len() + self.aliases.len() + self.defaults.len() + self.raw_dirs.len() + self.shown.len();
        if after != before {
            self.poll_stamp.set(None);
            true
        } else {
            false
        }
    }

    /// Approximate heap bytes retained by `LocationFlags` tables, directory keys, and flag maps.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self) -> usize {
        let btree_bytes = |map: &Flags| -> usize {
            let mut n = map.len().saturating_mul(size_of::<String>() + size_of::<bool>() + 16);
            for k in map.keys() {
                n = n.saturating_add(k.capacity());
            }
            n
        };
        let key_bytes = |k: &Key| k.directory.as_ref().map_or(0, String::capacity);
        let mut total = self.entries.capacity().saturating_mul(size_of::<Key>() + size_of::<FlagEntry>() + 1)
            .saturating_add(self.aliases.capacity().saturating_mul(size_of::<(ServerKey, String)>() + size_of::<String>() + 1))
            .saturating_add(self.defaults.capacity().saturating_mul(size_of::<ServerKey>() + size_of::<String>() + 1))
            .saturating_add(self.raw_dirs.capacity().saturating_mul(size_of::<Key>() + size_of::<String>() + 1))
            .saturating_add(self.shown.capacity().saturating_mul(size_of::<ServerKey>() + size_of::<Key>() + 1));
        for (k, entry) in &self.entries {
            total = total.saturating_add(key_bytes(k));
            match entry {
                FlagEntry::Loaded(m) => total = total.saturating_add(btree_bytes(m)),
                FlagEntry::Dormant(m) | FlagEntry::Missing(m) | FlagEntry::Retry { previous: m, .. } => {
                    if let Some(m) = m { total = total.saturating_add(btree_bytes(m)); }
                }
                FlagEntry::Pending { previous, shut, .. } => {
                    if let Some(m) = previous { total = total.saturating_add(btree_bytes(m)); }
                    total = total.saturating_add(shut.capacity().saturating_mul(size_of::<String>()));
                    for s in shut { total = total.saturating_add(s.capacity()); }
                }
            }
        }
        for ((_, req), canon) in &self.aliases {
            total = total.saturating_add(req.capacity()).saturating_add(canon.capacity());
        }
        for canon in self.defaults.values() {
            total = total.saturating_add(canon.capacity());
        }
        for (k, raw) in &self.raw_dirs {
            total = total.saturating_add(key_bytes(k)).saturating_add(raw.capacity());
        }
        for k in self.shown.values() {
            total = total.saturating_add(key_bytes(k));
        }
        total
    }
}

fn shrink_flag_map<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>) {
    if map.is_empty() {
        if map.capacity() > 0 { map.shrink_to_fit(); }
    } else if map.capacity() > map.len().max(16).saturating_mul(2) {
        let len = map.len();
        map.shrink_to(len);
    }
}

/// Prunes dead directories and removed servers from `FLAGS` on maintenance/rest sweeps without
/// bumping the tracked slot when clean.
pub(crate) fn prune_maintenance(s: &mut App, keep_servers: &[ServerKey], live_dirs: &[(ServerKey, String)]) {
    if s.kernel.slots.try_untracked(&FLAGS).is_some_and(|st| st.has_prunable(keep_servers, live_dirs)) {
        let _ = s.kernel.slots.get_mut(&FLAGS).prune_dead(keep_servers, live_dirs);
    }
}

/// The server's opt-in `env_secrets` flag at the active composer's workspace directory
/// (`packages/app/src/secrets/enabled.ts`).
pub(crate) fn env_secrets_for_composer(s: &App) -> bool {
    let store = s.kernel.slots.get(&FLAGS);
    if store.entries.is_empty() { return false; }
    let dir = s.composer_directory();
    let raw = (!dir.is_empty()).then_some(dir.as_str());
    store.entry(crate::servers::runtime::active(s), raw).and_then(FlagEntry::map).and_then(|m| m.get("env_secrets").copied()).unwrap_or(false)
}
