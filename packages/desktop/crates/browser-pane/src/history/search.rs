//! In-memory omnibox search index & frecency ranking matching upstream
//! `packages/gui-plugins/src/browser/history/{match.ts,search.ts}`.

use std::borrow::Cow;
use std::collections::{HashMap, hash_map::Entry as MapEntry};

use super::page::{FoundPage, PageVisit, bare, origin_of};

pub const MISS: u8 = 0;
pub const INSIDE: u8 = 1;
pub const START: u8 = 2;

const MARK: char = '\u{0001}';
const DAY_MS: f64 = 86_400_000.0;

#[derive(Clone, Debug)]
struct Term {
    inside: String,
    start: Option<String>,
}

/// Parsed user omnibox query (`parseQuery`).
#[derive(Clone, Debug)]
pub struct Query {
    pub words: Vec<String>,
    terms: Vec<Term>,
    prefix: Option<String>,
}

/// SQLite-side pre-filter extracted from a parsed [`Query`] that preserves [`match_quality`].
pub(crate) enum ColdFilter<'a> {
    AsciiLower(&'a str),
    Exact(&'a str),
    None,
}

impl Query {
    /// Picks the longest SQLite-safe pre-filter needle of at least `min_len` scalar values:
    /// prefers an ASCII word (for `instr(lower(...))`), then a contiguous run of caseless CJK
    /// characters or ASCII digits (for exact UTF-8 `instr(...)`).
    pub(crate) fn cold_filter(&self, min_len: usize) -> ColdFilter<'_> {
        if let Some(needle) = self
            .words
            .iter()
            .filter(|w| w.is_ascii())
            .map(|w| w.trim_end_matches('/'))
            .filter(|w| w.len() >= min_len)
            .max_by_key(|w| w.len())
        {
            return ColdFilter::AsciiLower(needle);
        }
        if let Some(needle) = self
            .words
            .iter()
            .flat_map(|w| w.split(|c: char| !is_caseless_cjk(c) && !c.is_ascii_digit()))
            .filter_map(|run| {
                let chars = run.chars().count();
                (chars >= min_len).then_some((chars, run.len(), run))
            })
            .max_by_key(|&(chars, bytes, _)| (chars, bytes))
            .map(|(_, _, run)| run)
        {
            return ColdFilter::Exact(needle);
        }
        ColdFilter::None
    }
}

/// Returns `true` for CJK/Hangul/Kana/Bopomofo scalar values with no Unicode case mappings
/// (neither mapping away under `to_lowercase()` nor produced by lowercasing any other scalar
/// value), matching `push_marked_lower` which only applies `char::to_lowercase()` (no folding).
fn is_caseless_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{1100}'..='\u{11FF}'
            | '\u{3005}'..='\u{3007}'
            | '\u{3041}'..='\u{3096}'
            | '\u{309D}'..='\u{309F}'
            | '\u{30A1}'..='\u{30FF}'
            | '\u{3105}'..='\u{312F}'
            | '\u{3131}'..='\u{318E}'
            | '\u{31F0}'..='\u{31FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{AC00}'..='\u{D7A3}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FF66}'..='\u{FF9F}'
            | '\u{20000}'..='\u{323AF}'
    )
}

pub fn parse_query(text: &str) -> Option<Query> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let words: Vec<String> = if trimmed.is_ascii() {
        trimmed
            .split_whitespace()
            .map(bare)
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_lowercase)
            .collect()
    } else {
        trimmed
            .to_lowercase()
            .split_whitespace()
            .map(|w| bare(w).to_owned())
            .filter(|w| !w.is_empty())
            .collect()
    };
    if words.is_empty() {
        return None;
    }
    let mut terms = Vec::with_capacity(words.len());
    for w in &words {
        let marked = mark_words(w);
        if let Some(inside) = marked.strip_prefix(MARK) {
            terms.push(Term { inside: inside.to_owned(), start: Some(marked) });
        } else {
            terms.push(Term { inside: marked, start: None });
        }
    }
    let prefix = (words.len() == 1)
        .then(|| terms[0].start.clone().unwrap_or_else(|| terms[0].inside.clone()));
    Some(Query { words, terms, prefix })
}

/// Inserts `\x01` before every word start (letter/digit following non-word char) so word-prefix
/// matches are a single substring scan.
pub fn search_text(url: &str, title: &str) -> String {
    search_text_from_bare(bare(url), title)
}

fn search_text_from_bare(bare_url: &str, title: &str) -> String {
    let mut out = String::new();
    write_search_text_from_bare(bare_url, title, &mut out);
    out
}

fn write_search_text_from_bare(bare_url: &str, title: &str, out: &mut String) {
    out.clear();
    out.reserve(bare_url.len().saturating_add(title.len()).saturating_add(17));
    let mut in_word = false;
    push_marked_lower(bare_url, out, &mut in_word);
    out.push('\n');
    in_word = false;
    push_marked_lower(title, out, &mut in_word);
}

fn push_marked_lower(src: &str, out: &mut String, in_word: &mut bool) {
    if src.is_ascii() {
        for b in src.bytes() {
            if b == 1 {
                continue;
            }
            let lb = b.to_ascii_lowercase();
            let is_word = lb.is_ascii_alphanumeric();
            if is_word && !*in_word {
                out.push(MARK);
            }
            out.push(lb as char);
            *in_word = is_word;
        }
        return;
    }
    for ch in src.chars() {
        if ch == MARK {
            continue;
        }
        if ch.is_ascii() {
            let lb = (ch as u8).to_ascii_lowercase();
            let is_word = lb.is_ascii_alphanumeric();
            if is_word && !*in_word {
                out.push(MARK);
            }
            out.push(lb as char);
            *in_word = is_word;
        } else {
            for lc in ch.to_lowercase() {
                let is_word = lc.is_alphanumeric();
                if is_word && !*in_word {
                    out.push(MARK);
                }
                out.push(lc);
                *in_word = is_word;
            }
        }
    }
}

fn mark_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut in_word = false;
    if text.is_ascii() {
        for b in text.bytes() {
            let is_word = b.is_ascii_alphanumeric();
            if is_word && !in_word {
                out.push(MARK);
            }
            out.push(b as char);
            in_word = is_word;
        }
        return out;
    }
    for ch in text.chars() {
        let is_word = ch.is_alphanumeric();
        if is_word && !in_word {
            out.push(MARK);
        }
        out.push(ch);
        in_word = is_word;
    }
    out
}

pub fn match_quality(query: &Query, text: &str) -> u8 {
    let mut quality = START;
    for term in &query.terms {
        let Some(at) = text.find(&term.inside) else {
            return MISS;
        };
        let starts_here = at > 0 && text.as_bytes()[at - 1] == 1;
        let starts_word = match &term.start {
            None => false,
            Some(start_pat) => {
                starts_here || {
                    let mut rest = text[at..].chars();
                    rest.next();
                    rest.as_str().contains(start_pat.as_str())
                }
            }
        };
        if !starts_word {
            quality = INSIDE;
        }
    }
    quality
}

pub fn completes(query: &Query, text: &str) -> bool {
    query.prefix.as_deref().is_some_and(|p| text.starts_with(p))
}

/// `log2(1 + visits + typed)`: typed visits count twice (`match.ts::frequency`).
pub fn frequency(visits: i64, typed: i64) -> f64 {
    (1.0 + (visits.max(0) + typed.max(0)) as f64).log2()
}

/// Five-step recency decay (`match.ts::recency`): 1.0 within 4d -> 0.7 at 14d -> 0.5 at 31d ->
/// 0.3 at 90d -> 0.1 at 365d+.
pub fn recency(visited_ms: i64, now_ms: i64) -> f64 {
    let days = (now_ms - visited_ms) as f64 / DAY_MS;
    if days <= 4.0 {
        1.0
    } else if days <= 14.0 {
        0.7 + ((14.0 - days) * 0.3) / 10.0
    } else if days <= 31.0 {
        0.5 + ((31.0 - days) * 0.2) / 17.0
    } else if days <= 90.0 {
        0.3 + ((90.0 - days) * 0.2) / 59.0
    } else if days <= 365.0 {
        0.1 + ((365.0 - days) * 0.2) / 275.0
    } else {
        0.1
    }
}

#[derive(Clone, Debug)]
struct Entry {
    id: i64,
    text: String,
    host: String,
    frequency: f64,
    visited: i64,
}

#[derive(Clone, Debug)]
struct Ranked {
    id: i64,
    quality: u8,
    score: f64,
    visited: i64,
}

#[derive(Clone, Debug)]
struct HostSum {
    score: f64,
    page: i64,
    best: f64,
}

impl HostSum {
    /// Caps summed multi-page host score at 4x the host's single best page so one site spamming
    /// `history.pushState` paths cannot hijack row-1 inline autocomplete over a typed site.
    fn capped_score(&self) -> f64 {
        self.score.min(self.best * 4.0)
    }
}

/// Borrowed view of one cold SQLite row streamed into [`PageIndex::find_pages_with_cold`].
pub(crate) struct ColdRow<'a> {
    pub id: i64,
    pub url: &'a str,
    pub title: &'a str,
    pub visits: i64,
    pub typed: i64,
    pub visited: i64,
}

type ColdVisitor<'a> = dyn FnMut(&Query, &mut dyn FnMut(ColdRow<'_>)) + 'a;

/// Compact in-memory search index synchronized with `history.sqlite`.
#[derive(Default)]
pub struct PageIndex {
    entries: Vec<Entry>,
    slots: HashMap<i64, usize>,
}

fn host_from_bare(bare_url: &str) -> String {
    let host_end = bare_url.find(['/', '?', '#']).unwrap_or(bare_url.len());
    let raw_host = &bare_url[..host_end];
    if raw_host.is_ascii() { raw_host.to_ascii_lowercase() } else { raw_host.to_lowercase() }
}

fn make_entry(id: i64, page: &PageVisit) -> Entry {
    let bare_url = bare(&page.url);
    Entry {
        id,
        text: search_text_from_bare(bare_url, &page.title),
        host: host_from_bare(bare_url),
        frequency: frequency(page.visits, page.typed),
        visited: page.visited,
    }
}

struct SearchCtx<'a> {
    query: &'a Query,
    track_hosts: bool,
    limit: usize,
    now_ms: i64,
    sums: HashMap<String, HostSum>,
    top: Vec<Ranked>,
}

impl SearchCtx<'_> {
    fn score<'a>(
        &mut self,
        id: i64,
        text: &str,
        entry_freq: f64,
        visited: i64,
        host_fn: impl FnOnce() -> Cow<'a, str>,
    ) {
        let quality = match_quality(self.query, text);
        if quality == MISS {
            return;
        }
        let score = entry_freq * recency(visited, self.now_ms);
        if self.track_hosts && completes(self.query, text) {
            let host = host_fn();
            if let Some(h) = self.sums.get_mut(host.as_ref()) {
                h.score += score;
                if score > h.best {
                    h.page = id;
                    h.best = score;
                }
            } else {
                self.sums.insert(host.into_owned(), HostSum { score, page: id, best: score });
            }
        }
        let cand = Ranked { id, quality, score, visited };
        if self.top.len() == self.limit && !ranked_before(&cand, &self.top[self.limit - 1]) {
            return;
        }
        let pos = self
            .top
            .iter()
            .position(|other| ranked_before(&cand, other))
            .unwrap_or(self.top.len());
        self.top.insert(pos, cand);
        if self.top.len() > self.limit {
            self.top.pop();
        }
    }
}

impl PageIndex {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            slots: HashMap::with_capacity(capacity),
        }
    }

    pub fn size(&self) -> usize {
        self.entries.len()
    }

    pub fn contains(&self, id: i64) -> bool {
        self.slots.contains_key(&id)
    }

    pub fn shrink_to_fit(&mut self) {
        self.entries.shrink_to_fit();
        self.slots.shrink_to_fit();
    }

    /// Evicts least-frecency / oldest entries from the in-memory index down to `keep` and shrinks
    /// excess capacity (does not affect `history.sqlite`).
    pub fn trim_to(&mut self, keep: usize, now_ms: i64) {
        let _ = self.trim_to_returning_max(keep, now_ms);
    }

    /// Like [`Self::trim_to`], returning the maximum `(visited, id)` among evicted entries.
    pub(crate) fn trim_to_returning_max(&mut self, keep: usize, now_ms: i64) -> Option<(i64, i64)> {
        let mut max_evicted: Option<(i64, i64)> = None;
        for id in self.least(keep, now_ms) {
            if let Some(&slot) = self.slots.get(&id) {
                let key = (self.entries[slot].visited, id);
                max_evicted = Some(max_evicted.map_or(key, |cur| cur.max(key)));
            }
            self.remove(id);
        }
        self.shrink_to_fit();
        max_evicted
    }

    pub fn set(&mut self, id: i64, page: &PageVisit) {
        let entry = make_entry(id, page);
        match self.slots.entry(id) {
            MapEntry::Occupied(e) => self.entries[*e.get()] = entry,
            MapEntry::Vacant(v) => {
                let slot = self.entries.len();
                v.insert(slot);
                self.entries.push(entry);
            }
        }
    }

    pub fn remove(&mut self, id: i64) {
        let Some(slot) = self.slots.remove(&id) else { return };
        let Some(last) = self.entries.pop() else { return };
        if last.id != id {
            self.slots.insert(last.id, slot);
            self.entries[slot] = last;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.slots.clear();
        self.shrink_to_fit();
    }

    /// Returns IDs of the least-frecency / oldest pages to prune down to `keep`.
    pub fn least(&self, keep: usize, now_ms: i64) -> Vec<i64> {
        if self.entries.len() <= keep {
            return Vec::new();
        }
        let drop_count = self.entries.len() - keep;
        let mut scored: Vec<(i64, f64, i64)> = self
            .entries
            .iter()
            .map(|e| (e.id, e.frequency * recency(e.visited, now_ms), e.visited))
            .collect();
        // The id tie-break makes the order total, so the cut and the order are deterministic and
        // the sort needs no stable merge buffer.
        let cmp = |a: &(i64, f64, i64), b: &(i64, f64, i64)| {
            a.1.total_cmp(&b.1)
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.0.cmp(&b.0))
        };
        if drop_count < scored.len() {
            scored.select_nth_unstable_by(drop_count, cmp);
            scored.truncate(drop_count);
        }
        scored.sort_unstable_by(cmp);
        scored.into_iter().map(|(id, _, _)| id).collect()
    }

    /// Ranks up to `limit` matching pages plus the best host-prefix front page when typing a single
    /// host prefix (`search.ts::findPages`), streaming additional cold SQLite rows (not present in
    /// `self`) through the same frecency/host-prefix ranker without keeping all 50k rows in RAM.
    #[inline]
    pub(crate) fn find_pages_with_cold<FCold, FShown, FFront>(
        &self,
        text: &str,
        limit: usize,
        now_ms: i64,
        mut visit_cold: FCold,
        mut shown: FShown,
        mut front: FFront,
    ) -> Vec<FoundPage>
    where
        FCold: FnMut(&Query, &mut dyn FnMut(ColdRow<'_>)),
        FShown: FnMut(i64) -> Option<(String, String)>,
        FFront: FnMut(&str) -> Option<(String, String)>,
    {
        self.find_pages_with_cold_in(text, limit, now_ms, &mut visit_cold, &mut shown, &mut front)
    }

    #[inline(never)]
    fn find_pages_with_cold_in(
        &self,
        text: &str,
        limit: usize,
        now_ms: i64,
        visit_cold: &mut ColdVisitor<'_>,
        shown: &mut dyn FnMut(i64) -> Option<(String, String)>,
        front: &mut dyn FnMut(&str) -> Option<(String, String)>,
    ) -> Vec<FoundPage> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(query) = parse_query(text) else {
            return Vec::new();
        };
        let track_hosts = query.words.len() == 1 && !query.words[0].contains(['/', '?', '#']);
        let mut ctx = SearchCtx {
            query: &query,
            track_hosts,
            limit,
            now_ms,
            sums: HashMap::new(),
            top: Vec::with_capacity(limit + 1),
        };

        for entry in &self.entries {
            ctx.score(entry.id, &entry.text, entry.frequency, entry.visited, || {
                Cow::Borrowed(entry.host.as_str())
            });
        }
        let mut scratch = String::new();
        visit_cold(&query, &mut |row| {
            if !self.slots.contains_key(&row.id) {
                let bare_url = bare(row.url);
                write_search_text_from_bare(bare_url, row.title, &mut scratch);
                ctx.score(row.id, &scratch, frequency(row.visits, row.typed), row.visited, || {
                    Cow::Owned(host_from_bare(bare_url))
                });
            }
        });

        let mut pages: Vec<(FoundPage, u8)> = Vec::with_capacity(ctx.top.len() + 1);
        for item in ctx.top {
            if let Some((url, title)) = shown(item.id) {
                pages.push((FoundPage { url, title, score: item.score }, item.quality));
            }
        }

        let best_host = ctx
            .sums
            .into_iter()
            .max_by(|(_, a), (_, b)| a.capped_score().total_cmp(&b.capped_score()));
        if let Some((host_key, host_sum)) = best_host
            && let Some((best_url, _)) = shown(host_sum.page)
            && let Some(origin) = origin_of(&best_url)
        {
            let (site_url, site_title) = match front(&host_key) {
                Some((u, t)) => (u, t),
                None => (format!("{origin}/"), String::new()),
            };
            pages.retain(|(p, _)| p.url != site_url);
            let site_page = FoundPage { url: site_url, title: site_title, score: host_sum.capped_score() };
            let insert_at = pages
                .iter()
                .position(|(p, q)| *q < START || p.score <= site_page.score)
                .unwrap_or(pages.len());
            pages.insert(insert_at, (site_page, START));
            pages.truncate(limit);
        }

        pages.into_iter().map(|(p, _)| p).collect()
    }

    /// Approximate heap bytes retained by the in-memory omnibox search index.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<Entry>())
            .saturating_add(
                self.slots
                    .capacity()
                    .saturating_mul(std::mem::size_of::<i64>() + std::mem::size_of::<usize>() + 1),
            );
        for e in &self.entries {
            total = total.saturating_add(e.text.capacity()).saturating_add(e.host.capacity());
        }
        total
    }
}

fn ranked_before(a: &Ranked, b: &Ranked) -> bool {
    if a.quality != b.quality {
        return a.quality > b.quality;
    }
    if a.score != b.score {
        return a.score > b.score;
    }
    if a.visited != b.visited {
        return a.visited > b.visited;
    }
    a.id < b.id
}
