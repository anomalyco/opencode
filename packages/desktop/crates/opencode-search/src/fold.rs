use std::num::NonZeroUsize;
use std::ops::Range;

use icu_normalizer::ComposingNormalizerBorrowed;
#[cfg(not(target_arch = "wasm32"))]
use unicode_segmentation::UnicodeSegmentation;

static NFKC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfkc();

/// A query chooses which distinctions it asks to keep. An unmarked query is the
/// projection kept in the index. A marked query verifies candidates against the source.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct SearchFold {
    accents: bool,
    vocalization: bool,
    hamza: bool,
    digits: bool,
}

pub(crate) fn vocalization(c: char) -> bool {
    matches!(c as u32, 0x591..=0x5bd | 0x5bf | 0x5c1..=0x5c2 | 0x5c4..=0x5c5 | 0x5c7 | 0x610..=0x61a | 0x64b..=0x65f | 0x670 | 0x6d6..=0x6ed)
}

fn accent(c: char) -> bool {
    matches!(c as u32, 0x300..=0x36f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0xfe20..=0xfe2f)
}

impl SearchFold {
    #[inline]
    pub fn for_query(s: &str) -> Self {
        if s.is_ascii() {
            return Self::default();
        }
        Self::for_query_unicode_cold(s)
    }

    #[cold]
    #[inline(never)]
    fn for_query_unicode_cold(s: &str) -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            match crate::unicode_ops() {
                Some(ops) => (ops.for_query)(s),
                None => for_query_unicode_fallback(s),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            for_query_unicode_impl(s)
        }
    }

    #[inline]
    pub fn fold(self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        self.fold_into(s, &mut out);
        out
    }

    /// Folds `s` into `out`, clearing and reusing its existing allocation.
    #[inline]
    pub fn fold_into(self, s: &str, out: &mut String) {
        out.clear();
        if s.is_ascii() {
            out.push_str(s);
            out.make_ascii_lowercase();
            return;
        }
        self.fold_unicode_into_cold(s, out);
    }

    #[cold]
    #[inline(never)]
    fn fold_unicode_into_cold(self, s: &str, out: &mut String) {
        #[cfg(target_arch = "wasm32")]
        {
            match crate::unicode_ops() {
                Some(ops) => (ops.fold_into)(self, s, out, ops.for_each_grapheme),
                None => fold_unicode_into_fallback(s, out),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            fold_unicode_into_impl(self, s, out);
        }
    }

    fn push(self, cluster: &str, out: &mut String) {
        if cluster.is_ascii() {
            append_ascii_lower(cluster, out);
            return;
        }
        // Compose before folding, including half-width kana plus a voiced mark and
        // Arabic presentation forms. Keep a whole source cluster as one highlight.
        let normalized = NFKC.normalize(cluster);
        for c in normalized.chars() {
            match c {
                'ß' | 'ẞ' => out.push_str("ss"),
                'İ' | 'ı' => out.push('i'),
                'ς' => out.push('σ'),
                'أ' | 'آ' | 'إ' | 'ٱ' if !self.hamza => out.push('ا'),
                'ي' | 'ى' => out.push('ی'),
                'ك' => out.push('ک'),
                'ہ' | 'ۀ' => out.push('ه'),
                'ך' => out.push('כ'),
                'ם' => out.push('מ'),
                'ן' => out.push('נ'),
                'ף' => out.push('פ'),
                'ץ' => out.push('צ'),
                '٠'..='٩' | '۰'..='۹' if !self.digits => {
                    out.push(char::from(b'0' + (c as u32 % 16) as u8))
                }
                'ـ'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{e0100}'..='\u{e01ef}' => (),
                c if !self.vocalization && vocalization(c) => (),
                c if !self.accents && accent(c) => (),
                'ø' | 'Ø' if !self.accents => out.push('o'),
                'ł' | 'Ł' if !self.accents => out.push('l'),
                'đ' | 'Đ' | 'ð' | 'Ð' if !self.accents => out.push('d'),
                'œ' | 'Œ' if !self.accents => out.push_str("oe"),
                'æ' | 'Æ' if !self.accents => out.push_str("ae"),
                'þ' | 'Þ' if !self.accents => out.push_str("th"),
                'ħ' | 'Ħ' if !self.accents => out.push('h'),
                'ŧ' | 'Ŧ' if !self.accents => out.push('t'),
                c if !self.accents
                    && matches!(c as u32, 0xc0..=0x24f | 0x370..=0x52f | 0x1e00..=0x1fff) =>
                {
                    out.extend(
                        crate::nfd()
                            .normalize_iter([c].into_iter())
                            .filter(|d| !accent(*d))
                            .flat_map(char::to_lowercase),
                    );
                }
                c => out.extend(c.to_lowercase()),
            }
        }
    }

    /// The fold with every character that isn't a letter or digit removed. Removing a fixed
    /// set of characters keeps substrings substrings, so when rendered text holds a query,
    /// the letters of its source hold the query's letters wherever markup inserts only
    /// punctuation. A cheap necessary condition before an exact match over rendered text.
    pub fn letters(self, s: &str) -> String {
        let mut out = self.fold(s);
        out.retain(char::is_alphanumeric);
        out
    }

    #[inline]
    pub fn fold_with_map(self, s: &str) -> Folded {
        if s.is_ascii() {
            return Folded {
                text: s.to_ascii_lowercase(),
                spans: Vec::new(),
            };
        }
        self.fold_with_map_unicode_cold(s)
    }

    #[cold]
    #[inline(never)]
    fn fold_with_map_unicode_cold(self, s: &str) -> Folded {
        #[cfg(target_arch = "wasm32")]
        {
            match crate::unicode_ops() {
                Some(ops) => (ops.fold_with_map)(self, s, ops.for_each_grapheme),
                None => fold_with_map_unicode_fallback(s),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            fold_with_map_unicode_impl(self, s)
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl SearchFold {
    #[inline]
    pub(crate) fn for_query_with(s: &str, use_unicode: bool) -> Self {
        if s.is_ascii() {
            return Self::default();
        }
        if use_unicode {
            Self::for_query_unicode_cold(s)
        } else {
            for_query_unicode_fallback(s)
        }
    }

    #[inline]
    pub(crate) fn fold_with(self, s: &str, use_unicode: bool) -> String {
        let mut out = String::with_capacity(s.len());
        self.fold_into_with(s, &mut out, use_unicode);
        out
    }

    #[inline]
    pub(crate) fn fold_into_with(self, s: &str, out: &mut String, use_unicode: bool) {
        out.clear();
        if s.is_ascii() {
            out.push_str(s);
            out.make_ascii_lowercase();
            return;
        }
        if use_unicode {
            self.fold_unicode_into_cold(s, out);
        } else {
            fold_unicode_into_fallback(s, out);
        }
    }

    #[inline]
    pub(crate) fn fold_with_map_with(self, s: &str, use_unicode: bool) -> Folded {
        if s.is_ascii() {
            return Folded {
                text: s.to_ascii_lowercase(),
                spans: Vec::new(),
            };
        }
        if use_unicode {
            self.fold_with_map_unicode_cold(s)
        } else {
            fold_with_map_unicode_fallback(s)
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn for_query_unicode_fallback(s: &str) -> SearchFold {
    let mut f = SearchFold::default();
    for c in s.chars().filter(|c| !c.is_ascii()) {
        f.vocalization |= vocalization(c);
        f.hamza |= matches!(c, 'أ' | 'آ' | 'إ' | 'ٱ');
        f.digits |= matches!(c, '٠'..='٩' | '۰'..='۹');
        f.accents |= accent(c) || matches!(c, 'ø' | 'Ø' | 'ł' | 'Ł' | 'đ' | 'Đ');
    }
    f
}

/// True for ASCII bytes that never join with an adjacent safe ASCII byte under UAX #29
/// (only `\r` can join forward into `\r\n`).
#[inline]
fn is_safe_ascii(b: u8) -> bool {
    b.is_ascii() && b != b'\r'
}

/// Returns the end of a contiguous safe ASCII prefix of `bytes[start..]`, leaving one guard
/// byte before any non-ASCII byte so base-plus-combining-mark clusters stay together.
#[inline]
fn safe_ascii_run_end(bytes: &[u8], start: usize) -> usize {
    let Some(rel) = bytes[start..].iter().position(|&b| !is_safe_ascii(b)) else {
        return bytes.len();
    };
    let end = start + rel;
    if rel > 0 && !bytes[end].is_ascii() {
        end - 1
    } else {
        end
    }
}

#[inline]
fn append_ascii_lower(src: &str, out: &mut String) {
    let start = out.len();
    out.push_str(src);
    out[start..].make_ascii_lowercase();
}

/// Splits `s` into guaranteed-independent 1:1 ASCII runs (`true`) and minimal slow slices
/// (`false`) that preserve exact UAX #29 extended grapheme cluster boundaries, keeping one
/// guard ASCII byte before any non-ASCII byte (combining marks) and one guard ASCII byte after
/// any non-ASCII byte or `\r` (`Prepend` and `\r\n`).
#[inline]
fn visit_unicode_runs(s: &str, mut visit: impl FnMut(Range<usize>, bool)) {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut fast_end = safe_ascii_run_end(bytes, 0);
    while i < bytes.len() {
        if fast_end > i {
            visit(i..fast_end, true);
            i = fast_end;
            if i == bytes.len() {
                break;
            }
        }
        let slow_start = i;
        i += 1;
        while i < bytes.len() {
            if is_safe_ascii(bytes[i - 1]) {
                fast_end = safe_ascii_run_end(bytes, i);
                if fast_end > i {
                    break;
                }
            }
            i += 1;
        }
        visit(slow_start..i, false);
    }
}

#[cfg(target_arch = "wasm32")]
fn fold_unicode_into_fallback(s: &str, out: &mut String) {
    out.reserve(s.len());
    visit_unicode_runs(s, |range, is_ascii| {
        if is_ascii {
            append_ascii_lower(&s[range], out);
            return;
        }
        out.extend(s[range].chars().flat_map(char::to_lowercase));
    });
}

#[cfg(target_arch = "wasm32")]
fn fold_with_map_unicode_fallback(s: &str) -> Folded {
    let mut text = String::with_capacity(s.len());
    let mut spans = Vec::new();
    visit_unicode_runs(s, |range, is_ascii| {
        if is_ascii {
            spans.push(Span::ascii(text.len(), range.start));
            append_ascii_lower(&s[range], &mut text);
            return;
        }
        let base = range.start;
        for (rel, c) in s[range].char_indices() {
            let folded_start = text.len();
            text.extend(c.to_lowercase());
            if folded_start != text.len() {
                let at = base + rel;
                spans.push(Span::cluster(folded_start, at, at + c.len_utf8()));
            }
        }
    });
    Folded { text, spans }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn for_query_unicode_impl(s: &str) -> SearchFold {
    let mut f = SearchFold::default();
    for c in s.chars().filter(|c| !c.is_ascii()) {
        f.vocalization |= vocalization(c);
        f.hamza |= matches!(c, 'أ' | 'آ' | 'إ' | 'ٱ');
        f.digits |= matches!(c, '٠'..='٩' | '۰'..='۹');
        f.accents |= accent(c)
            || matches!(c.to_ascii_lowercase(), 'ø' | 'Ø' | 'ł' | 'Ł' | 'đ' | 'Đ')
            || (c != 'İ'
                && matches!(c as u32, 0xc0..=0x24f | 0x370..=0x52f | 0x1e00..=0x1fff)
                && crate::nfd()
                    .normalize_iter([c].into_iter())
                    .any(accent));
    }
    f
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn fold_unicode_into_impl(
    fold: SearchFold,
    s: &str,
    out: &mut String,
    #[cfg(target_arch = "wasm32")] graphemes: crate::GraphemeVisitor,
) {
    out.reserve(s.len());
    visit_unicode_runs(s, |range, is_ascii| {
        if is_ascii {
            append_ascii_lower(&s[range], out);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        for cluster in s[range].graphemes(true) {
            fold.push(cluster, out);
        }
        #[cfg(target_arch = "wasm32")]
        crate::visit_graphemes(graphemes, &s[range], |_, cluster| {
            fold.push(cluster, out);
            true
        });
    });
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn fold_with_map_unicode_impl(
    fold: SearchFold,
    s: &str,
    #[cfg(target_arch = "wasm32")] graphemes: crate::GraphemeVisitor,
) -> Folded {
    let mut text = String::with_capacity(s.len());
    let mut spans = Vec::new();
    visit_unicode_runs(s, |range, is_ascii| {
        if is_ascii {
            spans.push(Span::ascii(text.len(), range.start));
            append_ascii_lower(&s[range], &mut text);
            return;
        }
        let base = range.start;
        #[cfg(not(target_arch = "wasm32"))]
        for (rel, g) in s[range].grapheme_indices(true) {
            let folded_start = text.len();
            fold.push(g, &mut text);
            if folded_start != text.len() {
                let at = base + rel;
                spans.push(Span::cluster(folded_start, at, at + g.len()));
            }
        }
        #[cfg(target_arch = "wasm32")]
        crate::visit_graphemes(graphemes, &s[range], |rel, g| {
            let folded_start = text.len();
            fold.push(g, &mut text);
            if folded_start != text.len() {
                let at = base + rel;
                spans.push(Span::cluster(folded_start, at, at + g.len()));
            }
            true
        });
    });
    Folded { text, spans }
}

/// One folded-to-source span (`3 * size_of::<usize>()` via `Option<NonZeroUsize>` niche, matching
/// `(usize, Range<usize>)` so dense non-ASCII rows pay no extra bytes).
#[derive(Debug)]
struct Span {
    folded_start: usize,
    src_start: usize,
    /// Exclusive source end for an atomic cluster/char span; `None` for a 1:1 ASCII run.
    cluster_src_end: Option<NonZeroUsize>,
}

impl Span {
    #[inline]
    fn ascii(folded_start: usize, src_start: usize) -> Self {
        Self { folded_start, src_start, cluster_src_end: None }
    }

    #[inline]
    fn cluster(folded_start: usize, src_start: usize, src_end: usize) -> Self {
        debug_assert!(src_end > src_start);
        Self { folded_start, src_start, cluster_src_end: NonZeroUsize::new(src_end) }
    }

    #[inline]
    fn source_start(&self, folded: usize) -> usize {
        match self.cluster_src_end {
            Some(_) => self.src_start,
            None => self.src_start + (folded - self.folded_start),
        }
    }

    #[inline]
    fn source_end(&self, folded_end: usize) -> usize {
        match self.cluster_src_end {
            Some(end) => end.get(),
            None => self.src_start + (folded_end - self.folded_start),
        }
    }
}

#[derive(Debug)]
pub struct Folded {
    pub(crate) text: String,
    spans: Vec<Span>,
}

impl Folded {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn estimated_bytes(&self) -> usize {
        self.text.capacity().saturating_add(
            self.spans
                .capacity()
                .saturating_mul(std::mem::size_of::<Span>()),
        )
    }

    /// An expansion such as `ß` → `ss` still highlights exactly one source grapheme.
    pub fn source_range(&self, range: Range<usize>) -> Option<Range<usize>> {
        if range.is_empty() || self.text.get(range.clone()).is_none() {
            return None;
        }
        if self.spans.is_empty() {
            return Some(range);
        }
        let a = self.spans.partition_point(|s| s.folded_start <= range.start) - 1;
        let b = self.spans.partition_point(|s| s.folded_start < range.end) - 1;
        Some(self.spans[a].source_start(range.start)..self.spans[b].source_end(range.end))
    }
}
