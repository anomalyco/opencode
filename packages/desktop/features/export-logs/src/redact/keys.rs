//! Stack-allocated, zero-allocation identifier word splitter and ASCII case-insensitive matcher
//! for [`super::Redactor`].
//!
//! Splits camelCase, acronym, snake_case, kebab-case, and dot-separated keys into contiguous ASCII
//! alphanumeric byte spans of the original slice, matching the former `split_key_words` semantics
//! byte-for-byte without allocating a `Vec<String>` or per-word `String`s. Keys with more than
//! [`INLINE_WORDS`] words or byte lengths above `u16::MAX` transparently spill to a heap `Vec` so
//! adversarial keys are never truncated.

const INLINE_WORDS: usize = 16;

enum WordSpans {
    Inline { spans: [(u16, u16); INLINE_WORDS], len: u8 },
    Heap(Vec<(usize, usize)>),
}

impl WordSpans {
    fn push(&mut self, start: usize, end: usize) {
        let spilled = match self {
            Self::Inline { spans, len } => {
                let count = usize::from(*len);
                if count < INLINE_WORDS
                    && let (Ok(s), Ok(e)) = (u16::try_from(start), u16::try_from(end))
                {
                    spans[count] = (s, e);
                    *len += 1;
                    return;
                }
                let mut vec = Vec::with_capacity(count + 8);
                for &(s, e) in &spans[..count] {
                    vec.push((usize::from(s), usize::from(e)));
                }
                vec.push((start, end));
                vec
            }
            Self::Heap(vec) => {
                vec.push((start, end));
                return;
            }
        };
        *self = Self::Heap(spilled);
    }
}

/// Returns `true` when `word` matches `target` under ASCII case-insensitive comparison.
#[inline]
pub(super) fn eq_ascii_ci(word: &[u8], target: &str) -> bool {
    word.eq_ignore_ascii_case(target.as_bytes())
}

/// Borrowed identifier split into contiguous ASCII alphanumeric word spans (inline up to
/// [`INLINE_WORDS`] words and `u16::MAX` bytes, spilling to heap beyond either bound).
pub(super) struct KeyWords<'a> {
    src: &'a [u8],
    spans: WordSpans,
    compact_len: usize,
}

impl<'a> KeyWords<'a> {
    /// Splits `key` on non-ASCII-alphanumeric bytes and camelCase/acronym boundaries.
    pub(super) fn parse(key: &'a str) -> Self {
        let bytes = key.as_bytes();
        let mut spans = WordSpans::Inline { spans: [(0, 0); INLINE_WORDS], len: 0 };
        let mut compact_len = 0usize;
        let mut word_start = None;
        for (i, &b) in bytes.iter().enumerate() {
            if !b.is_ascii_alphanumeric() {
                if let Some(start) = word_start.take() {
                    compact_len += i - start;
                    spans.push(start, i);
                }
                continue;
            }
            if b.is_ascii_uppercase()
                && let Some(start) = word_start
            {
                let prev_lower_or_digit =
                    i > 0 && (bytes[i - 1].is_ascii_lowercase() || bytes[i - 1].is_ascii_digit());
                let next_lower = bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase);
                if prev_lower_or_digit || next_lower {
                    compact_len += i - start;
                    spans.push(start, i);
                    word_start = Some(i);
                }
            } else if word_start.is_none() {
                word_start = Some(i);
            }
        }
        if let Some(start) = word_start {
            compact_len += bytes.len() - start;
            spans.push(start, bytes.len());
        }
        Self { src: bytes, spans, compact_len }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        match &self.spans {
            WordSpans::Inline { len, .. } => usize::from(*len),
            WordSpans::Heap(vec) => vec.len(),
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub(super) fn get(&self, idx: usize) -> Option<&'a [u8]> {
        let (start, end) = match &self.spans {
            WordSpans::Inline { spans, len } if idx < usize::from(*len) => {
                let (s, e) = spans[idx];
                (usize::from(s), usize::from(e))
            }
            WordSpans::Inline { .. } => return None,
            WordSpans::Heap(vec) => *vec.get(idx)?,
        };
        Some(&self.src[start..end])
    }

    #[inline]
    fn last(&self) -> Option<&'a [u8]> {
        self.len().checked_sub(1).and_then(|idx| self.get(idx))
    }

    #[inline]
    pub(super) fn last_eq(&self, target: &str) -> bool {
        self.last().is_some_and(|w| eq_ascii_ci(w, target))
    }

    #[inline]
    pub(super) fn last_eq_any(&self, targets: &[&str]) -> bool {
        self.last().is_some_and(|w| targets.iter().any(|t| eq_ascii_ci(w, t)))
    }

    #[inline]
    fn any_word(&self, mut pred: impl FnMut(&'a [u8]) -> bool) -> bool {
        match &self.spans {
            WordSpans::Inline { spans, len } => spans[..usize::from(*len)]
                .iter()
                .any(|&(s, e)| pred(&self.src[usize::from(s)..usize::from(e)])),
            WordSpans::Heap(vec) => vec.iter().any(|&(s, e)| pred(&self.src[s..e])),
        }
    }

    #[inline]
    pub(super) fn has_word(&self, target: &str) -> bool {
        self.any_word(|w| eq_ascii_ci(w, target))
    }

    #[inline]
    pub(super) fn has_any(&self, targets: &[&str]) -> bool {
        self.any_word(|w| targets.iter().any(|t| eq_ascii_ci(w, t)))
    }

    /// Returns `true` when the concatenation of all words equals `target` ASCII case-insensitively.
    #[inline]
    pub(super) fn compact_eq_ascii_ci(&self, target: &str) -> bool {
        let tb = target.as_bytes();
        if self.compact_len != tb.len() {
            return false;
        }
        let mut pos = 0usize;
        !self.any_word(|w| {
            let end = pos + w.len();
            let mismatch = !w.eq_ignore_ascii_case(&tb[pos..end]);
            pos = end;
            mismatch
        })
    }

    #[inline]
    pub(super) fn compact_eq_any(&self, targets: &[&str]) -> bool {
        targets.iter().any(|t| self.compact_eq_ascii_ci(t))
    }

    /// Returns `true` when the concatenation of all words contains `needle` ASCII
    /// case-insensitively. Runs in strictly linear `O(compact_len + needle.len())` time, using a
    /// zero-allocation `u128` sliding register for needles up to 16 bytes.
    pub(super) fn compact_contains_ascii_ci(&self, needle: &str) -> bool {
        let nb = needle.as_bytes();
        if nb.is_empty() {
            return true;
        }
        if self.compact_len < nb.len() {
            return false;
        }
        if nb.len() <= 16 {
            let mut target = 0u128;
            for &b in nb {
                target = (target << 8) | u128::from(b.to_ascii_lowercase());
            }
            let mask = if nb.len() == 16 { u128::MAX } else { (1u128 << (nb.len() * 8)) - 1 };
            let mut win = 0u128;
            let mut seen = 0usize;
            return self.any_word(|w| {
                for &b in w {
                    win = ((win << 8) | u128::from(b.to_ascii_lowercase())) & mask;
                    seen += 1;
                    if seen >= nb.len() && win == target {
                        return true;
                    }
                }
                false
            });
        }
        let mut compact = String::with_capacity(self.compact_len);
        for idx in 0..self.len() {
            if let Some(w) = self.get(idx) {
                for &b in w {
                    compact.push(char::from(b.to_ascii_lowercase()));
                }
            }
        }
        compact.contains(&needle.to_ascii_lowercase())
    }

    #[inline]
    pub(super) fn compact_contains_any(&self, needles: &[&str]) -> bool {
        needles.iter().any(|n| self.compact_contains_ascii_ci(n))
    }
}
