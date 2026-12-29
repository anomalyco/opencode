//! Bounded process-wide positive TTL + LRU cache for `GET /api/fs/find` path lists.
//!
//! Only `Ok(Some(paths))` responses within `MAX_BYTES` are cached (errors, timeouts, malformed
//! non-array envelopes, and oversized responses are returned uncached without evicting existing
//! entries). Entries are keyed by `(endpoint, auth_digest, win, dir, query, files_only, limit)` so
//! raw authorization headers are never stored and POSIX path identity (backslashes and whitespace)
//! stays intact, expiring after `TTL` or on invalidation of an overlapping directory/file or
//! server.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::mem::size_of;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rune_core::time::Instant;

use super::cache::{AuthKey, auth_key, is_prefix, shrink};

const TTL: Duration = Duration::from_secs(30);
const MAX_ENTRIES: usize = 64;
const MAX_BYTES: usize = 1 << 20;

fn is_windows_path(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
        || path.starts_with("\\\\")
}

fn is_win_root(s: &str) -> bool {
    let b = s.as_bytes();
    s == "//" || (b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/')
}

fn find_norm_dir(dir: &str, win: bool) -> String {
    if !win {
        let mut out = dir.to_owned();
        while out.len() > 1 && out.ends_with('/') {
            out.pop();
        }
        return out;
    }
    let unc = dir.starts_with("\\\\");
    let mut out = String::with_capacity(dir.len());
    let rest = if unc {
        out.push_str("//");
        dir.trim_start_matches(['\\', '/'])
    } else {
        dir
    };
    for ch in rest.chars() {
        let c = if ch == '\\' { '/' } else { ch };
        if !(c == '/' && out.ends_with('/')) {
            out.push(c);
        }
    }
    while out.ends_with('/') && !is_win_root(&out) {
        out.pop();
    }
    if out.is_ascii() {
        out.make_ascii_lowercase();
        out
    } else {
        out.to_lowercase()
    }
}

fn find_norm_rel(rel: &str, dir_win: bool, rel_win: bool) -> String {
    if rel_win {
        return find_norm_dir(rel, true);
    }
    if !dir_win && rel.starts_with('/') {
        return find_norm_dir(rel, false);
    }
    let mut out = if dir_win {
        let mut buf = String::with_capacity(rel.len());
        for ch in rel.chars() {
            let c = if ch == '\\' { '/' } else { ch };
            if !(c == '/' && buf.ends_with('/')) {
                buf.push(c);
            }
        }
        if buf.is_ascii() {
            buf.make_ascii_lowercase();
            buf
        } else {
            buf.to_lowercase()
        }
    } else {
        rel.to_owned()
    };
    while out.starts_with("./") {
        out.drain(..2);
    }
    if out == "." {
        out.clear();
    }
    while out.ends_with('/') {
        out.pop();
    }
    out
}

fn find_join(dir: &str, dir_win: bool, rel: &str, rel_win: bool) -> Option<(String, bool)> {
    if rel_win || (!dir_win && rel.starts_with('/')) {
        return Some((rel.to_owned(), rel_win));
    }
    if !(dir_win || dir.starts_with('/')) || rel.split('/').any(|s| s == "..") {
        return None;
    }
    let joined = if rel.is_empty() {
        dir.to_owned()
    } else if dir.ends_with('/') {
        format!("{dir}{rel}")
    } else {
        format!("{dir}/{rel}")
    };
    Some((joined, dir_win))
}

fn dirs_overlap(a: &str, a_win: bool, b: &str, b_win: bool) -> bool {
    !a.is_empty() && !b.is_empty() && a_win == b_win && (is_prefix(a, b) || is_prefix(b, a))
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FindKey {
    ep: String,
    auth: AuthKey,
    win: bool,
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
        let win = is_windows_path(dir);
        Self {
            ep: ep.trim().trim_end_matches('/').to_owned(),
            auth: auth_key(auth),
            win,
            dir: find_norm_dir(dir, win),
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
    entries: HashMap<FindKey, Entry>,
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

impl State {
    #[inline]
    fn prune(&mut self, keep: impl Fn(&FindKey) -> bool) {
        self.prune_inner(&keep);
    }

    #[inline(never)]
    fn prune_inner(&mut self, keep: &dyn Fn(&FindKey) -> bool) {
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
        if entry_bytes(&self.key, paths, paths.len(), false) > MAX_BYTES {
            return;
        }
        let vec = paths.to_vec();
        let entry_size = entry_bytes(&self.key, &vec, vec.capacity(), true);
        if entry_size > MAX_BYTES {
            return;
        }
        let now = Instant::now();
        let mut st = lock();
        if st.epoch != self.epoch {
            return;
        }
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

fn invalidate_path(endpoint: &str, dir: &str, rel: &str, skip_both_empty: bool) {
    let Some(cell) = CACHE.get() else { return };
    let ep = endpoint.trim().trim_end_matches('/');
    let d_win = is_windows_path(dir);
    let d = find_norm_dir(dir, d_win);
    let r_win = is_windows_path(rel);
    let r = find_norm_rel(rel, d_win, r_win);
    if skip_both_empty && d.is_empty() && r.is_empty() {
        return;
    }
    let target = find_join(&d, d_win, &r, r_win);
    let rel_abs = r_win || (!d_win && r.starts_with('/'));
    cell.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .prune(|k| {
            if k.ep != ep {
                return true;
            }
            let matched = match &target {
                Some((t, t_win)) => dirs_overlap(&k.dir, k.win, t, *t_win),
                None => {
                    !rel_abs
                        && (dirs_overlap(&k.dir, k.win, &d, d_win)
                            || (d.is_empty() && k.dir.is_empty()))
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
