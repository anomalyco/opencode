//! Model names, IDs and providers. Keep compact matches (`gpt5` → `GPT-5.5`) ahead
//! of reordered terms (`sol6` → `GPT-6.3 Sol`), then fall back to letters in order.

use std::borrow::Cow;

use crate::tokenizer::{Mode, tokenize_borrowed};

/// Prepare once for the whole catalog. Settings also uses the single-phrase
/// [`score`] for commands, where splitting names from versions doesn't apply.
pub struct Query {
    tight: String,
    terms: Vec<String>,
}

impl Query {
    pub fn new(query: &str) -> Self {
        let mut tight = normalize(query);
        let mut terms: Vec<String> = Vec::new();
        tokenize_borrowed(&tight, Mode::Query, |_, range, _| {
            let word = &tight[range];
            // Keep the digits of a dotted version together: `sol6.3` and `sol63`
            // should agree, and neither should find version 3.6.
            if word.starts_with(|c: char| c.is_ascii_digit())
                && let Some(last) = terms.last_mut()
                && last.ends_with(|c: char| c.is_ascii_digit())
            {
                last.push_str(word);
            } else {
                terms.push(word.to_owned());
            }
        });
        tight.retain(|c| c != ' ');
        Self { tight, terms }
    }

    pub fn exact(&self, field: &str) -> bool {
        !self.tight.is_empty()
            && normalize(field)
                .bytes()
                .filter(|&b| b != b' ')
                .eq(self.tight.bytes())
    }

    pub fn score(&self, fields: &[&str]) -> Option<i64> {
        score_fields(&self.tight, &self.terms, fields)
    }
}

/// A field that starts with the query: Desktop's own best match.
const PREFIX: i64 = 20_000;
/// The query inside a field: any other match Desktop makes.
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
    score_fields(&strip_spaces(&needle), &[], fields)
}

fn score_fields(tight: &str, terms: &[String], fields: &[&str]) -> Option<i64> {
    if tight.is_empty() {
        return Some(0);
    }
    let mut best: Option<i64> = None;
    for (n, field) in fields.iter().enumerate() {
        let near = -(n as i64) * FIELD;
        let text = normalize(field);
        let packed = strip_spaces(&text);
        let hit = if packed == tight {
            Some(PREFIX + EXACT + near)
        } else if packed.starts_with(tight) {
            Some(PREFIX + near)
        } else if packed.contains(tight) {
            Some(CONTAINS + near)
        } else {
            reordered(terms, &text, &packed)
                .or_else(|| scattered(tight, &text).map(|s| s.min(SCATTERED - 1)))
                .map(|s| (s + near).max(1))
        };
        best = best.max(hit);
    }
    best
}

/// Reordered terms must still refer to the same field. Match a version
/// from its first digit so `sol6` doesn't pick up `GPT-5.6 Sol`.
fn reordered(terms: &[String], text: &str, packed: &str) -> Option<i64> {
    if terms.len() < 2 {
        return None;
    }
    let mut score = TERMS;
    for term in terms {
        if term.starts_with(|c: char| c.is_ascii_digit()) {
            if !packed
                .split(|c: char| !c.is_ascii_digit())
                .any(|v| v.starts_with(term))
            {
                return None;
            }
        } else if !packed.contains(term) {
            score = score.min(scattered(term, text)?.clamp(1, SCATTERED - 1));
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
