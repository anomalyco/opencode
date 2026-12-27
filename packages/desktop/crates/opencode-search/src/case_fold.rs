//! Allocation-free Unicode case-folding substring helpers matching
//! `str::to_lowercase().contains(...)`.
//!
//! Unlike [`crate::SearchFold`], these helpers preserve accents, vocalization, and digits; they
//! implement exact `str::to_lowercase` parity for lightweight filter fields and menus.

use std::borrow::Cow;

/// Lowercases `q`, borrowing it without allocating when it is already lowercase ASCII.
///
/// Does not trim whitespace; callers filtering user input with leading or trailing spaces pass
/// `raw.trim()`.
#[inline]
pub fn lower_query(q: &str) -> Cow<'_, str> {
    if q.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(q)
    } else {
        Cow::Owned(q.to_lowercase())
    }
}

/// Returns `true` when an ASCII `lower_ascii` needle contains neither `'i'` nor `'k'`.
///
/// Only `İ` (`U+0130` -> `"i\u{0307}"`) and `K` (`U+212A` -> `"k"`) lowercase from non-ASCII into
/// ASCII under `str::to_lowercase`, and UTF-8 multi-byte sequences never contain ASCII bytes, so
/// needles without `'i'` or `'k'` can use an ASCII byte-window scan on non-ASCII haystacks too.
#[inline]
fn is_ascii_safe(lower_ascii: &str) -> bool {
    !lower_ascii.bytes().any(|b| matches!(b, b'i' | b'k'))
}

/// Pre-folded query matching `hay.to_lowercase().contains(&q.to_lowercase())` across many rows
/// without per-row allocations, precomputing the ASCII fast-path flags once per query.
#[derive(Clone, Debug)]
pub struct LowerQuery<'a> {
    lower: Cow<'a, str>,
    ascii: bool,
    ascii_safe: bool,
}

impl<'a> LowerQuery<'a> {
    /// Folds `q` without trimming whitespace, borrowing it when it is already lowercase ASCII.
    #[inline]
    pub fn new(q: &'a str) -> Self {
        let lower = lower_query(q);
        let ascii = lower.is_ascii();
        let ascii_safe = ascii && is_ascii_safe(&lower);
        Self {
            lower,
            ascii,
            ascii_safe,
        }
    }

    /// Returns `hay.to_lowercase().contains(&q.to_lowercase())`.
    #[inline]
    pub fn matches(&self, hay: &str) -> bool {
        let needle: &str = &self.lower;
        if needle.is_empty() {
            return true;
        }
        // Delegate long inputs to `str::contains` (Two-Way) to stay linear-time.
        if needle.len() > 32 && hay.len() > 128 {
            return hay.to_lowercase().contains(needle);
        }
        contains_fold_short(hay, needle, self.ascii, self.ascii_safe)
    }
}

/// `hay.to_lowercase().contains(lower_needle)` for an already-lowercased `lower_needle`.
///
/// Streams case-folding without allocating except on contextual Greek final sigma (`Σ`) with a
/// non-ASCII needle and on long inputs (`lower_needle.len() > 32 && hay.len() > 128`), where it
/// delegates to `str::contains` (Two-Way) to stay linear-time.
#[inline]
pub fn contains_fold(hay: &str, lower_needle: &str) -> bool {
    if lower_needle.is_empty() {
        return true;
    }
    // Delegate long inputs to `str::contains` (Two-Way) to stay linear-time.
    if lower_needle.len() > 32 && hay.len() > 128 {
        return hay.to_lowercase().contains(lower_needle);
    }
    let ascii = lower_needle.is_ascii();
    contains_fold_short(
        hay,
        lower_needle,
        ascii,
        ascii && is_ascii_safe(lower_needle),
    )
}

#[inline]
fn contains_fold_short(hay: &str, lower_needle: &str, ascii: bool, ascii_safe: bool) -> bool {
    debug_assert!(!lower_needle.is_empty());
    if ascii {
        // Check `ascii_safe` before `hay.is_ascii()` so queries without `'i'` or `'k'` skip
        // scanning the entire haystack twice.
        if ascii_safe || hay.is_ascii() {
            let needle = lower_needle.as_bytes();
            return hay
                .as_bytes()
                .windows(needle.len())
                .any(|w| w.eq_ignore_ascii_case(needle));
        }
    } else if hay.is_ascii() {
        return false;
    } else if hay.contains('Σ') {
        // Contextual final sigma (`Σ` -> `ς` vs `σ`) is the only case where `str::to_lowercase`
        // differs from streaming `char::to_lowercase`.
        return hay.to_lowercase().contains(lower_needle);
    }
    contains_fold_stream(hay, lower_needle)
}

fn contains_fold_stream(hay: &str, lower_needle: &str) -> bool {
    let mut needle = lower_needle.chars();
    let Some(first) = needle.next() else {
        return true;
    };
    let mut hay_chars = hay.chars().flat_map(char::to_lowercase);
    while let Some(c) = hay_chars.next() {
        if c == first {
            let mut probe = hay_chars.clone();
            if needle.clone().all(|nc| probe.next() == Some(nc)) {
                return true;
            }
        }
    }
    false
}
