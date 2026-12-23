use std::ops::Range;

use memchr::memmem::Finder;

use crate::{Folded, SearchFold, checked_packed_end};

#[derive(Debug, PartialEq, Eq)]
pub struct SlabMatch {
    pub row: usize,
    pub bytes: Range<usize>,
}

/// One contiguous scan over the loaded document. ASCII rows need no offset map;
/// keep a source copy for non-ASCII rows only, for a query with explicit accents.
#[derive(Default)]
pub struct SlabFind {
    text: String,
    /// Byte end offset (including trailing `\n`) in `text` for each row.
    /// Rows that would push `text` past `MAX_PACKED_BYTES` store an empty sentinel so row indices
    /// stay aligned without panicking or wrapping.
    ends: Vec<u32>,
    mapped: Vec<(usize, Box<str>, Folded)>,
    /// Folding mode captured on the first non-ASCII push so later `UnicodeOps` installation cannot
    /// diverge indexed rows from subsequent queries.
    #[cfg(target_arch = "wasm32")]
    unicode_ops: Option<bool>,
}

impl SlabFind {
    /// Approximate heap bytes retained by the folded text buffer, row-end table, and non-ASCII map.
    pub fn estimated_bytes(&self) -> usize {
        let mapped_vec = self
            .mapped
            .capacity()
            .saturating_mul(std::mem::size_of::<(usize, Box<str>, Folded)>());
        let mapped_inner = self.mapped.iter().fold(0usize, |acc, (_, raw, folded)| {
            acc.saturating_add(raw.len())
                .saturating_add(folded.estimated_bytes())
        });
        self.text
            .capacity()
            .saturating_add(
                self.ends
                    .capacity()
                    .saturating_mul(std::mem::size_of::<u32>()),
            )
            .saturating_add(mapped_vec)
            .saturating_add(mapped_inner)
    }

    pub fn push(&mut self, row: &str) {
        let start = self.text.len();
        if row.is_ascii() {
            let end = row.len().checked_add(1).and_then(|add| checked_packed_end(start, add));
            let Some(end) = end else {
                self.ends.push(self.ends.last().copied().unwrap_or(0));
                return;
            };
            self.text.push_str(row);
            self.text[start..].make_ascii_lowercase();
            self.text.push('\n');
            self.ends.push(end);
        } else {
            #[cfg(target_arch = "wasm32")]
            let projection = {
                let use_unicode = *self.unicode_ops.get_or_insert_with(crate::has_unicode_ops);
                SearchFold::default().fold_with_map_with(row, use_unicode)
            };
            #[cfg(not(target_arch = "wasm32"))]
            let projection = SearchFold::default().fold_with_map(row);
            let end = projection
                .text()
                .len()
                .checked_add(1)
                .and_then(|add| checked_packed_end(start, add));
            let Some(end) = end else {
                self.ends.push(self.ends.last().copied().unwrap_or(0));
                return;
            };
            self.text.push_str(projection.text());
            self.text.push('\n');
            self.mapped.push((self.ends.len(), row.into(), projection));
            self.ends.push(end);
        }
    }

    #[inline]
    pub fn find(&self, query: &str, mut sink: impl FnMut(SlabMatch)) {
        self.find_dyn(query, &mut sink);
    }

    #[inline(never)]
    fn find_dyn(&self, query: &str, sink: &mut dyn FnMut(SlabMatch)) {
        #[cfg(target_arch = "wasm32")]
        let use_unicode = self.unicode_ops.unwrap_or_else(crate::has_unicode_ops);
        #[cfg(target_arch = "wasm32")]
        let mode = SearchFold::for_query_with(query, use_unicode);
        #[cfg(not(target_arch = "wasm32"))]
        let mode = SearchFold::for_query(query);
        #[cfg(target_arch = "wasm32")]
        let needle = mode.fold_with(query, use_unicode);
        #[cfg(not(target_arch = "wasm32"))]
        let needle = mode.fold(query);
        if needle.is_empty() {
            return;
        }
        let finder = Finder::new(needle.as_bytes());
        // A strict query is not necessarily present in the loose projection.
        if mode != SearchFold::default() {
            for (row, source, _) in &self.mapped {
                #[cfg(target_arch = "wasm32")]
                let text = mode.fold_with_map_with(source, use_unicode);
                #[cfg(not(target_arch = "wasm32"))]
                let text = mode.fold_with_map(source);
                let mut last_end = 0;
                for p in finder.find_iter(text.text().as_bytes()) {
                    if let Some(bytes) = text.source_range(p..p + needle.len())
                        && bytes.start >= last_end
                    {
                        last_end = bytes.end;
                        sink(SlabMatch { row: *row, bytes });
                    }
                }
            }
            return;
        }
        let mut row = 0;
        let mut mapped = 0;
        let mut prev = None;
        for p in finder.find_iter(self.text.as_bytes()) {
            // Invariant: `self.text.len() <= MAX_PACKED_BYTES <= u32::MAX`, so match offsets fit in `u32`.
            let p_u32 = p as u32;
            if self.ends[row] <= p_u32 {
                row += 1;
                if self.ends[row] <= p_u32 {
                    row += self.ends[row..].partition_point(|end| *end <= p_u32);
                }
            }
            let row_end = self.ends[row] as usize;
            if p + needle.len() >= row_end {
                continue;
            } // no cross-row matches
            let row_start = row.checked_sub(1).map_or(0, |prev| self.ends[prev] as usize);
            let from = p - row_start;
            let range = from..from + needle.len();
            mapped += self.mapped[mapped..].partition_point(|r| r.0 < row);
            let range = if let Some((id, _, map)) = self.mapped.get(mapped)
                && *id == row
            {
                let Some(r) = map.source_range(range) else {
                    continue;
                };
                if prev == Some((row, r.start)) {
                    continue;
                }
                prev = Some((row, r.start));
                r
            } else {
                range
            };
            sink(SlabMatch { row, bytes: range });
        }
    }
}
