//! Find's index of a session's searchable rows: each row's text, copied once per transcript
//! shape, its letters (to rule rows out with one scan) and, for a reply, the text its Markdown
//! shows (`rune_kit::markdown::Rendered`), so a query never parses a reply. It is built on a
//! worker, reusing every row whose text didn't change, and searched there too when a query
//! matches more rows than a key may match in its own frame.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroU32;
use std::ops::Range;
use std::sync::Arc;

use rune_kit::markdown::{Case, Rendered};
use rune_kit::search::Fold;

/// Minimum estimated heap bytes before handing a retired value to [`retire`]; smaller buffers drop
/// inline without boxing or touching the shared off-UI drop queue.
const RETIRE_MIN_BYTES: usize = 64 * 1024;

/// Frees `x` on the shared off-UI drop queue (`opencode_ui::drop_off_ui`): a dense query's matches
/// or a large index take tens of milliseconds to free, which a key's frame mustn't spend.
pub fn retire<T: Send + 'static>(x: T) {
    if std::mem::needs_drop::<T>() {
        opencode_ui::drop_off_ui(x);
    }
}

/// Frees `x` via [`retire`] only when `estimated_bytes >= RETIRE_MIN_BYTES`; otherwise drops it
/// inline.
pub(crate) fn retire_if_large<T: Send + 'static>(x: T, estimated_bytes: usize) {
    if estimated_bytes >= RETIRE_MIN_BYTES {
        retire(x);
    }
}

fn take_owned_source(source: Arc<Source>) -> (Option<Source>, usize) {
    let Some(inner) = Arc::into_inner(source) else { return (None, 0) };
    let bytes = std::mem::size_of::<Source>().saturating_add(inner.estimated_bytes());
    (Some(inner), bytes)
}

/// Frees a [`Source`] off-UI only when its owned capacity reaches [`RETIRE_MIN_BYTES`].
pub(crate) fn retire_source(source: Source) {
    let bytes = source.estimated_bytes();
    retire_if_large(source, bytes);
}

/// Frees a shared [`Source`] off-UI only when this handle is the sole remaining strong owner and
/// its retained bytes reach [`RETIRE_MIN_BYTES`]; shared clones drop inline via [`Arc::into_inner`].
pub(crate) fn retire_arc_source(source: Arc<Source>) {
    if let (Some(inner), bytes) = take_owned_source(source) {
        retire_if_large(inner, bytes);
    }
}

/// Frees a shared [`Index`] off-UI only when this handle is the sole remaining strong owner and
/// its unshared retained bytes reach [`RETIRE_MIN_BYTES`].
pub(crate) fn retire_index(index: Arc<Index>) {
    let Some(index) = Arc::into_inner(index) else { return };
    let Index { source, letters, ends, rendered, by_key } = index;
    let (owned_source, source_bytes) = take_owned_source(source);
    let remaining = RETIRE_MIN_BYTES.saturating_sub(source_bytes);
    if remaining == 0 || index_body_bytes_capped(&letters, &ends, &rendered, &by_key, remaining) >= remaining {
        retire((owned_source, letters, ends, rendered, by_key));
    }
}

/// Frees shared [`Results`] off-UI only when this handle is the sole remaining strong owner and
/// its unshared retained bytes reach [`RETIRE_MIN_BYTES`].
pub(crate) fn retire_results(results: Arc<Results>) {
    let Some(results) = Arc::into_inner(results) else { return };
    let Results { source, hits, by_key, total: _ } = results;
    let (owned_source, source_bytes) = take_owned_source(source);
    let remaining = RETIRE_MIN_BYTES.saturating_sub(source_bytes);
    if remaining == 0 || results_body_bytes_capped(&hits, &by_key, remaining) >= remaining {
        retire((owned_source, hits, by_key));
    }
}

/// Frees uniquely-owned components of a retired Find pipeline off-UI in one batch when their
/// combined estimated heap bytes reach [`RETIRE_MIN_BYTES`]; shared `Arc` handles and smaller
/// pipelines drop inline. `extra` carries already-owned side buffers sized by `extra_bytes`.
pub(crate) fn retire_pipeline_parts<T: Send + 'static>(
    extra: T,
    extra_bytes: usize,
    source: Option<Arc<Source>>,
    index: Option<Arc<Index>>,
    results: Option<Arc<Results>>,
) {
    let mut index_source = None;
    let mut results_source = None;
    let mut owned_index = None;
    let mut owned_results = None;
    let mut bytes = extra_bytes;
    if let Some(index) = index.and_then(Arc::into_inner) {
        let Index { source, letters, ends, rendered, by_key } = index;
        index_source = Some(source);
        if bytes < RETIRE_MIN_BYTES {
            let added = index_body_bytes_capped(&letters, &ends, &rendered, &by_key, RETIRE_MIN_BYTES - bytes);
            bytes = bytes.saturating_add(added);
        }
        owned_index = Some((letters, ends, rendered, by_key));
    }
    if let Some(results) = results.and_then(Arc::into_inner) {
        let Results { source, hits, by_key, total: _ } = results;
        results_source = Some(source);
        if bytes < RETIRE_MIN_BYTES {
            bytes = bytes.saturating_add(results_body_bytes_capped(&hits, &by_key, RETIRE_MIN_BYTES - bytes));
        }
        owned_results = Some((hits, by_key));
    }
    let owned_sources = [index_source, results_source, source].map(|s| {
        let (inner, src_bytes) = s.map_or((None, 0), take_owned_source);
        bytes = bytes.saturating_add(src_bytes);
        inner
    });
    retire_if_large((extra, owned_sources, owned_index, owned_results), bytes);
}

fn index_body_bytes_capped(
    letters: &str,
    ends: &[usize],
    rendered: &[Option<Arc<Rendered>>],
    by_key: &HashMap<Box<str>, u32>,
    cap: usize,
) -> usize {
    let mut total = letters
        .len()
        .saturating_add(ends.len().saturating_mul(std::mem::size_of::<usize>()))
        .saturating_add(rendered.len().saturating_mul(std::mem::size_of::<Option<Arc<Rendered>>>()))
        .saturating_add(
            by_key
                .capacity()
                .saturating_mul(std::mem::size_of::<Box<str>>() + std::mem::size_of::<u32>() + 1),
        );
    if total >= cap {
        return cap;
    }
    for k in by_key.keys() {
        total = total.saturating_add(k.len());
        if total >= cap {
            return cap;
        }
    }
    for r in rendered.iter().flatten() {
        if Arc::strong_count(r) > 1 {
            continue;
        }
        total = total.saturating_add(std::mem::size_of::<Rendered>());
        if total >= cap {
            return cap;
        }
        for t in r.texts() {
            total = total
                .saturating_add(std::mem::size_of::<(String, Vec<(usize, usize)>)>())
                .saturating_add(t.len())
                .saturating_add(32);
            if total >= cap {
                return cap;
            }
        }
    }
    total
}

fn results_body_bytes_capped(hits: &[RowHit], by_key: &HashMap<Box<str>, usize>, cap: usize) -> usize {
    let mut total = hits.len().saturating_mul(std::mem::size_of::<RowHit>()).saturating_add(
        by_key
            .capacity()
            .saturating_mul(std::mem::size_of::<Box<str>>() + std::mem::size_of::<usize>() + 1),
    );
    if total >= cap {
        return cap;
    }
    for h in hits {
        total = total
            .saturating_add(h.key.len())
            .saturating_add(h.ranges.capacity().saturating_mul(std::mem::size_of::<Vec<Range<usize>>>()));
        if total >= cap {
            return cap;
        }
        for r in &h.ranges {
            total = total.saturating_add(r.capacity().saturating_mul(std::mem::size_of::<Range<usize>>()));
            if total >= cap {
                return cap;
            }
        }
    }
    for k in by_key.keys() {
        total = total.saturating_add(k.len());
        if total >= cap {
            return cap;
        }
    }
    total
}

/// Rows a key matches itself; past this, the rows on screen now and the rest on the worker.
pub const KEY_BUDGET: usize = 256;

/// Stable non-zero hash of a row's match ranges and active match index for `rune::memo` keys.
pub fn row_hash(ranges: &[Vec<Range<usize>>], active: Option<usize>) -> u64 {
    let mut h = DefaultHasher::new();
    ranges.hash(&mut h);
    active.hash(&mut h);
    h.finish().max(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A user bubble: plain text as shown.
    Bubble,
    /// A user bubble drawn as Markdown (`session_view::user_markdown::DIALECT`).
    UserMarkdown,
    /// A reply's text part, drawn as Markdown.
    Reply,
    /// A reply with an outline (```` ```ui ````) while a plugin draws them: matched in the words it shows.
    Outline,
}

struct SourceRow {
    body: Range<u32>,
    id: Range<u32>,
    /// Which text part of its message (a bubble's is 0).
    n: u32,
    /// 1-based row index of the exchange's preceding user prompt, if any.
    prompt: Option<NonZeroU32>,
    kind: Kind,
    sig: u64,
}

/// The searchable rows of a transcript as the UI thread copied them, in timeline order.
#[derive(Default)]
pub struct Source {
    pub shape: u64,
    text: String,
    ids: String,
    rows: Vec<SourceRow>,
}

impl Source {
    pub fn new(shape: u64) -> Self {
        Source { shape, ..Source::default() }
    }

    pub fn push(
        &mut self,
        id: &str,
        n: u32,
        kind: Kind,
        body: &str,
        sig: u64,
        prompt: Option<u32>,
    ) {
        let b = self.text.len() as u32;
        self.text.push_str(body);
        let i = self.ids.len() as u32;
        self.ids.push_str(id);
        let prompt = prompt.and_then(|p| p.checked_add(1)).and_then(NonZeroU32::new);
        self.rows.push(SourceRow {
            body: b..self.text.len() as u32,
            id: i..self.ids.len() as u32,
            n,
            prompt,
            kind,
            sig,
        });
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn body(&self, row: usize) -> &str {
        let r = &self.rows[row].body;
        &self.text[r.start as usize..r.end as usize]
    }

    fn id(&self, row: usize) -> &str {
        let r = &self.rows[row].id;
        &self.ids[r.start as usize..r.end as usize]
    }

    pub fn kind(&self, row: usize) -> Kind {
        self.rows[row].kind
    }

    /// Preceding user prompt row index for `row`, if any.
    pub fn prompt_row(&self, row: usize) -> Option<usize> {
        let idx = self.rows.get(row)?.prompt?.get() as usize - 1;
        (idx < self.rows.len()).then_some(idx)
    }

    /// The timeline's key for the row: `u-{id}` for a bubble, `t-{id}-{n}` for a reply's text.
    pub fn key(&self, row: usize) -> String {
        match self.rows[row].kind {
            Kind::Bubble | Kind::UserMarkdown => ["u-", self.id(row)].concat(),
            Kind::Reply | Kind::Outline => format!("t-{}-{}", self.id(row), self.rows[row].n),
        }
    }

    /// Releases excess doubling capacity once all transcript rows have been copied.
    pub fn compact(&mut self) {
        self.text.shrink_to_fit();
        self.ids.shrink_to_fit();
        self.rows.shrink_to_fit();
    }

    /// Approximate owned heap bytes retained by this copied transcript source.
    pub fn estimated_bytes(&self) -> usize {
        self.text
            .capacity()
            .saturating_add(self.ids.capacity())
            .saturating_add(self.rows.capacity().saturating_mul(std::mem::size_of::<SourceRow>()))
    }
}

/// Incremental full-transcript search index for a session's visible rows.
pub struct Index {
    pub source: Arc<Source>,
    /// Each row's letters (`SearchFold::letters` of what it shows), end to end.
    letters: Box<str>,
    ends: Box<[usize]>,
    rendered: Box<[Option<Arc<Rendered>>]>,
    by_key: HashMap<Box<str>, u32>,
}

/// Alias for [`Index`] for callers naming the transcript search index explicitly.
pub type TranscriptIndex = Index;

impl Index {
    /// The index of `source`, taking each unchanged row's letters and rendered text from `prev`.
    pub fn build(source: Arc<Source>, prev: Option<&Index>) -> Index {
        let fold = opencode_search::SearchFold::default();
        let old: HashMap<(&str, u32, Kind), usize> = prev
            .map(|p| (0..p.source.len()).map(|i| ((p.source.id(i), p.source.rows[i].n, p.source.rows[i].kind), i)).collect())
            .unwrap_or_default();
        let mut letters = String::new();
        let mut ends = Vec::with_capacity(source.len());
        let mut rendered = Vec::with_capacity(source.len());
        let mut by_key = HashMap::with_capacity(source.len());
        for i in 0..source.len() {
            let row = &source.rows[i];
            let reuse = prev.zip(old.get(&(source.id(i), row.n, row.kind))).filter(|(p, j)| p.source.rows[**j].sig == row.sig);
            match reuse {
                Some((p, &j)) => {
                    letters.push_str(&p.letters[p.start(j)..p.ends[j] - 1]);
                    rendered.push(p.rendered[j].clone());
                }
                None => {
                    let body = source.body(i);
                    let shows = match row.kind {
                        Kind::Reply => Some(Arc::new(Rendered::new_with(body, session_view::style::REPLY_DIALECT))),
                        Kind::UserMarkdown => Some(Arc::new(Rendered::new_with(body, session_view::user_markdown::DIALECT))),
                        Kind::Bubble | Kind::Outline => None,
                    };
                    match &shows {
                        Some(r) => r.texts().for_each(|t| {
                            letters.push_str(&fold.letters(t));
                            letters.push('\n');
                        }),
                        None => letters.push_str(&fold.letters(body)),
                    }
                    rendered.push(shows);
                }
            }
            letters.push('\n');
            ends.push(letters.len());
            by_key.insert(source.key(i).into_boxed_str(), i as u32);
        }
        by_key.shrink_to_fit();
        Index {
            source,
            letters: letters.into_boxed_str(),
            ends: ends.into_boxed_slice(),
            rendered: rendered.into_boxed_slice(),
            by_key,
        }
    }

    fn start(&self, row: usize) -> usize {
        if row == 0 { 0 } else { self.ends[row - 1] }
    }

    pub fn row_of(&self, key: &str) -> Option<usize> {
        self.by_key.get(key).map(|&r| r as usize)
    }

    /// Rows that can hold the query: those whose letters hold its letters, and outlines (whose
    /// words come from a plugin). Every row for a query with no letters.
    pub fn candidates(&self, query: &str) -> Vec<usize> {
        self.candidates_within(query, usize::MAX).unwrap_or_default()
    }

    /// [`Self::candidates`] when there are at most `limit`; `None` as soon as there are more, so
    /// a key learns that the worker must match them without finding them all.
    pub fn candidates_within(&self, query: &str, limit: usize) -> Option<Vec<usize>> {
        let rows: Vec<usize> = self.candidate_rows(query).take(limit.saturating_add(1)).collect();
        (rows.len() <= limit).then_some(rows)
    }

    /// [`Self::candidates`] in order, found as they're asked for: one letters scan from the
    /// start, a hit a row however many it holds, outlines always.
    fn candidate_rows<'a>(&'a self, query: &str) -> Box<dyn Iterator<Item = usize> + 'a> {
        let needle = opencode_search::SearchFold::default().letters(query);
        let n = self.source.len();
        if needle.is_empty() {
            return Box::new(0..n);
        }
        let finder = memchr::memmem::Finder::new(needle.as_bytes()).into_owned();
        let outline = move |r: usize| self.source.rows[r].kind == Kind::Outline;
        // `hit`: the row of the next letters match at or after `row`, once found.
        let (mut row, mut hit) = (0usize, None::<usize>);
        Box::new(std::iter::from_fn(move || {
            while row < n {
                if outline(row) {
                    row += 1;
                    return Some(row - 1);
                }
                let next = match hit {
                    Some(h) if h >= row => h,
                    _ => {
                        let at = self.start(row);
                        let h = finder
                            .find(&self.letters.as_bytes()[at..])
                            .map_or(n, |f| row + self.ends[row..].partition_point(|&e| e <= at + f));
                        hit = Some(h);
                        h
                    }
                };
                if let Some(o) = (row..next.min(n)).find(|&r| outline(r)) {
                    row = o;
                    continue;
                }
                if next >= n {
                    row = n;
                    return None;
                }
                row = next + 1;
                return Some(next);
            }
            None
        }))
    }

    /// Row `row`'s matches as source byte ranges of its text (several where a match spans markup).
    pub fn matches(&self, row: usize, query: &str, fold: Fold) -> Vec<Vec<Range<usize>>> {
        let body = self.source.body(row);
        match (self.source.kind(row), &self.rendered[row]) {
            (Kind::Bubble, _) => fold.find(body, query).into_iter().map(|r| vec![r]).collect(),
            (Kind::UserMarkdown, Some(r)) | (Kind::Reply, Some(r)) => r.find(body, query, Case::Folded(fold)),
            (Kind::UserMarkdown, None) => {
                Rendered::new_with(body, session_view::user_markdown::DIALECT).find(body, query, Case::Folded(fold))
            }
            (Kind::Reply, None) => {
                rune_kit::markdown::find_with(body, query, Case::Folded(fold), session_view::style::REPLY_DIALECT)
            }
            (Kind::Outline, _) => session_view::genui::find(body, query),
        }
    }

    /// Every row's matches among `rows`, in timeline order.
    pub fn search(&self, rows: &[usize], query: &str, fold: Fold) -> Results {
        Results::new(
            Arc::clone(&self.source),
            rows.iter().filter_map(|&r| {
                let ranges = self.matches(r, query, fold);
                (!ranges.is_empty()).then(|| (r as u32, self.source.key(r), ranges))
            }),
        )
    }

    /// Approximate owned heap bytes retained by this index (including its `Arc<Source>`).
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Source>()
            .saturating_add(self.source.estimated_bytes())
            .saturating_add(self.estimated_bytes_without_source())
    }

    /// Approximate owned heap bytes retained by this index excluding its `Arc<Source>`
    /// (for callers deduplicating a separately held `Arc<Source>` handle).
    pub(crate) fn estimated_bytes_without_source(&self) -> usize {
        let rendered_slots = self.rendered.len().saturating_mul(std::mem::size_of::<Option<Arc<Rendered>>>());
        let rendered_entries = self.rendered.iter().flatten().fold(0usize, |acc, r| {
            let blocks = r.texts().fold(0usize, |b, t| {
                b.saturating_add(std::mem::size_of::<(String, Vec<(usize, usize)>)>())
                    .saturating_add(t.len())
                    .saturating_add(32)
            });
            acc.saturating_add(std::mem::size_of::<Rendered>()).saturating_add(blocks)
        });
        let by_key_table = self
            .by_key
            .capacity()
            .saturating_mul(std::mem::size_of::<Box<str>>() + std::mem::size_of::<u32>() + 1);
        let by_key_strs = self.by_key.keys().fold(0usize, |a, k| a.saturating_add(k.len()));
        self.letters
            .len()
            .saturating_add(self.ends.len().saturating_mul(std::mem::size_of::<usize>()))
            .saturating_add(rendered_slots)
            .saturating_add(rendered_entries)
            .saturating_add(by_key_table)
            .saturating_add(by_key_strs)
    }
}

/// One row's matches.
pub struct RowHit {
    pub key: Box<str>,
    pub ranges: Vec<Vec<Range<usize>>>,
    /// Row index inside [`Results::source`].
    pub row: u32,
    /// Its first match's place among all the matches.
    pub first: usize,
    /// A hash of its ranges, for the row's memo.
    pub version: u64,
}

/// A query's matches by row, in timeline order.
#[derive(Default)]
pub struct Results {
    /// Immutable transcript snapshot against which `hits` byte ranges were computed.
    pub source: Arc<Source>,
    pub hits: Box<[RowHit]>,
    by_key: HashMap<Box<str>, usize>,
    pub total: usize,
}

impl Results {
    pub fn new(
        source: Arc<Source>,
        rows: impl Iterator<Item = (u32, String, Vec<Vec<Range<usize>>>)>,
    ) -> Results {
        let mut hits = Vec::new();
        let mut by_key = HashMap::new();
        let mut total = 0usize;
        for (row, key, ranges) in rows {
            let key = key.into_boxed_str();
            by_key.insert(key.clone(), hits.len());
            let version = row_hash(&ranges, None);
            let first = total;
            total += ranges.len();
            hits.push(RowHit { key, ranges, row, first, version });
        }
        by_key.shrink_to_fit();
        Results { source, hits: hits.into_boxed_slice(), by_key, total }
    }

    pub fn get(&self, key: &str) -> Option<&RowHit> {
        self.by_key.get(key).map(|&i| &self.hits[i])
    }

    /// Match `n`'s row and its place in that row.
    pub fn locate(&self, n: usize) -> Option<(&RowHit, usize)> {
        if n >= self.total {
            return None;
        }
        let i = self.hits.partition_point(|h| h.first <= n) - 1;
        Some((&self.hits[i], n - self.hits[i].first))
    }

    /// Where message `id`'s first match is among all of them: its bubble (`u-{id}`) or its
    /// first reply part with one (`t-{id}-{n}`).
    pub fn first_in_message(&self, id: &str) -> Option<usize> {
        let (bubble, part) = (["u-", id].concat(), ["t-", id, "-"].concat());
        self.hits.iter().find(|h| *h.key == *bubble || h.key.starts_with(&part)).map(|h| h.first)
    }

    /// Where match `local` of row `key` is among all of them.
    pub fn place(&self, key: &str, local: usize) -> Option<usize> {
        self.get(key).filter(|h| local < h.ranges.len()).map(|h| h.first + local)
    }

    /// Like [`Self::place`], also verifying that occurrence `local` still spans `ranges` so a
    /// pending reveal does not adopt a shifted occurrence after an earlier hit disappears.
    pub fn place_matching(&self, key: &str, local: usize, ranges: &[Range<usize>]) -> Option<usize> {
        self.get(key)
            .filter(|h| h.ranges.get(local).is_some_and(|r| r.as_slice() == ranges))
            .map(|h| h.first + local)
    }

    /// Match in row `key` starting at (or covering) `start_byte`, used to pre-seed a refined
    /// query on the surviving visible occurrence while post-layout geometry confirms visibility.
    pub fn at_byte(&self, key: &str, start_byte: usize) -> Option<usize> {
        let hit = self.get(key)?;
        hit.ranges
            .iter()
            .position(|rs| rs.first().is_some_and(|r| r.start == start_byte))
            .or_else(|| {
                hit.ranges.iter().position(|rs| {
                    rs.first().is_some_and(|first| {
                        rs.last().is_some_and(|last| first.start <= start_byte && start_byte < last.end)
                    })
                })
            })
            .map(|local| hit.first + local)
    }

    /// Approximate owned heap bytes retained by these match results.
    pub fn estimated_bytes(&self) -> usize {
        let hits = self.hits.iter().fold(
            self.hits.len().saturating_mul(std::mem::size_of::<RowHit>()),
            |acc, h| {
                let ranges = h.ranges.iter().fold(
                    h.ranges.capacity().saturating_mul(std::mem::size_of::<Vec<Range<usize>>>()),
                    |a, r| a.saturating_add(r.capacity().saturating_mul(std::mem::size_of::<Range<usize>>())),
                );
                acc.saturating_add(h.key.len()).saturating_add(ranges)
            },
        );
        let by_key = self
            .by_key
            .capacity()
            .saturating_mul(std::mem::size_of::<Box<str>>() + std::mem::size_of::<usize>() + 1)
            .saturating_add(self.by_key.keys().fold(0usize, |a, k| a.saturating_add(k.len())));
        hits.saturating_add(by_key)
    }
}
