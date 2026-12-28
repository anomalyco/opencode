use std::cmp::Reverse;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use memchr::memmem::Finder;

use crate::packed_paths::PackedPaths;
use crate::{SearchFold, checked_packed_end};

/// The least score of a row that holds the query as a substring: a subsequence scores less.
pub const SUBSTRING: i32 = 5_000;

const ASCII_LOWER: &str = "abcdefghijklmnopqrstuvwxyz";

struct NonAsciiFold {
    id: u32,
    folded: Box<str>,
    /// Matches `ArenaText::Owned`'s `originals` gate: `true` iff
    /// `SearchFold::for_query(raw) != SearchFold::default()`, so marked queries re-fold only
    /// rows that carry query-distinguishable marks (preserving exact NFKC parity and avoiding
    /// redundant folding on CJK paths).
    precise: bool,
}

enum ArenaText {
    Owned {
        data: String,
        /// Byte end offset in `data` for each row (`u32` halves end-offset memory and doubles
        /// cache density; rows that would push `data` past `MAX_PACKED_BYTES` store an empty slice
        /// so row IDs remain aligned without panicking or wrapping).
        ends: Vec<u32>,
    },
    /// Zero-copy shared workspace path table (`Arc<PackedPaths>`), avoiding a second multi-MiB
    /// lowercased string copy. ASCII rows match zero-copy on ASCII queries; non-ASCII rows store
    /// their loosely folded form in `non_ascii_folded` (sorted by row ID).
    SharedAscii {
        paths: Arc<PackedPaths>,
        non_ascii_folded: Box<[NonAsciiFold]>,
    },
}

impl Default for ArenaText {
    fn default() -> Self {
        Self::Owned {
            data: String::new(),
            ends: Vec::new(),
        }
    }
}

struct FirstLetters {
    limit: usize,
    slots: Box<[OnceLock<Box<[u32]>>; 26]>,
}

/// Dense folded strings and a transposed character mask: one AND discards up to
/// 64 rows. IDs are insertion-order indices into the caller's immutable snapshot.
#[derive(Default)]
pub struct SearchArena {
    text: ArenaText,
    masks: Vec<[u64; 64]>,
    // Non-ASCII rows only (in `ArenaText::Owned`): a query that specifies accents can ask for the original.
    originals: Vec<(usize, Box<str>)>,
    first_letters: Option<FirstLetters>,
    /// Folding mode captured on the first non-ASCII row so later `UnicodeOps` installation cannot
    /// diverge indexed rows from subsequent queries.
    #[cfg(target_arch = "wasm32")]
    unicode_ops: Option<bool>,
}

#[inline]
fn byte_bit(b: u8) -> u64 {
    1u64 << match b {
        b'a'..=b'z' => b - b'a',
        b'0'..=b'9' => 26 + b - b'0',
        _ => 36 + b % 28,
    }
}

fn mask(s: &str) -> u64 {
    s.bytes().fold(0, |m, b| m | byte_bit(b))
}

fn mask_ascii_ci(s: &str) -> u64 {
    s.bytes().fold(0, |m, b| m | byte_bit(b.to_ascii_lowercase()))
}

fn boundary(c: u8) -> bool {
    matches!(c, b' ' | b'/' | b'\\' | b'-' | b'_' | b'.' | 0)
}

/// Returns `true` if `bytes` contains any ASCII uppercase byte (`b'A'..=b'Z'`), scanning 8-byte
/// chunks with SWAR and no `unsafe`.
#[inline]
fn has_ascii_uppercase(bytes: &[u8]) -> bool {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    // `b'A' = 0x41`, `b'Z' = 0x5a`. Masking bit 7 first bounds `(b & 0x7f) + 0x3f <= 0xbe < 0x100`
    // so lanes never carry into neighbors; `!w` masks out non-ASCII bytes (`>= 0x80`).
    const ADD_A: u64 = LO * (0x80 - 0x41);
    const ADD_GT_Z: u64 = LO * (0x80 - 0x5b);
    let (chunks, tail) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        let w = u64::from_ne_bytes(chunk);
        let low = w & !HI;
        let ge_a = low.wrapping_add(ADD_A);
        let gt_z = low.wrapping_add(ADD_GT_Z);
        let hits = !w & ge_a & !gt_z & HI;
        if hits != 0 {
            return true;
        }
    }
    tail.iter().any(u8::is_ascii_uppercase)
}

impl SearchArena {
    /// Builds an arena sharing `paths` directly with zero copy of ASCII path text.
    pub(crate) fn from_packed(paths: Arc<PackedPaths>) -> Self {
        let len = paths.len();
        let mut masks = vec![[0u64; 64]; len.div_ceil(64)];
        let mut non_ascii_folded: Vec<NonAsciiFold> = Vec::new();
        #[cfg(target_arch = "wasm32")]
        let mut unicode_ops = None;
        for (id, p) in paths.iter().enumerate() {
            let mut m = if p.is_ascii() {
                mask_ascii_ci(p)
            } else {
                #[cfg(target_arch = "wasm32")]
                let (folded, precise) = {
                    let use_unicode = *unicode_ops.get_or_insert_with(crate::has_unicode_ops);
                    (
                        SearchFold::default().fold_with(p, use_unicode),
                        SearchFold::for_query_with(p, use_unicode) != SearchFold::default(),
                    )
                };
                #[cfg(not(target_arch = "wasm32"))]
                let (folded, precise) = (
                    SearchFold::default().fold(p),
                    SearchFold::for_query(p) != SearchFold::default(),
                );
                let m = mask(&folded);
                if let Ok(id32) = u32::try_from(id) {
                    non_ascii_folded.push(NonAsciiFold {
                        id: id32,
                        folded: folded.into_boxed_str(),
                        precise,
                    });
                }
                m
            };
            let block = &mut masks[id / 64];
            let bit = 1u64 << (id % 64);
            while m != 0 {
                block[m.trailing_zeros() as usize] |= bit;
                m &= m - 1;
            }
        }
        Self {
            text: ArenaText::SharedAscii {
                paths,
                non_ascii_folded: non_ascii_folded.into_boxed_slice(),
            },
            masks,
            originals: Vec::new(),
            first_letters: None,
            #[cfg(target_arch = "wasm32")]
            unicode_ops,
        }
    }

    #[inline]
    fn row_count(&self) -> usize {
        match &self.text {
            ArenaText::Owned { ends, .. } => ends.len(),
            ArenaText::SharedAscii { paths, .. } => paths.len(),
        }
    }

    fn ensure_owned(&mut self) {
        let ArenaText::SharedAscii { paths, non_ascii_folded } = &self.text else {
            return;
        };
        let mut data = String::with_capacity(paths.data_len());
        let mut ends = Vec::with_capacity(paths.len());
        for (id, p) in paths.iter().enumerate() {
            if p.is_ascii() {
                let start = data.len();
                if let Some(end) = checked_packed_end(start, p.len()) {
                    data.push_str(p);
                    data[start..].make_ascii_lowercase();
                    ends.push(end);
                } else {
                    ends.push(ends.last().copied().unwrap_or(0));
                }
            } else {
                let cached = u32::try_from(id)
                    .ok()
                    .and_then(|id32| non_ascii_folded.binary_search_by_key(&id32, |r| r.id).ok())
                    .map(|i| &non_ascii_folded[i]);
                let owned;
                let (folded, precise) = match cached {
                    Some(entry) => (entry.folded.as_ref(), entry.precise),
                    None => {
                        #[cfg(target_arch = "wasm32")]
                        {
                            let use_unicode = *self.unicode_ops.get_or_insert_with(crate::has_unicode_ops);
                            owned = SearchFold::default().fold_with(p, use_unicode);
                            (owned.as_str(), SearchFold::for_query_with(p, use_unicode) != SearchFold::default())
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        {
                            owned = SearchFold::default().fold(p);
                            (owned.as_str(), SearchFold::for_query(p) != SearchFold::default())
                        }
                    }
                };
                if let Some(end) = checked_packed_end(data.len(), folded.len()) {
                    data.push_str(folded);
                    if precise {
                        self.originals.push((id, p.into()));
                    }
                    ends.push(end);
                } else {
                    ends.push(ends.last().copied().unwrap_or(0));
                }
            }
        }
        self.text = ArenaText::Owned { data, ends };
    }

    pub fn push(&mut self, text: &str) -> usize {
        self.first_letters = None;
        self.ensure_owned();
        let ArenaText::Owned { data, ends } = &mut self.text else {
            unreachable!("ensure_owned converts SharedAscii to Owned");
        };
        let id = ends.len();
        if id.is_multiple_of(64) {
            self.masks.push([0; 64]);
        }
        let start = data.len();
        let end = if text.is_ascii() {
            let end = checked_packed_end(start, text.len());
            if end.is_some() {
                data.push_str(text);
                data[start..].make_ascii_lowercase();
            }
            end
        } else {
            #[cfg(target_arch = "wasm32")]
            let (folded, precise) = {
                let use_unicode = *self.unicode_ops.get_or_insert_with(crate::has_unicode_ops);
                (
                    SearchFold::default().fold_with(text, use_unicode),
                    SearchFold::for_query_with(text, use_unicode) != SearchFold::default(),
                )
            };
            #[cfg(not(target_arch = "wasm32"))]
            let (folded, precise) = (
                SearchFold::default().fold(text),
                SearchFold::for_query(text) != SearchFold::default(),
            );
            let end = checked_packed_end(start, folded.len());
            if end.is_some() {
                data.push_str(&folded);
                if precise {
                    self.originals.push((id, text.into()));
                }
            }
            end
        };
        let Some(end) = end else {
            ends.push(ends.last().copied().unwrap_or(0));
            return id;
        };
        ends.push(end);
        let mut m = mask(&data[start..]);
        while m != 0 {
            self.masks[id / 64][m.trailing_zeros() as usize] |= 1 << (id % 64);
            m &= m - 1;
        }
        id
    }

    /// Release builder slack before publishing a snapshot to readers.
    pub fn compact(&mut self) {
        if let ArenaText::Owned { data, ends } = &mut self.text {
            data.shrink_to_fit();
            ends.shrink_to_fit();
        }
        self.masks.shrink_to_fit();
        self.originals.shrink_to_fit();
    }

    /// Enables lazy per-letter top-`limit` caching for single-letter ASCII queries (`query()`).
    /// Each letter's `Box<[u32]>` list populates on first single-letter query instead of running
    /// 26 eager full-arena ranking passes at index build time. Other scopes and larger limits
    /// still use full ranking; an exclusion after truncation would lose valid hits.
    pub fn prepare_first_letters(&mut self, limit: usize) {
        self.first_letters = Some(FirstLetters {
            limit,
            slots: Box::new(std::array::from_fn(|_| OnceLock::new())),
        });
    }

    /// Approximate heap bytes owned exclusively by this arena. When backed by
    /// `ArenaText::SharedAscii`, the shared `Arc<PackedPaths>` is accounted by its owner
    /// (e.g. `PathIndex::estimated_bytes_with`) so it is never double-counted.
    pub fn allocated_bytes(&self) -> usize {
        let text_bytes = match &self.text {
            ArenaText::Owned { data, ends } => {
                data.capacity().saturating_add(ends.capacity().saturating_mul(size_of::<u32>()))
            }
            ArenaText::SharedAscii { non_ascii_folded, .. } => non_ascii_folded
                .len()
                .saturating_mul(size_of::<NonAsciiFold>())
                .saturating_add(
                    non_ascii_folded
                        .iter()
                        .map(|r| r.folded.len())
                        .fold(0usize, usize::saturating_add),
                ),
        };
        text_bytes
            .saturating_add(self.masks.capacity().saturating_mul(size_of::<[u64; 64]>()))
            .saturating_add(
                self.originals
                    .capacity()
                    .saturating_mul(size_of::<(usize, Box<str>)>()),
            )
            .saturating_add(
                self.originals
                    .iter()
                    .map(|r| r.1.len())
                    .fold(0usize, usize::saturating_add),
            )
            .saturating_add(self.first_letters.as_ref().map_or(0, |first| {
                size_of_val(first.slots.as_ref()).saturating_add(
                    first
                        .slots
                        .iter()
                        .filter_map(OnceLock::get)
                        .map(|rows| rows.len().saturating_mul(size_of::<u32>()))
                        .fold(0usize, usize::saturating_add),
                )
            }))
    }

    pub fn query(&self, query: &str, limit: usize) -> Vec<usize> {
        if limit == 0 {
            return Vec::new();
        }
        if let [b] = query.trim().as_bytes()
            && b.is_ascii_alphabetic()
            && let Some(first) = &self.first_letters
            && limit <= first.limit
            && u32::try_from(self.row_count()).is_ok()
        {
            let idx = usize::from(b.to_ascii_lowercase() - b'a');
            let rows = first.slots[idx].get_or_init(|| {
                self.ranked(&ASCII_LOWER[idx..idx + 1], first.limit, |_| Some((0, 0)))
                    .into_iter()
                    .map(|id| id as u32)
                    .collect::<Vec<u32>>()
                    .into_boxed_slice()
            });
            return rows[..limit.min(rows.len())]
                .iter()
                .map(|&id| id as usize)
                .collect();
        }
        self.ranked(query, limit, |_| Some((0, 0)))
    }

    /// `context` excludes rows outside the surface's scope, or adds a context boost
    /// and recency tie break. Keep at most 2K candidates even for a one-letter query.
    pub fn ranked(
        &self,
        query: &str,
        limit: usize,
        context: impl Fn(usize) -> Option<(i32, i64)>,
    ) -> Vec<usize> {
        self.ranked_scored(query, limit, context).into_iter().map(|t| t.2).collect()
    }

    /// [`Self::ranked`] with each row's score and recency, best first, so results from
    /// several arenas merge in one order.
    pub fn ranked_scored(
        &self,
        query: &str,
        limit: usize,
        context: impl Fn(usize) -> Option<(i32, i64)>,
    ) -> Vec<(i32, i64, usize)> {
        self.ranked_scored_in(query, limit, usize::MAX, context)
    }

    /// [`Self::ranked_scored`] over each row's first `fields` `\0`-separated fields only (a
    /// surface that matches titles, of rows that hold `title\0project`).
    pub fn ranked_scored_in(
        &self,
        query: &str,
        limit: usize,
        fields: usize,
        context: impl Fn(usize) -> Option<(i32, i64)>,
    ) -> Vec<(i32, i64, usize)> {
        self.rank_fields(query, limit, fields, true, context)
    }

    /// Contiguous matches in the first field (a title). Filter before keeping the best K;
    /// non-contiguous matches must not displace a real title match at the cutoff.
    pub fn ranked_titles(&self, query: &str, limit: usize, context: impl Fn(usize) -> Option<(i32, i64)>) -> Vec<(i32, i64, usize)> {
        self.rank_fields(query, limit, 1, false, context)
    }

    #[inline]
    fn rank_fields(&self, query: &str, limit: usize, fields: usize, allow_fuzzy: bool, context: impl Fn(usize) -> Option<(i32, i64)>) -> Vec<(i32, i64, usize)> {
        self.rank_fields_dyn(query, limit, fields, allow_fuzzy, &context)
    }

    #[inline(never)]
    fn rank_fields_dyn(
        &self,
        query: &str,
        limit: usize,
        fields: usize,
        allow_fuzzy: bool,
        context: &dyn Fn(usize) -> Option<(i32, i64)>,
    ) -> Vec<(i32, i64, usize)> {
        let len = self.row_count();
        let limit = limit.min(len);
        if limit == 0 {
            return Vec::new();
        }
        let raw = query.trim();
        if raw.is_empty() {
            return rank_unfiltered(len, limit, context);
        }
        #[cfg(target_arch = "wasm32")]
        let use_unicode = self.unicode_ops.unwrap_or_else(crate::has_unicode_ops);
        #[cfg(target_arch = "wasm32")]
        let (mode, loose) = (
            SearchFold::for_query_with(raw, use_unicode),
            SearchFold::default().fold_with(raw, use_unicode),
        );
        #[cfg(not(target_arch = "wasm32"))]
        let (mode, loose) = (SearchFold::for_query(raw), SearchFold::default().fold(raw));
        if loose.is_empty() && mode == SearchFold::default() {
            return Vec::new();
        }
        let q = if mode == SearchFold::default() {
            loose.as_str().into()
        } else {
            #[cfg(target_arch = "wasm32")]
            let folded = mode.fold_with(raw, use_unicode);
            #[cfg(not(target_arch = "wasm32"))]
            let folded = mode.fold(raw);
            std::borrow::Cow::Owned(folded)
        };
        if q.is_empty() {
            return rank_unfiltered(len, limit, context);
        }
        let q_bytes = q.as_bytes();
        let q_is_ascii = q.is_ascii();
        let finder = Finder::new(q_bytes);
        let check_originals = mode != SearchFold::default() && !self.originals.is_empty();
        let mut bits = [0usize; 64];
        let mut count = 0;
        let mut m = mask(&loose);
        while m != 0 {
            bits[count] = m.trailing_zeros() as usize;
            count += 1;
            m &= m - 1;
        }
        let mut best = Vec::with_capacity(limit.saturating_mul(2));
        let mut scratch = String::new();
        for (block, masks) in self.masks.iter().enumerate() {
            let mut candidates = u64::MAX;
            for &bit in &bits[..count] {
                candidates &= masks[bit];
                if candidates == 0 {
                    break;
                }
            }
            while candidates != 0 {
                let id = block * 64 + candidates.trailing_zeros() as usize;
                if id >= len {
                    break;
                }
                candidates &= candidates - 1;
                let Some((boost, updated)) = context(id) else {
                    continue;
                };
                // Slice `\0` fields before folding: `SearchFold` and ASCII lowercasing preserve
                // `U+0000` verbatim, and UAX #29 always breaks around control characters.
                let score = match &self.text {
                    ArenaText::Owned { data, ends } => {
                        let hay = if check_originals
                            && let Ok(i) = self.originals.binary_search_by_key(&id, |r| r.0)
                        {
                            let raw_field = prefix_fields(&self.originals[i].1, fields);
                            #[cfg(target_arch = "wasm32")]
                            mode.fold_into_with(raw_field, &mut scratch, use_unicode);
                            #[cfg(not(target_arch = "wasm32"))]
                            mode.fold_into(raw_field, &mut scratch);
                            scratch.as_str()
                        } else {
                            let start = id.checked_sub(1).map_or(0, |prev| ends[prev] as usize);
                            prefix_fields(&data[start..ends[id] as usize], fields)
                        };
                        score_folded(hay, &q, q_is_ascii, &finder, allow_fuzzy)
                    }
                    ArenaText::SharedAscii { paths, non_ascii_folded } => {
                        let raw_hay = paths.at(id);
                        let id32 = u32::try_from(id).ok();
                        if !non_ascii_folded.is_empty()
                            && let Some(id32) = id32
                            && let Ok(i) = non_ascii_folded.binary_search_by_key(&id32, |r| r.id)
                        {
                            let entry = &non_ascii_folded[i];
                            let hay = if mode != SearchFold::default() && entry.precise {
                                let raw_field = prefix_fields(raw_hay, fields);
                                #[cfg(target_arch = "wasm32")]
                                mode.fold_into_with(raw_field, &mut scratch, use_unicode);
                                #[cfg(not(target_arch = "wasm32"))]
                                mode.fold_into(raw_field, &mut scratch);
                                scratch.as_str()
                            } else {
                                prefix_fields(&entry.folded, fields)
                            };
                            score_folded(hay, &q, q_is_ascii, &finder, allow_fuzzy)
                        } else if id32.is_none() && !raw_hay.is_ascii() {
                            #[cfg(target_arch = "wasm32")]
                            let raw_marked = SearchFold::for_query_with(raw_hay, use_unicode)
                                != SearchFold::default();
                            #[cfg(not(target_arch = "wasm32"))]
                            let raw_marked = SearchFold::for_query(raw_hay) != SearchFold::default();
                            let fold_mode = if mode != SearchFold::default() && raw_marked {
                                mode
                            } else {
                                SearchFold::default()
                            };
                            let raw_field = prefix_fields(raw_hay, fields);
                            #[cfg(target_arch = "wasm32")]
                            fold_mode.fold_into_with(raw_field, &mut scratch, use_unicode);
                            #[cfg(not(target_arch = "wasm32"))]
                            fold_mode.fold_into(raw_field, &mut scratch);
                            score_folded(scratch.as_str(), &q, q_is_ascii, &finder, allow_fuzzy)
                        } else if q_is_ascii {
                            // `from_packed` puts every non-ASCII row with `id <= u32::MAX` in `non_ascii_folded`.
                            score_ascii_ci(prefix_fields(raw_hay, fields).as_bytes(), q_bytes, allow_fuzzy)
                        } else {
                            let raw_field = prefix_fields(raw_hay, fields);
                            let hay = if has_ascii_uppercase(raw_field.as_bytes()) {
                                scratch.clear();
                                scratch.push_str(raw_field);
                                scratch.make_ascii_lowercase();
                                scratch.as_str()
                            } else {
                                raw_field
                            };
                            score_folded(hay, &q, false, &finder, allow_fuzzy)
                        }
                    }
                };
                let Some(score) = score else {
                    continue;
                };
                best.push((Reverse(score.saturating_add(boost)), Reverse(updated), id));
                if best.len() == limit * 2 {
                    best.select_nth_unstable(limit);
                    best.truncate(limit);
                }
            }
        }
        best.sort_unstable();
        best.truncate(limit);
        best.into_iter().map(|(Reverse(score), Reverse(updated), id)| (score, updated, id)).collect()
    }

    /// Only visible rows pay for byte maps, never the full list on a key.
    pub fn highlights(source: &str, query: &str) -> Vec<Range<usize>> {
        let mode = SearchFold::for_query(query.trim());
        let hay = mode.fold_with_map(source);
        let needle = mode.fold(query.trim());
        if needle.is_empty() {
            return Vec::new();
        }
        if let Some(pos) = hay.text().find(&needle) {
            return hay
                .source_range(pos..pos + needle.len())
                .into_iter()
                .collect();
        }
        let mut spans: Vec<Range<usize>> = Vec::new();
        if subsequence(hay.text(), &needle, |r| {
            if let Some(r) = hay.source_range(r) {
                if let Some(last) = spans.last_mut()
                    && last.end >= r.start
                {
                    last.end = last.end.max(r.end);
                } else {
                    spans.push(r);
                }
            }
        })
        .is_none()
        {
            spans.clear();
        }
        spans
    }
}

fn rank_unfiltered(
    len: usize,
    limit: usize,
    context: &dyn Fn(usize) -> Option<(i32, i64)>,
) -> Vec<(i32, i64, usize)> {
    let mut best = Vec::with_capacity(limit.saturating_mul(2));
    for id in 0..len {
        let Some((boost, updated)) = context(id) else {
            continue;
        };
        best.push((Reverse(boost), Reverse(updated), id));
        if best.len() == limit * 2 {
            best.select_nth_unstable(limit);
            best.truncate(limit);
        }
    }
    best.sort_unstable();
    best.truncate(limit);
    best.into_iter().map(|(Reverse(score), Reverse(updated), id)| (score, updated, id)).collect()
}

/// Truncates `s` before its `fields`-th `\0` (`0` and `usize::MAX` keep `s`, matching prior `wrapping_sub(1)`).
#[inline]
fn prefix_fields(s: &str, fields: usize) -> &str {
    if fields == 0 || fields == usize::MAX {
        return s;
    }
    let cut = if fields == 1 {
        memchr::memchr(0, s.as_bytes())
    } else {
        memchr::memchr_iter(0, s.as_bytes()).nth(fields - 1)
    };
    cut.map_or(s, |i| &s[..i])
}

#[inline]
fn find_byte_ascii_ci(hay: &[u8], lower: u8, upper: u8) -> Option<usize> {
    if upper == lower { memchr::memchr(lower, hay) } else { memchr::memchr2(lower, upper, hay) }
}

/// First byte offset where ASCII `hay` contains `needle`, ignoring ASCII case.
/// Caller ensures `needle` is ASCII with no uppercase bytes (as produced by `SearchFold`).
#[inline]
fn find_ascii_ci(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let Some((&first, tail)) = needle.split_first() else {
        return Some(0);
    };
    if needle.len() > hay.len() {
        return None;
    }
    let upper = first.to_ascii_uppercase();
    let end = hay.len() - tail.len();
    let mut from = 0;
    while from < end {
        let pos = from + find_byte_ascii_ci(&hay[from..end], first, upper)?;
        if tail.is_empty() || hay[pos + 1..pos + needle.len()].eq_ignore_ascii_case(tail) {
            return Some(pos);
        }
        from = pos + 1;
    }
    None
}

#[inline]
fn score_substring(hay: &[u8], q_len: usize, pos: usize) -> i32 {
    if hay.len() == q_len {
        return 30_000;
    }
    let base = if pos == 0 { 20_000 } else if boundary(hay[pos - 1]) { 15_000 } else { 10_000 };
    base - pos.saturating_mul(2).saturating_add(hay.len()).min(4_999) as i32
}

#[inline]
fn score_folded(hay: &str, q: &str, q_is_ascii: bool, finder: &Finder<'_>, allow_fuzzy: bool) -> Option<i32> {
    let bytes = hay.as_bytes();
    if let Some(pos) = finder.find(bytes) {
        return Some(score_substring(bytes, q.len(), pos));
    }
    if allow_fuzzy { fuzzy(hay, q, q_is_ascii) } else { None }
}

#[inline]
fn score_ascii_ci(hay: &[u8], q: &[u8], allow_fuzzy: bool) -> Option<i32> {
    if let Some(pos) = find_ascii_ci(hay, q) {
        return Some(score_substring(hay, q.len(), pos));
    }
    if allow_fuzzy { fuzzy_ascii_ci(hay, q) } else { None }
}

/// What a row may match loosely: one `\0` field at a time, so a query's letters never gather
/// across fields (`title\0project`).
fn fuzzy(hay: &str, q: &str, q_is_ascii: bool) -> Option<i32> {
    if q_is_ascii {
        return hay
            .as_bytes()
            .split(|&b| b == 0)
            .filter_map(|field| subsequence_ascii(field, q.as_bytes(), |_| ()))
            .max();
    }
    hay.split('\0').filter_map(|field| subsequence(field, q, |_| ())).max()
}

fn fuzzy_ascii_ci(hay: &[u8], q: &[u8]) -> Option<i32> {
    hay.split(|&b| b == 0).filter_map(|field| subsequence_ascii_ci(field, q)).max()
}

#[inline]
fn step_subsequence(score: i32, hay: &[u8], at: usize, gap: usize) -> i32 {
    let bonus = 12
        + if gap == 0 { 16 } else { 0 }
        + if at == 0 || boundary(hay[at - 1]) { 14 } else { 0 };
    score.saturating_add(bonus).saturating_sub(gap.min(1000) as i32)
}

fn subsequence_ascii(hay: &[u8], q: &[u8], mut found: impl FnMut(Range<usize>)) -> Option<i32> {
    if q.len() > hay.len() {
        return None;
    }
    let mut at = 0;
    let mut score = 1000i32;
    for &b in q {
        let gap = memchr::memchr(b, &hay[at..])?;
        at += gap;
        score = step_subsequence(score, hay, at, gap);
        found(at..at + 1);
        at += 1;
    }
    Some(score.min(4999))
}

fn subsequence_ascii_ci(hay: &[u8], q: &[u8]) -> Option<i32> {
    if q.len() > hay.len() {
        return None;
    }
    let mut at = 0;
    let mut score = 1000i32;
    for &b in q {
        let gap = find_byte_ascii_ci(&hay[at..], b, b.to_ascii_uppercase())?;
        at += gap;
        score = step_subsequence(score, hay, at, gap);
        at += 1;
    }
    Some(score.min(4999))
}

fn subsequence(hay: &str, q: &str, mut found: impl FnMut(Range<usize>)) -> Option<i32> {
    let bytes = hay.as_bytes();
    if q.is_ascii() {
        return subsequence_ascii(bytes, q.as_bytes(), found);
    }
    let mut at = 0;
    let mut score = 1000i32;
    for c in q.chars() {
        let gap = hay[at..].find(c)?;
        at += gap;
        score = step_subsequence(score, bytes, at, gap);
        found(at..at + c.len_utf8());
        at += c.len_utf8();
    }
    Some(score.min(4999))
}
