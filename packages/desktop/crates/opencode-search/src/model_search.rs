//! Keep the compact matches from `providers/models/search.ts` (`gpt5` → `GPT-5.5`).
//! Model names often put the version first, so also match reordered terms
//! (`sol6` → `GPT-6.3 Sol`) before falling back to letters in order.

use crate::tokenizer::{Mode, tokenize_borrowed};

/// Prepare once for the whole catalog. Settings also uses the single-phrase
/// [`score`] for commands, where splitting names from versions doesn't apply.
pub struct Query {
    tight: String,
    terms: Vec<String>,
}

impl Query {
    #[inline]
    pub fn new(query: &str) -> Self {
        if query.is_empty() {
            return Self { tight: String::new(), terms: Vec::new() };
        }
        Self::new_non_empty(query)
    }

    fn new_non_empty(query: &str) -> Self {
        let mut text = normalized(query, true);
        if text.is_empty() {
            return Self { tight: text, terms: Vec::new() };
        }
        let mut terms = Vec::new();
        for word in text.split_whitespace() {
            // Keep short IDs (o3, 4o, r1) and sizes (7B) intact. Reordering
            // a lone letter and a digit made "o3" match "Gemini 3 Pro".
            if word.bytes().filter(u8::is_ascii_alphabetic).count() == 1 && word.is_ascii() {
                terms.push(word.to_owned());
                continue;
            }
            tokenize_borrowed(word, Mode::Query, |_, range, _| {
                terms.push(word[range].to_owned());
            });
        }
        text.retain(|c| c != ' ');
        Self { tight: text, terms }
    }

    pub fn exact(&self, field: &str) -> bool {
        if self.tight.is_empty() {
            return false;
        }
        if field.is_ascii() {
            return field
                .bytes()
                .filter(u8::is_ascii_alphanumeric)
                .map(|b| b.to_ascii_lowercase())
                .eq(self.tight.bytes());
        }
        let mut packed = StackText::new();
        fill_packed(field, &mut packed);
        packed.as_str() == self.tight.as_str()
    }

    pub fn score(&self, fields: &[&str]) -> Option<i64> {
        score_fields(&self.tight, &self.terms, fields, scattered)
    }

    /// Hidden models can only enter results on a direct hit. Skip subsequence
    /// scoring while checking the catalog for eligible names and IDs.
    pub fn matches_named(&self, fields: &[&str]) -> bool {
        if self.tight.is_empty() || fields.is_empty() {
            return false;
        }
        let mut scratch = Scratch::new();
        fields.iter().any(|&field| {
            score_field(&self.tight, &self.terms, field, 0, &mut scratch, |_, _| None).is_some()
        })
    }
}

/// A field that starts with the query.
const PREFIX: i64 = 20_000;
/// The query inside a field.
const CONTAINS: i64 = 10_000;
/// All terms occur in a field, in any order.
const TERMS: i64 = 7_500;
/// A loose match never displaces a direct match.
const SCATTERED: i64 = 5_000;
/// Fields after the name (the provider, the id) rank a little lower than the name.
const FIELD: i64 = 100;
/// A field that matches the query whole leads other prefix matches on the same field without
/// overtaking an earlier field (`EXACT < FIELD`).
const EXACT: i64 = 50;

/// `normalizeModelSearch`: lowercase and separate words at punctuation.
pub fn normalize(value: &str) -> String {
    normalized(value, false)
}

/// Accept "opus 4 6" alongside "4.6" and IDs like `claude-opus-4-6`, while keeping sizes separate
/// in "Llama 3.1 405B" and "Qwen2.5-7B".
#[inline]
fn skip_version_sep(bytes: &[u8], i: usize, byte: u8) -> bool {
    (byte == b'.'
        || (matches!(byte, b'-' | b' ')
            && !bytes.get(i + 2).is_some_and(u8::is_ascii_alphanumeric)))
        && i > 0
        && bytes[i - 1].is_ascii_digit()
        && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
}

fn normalized(value: &str, model: bool) -> String {
    // ASCII needs no Unicode case mapping (or its whole-string copy): fold each char as it is
    // pushed. Anything else lowercases once up front, keeping `str::to_lowercase`'s final-sigma rule.
    let lowered;
    let text = if value.is_ascii() {
        value
    } else {
        lowered = value.to_lowercase();
        lowered.as_str()
    };
    let mut out = String::with_capacity(text.len());
    let mut gap = false;
    let bytes = text.as_bytes();
    for (i, c) in text.char_indices() {
        if model && skip_version_sep(bytes, i, bytes[i]) {
            continue;
        }
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c.to_ascii_lowercase());
        } else {
            gap = true;
        }
    }
    out
}

/// Direct matches include reordered terms. Unranked lists show looser
/// subsequences only when there are no direct matches.
pub fn named(score: i64) -> bool {
    score >= SCATTERED
}

/// How well `query` finds an entry with these fields (`name`, provider, id), best first;
/// `None` when it doesn't. An exact field beats starts-with, starts-with beats contains, and all
/// three beat letters in order; ties within a tier leave ordering to the caller.
pub fn score(query: &str, fields: &[&str]) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let mut needle = StackText::new();
    fill_packed(query, &mut needle);
    score_fields(needle.as_str(), &[], fields, scattered)
}

fn score_fields(
    tight: &str,
    terms: &[String],
    fields: &[&str],
    loose: impl Fn(&str, &str) -> Option<i64>,
) -> Option<i64> {
    if tight.is_empty() {
        return Some(0);
    }
    if fields.is_empty() {
        return None;
    }
    let mut scratch = Scratch::new();
    let mut best: Option<i64> = None;
    for (n, &field) in fields.iter().enumerate() {
        let near = -(n as i64) * FIELD;
        best = best.max(score_field(tight, terms, field, near, &mut scratch, &loose));
    }
    best
}

fn score_field(
    tight: &str,
    terms: &[String],
    field: &str,
    near: i64,
    scratch: &mut Scratch,
    loose: impl Fn(&str, &str) -> Option<i64>,
) -> Option<i64> {
    let (text, packed) = scratch.fill(field, !terms.is_empty());
    if packed == tight {
        Some(PREFIX + EXACT + near)
    } else if packed.starts_with(tight) {
        Some(PREFIX + near)
    } else if terms.len() > 1 && !versions_match(terms, text) {
        // "6sol" is a substring of "gpt56sol", but 6 is the minor version.
        None
    } else if packed.contains(tight) {
        Some(CONTAINS + near)
    } else {
        reordered(terms, text, packed, &loose)
            .or_else(|| loose(tight, text).map(|s| s.min(SCATTERED - 1)))
            .map(|s| (s + near).max(1))
    }
}

fn versions_match(terms: &[String], text: &str) -> bool {
    terms
        .iter()
        .filter(|term| term.bytes().all(|b| b.is_ascii_digit()))
        .all(|term| {
            text.split(|c: char| !c.is_ascii_digit())
                .any(|v| v.starts_with(term))
        })
}

/// Reordered terms must still refer to the same field.
fn reordered(
    terms: &[String],
    text: &str,
    packed: &str,
    loose: impl Fn(&str, &str) -> Option<i64>,
) -> Option<i64> {
    if terms.len() < 2 {
        return None;
    }
    let mut score = TERMS;
    for term in terms {
        if !packed.contains(term) {
            score = score.min(loose(term, text)?.clamp(1, SCATTERED - 1));
        }
    }
    Some(score)
}

const STACK_CAP: usize = 256;

/// Stack-backed UTF-8 scratch buffer that spills to a reusable `String` past `STACK_CAP` bytes.
struct StackText {
    buf: [u8; STACK_CAP],
    len: usize,
    heap: String,
}

impl StackText {
    #[inline]
    const fn new() -> Self {
        Self { buf: [0; STACK_CAP], len: 0, heap: String::new() }
    }

    #[inline]
    fn clear(&mut self) {
        self.len = 0;
        self.heap.clear();
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0 && self.heap.is_empty()
    }

    #[inline]
    fn as_str(&self) -> &str {
        if !self.heap.is_empty() {
            return self.heap.as_str();
        }
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or_default()
    }

    #[inline]
    fn push_ascii(&mut self, byte: u8) {
        debug_assert!(byte.is_ascii());
        if self.heap.is_empty() && self.len < STACK_CAP {
            self.buf[self.len] = byte;
            self.len += 1;
            return;
        }
        if !self.heap.is_empty() {
            self.heap.push(byte as char);
            return;
        }
        self.push_char(byte as char);
    }

    #[inline]
    fn push_char(&mut self, ch: char) {
        let mut encoded = [0u8; 4];
        self.push_str(ch.encode_utf8(&mut encoded));
    }

    #[inline]
    fn push_str(&mut self, text: &str) {
        if !self.heap.is_empty() {
            self.heap.push_str(text);
            return;
        }
        let bytes = text.as_bytes();
        if let Some(dst) = self.buf.get_mut(self.len..).and_then(|rest| rest.get_mut(..bytes.len()))
        {
            dst.copy_from_slice(bytes);
            self.len += bytes.len();
            return;
        }
        self.spill(text);
    }

    #[cold]
    #[inline(never)]
    fn spill(&mut self, extra: &str) {
        self.heap.reserve(self.len.saturating_add(extra.len()));
        self.heap.push_str(std::str::from_utf8(&self.buf[..self.len]).unwrap_or_default());
        self.heap.push_str(extra);
        self.len = 0;
    }
}

/// Reusable dual scratch buffer populated in one pass: space-separated `text` and space-free
/// `packed` (populated lazily once the first word gap is emitted).
struct Scratch {
    text: StackText,
    packed: StackText,
    has_space: bool,
}

impl Scratch {
    #[inline]
    const fn new() -> Self {
        Self { text: StackText::new(), packed: StackText::new(), has_space: false }
    }

    #[inline]
    fn clear(&mut self) {
        self.text.clear();
        if self.has_space {
            self.packed.clear();
            self.has_space = false;
        }
    }

    #[inline]
    fn push_gap(&mut self) {
        if self.text.is_empty() {
            return;
        }
        if !self.has_space {
            self.has_space = true;
            self.packed.push_str(self.text.as_str());
        }
        self.text.push_ascii(b' ');
    }

    fn fill(&mut self, value: &str, model: bool) -> (&str, &str) {
        self.clear();
        let mut gap = false;
        if value.is_ascii() {
            let bytes = value.as_bytes();
            for (i, &byte) in bytes.iter().enumerate() {
                if model && skip_version_sep(bytes, i, byte) {
                    continue;
                }
                if byte.is_ascii_alphanumeric() {
                    if gap {
                        self.push_gap();
                    }
                    let folded = byte.to_ascii_lowercase();
                    self.text.push_ascii(folded);
                    if self.has_space {
                        self.packed.push_ascii(folded);
                    }
                    gap = false;
                } else {
                    gap = true;
                }
            }
        } else {
            let lowered = value.to_lowercase();
            let bytes = lowered.as_bytes();
            for (i, ch) in lowered.char_indices() {
                if model && skip_version_sep(bytes, i, bytes[i]) {
                    continue;
                }
                if ch.is_alphanumeric() {
                    if gap {
                        self.push_gap();
                    }
                    self.text.push_char(ch);
                    if self.has_space {
                        self.packed.push_char(ch);
                    }
                    gap = false;
                } else {
                    gap = true;
                }
            }
        }
        let text = self.text.as_str();
        let packed = if self.has_space { self.packed.as_str() } else { text };
        (text, packed)
    }
}

fn fill_packed(value: &str, out: &mut StackText) {
    out.clear();
    if value.is_ascii() {
        for byte in value.bytes().filter(u8::is_ascii_alphanumeric) {
            out.push_ascii(byte.to_ascii_lowercase());
        }
        return;
    }
    if value.contains('Σ') {
        // Contextual final sigma (`Σ` -> `ς` vs `σ`) is the only rule where `str::to_lowercase`
        // differs from streaming `char::to_lowercase`.
        for ch in value.to_lowercase().chars().filter(|c| c.is_alphanumeric()) {
            out.push_char(ch);
        }
        return;
    }
    for ch in value.chars().flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()) {
        out.push_char(ch);
    }
}

/// Letters of the compact query in order, rewarding runs and word starts.
fn scattered(query: &str, value: &str) -> Option<i64> {
    let mut needle = query.chars();
    let mut want = needle.next();
    let (mut score, mut run, mut word) = (0, false, true);
    for c in value.chars() {
        if c == ' ' {
            run = false;
            word = true;
            continue;
        }
        if want == Some(c) {
            score += 10 + if run { 12 } else { 0 } + if word { 8 } else { 0 };
            run = true;
            want = needle.next();
        } else {
            run = false;
            score -= 1;
        }
        word = false;
    }
    want.is_none().then_some(score)
}
