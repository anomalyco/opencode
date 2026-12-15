//! How one folded row scores against one folded query: the query as written, then blind to
//! separators (`bloodmo` and `blood mo` find `blood-motion`), then each of its words anywhere,
//! then (where a surface allows it) its letters in order. Each tier scores below the last, so a
//! looser match never outranks a tighter one of the same row.

use std::ops::Range;

use crate::SearchFold;

/// The least score of a row that holds the query as a substring: a subsequence scores less.
pub const SUBSTRING: i32 = 5_000;

/// What [`Needle::score`] gives a row whose looser tiers it skipped: it may match, but scores
/// less than the rows already kept.
pub(crate) const UNSCORED: i32 = i32::MIN;

/// The most a match with separators skipped or words apart scores; one as written scores more.
const LOOSE_MAX: i32 = 6_800;

/// What splits words in a title, a folder or a query. All ASCII, so a byte test never lands
/// inside a multi-byte character.
#[inline]
pub(crate) fn separator(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'/' | b'\\' | b'-' | b'_' | b'.' | b':' | b',' | b'+')
}

#[inline]
pub(crate) fn boundary(c: u8) -> bool {
    separator(c) || c == 0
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
fn score_compact(bytes: &[u8], start: usize) -> i32 {
    let base = if start == 0 { LOOSE_MAX } else if boundary(bytes[start - 1]) { 6_600 } else { 6_400 };
    base - start.saturating_mul(2).saturating_add(bytes.len()).min(1_299) as i32
}

/// A folded query, taken apart once for every row it meets.
pub(crate) struct Needle {
    /// The query with its separators taken out (`blood mo` → `bloodmo`).
    pub(crate) compact: String,
    /// Its words, when it has more than one.
    words: Vec<String>,
    /// Whether `compact` differs from the query, so a row without separators may still match it.
    split: bool,
}

impl Needle {
    pub(crate) fn new(q: &str) -> Self {
        let mut words: Vec<String> = q.split(|c: char| c.is_ascii() && separator(c as u8)).filter(|w| !w.is_empty()).map(str::to_owned).collect();
        let compact = words.concat();
        let split = compact.len() != q.len();
        words.dedup();
        if words.len() < 2 {
            words.clear();
        }
        Self { compact, words, split }
    }

    /// The row's score, or `None` when it doesn't match. `exact` is where the query as written
    /// first occurs in `hay`, if it does. A looser tier that can't reach `floor` is skipped: a
    /// ranking whose kept rows all score more than it can never keep this one.
    pub(crate) fn score(&self, hay: &str, q: &str, exact: Option<usize>, fuzzy: bool, floor: i32) -> Option<i32> {
        if let Some(pos) = exact {
            return Some(score_substring(hay.as_bytes(), q.len(), pos));
        }
        if self.compact.is_empty() {
            return None;
        }
        if floor > LOOSE_MAX {
            return Some(UNSCORED);
        }
        let skipped = fuzzy && floor >= SUBSTRING;
        let fuzzy = fuzzy && !skipped;
        // Per `\0` field, so a match never runs from a title into its project.
        let mut best: Option<i32> = None;
        for field in hay.split('\0') {
            let score = self.field(field, fuzzy);
            if score > best {
                best = score;
            }
        }
        if best.is_none() && skipped {
            return Some(UNSCORED);
        }
        best
    }

    /// Zero-copy ASCII case-insensitive [`Self::score`] for `SharedAscii` arena rows. Caller
    /// ensures `hay` is ASCII and `q` (and therefore `self`) is lowercase ASCII.
    pub(crate) fn score_ascii_ci(&self, hay: &[u8], q: &[u8], fuzzy: bool, floor: i32) -> Option<i32> {
        if let Some(pos) = find_ascii_ci(hay, q) {
            return Some(score_substring(hay, q.len(), pos));
        }
        if self.compact.is_empty() {
            return None;
        }
        if floor > LOOSE_MAX {
            return Some(UNSCORED);
        }
        let skipped = fuzzy && floor >= SUBSTRING;
        let fuzzy = fuzzy && !skipped;
        let mut best: Option<i32> = None;
        for field in hay.split(|&b| b == 0) {
            let score = self.field_ascii_ci(field, fuzzy);
            if score > best {
                best = score;
            }
        }
        if best.is_none() && skipped {
            return Some(UNSCORED);
        }
        best
    }

    fn field(&self, hay: &str, fuzzy: bool) -> Option<i32> {
        let bytes = hay.as_bytes();
        if (self.split || bytes.iter().copied().any(separator))
            && let Some(span) = compact_find(bytes, self.compact.as_bytes())
        {
            return Some(score_compact(bytes, span.start));
        }
        if !self.words.is_empty() && self.words.iter().all(|w| memchr::memmem::find(bytes, w.as_bytes()).is_some()) {
            return Some(6_000 - hay.len().min(899) as i32);
        }
        if fuzzy {
            return subsequence(hay, &self.compact, |_| ());
        }
        None
    }

    fn field_ascii_ci(&self, bytes: &[u8], fuzzy: bool) -> Option<i32> {
        if (self.split || bytes.iter().copied().any(separator))
            && let Some(span) = compact_find_ascii_ci(bytes, self.compact.as_bytes())
        {
            return Some(score_compact(bytes, span.start));
        }
        if !self.words.is_empty() && self.words.iter().all(|w| find_ascii_ci(bytes, w.as_bytes()).is_some()) {
            return Some(6_000 - bytes.len().min(899) as i32);
        }
        if fuzzy {
            return subsequence_ascii_ci(bytes, self.compact.as_bytes());
        }
        None
    }

    /// Where the query matches `hay` (folded), as `score` found it: each range in `hay`'s bytes.
    fn spans(&self, hay: &str, q: &str, fuzzy: bool) -> Vec<Range<usize>> {
        if let Some(pos) = hay.find(q) {
            return std::iter::once(pos..pos + q.len()).collect();
        }
        if self.compact.is_empty() {
            return Vec::new();
        }
        let bytes = hay.as_bytes();
        if let Some(span) = compact_find(bytes, self.compact.as_bytes()) {
            // One range per run of letters, leaving the separators between them unlit.
            let mut out: Vec<Range<usize>> = Vec::new();
            let mut at = span.start;
            while at < span.end {
                while at < span.end && separator(bytes[at]) {
                    at += 1;
                }
                let start = at;
                while at < span.end && !separator(bytes[at]) {
                    at += 1;
                }
                if start < at {
                    out.push(start..at);
                }
            }
            return out;
        }
        if !self.words.is_empty() {
            let found: Option<Vec<Range<usize>>> = self.words.iter().map(|w| hay.find(w.as_str()).map(|p| p..p + w.len())).collect();
            if let Some(mut found) = found {
                found.sort_unstable_by_key(|r| r.start);
                return found;
            }
        }
        let mut out: Vec<Range<usize>> = Vec::new();
        if !fuzzy {
            return out;
        }
        if subsequence(hay, &self.compact, |r| match out.last_mut() {
            Some(last) if last.end >= r.start => last.end = last.end.max(r.end),
            _ => out.push(r),
        })
        .is_none()
        {
            out.clear();
        }
        out
    }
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

/// The first place `needle` occurs in `hay` when `hay`'s separators are skipped: the range runs
/// from its first matched byte to the end of its last.
pub(crate) fn compact_find(hay: &[u8], needle: &[u8]) -> Option<Range<usize>> {
    let (&first, rest) = needle.split_first()?;
    'start: for start in memchr::memchr_iter(first, hay) {
        let mut at = start + 1;
        for &n in rest {
            while at < hay.len() && separator(hay[at]) {
                at += 1;
            }
            if at >= hay.len() {
                // No later start has more of `hay` left to match.
                return None;
            }
            if hay[at] != n {
                continue 'start;
            }
            at += 1;
        }
        return Some(start..at);
    }
    None
}

/// ASCII case-insensitive [`compact_find`]. Caller ensures `needle` has no uppercase ASCII bytes.
fn compact_find_ascii_ci(hay: &[u8], needle: &[u8]) -> Option<Range<usize>> {
    let (&first, rest) = needle.split_first()?;
    let upper = first.to_ascii_uppercase();
    let mut from = 0;
    'start: while let Some(rel) = find_byte_ascii_ci(&hay[from..], first, upper) {
        let start = from + rel;
        from = start + 1;
        let mut at = start + 1;
        for &n in rest {
            while at < hay.len() && separator(hay[at]) {
                at += 1;
            }
            if at >= hay.len() {
                return None;
            }
            if hay[at].to_ascii_lowercase() != n {
                continue 'start;
            }
            at += 1;
        }
        return Some(start..at);
    }
    None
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
    Some(score.min(SUBSTRING - 1))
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
    Some(score.min(SUBSTRING - 1))
}

/// `q`'s characters in order in `hay`: consecutive ones and ones at a word's start score more.
pub(crate) fn subsequence(hay: &str, q: &str, mut found: impl FnMut(Range<usize>)) -> Option<i32> {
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
    Some(score.min(SUBSTRING - 1))
}

/// How well `hay` matches `query`, both folded as a search arena folds them (`None`: it doesn't):
/// at least [`SUBSTRING`] when it holds the query, its words or its letters run together;
/// below it when only `fuzzy` lets the query's letters match in order.
pub fn score(hay: &str, query: &str, fuzzy: bool) -> Option<i32> {
    let raw = query.trim();
    let mode = SearchFold::for_query(raw);
    let q = mode.fold(raw);
    if q.is_empty() {
        return None;
    }
    let hay = mode.fold(hay);
    Needle::new(&q).score(&hay, &q, memchr::memmem::find(hay.as_bytes(), q.as_bytes()), fuzzy, i32::MIN)
}

/// The byte ranges of `source` to light for `query`, as [`score`] matched it: nothing when it
/// doesn't, or when only `fuzzy` would let its letters match in order. Only visible rows pay
/// for the byte maps, never the full list on a key.
pub fn spans(source: &str, query: &str, fuzzy: bool) -> Vec<Range<usize>> {
    let mode = SearchFold::for_query(query.trim());
    let needle = mode.fold(query.trim());
    if needle.is_empty() {
        return Vec::new();
    }
    let hay = mode.fold_with_map(source);
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in Needle::new(&needle).spans(hay.text(), &needle, fuzzy) {
        if let Some(r) = hay.source_range(r) {
            match out.last_mut() {
                Some(last) if last.end >= r.start => last.end = last.end.max(r.end),
                _ => out.push(r),
            }
        }
    }
    out
}
