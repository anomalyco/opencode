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

/// Deduplicates owned paths by [`super::trim`] + [`super::same`] in insertion order.
/// Stays allocation-free (linear scan) through 8 entries, then switches to a per-instance
/// seeded SipHash-1-3 bucket table so large worktree lists parse in `O(N)` time.
#[derive(Default)]
pub(crate) struct PathDedup {
    entries: Vec<String>,
    buckets: rune_core::HashMap<u64, Bucket>,
    state: RandomState,
}

impl PathDedup {
    const LINEAR_LIMIT: usize = 8;

    fn hash_key(&self, trimmed: &str) -> u64 {
        let mut hash = self.state.build_hasher();
        write_folded(&mut hash, trimmed);
        hash.finish()
    }

    fn insert_bucket(buckets: &mut rune_core::HashMap<u64, Bucket>, key: u64, idx: usize) {
        if let Some(slot) = buckets.get_mut(&key) {
            match slot {
                Bucket::One(first) => *slot = Bucket::Many(vec![*first, idx]),
                Bucket::Many(list) => list.push(idx),
            }
            return;
        }
        buckets.insert(key, Bucket::One(idx));
    }

    fn ensure_indexed(&mut self) {
        if !self.buckets.is_empty() {
            return;
        }
        for (i, entry) in self.entries.iter().enumerate() {
            let key = self.hash_key(super::trim(entry));
            Self::insert_bucket(&mut self.buckets, key, i);
        }
    }

    fn contains_key(&self, key: u64, trimmed: &str) -> bool {
        let Some(slot) = self.buckets.get(&key) else {
            return false;
        };
        match slot {
            Bucket::One(i) => super::same(super::trim(&self.entries[*i]), trimmed),
            Bucket::Many(list) => list.iter().any(|&i| super::same(super::trim(&self.entries[i]), trimmed)),
        }
    }

    pub(crate) fn insert_with(&mut self, trimmed: &str, make: impl FnOnce() -> String) -> bool {
        if self.buckets.is_empty() && self.entries.len() < Self::LINEAR_LIMIT {
            if self.entries.iter().any(|x| super::same(super::trim(x), trimmed)) {
                return false;
            }
            self.entries.push(make());
            return true;
        }
        self.ensure_indexed();
        let key = self.hash_key(trimmed);
        if self.contains_key(key, trimmed) {
            return false;
        }
        let idx = self.entries.len();
        self.entries.push(make());
        Self::insert_bucket(&mut self.buckets, key, idx);
        true
    }

    pub(crate) fn insert_owned(&mut self, value: String) -> bool {
        let is_dup_or_key = {
            let trimmed = super::trim(&value);
            if self.buckets.is_empty() && self.entries.len() < Self::LINEAR_LIMIT {
                if self.entries.iter().any(|x| super::same(super::trim(x), trimmed)) {
                    return false;
                }
                None
            } else {
                Some(self.hash_key(trimmed))
            }
        };
        match is_dup_or_key {
            None => {
                self.entries.push(value);
                true
            }
            Some(key) => {
                self.ensure_indexed();
                if self.contains_key(key, super::trim(&value)) {
                    return false;
                }
                let idx = self.entries.len();
                self.entries.push(value);
                Self::insert_bucket(&mut self.buckets, key, idx);
                true
            }
        }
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
