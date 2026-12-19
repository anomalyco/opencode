//! Bounded process-wide positive TTL + LRU cache for `GET /api/fs/find` path lists.
//!
//! Only `Ok(paths)` responses within `MAX_BYTES` are cached (errors, timeouts, and oversized
//! responses are returned uncached). Entries are keyed by normalized `(endpoint, auth_digest,
//! dir, query, files_only, limit)` so raw authorization headers are never stored, and expire
//! after `TTL` or on invalidation of an overlapping directory/file or server.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;
use rustc_hash::FxHashMap;

use super::cache::{
    AuthKey, auth_key, fold_for, is_abs, is_prefix, is_win, join_abs, norm_dir, norm_rel, shrink,
};

const TTL: Duration = Duration::from_secs(30);
const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 1 << 20;

#[derive(Clone, PartialEq, Eq, Hash)]
struct FindKey {
    ep: String,
    auth: AuthKey,
    dir: String,
    query: String,
    files_only: bool,
    limit: Option<usize>,
}

impl FindKey {
    fn new(
        ep: &str,
        auth: Option<&str>,
        dir: &str,
        query: &str,
        files_only: bool,
        limit: Option<usize>,
    ) -> Self {
        Self {
            ep: ep.trim().trim_end_matches('/').to_owned(),
            auth: auth_key(auth),
            dir: norm_dir(dir),
            query: query.to_owned(),
            files_only,
            limit,
        }
    }

    fn heap_bytes(&self) -> usize {
        self.ep
            .capacity()
            .saturating_add(self.dir.capacity())
            .saturating_add(self.query.capacity())
    }
}

struct Entry {
    paths: Vec<String>,
    stored_at: Instant,
    last_used: u64,
    bytes: usize,
}

#[derive(Default)]
struct State {
    entries: FxHashMap<FindKey, Entry>,
    bytes: usize,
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

fn entry_bytes(key: &FindKey, paths: &[String], paths_cap: usize, use_cap: bool) -> usize {
    let mut total = size_of::<FindKey>()
        .saturating_add(size_of::<Entry>())
        .saturating_add(1)
        .saturating_add(key.heap_bytes())
        .saturating_add(paths_cap.saturating_mul(size_of::<String>()));
    for path in paths {
        total = total.saturating_add(if use_cap { path.capacity() } else { path.len() });
    }
    total
}

fn remove_key(st: &mut State, key: &FindKey) {
    if let Some(prev) = st.entries.remove(key) {
        st.bytes = st.bytes.saturating_sub(prev.bytes);
        shrink(&mut st.entries);
    }
}

impl State {
    fn prune(&mut self, keep: impl Fn(&FindKey) -> bool) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.entries.is_empty() {
            return;
        }
        let Self { entries, bytes, .. } = self;
        let before = entries.len();
        entries.retain(|k, e| {
            if keep(k) {
                true
            } else {
                *bytes = bytes.saturating_sub(e.bytes);
                false
            }
        });
        if entries.len() != before {
            shrink(entries);
        }
    }
}

pub(super) struct Ticket {
    key: FindKey,
    epoch: u64,
}

pub(super) enum Lookup {
    Hit(Vec<String>),
    Miss(Ticket),
}

pub(super) fn lookup(
    ep: &str,
    auth: Option<&str>,
    dir: &str,
    query: &str,
    files_only: bool,
    limit: Option<usize>,
) -> Lookup {
    let key = FindKey::new(ep, auth, dir, query, files_only, limit);
    let now = Instant::now();
    let mut st = lock();
    let State {
        entries,
        bytes,
        tick,
        epoch,
    } = &mut *st;
    if let Some(entry) = entries.get_mut(&key) {
        if now.saturating_duration_since(entry.stored_at) < TTL {
            *tick = tick.wrapping_add(1);
            entry.last_used = *tick;
            return Lookup::Hit(entry.paths.clone());
        }
        if let Some(expired) = entries.remove(&key) {
            *bytes = bytes.saturating_sub(expired.bytes);
            shrink(entries);
        }
    }
    Lookup::Miss(Ticket { key, epoch: *epoch })
}

impl Ticket {
    pub(super) fn store(self, paths: &[String]) {
        let stored = if entry_bytes(&self.key, paths, paths.len(), false) > MAX_BYTES {
            None
        } else {
            let vec = paths.to_vec();
            let size = entry_bytes(&self.key, &vec, vec.capacity(), true);
            (size <= MAX_BYTES).then_some((vec, size))
        };
        let now = Instant::now();
        let mut st = lock();
        if st.epoch != self.epoch {
            return;
        }
        let Some((vec, entry_size)) = stored else {
            remove_key(&mut st, &self.key);
            return;
        };
        let State {
            entries,
            bytes,
            tick,
            ..
        } = &mut *st;
        if let Some(prev) = entries.remove(&self.key) {
            *bytes = bytes.saturating_sub(prev.bytes);
        }
        if entries.len() >= MAX_ENTRIES || bytes.saturating_add(entry_size) > MAX_BYTES {
            entries.retain(|_, e| {
                if now.saturating_duration_since(e.stored_at) < TTL {
                    true
                } else {
                    *bytes = bytes.saturating_sub(e.bytes);
                    false
                }
            });
            while entries.len() >= MAX_ENTRIES || bytes.saturating_add(entry_size) > MAX_BYTES {
                let Some(old_key) = entries
                    .iter()
                    .min_by_key(|(_, e)| e.last_used)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                if let Some(old) = entries.remove(&old_key) {
                    *bytes = bytes.saturating_sub(old.bytes);
                }
            }
            shrink(entries);
        }
        *tick = tick.wrapping_add(1);
        entries.insert(
            self.key,
            Entry {
                paths: vec,
                stored_at: now,
                last_used: *tick,
                bytes: entry_size,
            },
        );
        *bytes = bytes.saturating_add(entry_size);
    }
}

fn dirs_overlap(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    is_prefix(a, &fold_for(b, a)) || is_prefix(b, &fold_for(a, b))
}

fn invalidate_path(endpoint: &str, dir: &str, rel: &str, skip_both_empty: bool) {
    let Some(cell) = CACHE.get() else { return };
    let ep = endpoint.trim().trim_end_matches('/');
    let d = norm_dir(dir);
    let r = norm_rel(rel, is_win(&d));
    if skip_both_empty && d.is_empty() && r.is_empty() {
        return;
    }
    let abs = join_abs(&d, &r);
    let rel_is_abs = is_abs(&r);
    cell.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prune(|k| {
            if k.ep != ep {
                return true;
            }
            let matched = match abs.as_deref() {
                Some(target) => dirs_overlap(&k.dir, target),
                None => {
                    !rel_is_abs && (dirs_overlap(&k.dir, &d) || (d.is_empty() && k.dir.is_empty()))
                }
            };
            !matched
        });
}

pub(super) fn invalidate_server(endpoint: &str) {
    let Some(cell) = CACHE.get() else { return };
    let ep = endpoint.trim().trim_end_matches('/');
    cell.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prune(|k| k.ep != ep);
}

pub(super) fn invalidate_dir(endpoint: &str, dir: &str, rel_dir: &str) {
    invalidate_path(endpoint, dir, rel_dir, false);
}

pub(super) fn invalidate_file(endpoint: &str, dir: &str, rel_path: &str) {
    invalidate_path(endpoint, dir, rel_path, true);
}

pub(super) fn clear_cache() {
    let Some(cell) = CACHE.get() else { return };
    cell.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prune(|_| false);
}

pub(super) fn estimated_bytes() -> usize {
    let Some(cell) = CACHE.get() else { return 0 };
    let Ok(st) = cell.try_lock() else { return 0 };
    let mut total = st
        .entries
        .capacity()
        .saturating_mul(size_of::<FindKey>() + size_of::<Entry>() + 1);
    for (k, e) in &st.entries {
        total = total
            .saturating_add(k.heap_bytes())
            .saturating_add(e.paths.capacity().saturating_mul(size_of::<String>()));
        for path in &e.paths {
            total = total.saturating_add(path.capacity());
        }
    }
    total
}
