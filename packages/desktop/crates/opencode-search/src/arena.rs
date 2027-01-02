use std::cmp::Reverse;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

use memchr::memmem::Finder;

use crate::loose::{Needle, separator};
use crate::packed_paths::PackedPaths;
use crate::{SearchFold, checked_packed_end};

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

/// The rows one ranking found its query may match, one bit each (a row whose looser tiers it
/// skipped counts), so a ranking of a query that extends it looks at no others.
#[derive(Default)]
pub struct Narrowed {
    query: Box<str>,
    fields: usize,
    fuzzy: bool,
    rows: Box<[u64]>,
}

impl Narrowed {
    /// Heap bytes it holds: one bit per row of its arena.
    pub fn allocated_bytes(&self) -> usize {
        self.query.len().saturating_add(self.rows.len().saturating_mul(size_of::<u64>()))
    }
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
        self.rank_fields(query, limit, fields, true, context, None)
    }

    /// Contiguous matches in the first field (a title). Filter before keeping the best K;
    /// non-contiguous matches must not displace a real title match at the cutoff.
    pub fn ranked_titles(&self, query: &str, limit: usize, context: impl Fn(usize) -> Option<(i32, i64)>) -> Vec<(i32, i64, usize)> {
        self.rank_fields(query, limit, 1, false, context, None)
    }

    /// [`Self::ranked_scored_in`] that ranks only the rows `narrowed` kept when `query` extends
    /// the query it kept them for, as each key typed does, and keeps this query's for the next.
    /// `narrowed` belongs to one surface: the same `context` fills and reads it.
    pub fn ranked_scored_in_narrowed(&self, query: &str, limit: usize, fields: usize, context: impl Fn(usize) -> Option<(i32, i64)>, narrowed: &mut Narrowed) -> Vec<(i32, i64, usize)> {
        self.rank_fields(query, limit, fields, true, context, Some(narrowed))
    }

    /// [`Self::ranked_titles`], narrowed as [`Self::ranked_scored_in_narrowed`] is.
    pub fn ranked_titles_narrowed(&self, query: &str, limit: usize, context: impl Fn(usize) -> Option<(i32, i64)>, narrowed: &mut Narrowed) -> Vec<(i32, i64, usize)> {
        self.rank_fields(query, limit, 1, false, context, Some(narrowed))
    }

    #[inline]
    fn rank_fields(&self, query: &str, limit: usize, fields: usize, allow_fuzzy: bool, context: impl Fn(usize) -> Option<(i32, i64)>, narrowed: Option<&mut Narrowed>) -> Vec<(i32, i64, usize)> {
        self.rank_fields_dyn(query, limit, fields, allow_fuzzy, &context, narrowed)
    }

    #[inline(never)]
    fn rank_fields_dyn(
        &self,
        query: &str,
        limit: usize,
        fields: usize,
        allow_fuzzy: bool,
        context: &dyn Fn(usize) -> Option<(i32, i64)>,
        mut narrowed: Option<&mut Narrowed>,
    ) -> Vec<(i32, i64, usize)> {
        let len = self.row_count();
        // What the last query kept, taken so a query this one doesn't extend never reads it.
        let prior = narrowed.as_deref_mut().map(std::mem::take);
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
        let needle = Needle::new(&q);
        // Every row a query matches holds the letters of any query it extends, run together or
        // apart, so only what the shorter one may have matched needs ranking again. Unmarked
        // queries only: a marked one compares against differently folded rows.
        let key = (mode == SearchFold::default()).then(|| (q.to_string(), fields, allow_fuzzy));
        let prior = prior.filter(|p| p.rows.len() == self.masks.len() && key.as_ref().is_some_and(|(q, f, z)| *f == p.fields && *z == p.fuzzy && !p.query.is_empty() && q.starts_with(&*p.query)));
        let mut kept = match (&key, &narrowed) {
            (Some(_), Some(_)) => vec![0u64; self.masks.len()],
            _ => Vec::new(),
        };
        let check_originals = mode != SearchFold::default() && !self.originals.is_empty();
        let mut bits = [0usize; 64];
        let mut count = 0;
        // Separators don't narrow the rows: `blood mo` still finds `blood-motion`.
        let mut m = loose.bytes().filter(|&b| !separator(b)).fold(0, |m, b| m | byte_bit(b));
        while m != 0 {
            bits[count] = m.trailing_zeros() as usize;
            count += 1;
            m &= m - 1;
        }
        let mut best = Vec::with_capacity(limit.saturating_mul(2));
        let mut scratch = String::new();
        // The least score of the `limit` best rows kept so far.
        let mut floor = i32::MIN;
        for (block, masks) in self.masks.iter().enumerate() {
            let mut candidates = prior.as_ref().map_or(u64::MAX, |p| p.rows[block]);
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
                let row_floor = floor.saturating_sub(boost);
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
                        needle.score(hay, &q, finder.find(hay.as_bytes()), allow_fuzzy, row_floor)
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
                            needle.score(hay, &q, finder.find(hay.as_bytes()), allow_fuzzy, row_floor)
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
                            needle.score(scratch.as_str(), &q, finder.find(scratch.as_bytes()), allow_fuzzy, row_floor)
                        } else if q_is_ascii {
                            // `from_packed` puts every non-ASCII row with `id <= u32::MAX` in `non_ascii_folded`.
                            needle.score_ascii_ci(prefix_fields(raw_hay, fields).as_bytes(), q_bytes, allow_fuzzy, row_floor)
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
                            needle.score(hay, &q, finder.find(hay.as_bytes()), allow_fuzzy, row_floor)
                        }
                    }
                };
                let Some(score) = score else {
                    continue;
                };
                if let Some(word) = kept.get_mut(block) {
                    *word |= 1 << (id % 64);
                }
                let score = score.saturating_add(boost);
                if score < floor {
                    continue;
                }
                best.push((Reverse(score), Reverse(updated), id));
                if best.len() == limit * 2 {
                    best.select_nth_unstable(limit);
                    best.truncate(limit);
                    floor = best.iter().map(|e| e.0.0).min().unwrap_or(i32::MIN);
                }
            }
        }
        if let (Some(n), Some((query, fields, fuzzy))) = (narrowed, key)
            && !kept.is_empty()
        {
            *n = Narrowed { query: query.into_boxed_str(), fields, fuzzy, rows: kept.into_boxed_slice() };
        }
        best.sort_unstable();
        best.truncate(limit);
        best.into_iter().map(|(Reverse(score), Reverse(updated), id)| (score, updated, id)).collect()
    }

    /// Only visible rows pay for byte maps, never the full list on a key.
    pub fn highlights(source: &str, query: &str) -> Vec<Range<usize>> {
        crate::loose::spans(source, query, true)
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
