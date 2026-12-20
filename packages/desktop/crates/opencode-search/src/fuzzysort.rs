//! fuzzysort 3.0.2, the matcher Desktop's lists filter with (`packages/ui/src/hooks/list-machine.ts:337-351`:
//! `fuzzysort.go(needle, items, { keys })`), ported line for line from `fuzzysort.js` so a query finds what
//! Desktop's finds and ranks it the same, ties included: results come out of the same binary heap
//! (`fastpriorityqueue`) Desktop's do. Strings are matched as JavaScript sees them, in UTF-16 units,
//! with Latin accents taken off first (`remove_accents`).

use std::borrow::Cow;

use icu_normalizer::DecomposingNormalizerBorrowed;
use icu_properties::CodePointMapData;
use icu_properties::props::Script;

const NEG: f64 = f64::NEG_INFINITY;

/// A target made ready (`prepare`): its lowercased units, which letters it holds, and where each
/// next word starts (`_nextBeginningIndexes`).
#[derive(Clone, Debug, Default)]
pub struct Target {
    lower: Vec<u16>,
    bitflags: u32,
    next: Vec<usize>,
    /// `!target`: an empty key, which matches nothing (`noTarget`).
    empty: bool,
}

impl Target {
    pub fn new(target: &str) -> Self {
        let info = lower_info(target);
        Target { lower: info.codes, bitflags: info.bitflags, next: next_beginnings(target), empty: target.is_empty() }
    }
}

/// `prepareSearch`: the trimmed query, and each distinct word of it when it holds a space.
struct Search {
    /// `_lower`.
    lower: Vec<u16>,
    /// `lowerCodes`.
    codes: Vec<u16>,
    contains_space: bool,
    bitflags: u32,
    spaces: Vec<Search>,
}

impl Search {
    fn new(search: &str) -> Self {
        let search = search.trim_matches(js_space);
        let info = lower_info(search);
        let mut spaces = Vec::new();
        if info.contains_space {
            let mut words: Vec<&str> = Vec::new();
            for word in search.split(js_space).filter(|w| !w.is_empty()) {
                if !words.contains(&word) {
                    words.push(word);
                }
            }
            spaces = words
                .into_iter()
                .map(|word| {
                    let i = lower_info(word);
                    // `_lower` is the word lowercased with its accents kept, as fuzzysort has it.
                    let lower = if word.is_ascii() {
                        i.codes.clone()
                    } else {
                        word.to_lowercase().encode_utf16().collect()
                    };
                    Search { lower, codes: i.codes, contains_space: false, bitflags: 0, spaces: Vec::new() }
                })
                .collect();
        }
        Search { lower: info.codes.clone(), codes: info.codes, contains_space: info.contains_space, bitflags: info.bitflags, spaces }
    }
}

/// Reusable scratch buffers shared across every candidate in one `go` call.
#[derive(Default)]
struct MatchScratch {
    simple: Vec<usize>,
    matches: Vec<usize>,
}

/// Reusable scratch buffers across candidates and keys in `go`.
#[derive(Default)]
struct Scratch {
    matcher: MatchScratch,
    scores: Vec<f64>,
    best: Vec<f64>,
    shares: Vec<f64>,
    next: Vec<usize>,
}

/// Summary of a non-empty `strict` match, keeping only what `spaces` and `go` inspect.
#[derive(Clone, Copy)]
struct StrictHit {
    score: f64,
    first: usize,
    last: usize,
    contiguous: bool,
}

/// Whether `spaces` is still borrowing `Target::next` or writing into `Scratch::next`.
#[derive(Clone, Copy)]
enum NextState {
    Borrowed,
    Rewritten,
}

/// `go(search, targets, { keys })`: which objects (each its keys' targets) the query finds, best first.
/// An empty query finds none (`noResults`); the lists don't filter then.
pub fn go(search: &str, objects: &[&[Target]]) -> Vec<usize> {
    if search.is_empty() {
        return Vec::new();
    }
    let s = Search::new(search);
    let mut q = Queue::default();
    let mut scratch = Scratch::default();
    'outer: for (i, keys) in objects.iter().enumerate() {
        let flags = keys.iter().filter(|t| !t.empty).fold(0, |f, t| f | t.bitflags);
        if s.bitflags & flags != s.bitflags {
            continue;
        }
        scratch.best.clear();
        scratch.best.resize(s.spaces.len(), NEG);
        scratch.scores.clear();
        for t in keys.iter() {
            if t.empty {
                scratch.scores.push(NEG);
                continue;
            }
            let Some(hit_score) = algorithm(&s, t, s.contains_space, &mut scratch) else {
                scratch.scores.push(NEG);
                continue;
            };
            if s.contains_space {
                for (b, &p) in scratch.best.iter_mut().zip(&scratch.shares) {
                    if p > -1000.0 && *b > NEG {
                        let tmp = (*b + p) / 4.0;
                        if tmp > *b {
                            *b = tmp;
                        }
                    }
                    if p > *b {
                        *b = p;
                    }
                }
            }
            scratch.scores.push(hit_score);
        }
        let score = if s.contains_space {
            if scratch.best.contains(&NEG) {
                continue 'outer;
            }
            scratch.best.iter().sum()
        } else {
            if scratch.scores.iter().all(|s| *s == NEG) {
                continue;
            }
            let mut score = NEG;
            for &r in &scratch.scores {
                if r > -1000.0 && score > NEG {
                    let tmp = (score + r) / 4.0;
                    if tmp > score {
                        score = tmp;
                    }
                }
                if r > score {
                    score = r;
                }
            }
            score
        };
        q.add((score, i));
    }
    let mut out = vec![0; q.len];
    for slot in out.iter_mut().rev() {
        *slot = q.poll().map_or(0, |(_, i)| i);
    }
    out
}

/// `algorithm` with `allowSpaces` false: a query with a space goes word by word
/// (`algorithmSpaces`), writing each word's share into `scratch.shares` when `partial`.
fn algorithm(s: &Search, t: &Target, partial: bool, scratch: &mut Scratch) -> Option<f64> {
    if s.contains_space {
        return spaces(s, t, partial, scratch);
    }
    strict(s, t, &t.next, &mut scratch.matcher).map(|hit| hit.score)
}

/// The next word start after `i`; past the end, the end (JavaScript's `undefined` there).
fn nx(next: &[usize], i: usize, end: usize) -> usize {
    next.get(i).copied().unwrap_or(end)
}

/// `algorithm`'s body: the query's letters in order, then a stricter pass that only takes runs and
/// word starts, then a substring, scored as fuzzysort scores them.
fn strict(s: &Search, t: &Target, next: &[usize], scratch: &mut MatchScratch) -> Option<StrictHit> {
    let (q, h) = (&s.codes[..], &t.lower[..]);
    let (slen, tlen) = (q.len(), h.len());
    if slen == 0 || tlen == 0 {
        return None;
    }
    scratch.simple.clear();
    scratch.simple.reserve(slen);
    let (mut si, mut ti) = (0, 0);
    loop {
        if q[si] == h[ti] {
            scratch.simple.push(ti);
            si += 1;
            if si == slen {
                break;
            }
        }
        ti += 1;
        if ti >= tlen {
            return None;
        }
    }

    let first_simple = scratch.simple[0];
    let mut si = 0;
    let mut success = false;
    scratch.matches.clear();
    scratch.matches.reserve(slen);
    let mut ti = if first_simple == 0 {
        0
    } else {
        nx(next, first_simple - 1, tlen)
    };
    let mut backtrack = 0;
    if ti != tlen {
        loop {
            if ti >= tlen {
                if si == 0 {
                    break;
                }
                backtrack += 1;
                if backtrack > 200 {
                    break;
                }
                si -= 1;
                let last = scratch.matches.pop().unwrap_or(0);
                ti = nx(next, last, tlen);
            } else if q[si] == h[ti] {
                scratch.matches.push(ti);
                si += 1;
                if si == slen {
                    success = true;
                    break;
                }
                ti += 1;
            } else {
                ti = nx(next, ti, tlen);
            }
        }
    }

    let mut sub = if slen <= 1 {
        None
    } else {
        index_of(h, &s.lower, first_simple)
    };
    let is_sub = sub.is_some();
    let mut is_sub_begin = sub.is_some_and(|i| i == 0 || nx(next, i - 1, tlen) == i);
    if let Some(found) = sub
        && !is_sub_begin
    {
        let mut i = 0;
        while let Some(&step) = next.get(i) {
            if i > found && h.get(i..).is_some_and(|tail| tail.starts_with(q)) {
                sub = Some(i);
                is_sub_begin = true;
                break;
            }
            i = step;
        }
    }

    let finish_score = |mut score: f64, groups: f64, first: usize, last: usize| {
        let unmatched = last as f64 - first as f64 - (slen - 1) as f64;
        score -= (12.0 + unmatched) * groups;
        if first != 0 {
            score -= (first * first) as f64 * 0.2;
        }
        if !success {
            score *= 1000.0;
        } else {
            let mut unique = 1;
            let mut i = nx(next, 0, tlen);
            while i < tlen {
                unique += 1;
                i = nx(next, i, tlen);
            }
            if unique > 24 {
                score *= ((unique - 24) * 10) as f64;
            }
        }
        let longer = (tlen as f64 - slen as f64) / 2.0;
        score -= longer;
        let bonus = 1.0 + (slen * slen) as f64;
        if is_sub {
            score /= bonus;
        }
        if is_sub_begin {
            score /= bonus;
        }
        score - longer
    };

    let sub_hit = match (success, sub) {
        (false, Some(at)) => Some(at),
        (true, Some(at)) if is_sub_begin => Some(at),
        _ => None,
    };
    if let Some(at) = sub_hit {
        let last = at + slen - 1;
        return Some(StrictHit {
            score: finish_score(0.0, 0.0, at, last),
            first: at,
            last,
            contiguous: true,
        });
    }
    let best: &[usize] = if success {
        &scratch.matches
    } else {
        &scratch.simple
    };
    let mut score = 0.0;
    let mut groups = 0.0;
    let mut contiguous = true;
    for w in best.windows(2) {
        let &[prev, curr] = w else {
            continue;
        };
        if curr as isize - prev as isize != 1 {
            score -= curr as f64;
            groups += 1.0;
            contiguous = false;
        }
    }
    let first = best.first().copied().unwrap_or(0);
    let last = best.last().copied().unwrap_or(0);
    Some(StrictHit {
        score: finish_score(score, groups, first, last),
        first,
        last,
        contiguous,
    })
}

/// `algorithmSpaces`: each word in turn, a run ending a word's match counting as a word start for
/// the next, docked when a word lands before the last; the whole query as one substring wins when
/// it scores better. `partial` lets some words miss and reports each word's share in `scratch.shares`.
fn spaces(s: &Search, t: &Target, partial: bool, scratch: &mut Scratch) -> Option<f64> {
    let n = s.spaces.len();
    let mut next_state = NextState::Borrowed;
    scratch.shares.clear();
    scratch.shares.resize(n, NEG);
    let (mut score, mut first, mut any) = (0.0, 0usize, false);
    for (i, word) in s.spaces.iter().enumerate() {
        let cur_next: &[usize] = match next_state {
            NextState::Borrowed => &t.next,
            NextState::Rewritten => &scratch.next,
        };
        let Some(hit) = strict(word, t, cur_next, &mut scratch.matcher) else {
            if partial {
                continue;
            }
            return None;
        };
        any = true;
        if i != n - 1 && hit.contiguous {
            let begin = hit.last + 1;
            if let Some(replace) = cur_next.get(hit.last).copied()
                && replace != begin
            {
                if matches!(next_state, NextState::Borrowed) {
                    scratch.next.clone_from(&t.next);
                    next_state = NextState::Rewritten;
                }
                for slot in scratch.next[..begin]
                    .iter_mut()
                    .rev()
                    .take_while(|s| **s == replace)
                {
                    *slot = begin;
                }
            }
        }
        let share = hit.score / n as f64;
        score += share;
        scratch.shares[i] = share;
        if hit.first < first {
            score -= (first - hit.first) as f64 * 2.0;
        }
        first = hit.first;
    }
    if partial && !any {
        return None;
    }
    if let Some(whole) = strict(s, t, &t.next, &mut scratch.matcher)
        && whole.score > score
    {
        if partial {
            scratch.shares.fill(whole.score / n as f64);
        }
        return Some(whole.score);
    }
    Some(score)
}

/// `String.prototype.indexOf` over UTF-16 units.
fn index_of(h: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(h.len()));
    }
    (from..=h.len().checked_sub(needle.len())?).find(|&i| h[i..].starts_with(needle))
}

struct LowerInfo {
    codes: Vec<u16>,
    bitflags: u32,
    contains_space: bool,
}

/// `prepareLowerInfo`: accents off, lowercased, and a bit for each letter, digits, other ASCII and
/// anything else it holds (a space sets none).
fn lower_info(s: &str) -> LowerInfo {
    let (mut bitflags, mut contains_space) = (0u32, false);
    if s.is_ascii() {
        let mut codes = Vec::with_capacity(s.len());
        for &b in s.as_bytes() {
            let c = b.to_ascii_lowercase();
            codes.push(u16::from(c));
            if c == b' ' {
                contains_space = true;
                continue;
            }
            let bit = match c {
                b'a'..=b'z' => u32::from(c - b'a'),
                b'0'..=b'9' => 26,
                _ => 30,
            };
            bitflags |= 1 << bit;
        }
        return LowerInfo { codes, bitflags, contains_space };
    }
    let lower = remove_accents(s).to_lowercase();
    let mut codes = Vec::with_capacity(lower.len());
    for c in lower.encode_utf16() {
        codes.push(c);
        if c == 32 {
            contains_space = true;
            continue;
        }
        let bit = match c {
            97..=122 => u32::from(c - 97),
            48..=57 => 26,
            0..=127 => 30,
            _ => 31,
        };
        bitflags |= 1 << bit;
    }
    LowerInfo { codes, bitflags, contains_space }
}

/// `prepareNextBeginningIndexes`: for each unit, where the next word starts (an uppercase letter
/// after a non-uppercase one, or a change between alphanumeric and not), or the end.
fn next_beginnings(target: &str) -> Vec<usize> {
    let (mut was_upper, mut was_alnum) = (false, false);
    if target.is_ascii() {
        let bytes = target.as_bytes();
        let len = bytes.len();
        let mut next = Vec::with_capacity(len);
        for (i, &b) in bytes.iter().enumerate() {
            let upper = b.is_ascii_uppercase();
            let alnum = b.is_ascii_alphanumeric();
            if (upper && !was_upper) || !was_alnum || !alnum {
                next.resize(i, i);
            }
            was_upper = upper;
            was_alnum = alnum;
        }
        next.resize(len, len);
        return next;
    }
    let stripped = remove_accents(target);
    let mut next = Vec::with_capacity(stripped.len());
    let mut len = 0usize;
    for (i, c) in stripped.encode_utf16().enumerate() {
        let upper = (65..=90).contains(&c);
        let alnum = upper || (97..=122).contains(&c) || (48..=57).contains(&c);
        if (upper && !was_upper) || !was_alnum || !alnum {
            next.resize(i, i);
        }
        was_upper = upper;
        was_alnum = alnum;
        len = i + 1;
    }
    next.resize(len, len);
    next
}

/// `remove_accents`: Latin runs decomposed (NFD), then U+0300-U+036F dropped.
fn remove_accents(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        return Cow::Borrowed(s);
    }
    let script = CodePointMapData::<Script>::new();
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let (mut out, mut run) = (String::with_capacity(s.len()), String::new());
    for c in s.chars() {
        if script.get(c) == Script::Latin {
            run.push(c);
            continue;
        }
        if !run.is_empty() {
            out.push_str(&nfd.normalize(&run));
            run.clear();
        }
        out.push(c);
    }
    out.push_str(&nfd.normalize(&run));
    out.retain(|c| !('\u{300}'..='\u{36f}').contains(&c));
    Cow::Owned(out)
}

/// JavaScript's `\s` (and `trim`'s whitespace): Unicode spaces and the byte order mark.
fn js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// fuzzysort's `fastpriorityqueue`: a min-heap on the score, whose order for equal scores is the
/// order Desktop's results take.
#[derive(Default)]
struct Queue {
    e: Vec<(f64, usize)>,
    len: usize,
}

impl Queue {
    fn add(&mut self, r: (f64, usize)) {
        let mut a = self.len;
        if a < self.e.len() {
            self.e[a] = r;
        } else {
            self.e.push(r);
        }
        self.len += 1;
        while a > 0 {
            let v = (a - 1) >> 1;
            if r.0 >= self.e[v].0 {
                break;
            }
            self.e[a] = self.e[v];
            a = v;
        }
        self.e[a] = r;
    }

    fn poll(&mut self) -> Option<(f64, usize)> {
        if self.len == 0 {
            return None;
        }
        let top = self.e[0];
        self.len -= 1;
        self.e[0] = self.e[self.len];
        let v = self.e[0];
        let (mut a, mut c) = (0, 1);
        while c < self.len {
            let s = c + 1;
            a = c;
            if s < self.len && self.e[s].0 < self.e[c].0 {
                a = s;
            }
            self.e[(a - 1) >> 1] = self.e[a];
            c = 1 + (a << 1);
        }
        while a > 0 {
            let f = (a - 1) >> 1;
            if v.0 >= self.e[f].0 {
                break;
            }
            self.e[a] = self.e[f];
            a = f;
        }
        self.e[a] = v;
        Some(top)
    }
}

/// `rankSessionTitle` (`composer/session-match.ts`): 0 for the whole title, 1 when the title starts
/// with the query, 2 when a later word does; each query word must start consecutive title words,
/// ignoring case, and a trailing space asks for one more word.
pub fn rank_session_title(title: &str, query: &str) -> Option<u8> {
    if title.is_ascii() && query.is_ascii() {
        if title.eq_ignore_ascii_case(query) {
            return Some(0);
        }
        let mut title_iter = title.split(js_space).filter(|w| !w.is_empty());
        let mut start = 0usize;
        while title_iter.clone().next().is_some() {
            let mut t = title_iter.clone();
            if query.split(' ').all(|w| {
                t.next().is_some_and(|cand| {
                    cand.as_bytes().get(..w.len()).is_some_and(|head| head.eq_ignore_ascii_case(w.as_bytes()))
                })
            }) {
                return Some(if start == 0 { 1 } else { 2 });
            }
            title_iter.next();
            start += 1;
        }
        return None;
    }
    let lower = title.to_lowercase();
    let query = query.to_lowercase();
    if lower == query {
        return Some(0);
    }
    let words: Vec<&str> = query.split(' ').collect();
    let titles: Vec<&str> = lower.split(js_space).filter(|w| !w.is_empty()).collect();
    let start = (0..titles.len()).find(|&start| words.iter().enumerate().all(|(i, w)| titles.get(start + i).is_some_and(|t| t.starts_with(w))))?;
    Some(if start == 0 { 1 } else { 2 })
}
