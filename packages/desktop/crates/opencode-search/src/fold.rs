use std::ops::Range;

use icu_normalizer::ComposingNormalizerBorrowed;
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
                Some(ops) => (ops.fold_into)(self, s, out),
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
            out.extend(cluster.bytes().map(|b| char::from(b.to_ascii_lowercase())));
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
                Some(ops) => (ops.fold_with_map)(self, s),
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

#[cfg(target_arch = "wasm32")]
fn fold_unicode_into_fallback(s: &str, out: &mut String) {
    out.reserve(s.len());
    out.extend(s.chars().flat_map(char::to_lowercase));
}

#[cfg(target_arch = "wasm32")]
fn fold_with_map_unicode_fallback(s: &str) -> Folded {
    let mut text = String::with_capacity(s.len());
    let mut spans = Vec::new();
    for (at, c) in s.char_indices() {
        let start = text.len();
        text.extend(c.to_lowercase());
        if start != text.len() {
            spans.push((start, at..at + c.len_utf8()));
        }
    }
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
pub(crate) fn fold_unicode_into_impl(fold: SearchFold, s: &str, out: &mut String) {
    out.reserve(s.len());
    for cluster in s.graphemes(true) {
        fold.push(cluster, out);
    }
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn fold_with_map_unicode_impl(fold: SearchFold, s: &str) -> Folded {
    let mut text = String::with_capacity(s.len());
    let mut spans = Vec::new();
    for (at, g) in s.grapheme_indices(true) {
        let start = text.len();
        fold.push(g, &mut text);
        if start != text.len() {
            spans.push((start, at..at + g.len()));
        }
    }
    Folded { text, spans }
}

#[derive(Debug)]
pub struct Folded {
    pub(crate) text: String,
    spans: Vec<(usize, Range<usize>)>,
}

impl Folded {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn estimated_bytes(&self) -> usize {
        self.text.capacity().saturating_add(
            self.spans
                .capacity()
                .saturating_mul(std::mem::size_of::<(usize, Range<usize>)>()),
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
        let a = self.spans.partition_point(|(i, _)| *i <= range.start) - 1;
        let b = self.spans.partition_point(|(i, _)| *i < range.end) - 1;
        Some(self.spans[a].1.start..self.spans[b].1.end)
    }
}
