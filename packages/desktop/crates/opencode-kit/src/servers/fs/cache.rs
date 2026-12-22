//! Bounded process-wide negative-404 cache and native single-flight dedup for `GET /api/fs/list`.
//!
//! Only tagged `404` responses (`FileNotFoundError` 120 s, `LocationNotFoundError` 300 s) are
//! cached; untagged `404`s, other statuses, timeouts, and transport errors are never cached. On
//! `wasm32`, `Condvar` waiting is skipped so the browser main thread never blocks.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash};
use std::mem::size_of;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Condvar};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use super::{has_drive_prefix, normalize};
use crate::wire_error::{WireError, WireKind};

const MAX_MISSING_PATHS: usize = 512;
const MAX_MISSING_LOCATIONS: usize = 64;
const MISSING_PATH_TTL: Duration = Duration::from_secs(120);
const MISSING_LOCATION_TTL: Duration = Duration::from_secs(300);
const SHRINK_MIN_CAP: usize = 16;
#[cfg(not(target_arch = "wasm32"))]
const MAX_WAIT: Duration = Duration::from_secs(300);

pub(super) type AuthKey = Option<(u64, u64, usize)>;
type LocKey = (String, AuthKey, String);
type Entry = (Instant, u64);

static AUTH_SEED: OnceLock<[RandomState; 2]> = OnceLock::new();

pub(super) fn auth_key(auth: Option<&str>) -> AuthKey {
    let raw = auth?.as_bytes();
    let [s0, s1] = AUTH_SEED.get_or_init(|| [RandomState::new(), RandomState::new()]);
    Some((s0.hash_one(raw), s1.hash_one(raw), raw.len()))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct PathKey {
    ep: String,
    auth: AuthKey,
    dir: String,
    rel: String,
}

impl PathKey {
    fn new(ep: &str, auth: Option<&str>, dir: &str, rel: &str) -> Self {
        let dir = norm_dir(dir);
        let rel = norm_rel(rel, is_win(&dir));
        Self {
            ep: ep.trim().trim_end_matches('/').to_owned(),
            auth: auth_key(auth),
            dir,
            rel,
        }
    }

    fn loc(&self) -> LocKey {
        (self.ep.clone(), self.auth, self.dir.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MissKind {
    Path,
    Location,
}

impl MissKind {
    fn from_err(err: &WireError) -> Option<Self> {
        let WireKind::Status {
            status: 404,
            tag: Some(tag),
            ..
        } = &err.kind
        else {
            return None;
        };
        match tag.as_str() {
            "FileNotFoundError" => Some(Self::Path),
            "LocationNotFoundError" => Some(Self::Location),
            _ => None,
        }
    }

    pub(super) fn into_wire_error(self, url: &str) -> WireError {
        let (tag, msg) = match self {
            Self::Path => ("FileNotFoundError", "Directory not found (cached)"),
            Self::Location => ("LocationNotFoundError", "Location not found (cached)"),
        };
        WireError::new(
            "GET",
            url,
            WireKind::Status {
                status: 404,
                tag: Some(tag.into()),
                message: Some(msg.into()),
            },
        )
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub(super) enum SharedOutcome {
    Miss(MissKind),
    Entries(Option<Vec<(String, bool)>>),
    Listing(super::Listing),
}

pub(super) enum Acquire {
    Miss(MissKind),
    #[cfg(not(target_arch = "wasm32"))]
    Shared(SharedOutcome),
    Fetch(Flight),
}

#[cfg(not(target_arch = "wasm32"))]
enum SlotState {
    Pending,
    Done(Option<SharedOutcome>),
}

#[cfg(not(target_arch = "wasm32"))]
struct InFlight {
    state: Mutex<SlotState>,
    cv: Condvar,
}

#[derive(Default)]
struct State {
    paths: HashMap<PathKey, Entry>,
    locs: HashMap<LocKey, Entry>,
    #[cfg(not(target_arch = "wasm32"))]
    inflight: HashMap<PathKey, Arc<InFlight>>,
    tick: u64,
    epoch: u64,
}

static CACHE: OnceLock<Mutex<State>> = OnceLock::new();

fn lock() -> MutexGuard<'static, State> {
    CACHE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn shrink<K: Eq + Hash, V>(map: &mut HashMap<K, V>) {
    if map.is_empty() {
        if map.capacity() > 0 {
            map.shrink_to_fit();
        }
    } else if map.capacity() > map.len().saturating_mul(2).saturating_add(SHRINK_MIN_CAP) {
        map.shrink_to(map.len().saturating_add(SHRINK_MIN_CAP));
    }
}

fn touch<K: Eq + Hash>(
    map: &mut HashMap<K, Entry>,
    key: &K,
    now: Instant,
    ttl: Duration,
    tick: &mut u64,
) -> bool {
    let Some(entry) = map.get_mut(key) else {
        return false;
    };
    if now.saturating_duration_since(entry.0) < ttl {
        *tick = tick.wrapping_add(1);
        entry.1 = *tick;
        return true;
    }
    map.remove(key);
    shrink(map);
    false
}

fn insert_lru<K: Clone + Eq + Hash>(
    map: &mut HashMap<K, Entry>,
    key: K,
    entry: Entry,
    now: Instant,
    ttl: Duration,
    max: usize,
) {
    if let Some(cur) = map.get_mut(&key) {
        *cur = entry;
        return;
    }
    if map.len() >= max {
        map.retain(|_, (at, _)| now.saturating_duration_since(*at) < ttl);
        if map.len() >= max
            && let Some(old) = map
                .iter()
                .min_by_key(|(_, (_, u))| *u)
                .map(|(k, _)| k.clone())
        {
            map.remove(&old);
        }
    }
    map.insert(key, entry);
}

impl State {
    fn lookup(&mut self, key: &PathKey, now: Instant) -> Option<MissKind> {
        if !self.locs.is_empty()
            && touch(
                &mut self.locs,
                &key.loc(),
                now,
                MISSING_LOCATION_TTL,
                &mut self.tick,
            )
        {
            return Some(MissKind::Location);
        }
        if self.paths.is_empty() {
            return None;
        }
        if touch(&mut self.paths, key, now, MISSING_PATH_TTL, &mut self.tick) {
            return Some(MissKind::Path);
        }
        if key.rel.is_empty() || key.rel.split('/').any(|s| s == "..") {
            return None;
        }
        let mut probe = key.clone();
        while let Some(slash) = probe.rel.rfind('/') {
            if is_root_slash(&probe.rel, slash) {
                break;
            }
            probe.rel.truncate(slash);
            if touch(
                &mut self.paths,
                &probe,
                now,
                MISSING_PATH_TTL,
                &mut self.tick,
            ) {
                return Some(MissKind::Path);
            }
        }
        if !is_abs(&key.rel) {
            probe.rel.clear();
            if touch(
                &mut self.paths,
                &probe,
                now,
                MISSING_PATH_TTL,
                &mut self.tick,
            ) {
                return Some(MissKind::Path);
            }
        }
        None
    }

    fn insert_miss(&mut self, key: &PathKey, kind: MissKind, now: Instant) {
        self.tick = self.tick.wrapping_add(1);
        let entry = (now, self.tick);
        match kind {
            MissKind::Location => insert_lru(
                &mut self.locs,
                key.loc(),
                entry,
                now,
                MISSING_LOCATION_TTL,
                MAX_MISSING_LOCATIONS,
            ),
            MissKind::Path => insert_lru(
                &mut self.paths,
                key.clone(),
                entry,
                now,
                MISSING_PATH_TTL,
                MAX_MISSING_PATHS,
            ),
        }
    }

    fn clear_on_ok(&mut self, key: &PathKey) -> bool {
        let mut cleared = false;
        if !self.locs.is_empty() && self.locs.remove(&key.loc()).is_some() {
            shrink(&mut self.locs);
            cleared = true;
        }
        if self.paths.is_empty() {
            return cleared;
        }
        let dotdot = key.rel.split('/').any(|s| s == "..");
        let abs_path = (!dotdot).then(|| join_abs(&key.dir, &key.rel)).flatten();
        let rel_in_d = if dotdot {
            None
        } else if is_abs(&key.rel) {
            strip_prefix(&key.rel, &key.dir)
        } else {
            Some(key.rel.as_str())
        };
        let before = self.paths.len();
        self.paths.retain(|k, _| {
            if k.ep != key.ep || k.auth != key.auth || k.dir != key.dir {
                return true;
            }
            if k.rel == key.rel {
                return false;
            }
            if dotdot {
                return true;
            }
            if is_abs(&k.rel) {
                !abs_path
                    .as_deref()
                    .is_some_and(|ap| is_prefix(&k.rel, &fold_for(ap, &k.rel)))
            } else {
                !rel_in_d.is_some_and(|r| k.rel.is_empty() || is_prefix(&k.rel, r))
            }
        });
        if self.paths.len() != before {
            shrink(&mut self.paths);
            cleared = true;
        }
        cleared
    }

    fn prune(&mut self, keep_loc: impl Fn(&LocKey) -> bool, keep_path: impl Fn(&PathKey) -> bool) {
        self.epoch = self.epoch.wrapping_add(1);
        self.locs.retain(|k, _| keep_loc(k));
        self.paths.retain(|k, _| keep_path(k));
        shrink(&mut self.locs);
        shrink(&mut self.paths);
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inflight.retain(|k, _| keep_path(k));
            shrink(&mut self.inflight);
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn take_slot(&mut self, key: &PathKey, slot: &Arc<InFlight>) {
        if self
            .inflight
            .get(key)
            .is_some_and(|cur| Arc::ptr_eq(cur, slot))
        {
            self.inflight.remove(key);
            shrink(&mut self.inflight);
        }
    }
}

pub(super) struct Flight {
    key: PathKey,
    epoch: u64,
    bypass: bool,
    #[cfg(not(target_arch = "wasm32"))]
    slot: Option<Arc<InFlight>>,
    done: bool,
}

impl Flight {
    fn new(key: PathKey, epoch: u64, bypass: bool) -> Self {
        Self {
            key,
            epoch,
            bypass,
            #[cfg(not(target_arch = "wasm32"))]
            slot: None,
            done: false,
        }
    }

    fn finish_state(&mut self, ok: bool, miss: Option<MissKind>) -> bool {
        self.done = true;
        let now = miss.map(|_| Instant::now());
        let mut st = lock();
        let same = st.epoch == self.epoch;
        if ok {
            let cleared = st.clear_on_ok(&self.key);
            if self.bypass || cleared {
                st.epoch = st.epoch.wrapping_add(1);
                #[cfg(not(target_arch = "wasm32"))]
                if self.bypass && st.inflight.remove(&self.key).is_some() {
                    shrink(&mut st.inflight);
                }
            }
        } else if same && let (Some(kind), Some(now)) = (miss, now) {
            st.insert_miss(&self.key, kind, now);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(slot) = &self.slot {
            st.take_slot(&self.key, slot);
        }
        same
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn notify(&mut self, same: bool, build: impl FnOnce() -> Option<SharedOutcome>) {
        if let Some(slot) = self.slot.take() {
            let out = (same && Arc::strong_count(&slot) > 1).then(build).flatten();
            notify_slot(&slot, out);
        }
    }

    pub(super) fn complete_entries(mut self, entries: &Option<Vec<(String, bool)>>) {
        let same = self.finish_state(entries.is_some(), None);
        #[cfg(not(target_arch = "wasm32"))]
        self.notify(same, || Some(SharedOutcome::Entries(entries.clone())));
        #[cfg(target_arch = "wasm32")]
        let _ = same;
    }

    pub(super) fn complete_listing(mut self, listing: &super::Listing) {
        let same = self.finish_state(true, None);
        #[cfg(not(target_arch = "wasm32"))]
        self.notify(same, || Some(SharedOutcome::Listing(listing.clone())));
        #[cfg(target_arch = "wasm32")]
        let _ = (same, listing);
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn complete_ok(mut self) {
        self.finish_state(true, None);
    }

    pub(super) fn complete_err(mut self, err: &WireError) {
        let miss = MissKind::from_err(err);
        let same = self.finish_state(false, miss);
        #[cfg(not(target_arch = "wasm32"))]
        self.notify(same, || miss.map(SharedOutcome::Miss));
        #[cfg(target_arch = "wasm32")]
        let _ = same;
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(slot) = self.slot.take() {
            lock().take_slot(&self.key, &slot);
            notify_slot(&slot, None);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn notify_slot(slot: &Arc<InFlight>, out: Option<SharedOutcome>) {
    *slot.state.lock().unwrap_or_else(PoisonError::into_inner) = SlotState::Done(out);
    slot.cv.notify_all();
}

#[cfg(not(target_arch = "wasm32"))]
fn wait_slot(slot: &Arc<InFlight>, timeout: Duration) -> Option<SharedOutcome> {
    let deadline = Instant::now() + timeout.min(MAX_WAIT);
    let mut st = slot.state.lock().unwrap_or_else(PoisonError::into_inner);
    while matches!(*st, SlotState::Pending) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let (guard, res) = slot
            .cv
            .wait_timeout(st, left)
            .unwrap_or_else(PoisonError::into_inner);
        st = guard;
        if res.timed_out() {
            break;
        }
    }
    match &*st {
        SlotState::Done(out) => out.clone(),
        SlotState::Pending => None,
    }
}

pub(super) fn acquire(
    ep: &str,
    auth: Option<&str>,
    dir: &str,
    rel: &str,
    bypass_cache: bool,
    timeout: Duration,
) -> Acquire {
    let key = PathKey::new(ep, auth, dir, rel);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let slot = {
            let mut st = lock();
            if bypass_cache {
                return Acquire::Fetch(Flight::new(key, st.epoch, true));
            }
            if let Some(kind) = st.lookup(&key, Instant::now()) {
                return Acquire::Miss(kind);
            }
            if let Some(cur) = st.inflight.get(&key) {
                Arc::clone(cur)
            } else {
                let slot = Arc::new(InFlight {
                    state: Mutex::new(SlotState::Pending),
                    cv: Condvar::new(),
                });
                st.inflight.insert(key.clone(), Arc::clone(&slot));
                return Acquire::Fetch(Flight {
                    key,
                    epoch: st.epoch,
                    bypass: false,
                    slot: Some(slot),
                    done: false,
                });
            }
        };
        if let Some(out) = wait_slot(&slot, timeout) {
            return match out {
                SharedOutcome::Miss(kind) => Acquire::Miss(kind),
                other => Acquire::Shared(other),
            };
        }
        Acquire::Fetch(Flight::new(key, lock().epoch, true))
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = timeout;
        let mut st = lock();
        if !bypass_cache && let Some(kind) = st.lookup(&key, Instant::now()) {
            return Acquire::Miss(kind);
        }
        Acquire::Fetch(Flight::new(key, st.epoch, bypass_cache))
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn standalone(ep: &str, auth: Option<&str>, dir: &str, rel: &str) -> Flight {
    Flight::new(PathKey::new(ep, auth, dir, rel), lock().epoch, false)
}

/// Drops all cached `/api/fs/list` misses for `endpoint`.
pub fn invalidate_server(endpoint: &str) {
    let Some(cell) = CACHE.get() else { return };
    let ep = endpoint.trim().trim_end_matches('/');
    cell.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prune(|k| k.0 != ep, |k| k.ep != ep);
}

/// Drops cached misses covering `rel_dir` (all paths in `dir` when empty) and `(endpoint, dir)`.
pub fn invalidate_dir(endpoint: &str, dir: &str, rel_dir: &str) {
    let Some(cell) = CACHE.get() else { return };
    let ep = endpoint.trim().trim_end_matches('/');
    let d = norm_dir(dir);
    let r = norm_rel(rel_dir, is_win(&d));
    let abs_dir = join_abs(&d, &r);
    cell.lock().unwrap_or_else(PoisonError::into_inner).prune(
        |k| !(k.0 == ep && k.2 == d),
        |k| {
            if k.ep != ep {
                return true;
            }
            if k.dir == d {
                if r.is_empty() {
                    return false;
                }
                if !is_abs(&k.rel)
                    && (k.rel.is_empty() || is_prefix(&k.rel, &r) || is_prefix(&r, &k.rel))
                {
                    return false;
                }
            }
            !(is_abs(&k.rel)
                && abs_dir.as_deref().is_some_and(|ad| {
                    let cmp = fold_for(ad, &k.rel);
                    is_prefix(&k.rel, &cmp) || is_prefix(&cmp, &k.rel)
                }))
        },
    );
}

/// Drops cached misses covering `rel_path`, its parent, and any ancestor-prefix miss covering it.
pub fn invalidate_file(endpoint: &str, dir: &str, rel_path: &str) {
    let Some(cell) = CACHE.get() else { return };
    let ep = endpoint.trim().trim_end_matches('/');
    let d = norm_dir(dir);
    let raw = norm_rel(rel_path, is_win(&d));
    if raw.is_empty() && d.is_empty() {
        return;
    }
    let abs = is_abs(&raw);
    let sub_in_d = abs.then(|| strip_prefix(&raw, &d)).flatten();
    let in_d = !abs || sub_in_d.is_some();
    let rel_in_d = sub_in_d.unwrap_or(raw.as_str());
    let abs_path = join_abs(&d, &raw);
    cell.lock().unwrap_or_else(PoisonError::into_inner).prune(
        |k| {
            k.0 != ep
                || !((!d.is_empty() && k.2 == d && in_d)
                    || abs_path
                        .as_deref()
                        .is_some_and(|ap| !k.2.is_empty() && is_prefix(&k.2, &fold_for(ap, &k.2))))
        },
        |k| {
            if k.ep != ep {
                return true;
            }
            if is_abs(&k.rel) {
                return !abs_path
                    .as_deref()
                    .is_some_and(|ap| is_prefix(&k.rel, &fold_for(ap, &k.rel)));
            }
            if !d.is_empty()
                && k.dir == d
                && in_d
                && (k.rel.is_empty() || is_prefix(&k.rel, rel_in_d))
            {
                return false;
            }
            if d.is_empty() && !abs && (k.rel.is_empty() || is_prefix(&k.rel, &raw)) {
                return false;
            }
            !abs_path.as_deref().is_some_and(|ap| {
                !k.dir.is_empty()
                    && strip_prefix(&fold_for(ap, &k.dir), &k.dir)
                        .is_some_and(|s| k.rel.is_empty() || is_prefix(&k.rel, s))
            })
        },
    );
}

/// Clears all cached `/api/fs/list` negative entries and releases spare capacity (for idle rest).
pub fn clear_cache() {
    let Some(cell) = CACHE.get() else { return };
    cell.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prune(|_| false, |_| false);
}

/// Approximate heap bytes retained by the shared `/api/fs/list` negative cache and in-flight map.
pub fn estimated_bytes() -> usize {
    let Some(cell) = CACHE.get() else { return 0 };
    let Ok(st) = cell.try_lock() else { return 0 };
    let pk = |k: &PathKey| {
        k.ep.capacity()
            .saturating_add(k.dir.capacity())
            .saturating_add(k.rel.capacity())
    };
    let mut total = st
        .paths
        .capacity()
        .saturating_mul(size_of::<PathKey>() + size_of::<Entry>() + 1)
        .saturating_add(
            st.locs
                .capacity()
                .saturating_mul(size_of::<LocKey>() + size_of::<Entry>() + 1),
        );
    for k in st.paths.keys() {
        total = total.saturating_add(pk(k));
    }
    for (ep, _, dir) in st.locs.keys() {
        total = total
            .saturating_add(ep.capacity())
            .saturating_add(dir.capacity());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        total = total
            .saturating_add(
                st.inflight
                    .capacity()
                    .saturating_mul(size_of::<PathKey>() + size_of::<Arc<InFlight>>() + 1),
            )
            .saturating_add(st.inflight.len().saturating_mul(size_of::<InFlight>()));
        for k in st.inflight.keys() {
            total = total.saturating_add(pk(k));
        }
    }
    total
}

/// Normalizes a `rel_dir` key relative to `dir` for grouping concurrent `/api/fs/list` calls.
pub(crate) fn normalize_rel_dir(dir: &str, rel_dir: &str) -> String {
    norm_rel(rel_dir, is_win(&norm_dir(dir)))
}

fn norm_dir(dir: &str) -> String {
    let mut out = normalize(dir.trim());
    while out.ends_with('/') && !is_root(&out) {
        out.pop();
    }
    if is_win(&out) { fold_win(out) } else { out }
}

fn norm_rel(rel: &str, fold: bool) -> String {
    let mut out = normalize(rel.trim());
    while out.starts_with("./") {
        out.drain(..2);
    }
    if out == "." {
        out.clear();
    }
    while out.ends_with('/') && !is_root(&out) {
        out.pop();
    }
    if fold || is_win(&out) { fold_win(out) } else { out }
}

fn is_root(s: &str) -> bool {
    s == "/" || s == "//" || (s.len() == 3 && has_drive_prefix(s.as_bytes()) && s.ends_with('/'))
}

fn is_root_slash(s: &str, slash: usize) -> bool {
    slash == 0
        || (slash == 1 && s.starts_with("//"))
        || (slash == 2 && has_drive_prefix(s.as_bytes()))
}

fn is_win(s: &str) -> bool {
    has_drive_prefix(s.as_bytes()) || s.starts_with("//")
}

fn is_abs(s: &str) -> bool {
    s.starts_with('/') || has_drive_prefix(s.as_bytes())
}

fn join_abs<'a>(dir: &str, rel: &'a str) -> Option<Cow<'a, str>> {
    if is_abs(rel) {
        Some(Cow::Borrowed(rel))
    } else if is_abs(dir) && !rel.split('/').any(|s| s == "..") {
        let joined = if rel.is_empty() {
            dir.to_owned()
        } else if dir.ends_with('/') {
            format!("{dir}{rel}")
        } else {
            format!("{dir}/{rel}")
        };
        Some(Cow::Owned(joined))
    } else {
        None
    }
}

fn strip_prefix<'a>(target: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        None
    } else if target == prefix {
        Some("")
    } else if prefix.ends_with('/') {
        target.strip_prefix(prefix)
    } else {
        target
            .strip_prefix(prefix)
            .and_then(|r| r.strip_prefix('/'))
    }
}

pub(super) fn is_prefix(prefix: &str, target: &str) -> bool {
    strip_prefix(target, prefix).is_some()
}

fn fold_win(mut s: String) -> String {
    if s.is_ascii() {
        s.make_ascii_lowercase();
        s
    } else {
        s.to_lowercase()
    }
}

fn fold_for<'a>(path: &'a str, reference: &str) -> Cow<'a, str> {
    if is_win(reference) && path.bytes().any(|b| !b.is_ascii() || b.is_ascii_uppercase()) {
        Cow::Owned(if path.is_ascii() {
            path.to_ascii_lowercase()
        } else {
            path.to_lowercase()
        })
    } else {
        Cow::Borrowed(path)
    }
}
