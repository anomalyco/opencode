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

use opencode_kit::model::{Message, Part};
use rune_kit::markdown::{Case, Rendered};
use rune_kit::search::Fold;
use session_view::style::{REPLY_DIALECT, reply};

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
    let Index { source, letters, ends, rendered, keys, by_key } = index;
    let (owned_source, source_bytes) = take_owned_source(source);
    let remaining = RETIRE_MIN_BYTES.saturating_sub(source_bytes);
    if remaining == 0 || index_body_bytes_capped(&letters, &ends, &rendered, &keys, &by_key, remaining, true) >= remaining {
        retire((owned_source, letters, ends, rendered, keys, by_key));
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
        let Index { source, letters, ends, rendered, keys, by_key } = index;
        index_source = Some(source);
        if bytes < RETIRE_MIN_BYTES {
            let added = index_body_bytes_capped(&letters, &ends, &rendered, &keys, &by_key, RETIRE_MIN_BYTES - bytes, true);
            bytes = bytes.saturating_add(added);
        }
        owned_index = Some((letters, ends, rendered, keys, by_key));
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

/// Shared heap-byte estimator for [`Index`] body fields (excluding `source`), stopping at `cap`.
/// Pass `usize::MAX` for an uncapped total and `unique_only = true` when sizing a retired
/// index so still-shared `Arc<str>` keys and `Arc<Rendered>` entries are excluded.
fn index_body_bytes_capped(
    letters: &str,
    ends: &[usize],
    rendered: &[Option<Arc<Rendered>>],
    keys: &[Arc<str>],
    by_key: &HashMap<Arc<str>, u32>,
    cap: usize,
    unique_only: bool,
) -> usize {
    let mut total = letters
        .len()
        .saturating_add(ends.len().saturating_mul(std::mem::size_of::<usize>()))
        .saturating_add(rendered.len().saturating_mul(std::mem::size_of::<Option<Arc<Rendered>>>()))
        .saturating_add(keys.len().saturating_mul(std::mem::size_of::<Arc<str>>()))
        .saturating_add(
            by_key
                .capacity()
                .saturating_mul(std::mem::size_of::<Arc<str>>() + std::mem::size_of::<u32>() + 1),
        );
    if total >= cap {
        return cap;
    }
    let arc_header = 2 * std::mem::size_of::<usize>();
    for k in by_key.keys() {
        // Each unique row key is held once in `keys` and once in `by_key` while unshared.
        if unique_only && Arc::strong_count(k) > 2 { continue; }
        total = total.saturating_add(arc_header).saturating_add(k.len());
        if total >= cap { return cap; }
    }
    for r in rendered.iter().flatten() {
        if unique_only && Arc::strong_count(r) > 1 {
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

/// Shared heap-byte estimator for [`Results`] body fields (excluding `source`), stopping at `cap`.
/// Pass `usize::MAX` for an uncapped total.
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

#[derive(Clone)]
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

/// Verified prefix snapshot for messages `0..msgs` (rows `0..rows`), letting `copy_rows`
/// bulk-copy the unchanged prefix when only the trailing message changed.
#[derive(Clone)]
pub(crate) struct SourcePrefix {
    pub(crate) stamp: (u64, u8, u64, u64),
    pub(crate) msgs: usize,
    pub(crate) rows: usize,
    pub(crate) last_prompt: Option<u32>,
    pub(crate) hash: DefaultHasher,
    pub(crate) fp: u64,
}

/// The searchable rows of a transcript as the UI thread copied them, in timeline order.
#[derive(Default)]
pub struct Source {
    pub shape: u64,
    text: String,
    ids: String,
    rows: Vec<SourceRow>,
    prefix: Option<Box<SourcePrefix>>,
}

fn shrink_excess(cap: usize, len: usize) -> bool { cap > len.saturating_add(len / 4).saturating_add(64) }

fn push_u32(out: &mut String, mut n: u32) {
    let (mut buf, mut i) = ([0u8; 10], 10);
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 { break; }
    }
    out.extend(buf[i..].iter().copied().map(char::from));
}

fn push_letters(fold: opencode_search::SearchFold, s: &str, out: &mut String) {
    if s.is_ascii() {
        out.extend(s.bytes().filter(u8::is_ascii_alphanumeric).map(|b| char::from(b.to_ascii_lowercase())));
    } else {
        out.push_str(&fold.letters(s));
    }
}

impl Source {
    pub fn new(shape: u64) -> Self { Source { shape, ..Source::default() } }

    pub fn with_capacity(shape: u64, text: usize, ids: usize, rows: usize) -> Self {
        Source { shape, text: String::with_capacity(text), ids: String::with_capacity(ids), rows: Vec::with_capacity(rows), prefix: None }
    }

    pub(crate) fn with_capacity_from(prev: Option<&Source>) -> Self {
        let Some(prev) = prev else { return Self::new(0) };
        let pad = |n: usize| if n == 0 { 0 } else { n.saturating_add(n / 16).saturating_add(64) };
        Self::with_capacity(0, pad(prev.text.len()), pad(prev.ids.len()), pad(prev.rows.len()))
    }

    fn copy_prefix_from(prev: &Source, prefix_rows: usize, tail_text: usize, tail_ids: usize, tail_rows: usize) -> Option<Self> {
        if prefix_rows > prev.rows.len() || u32::try_from(prev.text.len()).is_err() || u32::try_from(prev.ids.len()).is_err() {
            return None;
        }
        let (text_end, ids_end) = prefix_rows
            .checked_sub(1)
            .map_or((0, 0), |last| (prev.rows[last].body.end as usize, prev.rows[last].id.end as usize));
        if text_end > prev.text.len() || ids_end > prev.ids.len() || !prev.text.is_char_boundary(text_end) || !prev.ids.is_char_boundary(ids_end) {
            return None;
        }
        let mut out = Self::with_capacity(0, text_end.saturating_add(tail_text), ids_end.saturating_add(tail_ids), prefix_rows.saturating_add(tail_rows));
        out.text.push_str(&prev.text[..text_end]);
        out.ids.push_str(&prev.ids[..ids_end]);
        out.rows.extend_from_slice(&prev.rows[..prefix_rows]);
        Some(out)
    }

    pub(crate) fn set_prefix(&mut self, prefix: SourcePrefix) { self.prefix = Some(Box::new(prefix)); }

    /// Hashes every field of `msg` that `copy_rows` reads for a prefix message (`0..shown - 1`)
    /// without decompressing settled prose. Returns `false` if a text part lacks a generation.
    pub(crate) fn hash_prefix_msg(msg: &Message, h: &mut DefaultHasher, hash_bubble: impl Fn(&str, &str, &mut DefaultHasher)) -> bool {
        match msg {
            Message::Assistant(a) => {
                (1u8, &a.id, a.parts.len()).hash(h);
                for (pi, part) in a.parts.iter().enumerate() {
                    if let Part::Text { text } = part {
                        let Some(part_gen) = a.part_gen(pi) else { return false };
                        (pi, part_gen.get(), text.len()).hash(h);
                    }
                }
            }
            Message::User { id, text } => {
                (2u8, id, text.len()).hash(h);
                let live = text.as_live_str();
                if text.is_settled() { (0u8, text.content_hash()).hash(h); }
                else if let Some(raw) = live { (1u8, raw).hash(h); }
                else { return false; }
                // Matches `App::bubble_text` (`features/mentions/src/badge.rs:110-114`): `set_user_mentions`
                // does not advance `prompt_extras_generation`, so check `@` / recorded mentions too.
                let needs_bubble = !session_view::user_markdown::skips_bubble_badges(text.len(), false)
                    && (text.may_have_session_id()
                        || live.map_or_else(|| !opencode_kit::mention::user_mentions(id).is_empty(), |raw| raw.contains('@')));
                needs_bubble.hash(h);
                if needs_bubble {
                    if let Some(raw) = live { hash_bubble(id, raw, h); } else { hash_bubble(id, &text.as_cow(), h); }
                }
            }
            Message::Note { id, .. } => (3u8, id).hash(h),
            Message::Compaction(_) => (4u8, msg.id()).hash(h),
            Message::Notice(_) => (5u8, msg.id()).hash(h),
        }
        true
    }

    /// Bulk-copies `prev`'s unchanged rows for `msgs[..msgs.len() - 1]` when `stamp`
    /// (`(source_id, flags, structural_rev, extras_gen)`), prefix length, and per-message
    /// metadata fingerprint all match, pre-sizing buffers for the trailing message.
    pub(crate) fn reuse_prefix(msgs: &[Message], prev: &Source, stamp: (u64, u8, u64, u64), hash_bubble: impl Fn(&str, &str, &mut DefaultHasher)) -> Option<(Self, SourcePrefix)> {
        let prefix_msgs = msgs.len().checked_sub(1).filter(|&n| n > 0)?;
        let meta = prev.prefix.as_deref().filter(|m| m.stamp == stamp && m.msgs == prefix_msgs)?;
        let mut h = DefaultHasher::new();
        if !msgs[..prefix_msgs].iter().all(|m| Self::hash_prefix_msg(m, &mut h, &hash_bubble)) || h.finish() != meta.fp {
            return None;
        }
        let (tail_text, tail_ids, tail_rows) = match &msgs[prefix_msgs] {
            Message::Assistant(a) => {
                let (b, c) = a.parts.iter().fold((0usize, 0usize), |(b, c), p| match p {
                    Part::Text { text } => (b.saturating_add(text.len()), c + 1),
                    _ => (b, c),
                });
                (b, a.id.len().saturating_mul(c), c)
            }
            Message::User { id, text } => (text.len(), id.len(), 1),
            _ => (0, 0, 0),
        };
        Some((Self::copy_prefix_from(prev, meta.rows, tail_text, tail_ids, tail_rows)?, meta.clone()))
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

    fn matches_key(&self, row: usize, id: &str, n: u32, kind: Kind) -> bool {
        let r = &self.rows[row];
        r.n == n && r.kind == kind && self.id(row) == id
    }

    fn write_key(&self, row: usize, out: &mut String) {
        out.clear();
        let id = self.id(row);
        match self.rows[row].kind {
            Kind::Bubble | Kind::UserMarkdown => { out.push_str("u-"); out.push_str(id); }
            Kind::Reply | Kind::Outline => { out.push_str("t-"); out.push_str(id); out.push('-'); push_u32(out, self.rows[row].n); }
        }
    }

    /// The timeline's key for the row: `u-{id}` for a bubble, `t-{id}-{n}` for a reply's text.
    pub fn key(&self, row: usize) -> String {
        match self.rows[row].kind {
            Kind::Bubble | Kind::UserMarkdown => ["u-", self.id(row)].concat(),
            Kind::Reply | Kind::Outline => format!("t-{}-{}", self.id(row), self.rows[row].n),
        }
    }

    /// Releases excess capacity (> 25% + 64 slack) once all transcript rows have been copied.
    pub fn compact(&mut self) {
        if shrink_excess(self.text.capacity(), self.text.len()) { self.text.shrink_to_fit(); }
        if shrink_excess(self.ids.capacity(), self.ids.len()) { self.ids.shrink_to_fit(); }
        if shrink_excess(self.rows.capacity(), self.rows.len()) { self.rows.shrink_to_fit(); }
    }

    /// Approximate owned heap bytes retained by this copied transcript source.
    pub fn estimated_bytes(&self) -> usize {
        self.text
            .capacity()
            .saturating_add(self.ids.capacity())
            .saturating_add(self.rows.capacity().saturating_mul(std::mem::size_of::<SourceRow>()))
            .saturating_add(if self.prefix.is_some() { std::mem::size_of::<SourcePrefix>() } else { 0 })
    }
}

/// Incremental full-transcript search index for a session's visible rows.
pub struct Index {
    pub source: Arc<Source>,
    /// Each row's letters (`SearchFold::letters` of what it shows), end to end.
    letters: Box<str>,
    ends: Box<[usize]>,
    rendered: Box<[Option<Arc<Rendered>>]>,
    keys: Box<[Arc<str>]>,
    by_key: HashMap<Arc<str>, u32>,
}

/// Alias for [`Index`] for callers naming the transcript search index explicitly.
pub type TranscriptIndex = Index;

fn build_row_map(p: &Index) -> HashMap<(&str, u32, Kind), usize> {
    (0..p.source.len()).map(|j| ((p.source.id(j), p.source.rows[j].n, p.source.rows[j].kind), j)).collect()
}

struct CandidateRows<'a> {
    index: &'a Index,
    finder: Option<memchr::memmem::Finder<'static>>,
    row: usize,
    /// Row of the next letters match at or after `row`, once found.
    hit: Option<usize>,
}

impl Iterator for CandidateRows<'_> {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let n = self.index.source.len();
        let Some(finder) = &self.finder else {
            if self.row >= n { return None; }
            self.row += 1;
            return Some(self.row - 1);
        };
        let is_outline = |r: usize| self.index.source.rows[r].kind == Kind::Outline;
        while self.row < n {
            if is_outline(self.row) { self.row += 1; return Some(self.row - 1); }
            let next = match self.hit {
                Some(h) if h >= self.row => h,
                _ => {
                    let at = self.index.start(self.row);
                    let h = finder.find(&self.index.letters.as_bytes()[at..])
                        .map_or(n, |f| self.row + self.index.ends[self.row..].partition_point(|&e| e <= at + f));
                    self.hit = Some(h);
                    h
                }
            };
            if let Some(o) = (self.row..next.min(n)).find(|&r| is_outline(r)) { self.row = o; continue; }
            if next >= n { self.row = n; return None; }
            self.row = next + 1;
            return Some(next);
        }
        None
    }
}

impl Index {
    /// The index of `source`, taking each unchanged row's letters, rendered text, and key from `prev`.
    pub fn build(source: Arc<Source>, prev: Option<&Index>) -> Index {
        let fold = opencode_search::SearchFold::default();
        let mut old: Option<HashMap<(&str, u32, Kind), usize>> = None;
        let mut prefix_matched = prev.is_some();
        let letters_cap = if source.is_empty() { 0 } else {
            prev.map_or(0, |p| p.letters.len().saturating_add(source.text.len().saturating_sub(p.source.text.len())))
        };
        let (mut letters, mut ends, mut rendered) = (String::with_capacity(letters_cap), Vec::with_capacity(source.len()), Vec::with_capacity(source.len()));
        let (mut keys, mut by_key, mut key_buf) = (Vec::with_capacity(source.len()), HashMap::with_capacity(source.len()), String::new());
        for i in 0..source.len() {
            let (row, row_id) = (&source.rows[i], source.id(i));
            let matched = match prev {
                Some(p) if i < p.source.len() && p.source.matches_key(i, row_id, row.n, row.kind) => Some((p, i)),
                Some(p) if i >= p.source.len() && prefix_matched => None,
                Some(p) => {
                    prefix_matched = false;
                    let map: &HashMap<(&str, u32, Kind), usize> = old.get_or_insert_with(|| build_row_map(p));
                    map.get(&(row_id, row.n, row.kind)).map(|&j| (p, j))
                }
                None => None,
            };
            let key = match matched {
                Some((p, j)) => Arc::clone(&p.keys[j]),
                None => { source.write_key(i, &mut key_buf); Arc::<str>::from(key_buf.as_str()) }
            };
            match matched.filter(|&(p, j)| p.source.rows[j].sig == row.sig && p.source.body(j) == source.body(i)) {
                Some((p, j)) => {
                    letters.push_str(&p.letters[p.start(j)..p.ends[j] - 1]);
                    rendered.push(p.rendered[j].clone());
                }
                None => {
                    let body = source.body(i);
                    let shows = match row.kind {
                        Kind::Reply => Some(Arc::new(match reply::transform(body) {
                            Some(t) => Rendered::new_with_transform(body, REPLY_DIALECT, &t),
                            None => Rendered::new_with(body, REPLY_DIALECT),
                        })),
                        Kind::UserMarkdown => Some(Arc::new(Rendered::new_with(body, session_view::user_markdown::DIALECT))),
                        Kind::Bubble | Kind::Outline => None,
                    };
                    match &shows {
                        Some(r) => r.texts().for_each(|t| {
                            push_letters(fold, t, &mut letters);
                            letters.push('\n');
                        }),
                        None => push_letters(fold, body, &mut letters),
                    }
                    rendered.push(shows);
                }
            }
            letters.push('\n');
            ends.push(letters.len());
            by_key.insert(Arc::clone(&key), i as u32);
            keys.push(key);
        }
        drop(old);
        by_key.shrink_to_fit();
        Index {
            source,
            letters: letters.into_boxed_str(),
            ends: ends.into_boxed_slice(),
            rendered: rendered.into_boxed_slice(),
            keys: keys.into_boxed_slice(),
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
    fn candidate_rows(&self, query: &str) -> CandidateRows<'_> {
        let needle = opencode_search::SearchFold::default().letters(query);
        let finder = (!needle.is_empty()).then(|| memchr::memmem::Finder::new(needle.as_bytes()).into_owned());
        CandidateRows { index: self, finder, row: 0, hit: None }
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
            (Kind::Reply, None) => reply::find(body, query, Case::Folded(fold), REPLY_DIALECT),
            #[cfg(not(target_arch = "wasm32"))]
            (Kind::Outline, _) => session_view::genui::find(body, query),
            #[cfg(target_arch = "wasm32")]
            (Kind::Outline, _) => session_view::genui::find_with(body, query, reply::find),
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
        index_body_bytes_capped(&self.letters, &self.ends, &self.rendered, &self.keys, &self.by_key, usize::MAX, false)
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
        results_body_bytes_capped(&self.hits, &self.by_key, usize::MAX)
    }
}
