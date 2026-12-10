//! An owned directory list with allocation-free membership queries. The bucket key folds
//! separators and ASCII case, then `path::same` checks candidates: Unix case sensitivity,
//! Windows/UNC spelling, whitespace and root/trailing-separator rules stay unchanged.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};

#[derive(Default)]
pub struct Directories {
    paths: Vec<String>,
    buckets: HashMap<u64, Vec<usize>>,
}

fn trimmed(path: &str) -> &str { super::trim(path.trim()) }

fn bucket(path: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    for byte in path.bytes() {
        hash.write_u8(if byte == b'\\' { b'/' } else { byte.to_ascii_lowercase() });
    }
    hash.finish()
}

impl From<Vec<String>> for Directories {
    fn from(paths: Vec<String>) -> Self {
        let mut list = Self { paths, buckets: HashMap::new() };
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

    pub(crate) fn estimated_bytes(&self) -> usize {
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
