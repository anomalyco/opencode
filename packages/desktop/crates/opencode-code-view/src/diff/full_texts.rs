//! Byte-budgeted LRU cache for full file texts attached to a [`DiffDocState`](super::DiffDocState).

use std::collections::HashMap;

use crate::SourceLines;

/// Per-document byte cap for cached full file texts (`8 MiB`). The active/protected file (and any
/// sole entry) stays resident even when it exceeds the cap on its own.
pub const MAX_FULL_TEXT_BYTES: usize = 8 * 1024 * 1024;

struct Entry {
    src: SourceLines,
    bytes: usize,
    last_used: u64,
}

#[derive(Default)]
pub(crate) struct FullTextCache {
    entries: HashMap<String, Entry>,
    total_bytes: usize,
    tick: u64,
}

fn entry_bytes(path: &str, src: &SourceLines) -> usize {
    path.len()
        .saturating_add(src.text().len())
        .saturating_add((src.len() as usize).saturating_mul(std::mem::size_of::<(u32, u32)>()))
}

pub(crate) fn estimate_bytes(path: &str, text: &str) -> usize {
    let lines = text.as_bytes().iter().filter(|&&b| b == b'\n').count()
        + usize::from(!text.is_empty() && !text.ends_with('\n'));
    path.len()
        .saturating_add(text.len())
        .saturating_add(lines.saturating_mul(std::mem::size_of::<(u32, u32)>()))
}

impl FullTextCache {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub(crate) fn contains_key(&self, path: &str) -> bool {
        self.entries.contains_key(path)
    }

    pub(crate) fn get(&self, path: &str) -> Option<&SourceLines> {
        self.entries.get(path).map(|e| &e.src)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &SourceLines)> {
        self.entries.iter().map(|(k, e)| (k, &e.src))
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &SourceLines> {
        self.entries.values().map(|e| &e.src)
    }

    pub(crate) fn entry_bytes_of(&self, path: &str) -> usize {
        self.entries.get(path).map_or(0, |e| e.bytes)
    }

    pub(crate) fn remove(&mut self, path: &str) {
        if let Some(removed) = self.entries.remove(path) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            if self.entries.is_empty() {
                self.entries.shrink_to_fit();
            } else {
                crate::shrink_map_slack(&mut self.entries, 4);
            }
        }
    }

    /// Compares full texts present on both sides so budget-driven evictions or manual expansions
    /// do not force a document swap, while still mismatching when `other` was pruned empty on rest
    /// and `self` carries texts to restore.
    pub(crate) fn matches(&self, other: &Self) -> bool {
        if !self.entries.is_empty() && other.entries.is_empty() {
            return false;
        }
        self.entries
            .iter()
            .all(|(k, v)| other.entries.get(k).is_none_or(|c| c.src.text() == v.src.text()))
    }

    pub(crate) fn touch(&mut self, path: &str) {
        if let Some(entry) = self.entries.get_mut(path) {
            self.tick = self.tick.wrapping_add(1);
            entry.last_used = self.tick;
        }
    }

    pub(crate) fn insert(&mut self, path: String, src: SourceLines) {
        let bytes = entry_bytes(&path, &src);
        self.tick = self.tick.wrapping_add(1);
        if let Some(prev) = self.entries.insert(path, Entry { src, bytes, last_used: self.tick }) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        let before = self.entries.len();
        self.entries.retain(|k, e| {
            if keep(k.as_str()) {
                true
            } else {
                self.total_bytes = self.total_bytes.saturating_sub(e.bytes);
                false
            }
        });
        if self.entries.is_empty() {
            self.clear();
        } else if self.entries.len() != before {
            crate::shrink_map_slack(&mut self.entries, 4);
        }
    }

    pub(crate) fn evict_over_budget(&mut self, protect: impl Fn(&str) -> bool) -> Vec<String> {
        let mut evicted = Vec::new();
        while self.total_bytes > MAX_FULL_TEXT_BYTES && self.entries.len() > 1 {
            let Some(oldest) = self
                .entries
                .iter()
                .filter(|(k, _)| !protect(k.as_str()))
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                evicted.push(oldest);
            }
        }
        if !evicted.is_empty() {
            crate::shrink_map_slack(&mut self.entries, 4);
        }
        evicted
    }

    /// Syncs full texts for a new file list, keeping `active_path` first and staying within
    /// [`MAX_FULL_TEXT_BYTES`] without materializing over-budget non-active files.
    pub(crate) fn sync_files(&mut self, files: &[rune_kit::diff::FileDiff], active_path: Option<&str>) {
        if !self.is_empty() {
            self.retain(|p| files.iter().any(|f| f.path() == p));
        }
        if let Some(active) = active_path
            && let Some(text) = files.iter().find(|f| f.path() == active).and_then(|f| f.text(rune_kit::diff::Side::New))
        {
            self.insert(active.to_owned(), SourceLines::new(text));
            let _ = self.evict_over_budget(|p| p == active);
        }
        for f in files {
            let path = f.path();
            if active_path == Some(path) { continue; }
            let Some(text) = f.text(rune_kit::diff::Side::New) else { continue };
            let est = estimate_bytes(path, text);
            if est > MAX_FULL_TEXT_BYTES && !self.is_empty() {
                self.remove(path);
                continue;
            }
            let prev = self.entry_bytes_of(path);
            if self.is_empty() || self.total_bytes.saturating_sub(prev).saturating_add(est) <= MAX_FULL_TEXT_BYTES {
                self.insert(path.to_owned(), SourceLines::new(text));
                let _ = self.evict_over_budget(|p| active_path == Some(p));
            } else if prev > 0 {
                self.remove(path);
            }
        }
        if let Some(active) = active_path { self.touch(active); }
        let _ = self.evict_over_budget(|p| active_path == Some(p));
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_bytes = 0;
    }
}
