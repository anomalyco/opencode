//! Linear-time forward and reverse iteration and index lookup over [`Projection`].

use std::iter::FusedIterator;

use super::super::RowSpec;
use super::Projection;

/// Two-cursor iterator over a [`Projection`]'s rows, walking chunk slices and seam overrides
/// directly in `O(rows_visited)` without per-index binary searches.
#[derive(Clone)]
pub struct ProjectionIter<'a> {
    proj: &'a Projection,
    front_idx: usize,
    back_idx: usize,
    front_span: usize,
    back_span: usize,
    front_seam: usize,
    back_seam: usize,
}

impl<'a> Iterator for ProjectionIter<'a> {
    type Item = &'a RowSpec;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.front_idx >= self.back_idx {
            return None;
        }
        let idx = self.front_idx;
        self.front_idx += 1;
        while self.front_seam < self.back_seam && self.proj.seams[self.front_seam].0 < idx {
            self.front_seam += 1;
        }
        if self.front_seam < self.back_seam && self.proj.seams[self.front_seam].0 == idx {
            let row = &*self.proj.seams[self.front_seam].1;
            self.front_seam += 1;
            return Some(row);
        }
        while self.front_span < self.proj.spans.len()
            && self.proj.starts[self.front_span] + self.proj.spans[self.front_span].len() <= idx
        {
            self.front_span += 1;
        }
        let base = self.proj.starts.get(self.front_span).copied()?;
        self.proj.spans.get(self.front_span)?.get(idx - base)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.back_idx - self.front_idx;
        (rem, Some(rem))
    }
}

impl DoubleEndedIterator for ProjectionIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.front_idx >= self.back_idx {
            return None;
        }
        self.back_idx -= 1;
        let idx = self.back_idx;
        while self.back_seam > self.front_seam && self.proj.seams[self.back_seam - 1].0 > idx {
            self.back_seam -= 1;
        }
        if self.back_seam > self.front_seam && self.proj.seams[self.back_seam - 1].0 == idx {
            self.back_seam -= 1;
            return Some(&*self.proj.seams[self.back_seam].1);
        }
        while self.back_span > 0 && self.proj.starts[self.back_span - 1] > idx {
            self.back_span -= 1;
        }
        let k = self.back_span.checked_sub(1)?;
        let base = self.proj.starts[k];
        self.proj.spans.get(k)?.get(idx - base)
    }
}

impl ExactSizeIterator for ProjectionIter<'_> {
    #[inline]
    fn len(&self) -> usize { self.back_idx - self.front_idx }
}

impl FusedIterator for ProjectionIter<'_> {}

impl Projection {
    #[inline]
    pub(crate) fn turns(&self) -> &[super::TurnMeta] { &self.turns }
    #[inline]
    pub fn len(&self) -> usize { self.len }
    #[inline]
    pub fn is_empty(&self) -> bool { self.len == 0 }
    /// Whether older loaded messages still await background projection above row 0.
    #[inline]
    pub fn is_partial(&self) -> bool { self.partial }

    #[inline]
    pub fn iter(&self) -> ProjectionIter<'_> {
        ProjectionIter {
            proj: self,
            front_idx: 0,
            back_idx: self.len,
            front_span: 0,
            back_span: self.spans.len(),
            front_seam: 0,
            back_seam: self.seams.len(),
        }
    }

    pub fn get(&self, i: usize) -> Option<&RowSpec> {
        self.seams.binary_search_by_key(&i, |(at, _)| *at).ok().map(|k| &*self.seams[k].1).or_else(|| self.base(i))
    }

    /// Last row whose key equals `key`, walking chunk slices and seam overrides directly in
    /// reverse in `O(rows_visited)` without per-index binary searches.
    pub(crate) fn rfind_key(&self, key: &str) -> Option<&RowSpec> {
        let mut seam = self.seams.len();
        for (chunk, &base) in self.spans.iter().zip(&self.starts).rev() {
            let end = base + chunk.len();
            while seam > 0 && self.seams[seam - 1].0 >= end {
                seam -= 1;
            }
            if seam == 0 || self.seams[seam - 1].0 < base {
                if let Some(row) = chunk.iter().rev().find(|r| r.key == key) {
                    return Some(row);
                }
                continue;
            }
            for (off, row) in chunk.iter().enumerate().rev() {
                let effective = if seam > 0 && self.seams[seam - 1].0 == base + off {
                    seam -= 1;
                    &*self.seams[seam].1
                } else {
                    row
                };
                if effective.key == key {
                    return Some(effective);
                }
            }
        }
        None
    }

    /// Current `(end, live)` for the turn starting at message `start`, falling back to
    /// `(default_end, default_live)` when absent.
    #[inline]
    pub fn turn_bounds(&self, start: usize, default_end: usize, default_live: bool) -> (usize, bool) {
        if let Some(last) = self.turns.last() && last.start == start { return (last.end, last.live); }
        match self.turns.binary_search_by_key(&start, |m| m.start) {
            Ok(i) => (self.turns[i].end, self.turns[i].live),
            Err(_) => (default_end, default_live),
        }
    }

    /// Row `i` as its chunk projected it.
    pub(super) fn base(&self, i: usize) -> Option<&RowSpec> {
        let k = self.starts.partition_point(|&s| s <= i).checked_sub(1)?;
        self.spans[k].get(i - self.starts[k])
    }
}
