//! Compact sorted workspace path storage (`PackedPaths`) and ordered direct-child iterators that
//! skip nested subtrees in logarithmic time instead of scanning the full catalog.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::Bound;
use std::sync::{Arc, OnceLock};

use crate::{MAX_PACKED_BYTES, checked_packed_end};

#[inline]
pub(crate) fn slice_at<'a>(data: &'a str, ends: &[u32], index: usize) -> &'a str {
    let start = index.checked_sub(1).map_or(0, |prev| ends[prev] as usize);
    &data[start..ends[index] as usize]
}

fn push_dedup(data: &mut String, ends: &mut Vec<u32>, s: &str) -> bool {
    if let Some(last) = ends.len().checked_sub(1)
        && slice_at(data, ends, last) == s
    {
        return false;
    }
    let Some(end) = checked_packed_end(data.len(), s.len()) else {
        return false;
    };
    data.push_str(s);
    ends.push(end);
    true
}

fn push_dedup_capped(data: &mut String, ends: &mut Vec<u32>, s: &str, headroom: &mut usize) -> bool {
    if let Some(last) = ends.len().checked_sub(1)
        && slice_at(data, ends, last) == s
    {
        return false;
    }
    if s.len() > *headroom {
        return false;
    }
    let Some(end) = checked_packed_end(data.len(), s.len()) else {
        return false;
    };
    *headroom -= s.len();
    data.push_str(s);
    ends.push(end);
    true
}

#[cfg(debug_assertions)]
fn assert_sorted<'a>(added: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    let mut prev: Option<&str> = None;
    added.into_iter().inspect(move |&a| {
        debug_assert!(
            prev.is_none_or(|p| p.cmp(a) != Ordering::Greater),
            "PackedPaths::merge_sorted requires non-decreasing `added` entries"
        );
        prev = Some(a);
    })
}

#[cfg(not(debug_assertions))]
fn assert_sorted<'a>(added: impl IntoIterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    added.into_iter()
}

/// Sorted, deduplicated workspace paths packed end-to-end into two exact-sized allocations
/// (`data: Box<str>` + `ends: Box<[u32]>`): zero per-path heap allocations, O(1) drop,
/// O(log N) binary-search membership, and zero-copy `Arc` sharing with [`crate::path_index::PathIndex`].
/// Total UTF-8 bytes are capped at `min(u32::MAX, isize::MAX)`; overflow entries are skipped
/// without panicking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackedPaths {
    data: Box<str>,
    ends: Box<[u32]>,
}

impl PackedPaths {
    /// Shared empty snapshot so default sessions perform zero heap allocation.
    pub fn empty_arc() -> Arc<Self> {
        static EMPTY: OnceLock<Arc<PackedPaths>> = OnceLock::new();
        Arc::clone(EMPTY.get_or_init(|| Arc::new(Self::default())))
    }

    /// Packs a `BTreeSet<String>` into exact-sized `data` and `ends` allocations.
    pub fn from_btree(set: &BTreeSet<String>) -> Self {
        if set.is_empty() {
            return Self::default();
        }
        let (cap, count) = set.iter().fold((0usize, 0usize), |(cap, n), p| {
            match cap.checked_add(p.len()).filter(|&next| next <= MAX_PACKED_BYTES) {
                Some(next) => (next, n + 1),
                None => (cap, n),
            }
        });
        let mut data = String::with_capacity(cap);
        let mut ends = Vec::with_capacity(count);
        for p in set {
            if let Some(end) = checked_packed_end(data.len(), p.len()) {
                data.push_str(p);
                ends.push(end);
            }
        }
        Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() }
    }

    #[inline]
    pub(crate) fn at(&self, index: usize) -> &str {
        slice_at(&self.data, &self.ends, index)
    }

    #[inline]
    pub(crate) fn data_len(&self) -> usize {
        self.data.len()
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<&str> {
        (index < self.ends.len()).then(|| self.at(index))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Exact heap bytes owned by this packed snapshot (`data` + `ends`).
    pub fn estimated_bytes(&self) -> usize {
        self.data.len().saturating_add(self.ends.len().saturating_mul(size_of::<u32>()))
    }

    fn binary_search(&self, target: &str) -> Result<usize, usize> {
        let (mut lo, mut hi) = (0usize, self.ends.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.at(mid).cmp(target) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return Ok(mid),
            }
        }
        Err(lo)
    }

    /// First index in `lo..hi` whose path is `>= target`, or `hi` if all are `< target`.
    fn lower_bound_in(&self, mut lo: usize, mut hi: usize, target: &str) -> usize {
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.at(mid) < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// First index in `start..end` whose path is `>= target`, using exponential (galloping)
    /// bracketing from `start` so skipping a small sibling subtree takes `O(log(subtree_size))`
    /// comparisons while a huge subtree still completes in `O(log(end - start))`.
    fn lower_bound_gallop(&self, start: usize, end: usize, target: &str) -> usize {
        if start >= end || self.at(start) >= target {
            return start.min(end);
        }
        let mut lo = start;
        let mut step = 1usize;
        let mut hi = lo + 1;
        while hi < end && self.at(hi) < target {
            lo = hi;
            step = step.saturating_mul(2);
            hi = lo.saturating_add(step).min(end);
        }
        self.lower_bound_in(lo + 1, hi, target)
    }

    #[inline]
    pub fn contains(&self, path: &str) -> bool {
        self.binary_search(path).is_ok()
    }

    /// Whether any stored path begins with `prefix` (`O(log N)`).
    pub fn has_prefix(&self, prefix: &str) -> bool {
        let idx = self.lower_bound_in(0, self.ends.len(), prefix);
        self.get(idx).is_some_and(|p| p.starts_with(prefix))
    }

    /// Yields direct children of `rel_dir` (`""` for workspace root) in ascending UTF-8 byte
    /// order, jumping past each nested child's entire slash-delimited subtree (`"{child}/"` ..
    /// `"{child}0"`, since `b'/' + 1 == b'0'`) via galloping binary search rather than visiting
    /// descendants.
    ///
    /// Expects `rel_dir` to be normalized (no leading or trailing `/`, matching stored paths).
    pub fn direct_children(&self, rel_dir: &str) -> DirectChildren<'_> {
        if rel_dir.is_empty() {
            return DirectChildren {
                paths: self,
                prefix_len: 0,
                index: 0,
                end: self.ends.len(),
                scratch: String::new(),
            };
        }
        let mut scratch = String::with_capacity(rel_dir.len() + 1);
        scratch.push_str(rel_dir);
        scratch.push('/');
        let start = self.lower_bound_in(0, self.ends.len(), &scratch);
        scratch.pop();
        scratch.push('0');
        let end = self.lower_bound_in(start, self.ends.len(), &scratch);
        scratch.clear();
        DirectChildren {
            paths: self,
            prefix_len: rel_dir.len() + 1,
            index: start,
            end,
            scratch,
        }
    }

    /// Yields every path in ascending UTF-8 byte order without allocating.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &str> + DoubleEndedIterator + '_ {
        (0..self.ends.len()).map(|i| self.at(i))
    }

    /// Returns a new snapshot containing `path`, or `None` if already present or over the byte cap.
    pub fn with_inserted(&self, path: &str) -> Option<Self> {
        let Err(idx) = self.binary_search(path) else { return None };
        let new_len = checked_packed_end(self.data.len(), path.len())? as usize;
        let add = path.len() as u32;
        let split = idx.checked_sub(1).map_or(0, |prev| self.ends[prev] as usize);
        let mut data = String::with_capacity(new_len);
        data.push_str(&self.data[..split]);
        data.push_str(path);
        data.push_str(&self.data[split..]);
        let mut ends = Vec::with_capacity(self.ends.len() + 1);
        ends.extend_from_slice(&self.ends[..idx]);
        ends.push(split as u32 + add);
        ends.extend(self.ends[idx..].iter().map(|&e| e + add));
        Some(Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() })
    }

    /// Returns a new snapshot without `path`, or `None` if `path` is absent.
    pub fn with_removed(&self, path: &str) -> Option<Self> {
        let Ok(idx) = self.binary_search(path) else { return None };
        let start = idx.checked_sub(1).map_or(0, |prev| self.ends[prev] as usize);
        let end = self.ends[idx] as usize;
        let removed_len = end - start;
        let sub = removed_len as u32;
        let mut data = String::with_capacity(self.data.len() - removed_len);
        data.push_str(&self.data[..start]);
        data.push_str(&self.data[end..]);
        let mut ends = Vec::with_capacity(self.ends.len() - 1);
        ends.extend_from_slice(&self.ends[..idx]);
        ends.extend(self.ends[idx + 1..].iter().map(|&e| e - sub));
        Some(Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() })
    }

    /// Sorted merge: retains entries matching `keep` and inserts non-decreasing `added`
    /// entries without displacing retained paths at the byte cap. Returns `None` when the
    /// resulting set equals `self`.
    pub fn merge_sorted<'a>(
        &self,
        keep: impl Fn(&str) -> bool,
        added: impl IntoIterator<Item = &'a str>,
    ) -> Option<Self> {
        let (kept_bytes, kept_count) = self.iter().fold((0usize, 0usize), |(bytes, count), e| {
            if keep(e) { (bytes + e.len(), count + 1) } else { (bytes, count) }
        });
        let mut headroom = MAX_PACKED_BYTES.saturating_sub(kept_bytes);
        let mut existing = self.iter().peekable();
        let mut incoming = assert_sorted(added).peekable();
        let mut data = String::with_capacity(kept_bytes);
        let mut ends = Vec::with_capacity(kept_count);
        let mut changed = false;
        loop {
            match (existing.peek().copied(), incoming.peek().copied()) {
                (Some(e), Some(a)) if e == a => {
                    existing.next();
                    incoming.next();
                    if keep(e) {
                        let _ = push_dedup(&mut data, &mut ends, e);
                    } else if !push_dedup_capped(&mut data, &mut ends, a, &mut headroom) {
                        changed = true;
                    }
                }
                (Some(e), Some(a)) if e > a => {
                    incoming.next();
                    changed |= push_dedup_capped(&mut data, &mut ends, a, &mut headroom);
                }
                (None, Some(a)) => {
                    incoming.next();
                    changed |= push_dedup_capped(&mut data, &mut ends, a, &mut headroom);
                }
                (Some(e), _) => {
                    existing.next();
                    if keep(e) {
                        let _ = push_dedup(&mut data, &mut ends, e);
                    } else {
                        changed = true;
                    }
                }
                (None, None) => break,
            }
        }
        changed.then(|| Self { data: data.into_boxed_str(), ends: ends.into_boxed_slice() })
    }
}

/// Ordered iterator over direct children of one directory in a [`PackedPaths`].
pub struct DirectChildren<'a> {
    paths: &'a PackedPaths,
    prefix_len: usize,
    index: usize,
    end: usize,
    scratch: String,
}

impl<'a> Iterator for DirectChildren<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        while self.index < self.end {
            let path = self.paths.at(self.index);
            let rest = &path[self.prefix_len..];
            match rest.find('/') {
                None => {
                    self.index += 1;
                    return Some(path);
                }
                Some(slash) => {
                    let child_dir = &path[..self.prefix_len + slash];
                    self.scratch.clear();
                    self.scratch.push_str(child_dir);
                    self.scratch.push('0');
                    self.index =
                        self.paths
                            .lower_bound_gallop(self.index + 1, self.end, &self.scratch);
                }
            }
        }
        None
    }
}

/// Ordered iterator over direct children of `rel_dir` (`""` for workspace root) in a sorted
/// `BTreeSet<String>` of normalized relative paths.
///
/// Jumps past each nested child's entire slash-delimited subtree (`"{child}/"` .. `"{child}0"`)
/// via `BTreeSet::range` rather than visiting descendants.
pub struct BTreeDirectChildren<'a> {
    dirs: &'a BTreeSet<String>,
    iter: std::collections::btree_set::Range<'a, String>,
    prefix_len: usize,
    upper: String,
    scratch: String,
}

/// Yields direct children of `rel_dir` (`""` for workspace root) from `dirs` in ascending UTF-8
/// byte order without scanning nested descendants.
pub fn direct_dir_children<'a>(
    dirs: &'a BTreeSet<String>,
    rel_dir: &str,
) -> BTreeDirectChildren<'a> {
    if rel_dir.is_empty() {
        return BTreeDirectChildren {
            dirs,
            iter: dirs.range::<str, _>(..),
            prefix_len: 0,
            upper: String::new(),
            scratch: String::new(),
        };
    }
    let mut prefix = String::with_capacity(rel_dir.len() + 1);
    prefix.push_str(rel_dir);
    prefix.push('/');
    let mut upper = String::with_capacity(rel_dir.len() + 1);
    upper.push_str(rel_dir);
    upper.push('0');
    let iter = dirs.range::<str, _>((
        Bound::Included(prefix.as_str()),
        Bound::Excluded(upper.as_str()),
    ));
    prefix.clear();
    BTreeDirectChildren {
        dirs,
        iter,
        prefix_len: rel_dir.len() + 1,
        upper,
        scratch: prefix,
    }
}

impl<'a> Iterator for BTreeDirectChildren<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(path) = self.iter.next() {
            let path = path.as_str();
            let rest = &path[self.prefix_len..];
            match rest.find('/') {
                None => return Some(path),
                Some(slash) => {
                    let child_dir = &path[..self.prefix_len + slash];
                    self.scratch.clear();
                    self.scratch.push_str(child_dir);
                    self.scratch.push('0');
                    if !self.upper.is_empty() && self.scratch.as_str() >= self.upper.as_str() {
                        return None;
                    }
                    self.iter = if self.upper.is_empty() {
                        self.dirs.range::<str, _>((
                            Bound::Included(self.scratch.as_str()),
                            Bound::Unbounded,
                        ))
                    } else {
                        self.dirs.range::<str, _>((
                            Bound::Included(self.scratch.as_str()),
                            Bound::Excluded(self.upper.as_str()),
                        ))
                    };
                }
            }
        }
        None
    }
}

/// Whether `set` contains any path starting with `prefix` (`O(log N)`).
pub fn btree_has_prefix(set: &BTreeSet<String>, prefix: &str) -> bool {
    set.range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
        .next()
        .is_some_and(|other| other.starts_with(prefix))
}

/// Removes `dir` and every slash-delimited descendant under `"{dir}/"` from `set` without
/// scanning unrelated entries (`O((S + 1) log N)` for `S` removed descendants). Returns `true`
/// if any entry was removed.
pub fn remove_dir_subtree(set: &mut BTreeSet<String>, dir: &str) -> bool {
    let mut removed = set.remove(dir);
    let mut prefix = String::with_capacity(dir.len() + 1);
    prefix.push_str(dir);
    prefix.push('/');
    let mut upper = String::with_capacity(dir.len() + 1);
    upper.push_str(dir);
    upper.push('0');
    let descendants: Vec<String> = set
        .range::<str, _>((
            Bound::Included(prefix.as_str()),
            Bound::Excluded(upper.as_str()),
        ))
        .cloned()
        .collect();
    for d in descendants {
        removed |= set.remove(&d);
    }
    removed
}
