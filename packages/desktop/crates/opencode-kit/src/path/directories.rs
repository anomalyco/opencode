//! An owned directory list with allocation-free membership queries. The bucket key folds
//! separators and ASCII case, then `path::same` checks candidates: Unix case sensitivity,
//! Windows/UNC spelling, whitespace and root/trailing-separator rules stay unchanged.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, DefaultHasher, Hasher};

#[derive(Default)]
pub struct Directories {
    paths: Vec<String>,
    buckets: rune_core::HashMap<u64, Vec<usize>>,
}

fn trimmed(path: &str) -> &str { super::trim(path.trim()) }

fn write_folded(hash: &mut impl Hasher, path: &str) {
    let bytes = path.as_bytes();
    if bytes.iter().all(|&b| b != b'\\' && !b.is_ascii_uppercase()) {
        hash.write(bytes);
        return;
    }
    let mut buf = [0_u8; 128];
    for chunk in bytes.chunks(buf.len()) {
        for (dst, &byte) in buf.iter_mut().zip(chunk) {
            *dst = if byte == b'\\' { b'/' } else { byte.to_ascii_lowercase() };
        }
        hash.write(&buf[..chunk.len()]);
    }
}

fn bucket(path: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    write_folded(&mut hash, path);
    hash.finish()
}

enum Bucket {
    One(usize),
    Many(Vec<usize>),
}

/// Returns `true` for a non-Windows path starting with mixed slash/backslash (`/\x` or `\/x`,
/// where `x` is not a separator). Under [`super::same`], two such paths compare case-sensitively
/// against each other, yet both match a canonical UNC path (`//x` or `\\x`) with the same folded
/// spelling because `windows(other)` turns on folding.
#[inline]
fn is_mixed_unc(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 2
        && (b[0] == b'/' || b[0] == b'\\')
        && (b[1] == b'/' || b[1] == b'\\')
        && b[0] != b[1]
        && b[2] != b'/'
        && b[2] != b'\\'
}

#[inline]
fn folded_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes().zip(b.bytes()).all(|(x, y)| {
            let fx = if x == b'\\' { b'/' } else { x.to_ascii_lowercase() };
            let fy = if y == b'\\' { b'/' } else { y.to_ascii_lowercase() };
            fx == fy
        })
}

/// Deduplicates owned paths by [`super::trim`] + [`super::same`] in insertion order.
/// Performs no bucket allocation through 8 entries, then promotes to per-instance
/// `RandomState`-seeded SipHash-1-3 tables (on `wasm32-unknown-unknown`, stdlib derives
/// `RandomState` from allocation addresses rather than OS entropy).
///
/// To avoid `O(N²)` chains from distinct POSIX paths that share a folded ASCII spelling
/// (e.g. `/a/b` vs `/A/B`), non-Windows paths are indexed by exact bytes, while Windows/UNC
/// paths are indexed by folded bytes and mixed-slash UNC prefixes (`/\x`, `\/x`) also record
/// one representative per distinct folded spelling so later `//x`/`\\x` entries match in `O(1)`.
#[derive(Default)]
pub(crate) struct PathDedup {
    entries: Vec<String>,
    /// Exact-byte index for non-Windows paths (including `is_mixed_unc`).
    exact: rune_core::HashMap<u64, Bucket>,
    /// Folded-byte index for `windows(path)` entries (drive and canonical UNC).
    windows: rune_core::HashMap<u64, Bucket>,
    /// Folded-byte representative index for `is_mixed_unc(path)` entries (at most one stored
    /// entry per distinct folded spelling, since any matches a later canonical UNC entry).
    mixed_folded: rune_core::HashMap<u64, Bucket>,
    indexed: bool,
    state: RandomState,
}

impl PathDedup {
    const LINEAR_LIMIT: usize = 8;

    fn hash_exact(&self, trimmed: &str) -> u64 {
        let mut hash = self.state.build_hasher();
        hash.write(trimmed.as_bytes());
        hash.finish()
    }

    fn hash_folded(&self, trimmed: &str) -> u64 {
        let mut hash = self.state.build_hasher();
        write_folded(&mut hash, trimmed);
        hash.finish()
    }

    fn push_bucket(map: &mut rune_core::HashMap<u64, Bucket>, key: u64, idx: usize) {
        if let Some(slot) = map.get_mut(&key) {
            match slot {
                Bucket::One(first) => *slot = Bucket::Many(vec![*first, idx]),
                Bucket::Many(list) => list.push(idx),
            }
            return;
        }
        map.insert(key, Bucket::One(idx));
    }

    fn bucket_any(
        entries: &[String],
        map: &rune_core::HashMap<u64, Bucket>,
        key: u64,
        mut pred: impl FnMut(&str) -> bool,
    ) -> bool {
        let Some(slot) = map.get(&key) else {
            return false;
        };
        match slot {
            Bucket::One(i) => pred(super::trim(&entries[*i])),
            Bucket::Many(list) => list.iter().any(|&i| pred(super::trim(&entries[i]))),
        }
    }

    fn index_entry(&mut self, idx: usize) {
        let (is_win, is_mixed, k_exact, k_fold) = {
            let trimmed = super::trim(&self.entries[idx]);
            if super::windows(trimmed) {
                (true, false, 0, self.hash_folded(trimmed))
            } else if is_mixed_unc(trimmed) {
                (false, true, self.hash_exact(trimmed), self.hash_folded(trimmed))
            } else {
                (false, false, self.hash_exact(trimmed), 0)
            }
        };
        if is_win {
            Self::push_bucket(&mut self.windows, k_fold, idx);
        } else {
            Self::push_bucket(&mut self.exact, k_exact, idx);
            if is_mixed {
                let trimmed = super::trim(&self.entries[idx]);
                if !Self::bucket_any(&self.entries, &self.mixed_folded, k_fold, |e| folded_eq(e, trimmed)) {
                    Self::push_bucket(&mut self.mixed_folded, k_fold, idx);
                }
            }
        }
    }

    fn ensure_indexed(&mut self) {
        if self.indexed {
            return;
        }
        self.indexed = true;
        for i in 0..self.entries.len() {
            self.index_entry(i);
        }
    }

    fn contains_indexed(&self, trimmed: &str) -> bool {
        if super::windows(trimmed) {
            let kf = self.hash_folded(trimmed);
            Self::bucket_any(&self.entries, &self.windows, kf, |e| super::same(e, trimmed))
                || Self::bucket_any(&self.entries, &self.mixed_folded, kf, |e| super::same(e, trimmed))
        } else if is_mixed_unc(trimmed) {
            let kf = self.hash_folded(trimmed);
            let ke = self.hash_exact(trimmed);
            Self::bucket_any(&self.entries, &self.windows, kf, |e| super::same(e, trimmed))
                || Self::bucket_any(&self.entries, &self.exact, ke, |e| e.as_bytes() == trimmed.as_bytes())
        } else {
            let ke = self.hash_exact(trimmed);
            Self::bucket_any(&self.entries, &self.exact, ke, |e| e.as_bytes() == trimmed.as_bytes())
        }
    }

    pub(crate) fn insert_with(&mut self, trimmed: &str, make: impl FnOnce() -> String) -> bool {
        if !self.indexed && self.entries.len() < Self::LINEAR_LIMIT {
            if self.entries.iter().any(|x| super::same(super::trim(x), trimmed)) {
                return false;
            }
            self.entries.push(make());
            return true;
        }
        self.ensure_indexed();
        if self.contains_indexed(trimmed) {
            return false;
        }
        let idx = self.entries.len();
        self.entries.push(make());
        self.index_entry(idx);
        true
    }

    pub(crate) fn insert_owned(&mut self, value: String) -> bool {
        if !self.indexed && self.entries.len() < Self::LINEAR_LIMIT {
            let trimmed = super::trim(&value);
            if self.entries.iter().any(|x| super::same(super::trim(x), trimmed)) {
                return false;
            }
            self.entries.push(value);
            return true;
        }
        self.ensure_indexed();
        if self.contains_indexed(super::trim(&value)) {
            return false;
        }
        let idx = self.entries.len();
        self.entries.push(value);
        self.index_entry(idx);
        true
    }

    pub(crate) fn into_vec(self) -> Vec<String> {
        self.entries
    }
}
impl From<Vec<String>> for Directories {
    fn from(paths: Vec<String>) -> Self {
        let mut list = Self { paths, buckets: rune_core::HashMap::default() };
        for (i, path) in list.paths.iter().enumerate() {
            list.buckets.entry(bucket(trimmed(path))).or_default().push(i);
        }
        list
    }
}

impl Directories {
    pub fn as_slice(&self) -> &[String] { &self.paths }

    pub fn contains(&self, path: &str) -> bool {
        self.get(path).is_some()
    }

    /// The first matching directory, keeping the spelling returned by the server.
    pub fn get(&self, path: &str) -> Option<&str> {
        let path = trimmed(path);
        self.buckets.get(&bucket(path))?.iter()
            .map(|&i| self.paths[i].as_str())
            .find(|stored| super::same(trimmed(stored), path))
    }

    pub fn push(&mut self, path: String) {
        self.buckets.entry(bucket(trimmed(&path))).or_default().push(self.paths.len());
        self.paths.push(path);
    }

    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .paths
            .capacity()
            .saturating_mul(size_of::<String>())
            .saturating_add(
                self.buckets
                    .capacity()
                    .saturating_mul(size_of::<u64>() + size_of::<Vec<usize>>() + 1),
            );
        for p in &self.paths {
            total = total.saturating_add(p.capacity());
        }
        for indices in self.buckets.values() {
            total = total.saturating_add(indices.capacity().saturating_mul(size_of::<usize>()));
        }
        total
    }
}
