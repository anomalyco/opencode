//! The model list's search. Desktop's own (`providers/models/search.ts`) matches the query
//! against a model's name, its provider and its id, ignoring case and punctuation: `gpt5` finds
//! `GPT-5.5` as `gpt 5` does, and the picker lists what it finds by name.
//!
//! That plain substring still misses a slip of the fingers: `gemiin` finds nothing (t1389).
//! The letters of the query appearing in order count too, scored below every match Desktop
//! would make, so a typo reaches the model it meant without reordering the rest.

use std::borrow::Cow;

/// A field that starts with the query: Desktop's own best match.
const PREFIX: i64 = 20_000;
/// The query inside a field: any other match Desktop makes.
const CONTAINS: i64 = 10_000;
/// Letters in order, a slip of the fingers, stay under this, below every match Desktop makes.
const SCATTERED: i64 = 5_000;
/// Fields after the name (the provider, the id) rank a little lower than the name.
const FIELD: i64 = 100;
/// A field that matches the query whole leads other prefix matches on the same field without
/// overtaking an earlier field (`EXACT < FIELD`).
const EXACT: i64 = 50;

/// `normalizeModelSearch`: lowercased, with every run of punctuation or spaces as one space.
pub fn normalize(value: &str) -> String {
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
    for c in text.chars() {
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

/// Whether `score` is a match Desktop's own search makes (the query inside a field), rather than
/// only the query's letters in order. A list that does not rank by score has nowhere to put the
/// second kind below the first, so it shows them only when the first finds nothing.
pub fn named(score: i64) -> bool {
    score >= SCATTERED
}

/// How well `query` finds an entry with these fields (`name`, provider, id), best first;
/// `None` when it doesn't. An exact field beats starts-with, starts-with beats contains, and all
/// three beat letters in order; ties within a tier leave ordering to the caller.
pub fn score(query: &str, fields: &[&str]) -> Option<i64> {
    let needle = normalize(query);
    if needle.is_empty() {
        return Some(0);
    }
    // `compactModelSearch`: "gpt5" still finds "GPT-5.5".
    let tight = strip_spaces(&needle);
    let tight: &str = &tight;
    let mut best: Option<i64> = None;
    for (n, field) in fields.iter().enumerate() {
        let near = -(n as i64) * FIELD;
        let text = normalize(field);
        let packed = strip_spaces(&text);
        let packed: &str = &packed;
        let hit = if text == needle || packed == tight {
            Some(PREFIX + EXACT + near)
        } else if text.starts_with(&needle) || packed.starts_with(tight) {
            Some(PREFIX + near)
        } else if text.contains(&needle) || packed.contains(tight) {
            Some(CONTAINS + near)
        } else {
            scattered(&needle, &text).map(|s| (s + near).clamp(1, SCATTERED - 1))
        };
        best = best.max(hit);
    }
    best
}

#[inline]
fn strip_spaces(value: &str) -> Cow<'_, str> {
    if value.contains(' ') {
        Cow::Owned(value.replace(' ', ""))
    } else {
        Cow::Borrowed(value)
    }
}

/// Letters of `query` anywhere in `value`, in order: a run of them, and one at the start of a
/// word, count for more, as Rune's combobox scores them. The query's spaces are skipped, so
/// "gpt 5" still reaches "gpt55".
fn scattered(query: &str, value: &str) -> Option<i64> {
    let mut needle = query.chars().filter(|c| !c.is_whitespace());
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
