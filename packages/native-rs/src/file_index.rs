use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::sync::Mutex;

use rayon::prelude::*;
use serde::Serialize;

use crate::ffi::memory_trim;
use crate::scanner::{FindFilesInput, find_files};

const KIND_FILE: u8 = 0;
const KIND_DIR: u8 = 1;

#[derive(Clone, Copy)]
struct IndexEntry {
    offset: u32,
    len: u32,
    char_mask: u32,
    kind: u8,
}

#[derive(Default)]
struct ArenaData {
    arena: Vec<u8>,
    entries: Vec<IndexEntry>,
}

/// Compact native file and directory index stored in a single contiguous Rust byte arena.
/// Eliminates hundreds of thousands of V8/JSC `fuzzysort.Prepared` objects and GC pressure.
pub struct FileIndex {
    data: Mutex<ArenaData>,
}

#[derive(Serialize)]
pub struct SearchHit {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub score: i32,
}

#[derive(Serialize)]
pub struct IndexStats {
    pub total_entries: usize,
    pub file_count: usize,
    pub dir_count: usize,
    pub arena_bytes: usize,
    pub metadata_bytes: usize,
}

impl FileIndex {
    pub fn new() -> Self {
        Self {
            data: Mutex::new(ArenaData::default()),
        }
    }

    /// Scans `cwd` in-process via `ignore::WalkBuilder` and atomically swaps the compact arena.
    pub fn refresh(
        &self,
        cwd: &str,
        hidden: bool,
        limit: usize,
        exclude: Vec<String>,
        sep: char,
    ) -> Result<usize, String> {
        let files = find_files(&FindFilesInput {
            cwd: cwd.to_owned(),
            pattern: "*".to_owned(),
            limit,
            exclude,
            hidden,
            follow: false,
            allow_positive_glob_hidden: false,
        })
        .map_err(|e| e.message().to_owned())?;

        let mut next = build_arena_from_iter(files.iter().map(|s| s.as_bytes()), files.len(), total_bytes_slice(&files), sep);
        drop(files);
        next.arena.shrink_to_fit();
        next.entries.shrink_to_fit();
        let count = next.entries.len();
        let mut guard = self.data.lock().map_err(|_| "index lock poisoned")?;
        *guard = next;
        drop(guard);
        memory_trim();
        Ok(count)
    }

    /// Populates the arena from a caller-provided slice of relative file paths.
    pub fn populate_from_paths(&self, paths: &[String], sep: char) -> Result<usize, String> {
        let mut next = build_arena_from_iter(paths.iter().map(|s| s.as_bytes()), paths.len(), total_bytes_slice(paths), sep);
        next.arena.shrink_to_fit();
        next.entries.shrink_to_fit();
        let count = next.entries.len();
        let mut guard = self.data.lock().map_err(|_| "index lock poisoned")?;
        *guard = next;
        drop(guard);
        memory_trim();
        Ok(count)
    }

    /// Populates the arena directly from newline-delimited UTF-8 bytes with zero intermediate `Vec<String>` allocations.
    pub fn populate_from_delimited_bytes(&self, data: &[u8], sep: char) -> Result<usize, String> {
        let est_count = memchr::memchr_iter(b'\n', data).count() + 1;
        let iter = data
            .split(|&b| b == b'\n')
            .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
            .filter(|line| !line.is_empty());
        let mut next = build_arena_from_iter(iter, est_count, data.len(), sep);
        next.arena.shrink_to_fit();
        next.entries.shrink_to_fit();
        let count = next.entries.len();
        let mut guard = self.data.lock().map_err(|_| "index lock poisoned")?;
        *guard = next;
        drop(guard);
        memory_trim();
        Ok(count)
    }

    pub fn stats(&self) -> IndexStats {
        let guard = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let file_count = guard.entries.iter().filter(|e| e.kind == KIND_FILE).count();
        let dir_count = guard.entries.len() - file_count;
        IndexStats {
            total_entries: guard.entries.len(),
            file_count,
            dir_count,
            arena_bytes: guard.arena.capacity(),
            metadata_bytes: guard.entries.capacity() * std::mem::size_of::<IndexEntry>(),
        }
    }

    /// Fuzzy-searches the arena with a 32-bit character-presence mask prefilter and bounded min-heap.
    pub fn search(&self, query: &str, filter_kind: Option<u8>, limit: usize) -> Vec<SearchHit> {
        if limit == 0 {
            return Vec::new();
        }
        let guard = self.data.lock().unwrap_or_else(|e| e.into_inner());
        let arena = &guard.arena;
        let entries = &guard.entries;
        let trimmed = query.trim();

        if trimmed.is_empty() {
            return entries
                .iter()
                .filter(|e| filter_kind.is_none_or(|k| e.kind == k))
                .take(limit)
                .map(|e| {
                    let s = unsafe {
                        std::str::from_utf8_unchecked(&arena[e.offset as usize..(e.offset + e.len) as usize])
                    };
                    SearchHit {
                        path: s.to_owned(),
                        kind: if e.kind == KIND_DIR { "directory" } else { "file" },
                        score: 0,
                    }
                })
                .collect();
        }

        let query_lower: Vec<u8> = trimmed.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let qmask = compute_mask(&query_lower);

        #[derive(Clone, Eq, PartialEq)]
        struct Candidate {
            score: i32,
            len: u32,
            idx: u32,
        }
        // Min-heap order: worst candidate at top so we can evict in O(log K).
        impl Ord for Candidate {
            fn cmp(&self, other: &Self) -> Ordering {
                other
                    .score
                    .cmp(&self.score)
                    .then_with(|| self.len.cmp(&other.len))
                    .then_with(|| self.idx.cmp(&other.idx))
            }
        }
        impl PartialOrd for Candidate {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        let score_slice = |slice: &[IndexEntry], base_idx: usize| -> Vec<Candidate> {
            let mut heap: BinaryHeap<Candidate> = BinaryHeap::with_capacity(limit + 1);
            for (i, entry) in slice.iter().enumerate() {
                if let Some(k) = filter_kind {
                    if entry.kind != k {
                        continue;
                    }
                }
                if (entry.char_mask & qmask) != qmask {
                    continue;
                }
                let bytes = &arena[entry.offset as usize..(entry.offset + entry.len) as usize];
                if let Some(score) = fuzzy_score(bytes, &query_lower) {
                    let cand = Candidate {
                        score,
                        len: entry.len,
                        idx: (base_idx + i) as u32,
                    };
                    if heap.len() < limit {
                        heap.push(cand);
                    } else if let Some(worst) = heap.peek() {
                        if cand < *worst {
                            heap.pop();
                            heap.push(cand);
                        }
                    }
                }
            }
            heap.into_vec()
        };

        let mut merged = if entries.len() >= 8_192 {
            let chunk_size = (entries.len() / rayon::current_num_threads().max(2)).max(2_048);
            entries
                .par_chunks(chunk_size)
                .enumerate()
                .flat_map_iter(|(chunk_idx, chunk)| score_slice(chunk, chunk_idx * chunk_size))
                .collect::<Vec<_>>()
        } else {
            score_slice(entries, 0)
        };

        merged.sort_unstable_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.len.cmp(&b.len))
                .then_with(|| a.idx.cmp(&b.idx))
        });
        merged.truncate(limit);

        merged
            .into_iter()
            .map(|c| {
                let e = &entries[c.idx as usize];
                let s = unsafe {
                    std::str::from_utf8_unchecked(&arena[e.offset as usize..(e.offset + e.len) as usize])
                };
                SearchHit {
                    path: s.to_owned(),
                    kind: if e.kind == KIND_DIR { "directory" } else { "file" },
                    score: c.score,
                }
            })
            .collect()
    }
}

#[inline]
fn total_bytes_slice(paths: &[String]) -> usize {
    paths.iter().map(|p| p.len()).sum()
}

#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Zero-allocation open-addressed directory deduplication table pointing directly into `arena`.
struct DirTable {
    slots: Vec<(u32, u32)>, // (dir_offset, prefix_len); prefix_len == 0 => empty
}

impl DirTable {
    fn with_capacity(expected_dirs: usize) -> Self {
        let cap = (expected_dirs * 2).max(64).next_power_of_two();
        Self {
            slots: vec![(0, 0); cap],
        }
    }

    fn grow(&mut self, arena: &[u8]) {
        let new_cap = self.slots.len() * 2;
        let old = std::mem::replace(&mut self.slots, vec![(0, 0); new_cap]);
        let mask = self.slots.len() - 1;
        for (off, len) in old {
            if len == 0 {
                continue;
            }
            let slice = &arena[off as usize..(off + len) as usize];
            let mut pos = (fnv1a_64(slice) as usize) & mask;
            while self.slots[pos].1 != 0 {
                pos = (pos + 1) & mask;
            }
            self.slots[pos] = (off, len);
        }
    }

    fn contains(&self, arena: &[u8], prefix: &[u8]) -> bool {
        let mask = self.slots.len() - 1;
        let mut pos = (fnv1a_64(prefix) as usize) & mask;
        loop {
            let (off, len) = self.slots[pos];
            if len == 0 {
                return false;
            }
            if len as usize == prefix.len() && &arena[off as usize..(off + len) as usize] == prefix {
                return true;
            }
            pos = (pos + 1) & mask;
        }
    }

    fn insert(&mut self, arena: &[u8], off: u32, len: u32, count: &mut usize) {
        if (*count + 1) * 10 >= self.slots.len() * 7 {
            self.grow(arena);
        }
        let prefix = &arena[off as usize..(off + len) as usize];
        let mask = self.slots.len() - 1;
        let mut pos = (fnv1a_64(prefix) as usize) & mask;
        while self.slots[pos].1 != 0 {
            pos = (pos + 1) & mask;
        }
        self.slots[pos] = (off, len);
        *count += 1;
    }
}

fn build_arena_from_iter<'a, I>(paths: I, est_count: usize, total_bytes: usize, sep: char) -> ArenaData
where
    I: Iterator<Item = &'a [u8]>,
{
    let mut arena = Vec::with_capacity(total_bytes + total_bytes / 4);
    let mut entries = Vec::with_capacity(est_count + est_count / 4);
    let mut seen_dirs = DirTable::with_capacity(est_count / 4);
    let mut seen_dir_count = 0usize;
    let mut sep_buf = [0u8; 4];
    let sep_bytes = sep.encode_utf8(&mut sep_buf).as_bytes();

    for bytes in paths {
        let offset = arena.len() as u32;
        arena.extend_from_slice(bytes);
        entries.push(IndexEntry {
            offset,
            len: bytes.len() as u32,
            char_mask: compute_mask(bytes),
            kind: KIND_FILE,
        });

        // Record each parent directory once (preserving trailing `sep`) using zero heap String allocs.
        for idx in memchr::memchr_iter(b'/', bytes) {
            if idx == 0 {
                continue;
            }
            let prefix = &bytes[..idx];
            if !seen_dirs.contains(&arena, prefix) {
                let dir_offset = arena.len() as u32;
                arena.extend_from_slice(prefix);
                seen_dirs.insert(&arena, dir_offset, idx as u32, &mut seen_dir_count);
                arena.extend_from_slice(sep_bytes);
                let dir_len = arena.len() as u32 - dir_offset;
                let mask = compute_mask(&arena[dir_offset as usize..arena.len()]);
                entries.push(IndexEntry {
                    offset: dir_offset,
                    len: dir_len,
                    char_mask: mask,
                    kind: KIND_DIR,
                });
            }
        }
    }

    ArenaData { arena, entries }
}

#[inline]
fn bit_for(b: u8) -> u32 {
    match b.to_ascii_lowercase() {
        c @ b'a'..=b'z' => 1u32 << (c - b'a'),
        b'0'..=b'9' => 1u32 << 26,
        b'/' | b'\\' => 1u32 << 27,
        b'.' => 1u32 << 28,
        b'_' | b'-' => 1u32 << 29,
        _ => 0,
    }
}

#[inline]
fn compute_mask(bytes: &[u8]) -> u32 {
    let mut m = 0u32;
    for &b in bytes {
        m |= bit_for(b);
    }
    m
}

/// Fast path-aware fuzzy subsequence scorer modeled after fuzzysort/nucleo:
/// rewards word-boundary starts (`/`, `_`, `-`, `.`, CamelCase), consecutive runs,
/// filename matches, and shorter targets.
#[inline]
fn fuzzy_score(target: &[u8], query_lower: &[u8]) -> Option<i32> {
    if query_lower.is_empty() {
        return Some(0);
    }
    if target.len() < query_lower.len() {
        return None;
    }

    let mut qi = 0usize;
    let mut score: i32 = 0;
    let mut consecutive: i32 = 0;
    let mut prev_match_idx: Option<usize> = None;

    let last_slash = memchr::memrchr(b'/', target);
    let basename_start = last_slash.map_or(0, |pos| pos + 1);

    for (ti, &tb) in target.iter().enumerate() {
        if tb.to_ascii_lowercase() == query_lower[qi] {
            let mut char_score = 10;
            if ti == 0 || matches!(target[ti - 1], b'/' | b'\\' | b'_' | b'-' | b'.' | b' ') {
                char_score += 24;
            } else if tb.is_ascii_uppercase() && target[ti - 1].is_ascii_lowercase() {
                char_score += 20;
            }
            if ti >= basename_start {
                char_score += 12;
            }
            if let Some(prev) = prev_match_idx {
                if prev + 1 == ti {
                    consecutive += 1;
                    char_score += 18 * consecutive.min(6);
                } else {
                    consecutive = 0;
                    char_score -= ((ti - prev) as i32).min(12);
                }
            }
            score += char_score;
            prev_match_idx = Some(ti);
            qi += 1;
            if qi == query_lower.len() {
                // Penalize overall path length slightly so exact/short matches win ties.
                return Some(score - (target.len() as i32 / 4));
            }
        }
    }
    None
}
