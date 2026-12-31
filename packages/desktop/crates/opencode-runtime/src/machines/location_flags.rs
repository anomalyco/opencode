//! Pure server UI feature-flag state machine (`GET /api/experimental/flag?location[directory]=...`,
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
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, Hash, Hasher};

use opencode_kit::client::FlagsOutcome;
use opencode_kit::servers::ServerKey;
use rustc_hash::FxHashMap;

/// Minimum slice and probe count before indexing `keep_servers` with SipHash.
const INDEX_THRESHOLD: usize = 8;

type StrPair<'a> = (&'a str, &'a str);
type CowPair<'a> = (&'a str, Cow<'a, str>);
type AliasMap = HashMap<(ServerKey, String), String>;

enum ServerLookup<'a> { Slice(&'a [ServerKey]), Set(HashSet<&'a str>) }
impl<'a> ServerLookup<'a> {
    fn new(servers: &'a [ServerKey], probes: usize) -> Self {
        if servers.len() > INDEX_THRESHOLD && probes > INDEX_THRESHOLD {
            let mut set = HashSet::with_capacity(servers.len());
            set.extend(servers.iter().map(ServerKey::as_str));
            Self::Set(set)
        } else {
            Self::Slice(servers)
        }
    }
    fn contains(&self, server: &ServerKey) -> bool {
        match self { Self::Slice(s) => s.contains(server), Self::Set(set) => set.contains(server.as_str()) }
    }
}

fn has_cow_pair<'a>(set: &HashSet<CowPair<'a>>, srv: &'a str, dir: &'a str) -> bool {
    !set.is_empty() && set.contains(&(srv, Cow::Borrowed(dir)))
}
fn has_str_pair<'a>(set: &HashSet<StrPair<'a>>, srv: &'a str, dir: &'a str) -> bool {
    !set.is_empty() && set.contains(&(srv, dir))
}

#[derive(Default)]
struct LiveDirs<'a> {
    /// Normalized `live_dirs` without an alias entry (live as both normalized request and key).
    unaliased: HashSet<CowPair<'a>>,
    /// Normalized `live_dirs` that resolve through an alias (live as normalized request only).
    aliased_norms: HashSet<CowPair<'a>>,
}
impl<'a> LiveDirs<'a> {
    fn build<'s>(aliases: &'s AliasMap, keep: &ServerLookup<'_>, live_dirs: &'a [(ServerKey, String)], need_targets: bool) -> (Self, HashSet<StrPair<'s>>) {
        let (mut unaliased, mut aliased_norms, mut alias_targets) = (HashSet::new(), HashSet::new(), HashSet::new());
        for (srv, raw) in live_dirs {
            if !keep.contains(srv) { continue; }
            let Some(norm) = normalize_dir(raw) else { continue; };
            // When `need_targets` is false, callers only query `has_norm` (the union of both sets).
            if !need_targets || aliases.is_empty() { unaliased.insert((srv.as_str(), norm)); continue; }
            let key: (&str, &str) = (srv.as_str(), &norm);
            let alias_hit = aliases.get_key_value(&key as &dyn PairRef).map(|((s, _), c)| (s.as_str(), c.as_str()));
            if let Some(target) = alias_hit {
                aliased_norms.insert((srv.as_str(), norm));
                alias_targets.insert(target);
            } else {
                unaliased.insert((srv.as_str(), norm));
            }
        }
        (Self { unaliased, aliased_norms }, alias_targets)
    }
    fn has_norm(&self, srv: &str, dir: &str) -> bool { has_cow_pair(&self.unaliased, srv, dir) || has_cow_pair(&self.aliased_norms, srv, dir) }
    fn has_unaliased(&self, srv: &str, dir: &str) -> bool { has_cow_pair(&self.unaliased, srv, dir) }
}

fn is_dir_entry_kept(
    k: &Key, e: &FlagEntry, defaults: &FxHashMap<ServerKey, String>, shown: &FxHashMap<ServerKey, Key>,
    live: &LiveDirs<'_>, alias_targets: &HashSet<StrPair<'_>>,
) -> bool {
    let Some(dir) = k.directory.as_deref() else { return true; };
    matches!(e, FlagEntry::Pending { .. })
        || defaults.get(&k.server).map(String::as_str) == Some(dir)
        || shown.get(&k.server) == Some(k)
        || live.has_unaliased(k.server.as_str(), dir)
        || has_str_pair(alias_targets, k.server.as_str(), dir)
}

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
pub struct FlagsPollStamp {
    pub source: (u64, u64),
    pub checkout: (u64, u64),
    pub route: (u64, u64),
    pub tabs: (u64, u64),
    pub sessions_lineage: (u64, u64),
    pub default_dir: (u64, u64),
    pub flags_slot: (u64, u64),
    pub settings_open: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct FlagsPollCache {
    pub stamp: FlagsPollStamp,
    pub retry_due: Option<f64>,
}

#[derive(Default)]
pub struct LocationFlags {
    entries: HashMap<Key, FlagEntry>,
    /// Maps normalized requested directory -> normalized canonical `location.directory`.
    aliases: HashMap<(ServerKey, String), String>,
    /// Each server's default location (a fetch without a directory), once it answered.
    defaults: FxHashMap<ServerKey, String>,
    /// Preserves raw directory string to send back to the server on refresh.
    raw_dirs: HashMap<Key, String>,
    /// The location each server's window shows, so reopening a dormant one wakes it. Absent while
    /// the window shows no location (Home, Automations).
    shown: FxHashMap<ServerKey, Key>,
    /// The id the next fetch carries.
    next_req: u64,
    /// Untracked O(1) short-circuit cache for the host `poll` loop.
    pub poll_stamp: Cell<Option<FlagsPollCache>>,
}

impl LocationFlags {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn flags_for(&self, server: &ServerKey, dir: Option<&str>) -> Option<&BTreeMap<String, bool>> {
        self.entry(server, dir).and_then(FlagEntry::map)
    }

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
        let mut out: Vec<Key> = self.entries.iter().filter(|(k, v)| k.server == *server && pick(v)).map(|(k, _)| k.clone()).collect();
        out.sort_unstable_by(|a, b| a.parts().cmp(&b.parts()));
        out
    }

    fn any(&self, server: &ServerKey, pick: impl Fn(&FlagEntry) -> bool) -> bool {
        self.entries.iter().any(|(k, v)| k.server == *server && pick(v))
    }

    fn retry_due(&self, server: &ServerKey, raw_dir: Option<&str>) -> Option<f64> {
        match self.entry(server, raw_dir) { Some(FlagEntry::Retry { due, .. }) => Some(*due), _ => None }
    }

    /// Earliest pending retry deadline across `server`'s default location and (when `check_shown`
    /// is true) its currently shown location.
    pub fn next_retry_due(&self, server: &ServerKey, check_shown: bool) -> Option<f64> {
        let default_due = self.retry_due(server, None);
        let shown_due = check_shown
            .then(|| self.shown.get(server))
            .flatten()
            .and_then(|k| match self.entries.get(k) {
                Some(FlagEntry::Retry { due, .. }) => Some(*due),
                _ => None,
            });
        match (default_due, shown_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Sets a feature flag directly for stories and headless verification scenes.
    pub fn set_fixture(&mut self, server: &ServerKey, directory: Option<&str>, name: &str, enabled: bool) {
        let key = self.resolve_key(server, directory);
        match self.entries.get_mut(&key) {
            Some(FlagEntry::Loaded(map)) => {
                map.insert(name.to_owned(), enabled);
            }
            _ => {
                let mut map = BTreeMap::new();
                map.insert(name.to_owned(), enabled);
                self.entries.insert(key, FlagEntry::Loaded(map));
            }
        }
    }

    /// Updates a cached boolean flag on `server`'s default location when already loaded.
    pub fn set_cached_default(&mut self, server: &ServerKey, name: &str, enabled: bool) {
        let dir = self.defaults.get(server).map(String::as_str);
        let lookup = (server.as_str(), dir);
        if let Some(FlagEntry::Loaded(map)) = self.entries.get_mut(&lookup as &dyn KeyRef) {
            if let Some(slot) = map.get_mut(name) {
                *slot = enabled;
            } else {
                map.insert(name.to_owned(), enabled);
            }
        }
    }

    /// What `Event::Ensure` would do, without allocating a `Key` or changing anything.
    fn plan_ref<'a>(
        &'a self,
        server: &ServerKey,
        raw_dir: Option<&'a str>,
        now: f64,
    ) -> (Option<Cow<'a, str>>, bool, Plan) {
        let dir = self.resolve_dir(server, raw_dir);
        let reopened = self
            .shown
            .get(server)
            .is_none_or(|k| k.server != *server || k.directory.as_deref() != dir.as_deref());
        let lookup = (server.as_str(), dir.as_deref());
        let plan = match self.entries.get(&lookup as &dyn KeyRef) {
            None => Plan::Fetch(0),
            Some(FlagEntry::Retry { due, attempt, .. }) if now >= *due => Plan::Fetch(*attempt),
            Some(FlagEntry::Retry { due, .. }) if reopened => Plan::Wake(*due),
            Some(FlagEntry::Dormant(_) | FlagEntry::Missing(_)) if reopened => Plan::Fetch(0),
            Some(_) => Plan::Nothing,
        };
        (dir, reopened, plan)
    }

    /// What `Event::EnsureDefault` would do for `server`'s default location, without touching `shown`.
    fn plan_default_ref(&self, server: &ServerKey, now: f64) -> Plan {
        let dir = self.defaults.get(server).map(String::as_str);
        let lookup = (server.as_str(), dir);
        match self.entries.get(&lookup as &dyn KeyRef) {
            None => Plan::Fetch(0),
            Some(FlagEntry::Retry { due, attempt, .. }) if now >= *due => Plan::Fetch(*attempt),
            Some(FlagEntry::Dormant(_)) => Plan::Fetch(0),
            Some(_) => Plan::Nothing,
        }
    }

    /// Whether `event` would change anything, so callers only take the tracked slot then.
    pub fn touches(&self, event: &Event, now: f64) -> bool {
        let pending = |e: &FlagEntry| matches!(e, FlagEntry::Pending { .. });
        let active = |e: &FlagEntry| !matches!(e, FlagEntry::Dormant(_) | FlagEntry::Missing(_));
        match event {
            Event::Ensure { server, raw_dir, .. } => {
                let (_, reopened, plan) = self.plan_ref(server, raw_dir.as_deref(), now);
                reopened || plan != Plan::Nothing
            }
            Event::EnsureDefault(server) => self.plan_default_ref(server, now) != Plan::Nothing,
            Event::Hidden(server) => self.shown.contains_key(server),
            Event::Answered { .. } => true,
            Event::ConfigUpdated { server, raw_dir: Some(raw) } => self.entry(server, Some(raw)).is_some() || self.any(server, pending),
            Event::ConfigUpdated { server, raw_dir: None } | Event::ConnectionReplaced(server) => self.any(server, active),
            Event::ServerReconnected(server) => self.shown.contains_key(server) || self.any(server, active),
            Event::LocationShutdown { server, raw_dir } => self.entry(server, Some(raw_dir)).is_some() || self.any(server, pending),
        }
    }

    pub fn has_prunable(&self, keep_servers: &[ServerKey], live_dirs: &[(ServerKey, String)]) -> bool {
        let slack = |len: usize, cap: usize| (len == 0 && cap > 0) || cap > len.max(16).saturating_mul(2);
        if slack(self.entries.len(), self.entries.capacity())
            || slack(self.aliases.len(), self.aliases.capacity())
            || slack(self.defaults.len(), self.defaults.capacity())
            || slack(self.raw_dirs.len(), self.raw_dirs.capacity())
            || slack(self.shown.len(), self.shown.capacity())
        {
            return true;
        }
        let active_len = self.shown.len() + self.defaults.len() + self.entries.len() + self.aliases.len();
        if active_len == 0 {
            return !self.raw_dirs.is_empty();
        }
        let keep = ServerLookup::new(keep_servers, active_len + live_dirs.len());
        if self.shown.keys().any(|srv| !keep.contains(srv))
            || self.defaults.keys().any(|srv| !keep.contains(srv))
        {
            return true;
        }
        let mut need_live_entries = false;
        for (k, e) in &self.entries {
            if !keep.contains(&k.server) {
                return true;
            }
            if let Some(dir) = k.directory.as_deref()
                && !matches!(e, FlagEntry::Pending { .. })
                && self.defaults.get(&k.server).map(String::as_str) != Some(dir)
                && self.shown.get(&k.server) != Some(k)
            {
                need_live_entries = true;
            }
        }
        if self.raw_dirs.keys().any(|k| !self.entries.contains_key(k)) {
            return true;
        }
        let mut need_live_aliases = false;
        for ((srv, _), canon) in &self.aliases {
            if !keep.contains(srv) {
                return true;
            }
            let target = (srv.as_str(), Some(canon.as_str()));
            if !self.entries.contains_key(&target as &dyn KeyRef) {
                need_live_aliases = true;
            }
        }
        if !need_live_entries && !need_live_aliases {
            return false;
        }
        if live_dirs.is_empty() {
            return true;
        }
        let (live, alias_targets) =
            LiveDirs::build(&self.aliases, &keep, live_dirs, need_live_entries);
        if need_live_entries
            && self.entries.iter().any(|(k, e)| {
                !is_dir_entry_kept(k, e, &self.defaults, &self.shown, &live, &alias_targets)
            })
        {
            return true;
        }
        need_live_aliases
            && self.aliases.iter().any(|((srv, req), canon)| {
                let target = (srv.as_str(), Some(canon.as_str()));
                !self.entries.contains_key(&target as &dyn KeyRef)
                    && !live.has_norm(srv.as_str(), req.as_str())
            })
    }

    pub fn prune_dead(&mut self, keep_servers: &[ServerKey], live_dirs: &[(ServerKey, String)]) -> bool {
        let before = self.entries.len() + self.aliases.len() + self.defaults.len() + self.raw_dirs.len() + self.shown.len();
        if before > 0 {
            let keep = ServerLookup::new(keep_servers, before - self.raw_dirs.len() + live_dirs.len());
            self.shown.retain(|srv, _| keep.contains(srv));
            self.defaults.retain(|srv, _| keep.contains(srv));
            let need_targets = !self.entries.is_empty();
            let (live, alias_targets) = if need_targets || !self.aliases.is_empty() {
                LiveDirs::build(&self.aliases, &keep, live_dirs, need_targets)
            } else {
                (LiveDirs::default(), HashSet::new())
            };
            let (defaults, shown) = (&self.defaults, &self.shown);
            self.entries.retain(|k, e| keep.contains(&k.server) && is_dir_entry_kept(k, e, defaults, shown, &live, &alias_targets));
            drop(alias_targets);
            let entries = &self.entries;
            self.raw_dirs.retain(|k, _| entries.contains_key(k));
            self.aliases.retain(|(srv, req), canon| {
                keep.contains(srv) && (live.has_norm(srv.as_str(), req.as_str()) || {
                    let target = (srv.as_str(), Some(canon.as_str()));
                    entries.contains_key(&target as &dyn KeyRef)
                })
            });
        }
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
    pub fn estimated_bytes(&self) -> usize {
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Plan {
    Nothing,
    Fetch(u8),
    Wake(f64),
}

pub enum Event {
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
pub enum Effect {
    Fetch { req: u64, dir: Option<String> },
    WakeAt(f64),
}

fn retry_delay(attempt: u8) -> f64 {
    let shift = i32::from(attempt.saturating_sub(1).min(4));
    (BASE_RETRY * 2f64.powi(shift)).min(MAX_RETRY)
}

pub fn step(state: &mut LocationFlags, event: Event, now: f64) -> Vec<Effect> {
    match event {
        Event::Ensure { server, raw_dir } => {
            let (dir, reopened, plan) = state.plan_ref(&server, raw_dir.as_deref(), now);
            if !reopened && plan == Plan::Nothing {
                return Vec::new();
            }
            let key = Key { server: server.clone(), directory: dir.map(Cow::into_owned) };
            match plan {
                Plan::Nothing => { state.shown.insert(server, key); Vec::new() }
                Plan::Wake(due) => { if reopened { state.shown.insert(server, key); } vec![Effect::WakeAt(due)] }
                Plan::Fetch(attempt) => {
                    if reopened {
                        state.shown.insert(server, key.clone());
                    }
                    let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
                    if let Some(raw) = &raw_dir {
                        state.raw_dirs.entry(key.clone()).or_insert_with(|| raw.clone());
                    }
                    let dir = raw_dir.or_else(|| state.raw_dirs.get(&key).cloned());
                    vec![state.fetch(key, dir, attempt, previous, Vec::new())]
                }
            }
        }
        Event::EnsureDefault(server) => match state.plan_default_ref(&server, now) {
            Plan::Nothing => Vec::new(),
            Plan::Wake(due) => vec![Effect::WakeAt(due)],
            Plan::Fetch(attempt) => {
                let key = state.resolve_key(&server, None);
                let previous = state.entries.remove(&key).and_then(FlagEntry::take_previous);
                vec![state.fetch(key, None, attempt, previous, Vec::new())]
            }
        },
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
            for (key, entry) in &mut state.entries {
                if key.server == server
                    && shown.as_ref() != Some(key)
                    && !matches!(entry, FlagEntry::Dormant(_) | FlagEntry::Missing(_))
                {
                    let previous = std::mem::replace(entry, FlagEntry::Dormant(None)).take_previous();
                    *entry = FlagEntry::Dormant(previous);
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
            for (key, entry) in &mut state.entries {
                if key.server == server
                    && !matches!(entry, FlagEntry::Dormant(_) | FlagEntry::Missing(_))
                {
                    let previous = std::mem::replace(entry, FlagEntry::Dormant(None)).take_previous();
                    *entry = FlagEntry::Retry { due: now, attempt: 0, previous };
                }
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

fn shrink_flag_map<K: Eq + Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>) {
    if map.is_empty() {
        if map.capacity() > 0 { map.shrink_to_fit(); }
    } else if map.capacity() > map.len().max(16).saturating_mul(2) {
        let len = map.len();
        map.shrink_to(len);
    }
}
