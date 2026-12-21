//! Keep the compact matches from `providers/models/search.ts` (`gpt5` → `GPT-5.5`).
//! Model names often put the version first, so also match reordered terms
//! (`sol6` → `GPT-6.3 Sol`) before falling back to letters in order.

use std::borrow::Cow;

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
        !self.tight.is_empty()
            && normalize(field)
                .bytes()
                .filter(|&b| b != b' ')
                .eq(self.tight.bytes())
    }

    pub fn score(&self, fields: &[&str]) -> Option<i64> {
        score_fields(&self.tight, &self.terms, fields, scattered)
    }

    /// Hidden models can only enter results on a direct hit. Skip subsequence
    /// scoring while checking the catalog for eligible names and IDs.
    pub fn matches_named(&self, fields: &[&str]) -> bool {
        !self.tight.is_empty()
            && fields.iter().any(|field| {
                score_fields(&self.tight, &self.terms, &[*field], |_, _| None).is_some()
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
        // Accept "opus 4 6" alongside "4.6" and IDs like claude-opus-4-6.
        // Keep sizes separate in "Llama 3.1 405B" and "Qwen2.5-7B".
        if model
            && (c == '.'
                || (matches!(c, '-' | ' ')
                    && !bytes.get(i + 2).is_some_and(u8::is_ascii_alphanumeric)))
            && i > 0
            && bytes[i - 1].is_ascii_digit()
            && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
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
    let needle = normalize(query);
    score_fields(&strip_spaces(&needle), &[], fields, scattered)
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
    let mut best: Option<i64> = None;
    for (n, field) in fields.iter().enumerate() {
        let near = -(n as i64) * FIELD;
        let text = normalized(field, !terms.is_empty());
        let packed = strip_spaces(&text);
        let hit = if packed == tight {
            Some(PREFIX + EXACT + near)
        } else if packed.starts_with(tight) {
            Some(PREFIX + near)
        } else if terms.len() > 1 && !versions_match(terms, &text) {
            // "6sol" is a substring of "gpt56sol", but 6 is the minor version.
            None
        } else if packed.contains(tight) {
            Some(CONTAINS + near)
        } else {
            reordered(terms, &text, &packed, &loose)
                .or_else(|| loose(tight, &text).map(|s| s.min(SCATTERED - 1)))
                .map(|s| (s + near).max(1))
        };
        best = best.max(hit);
    }
    best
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

#[inline]
fn strip_spaces(value: &str) -> Cow<'_, str> {
    if value.contains(' ') {
        Cow::Owned(value.replace(' ', ""))
    } else {
        Cow::Borrowed(value)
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
