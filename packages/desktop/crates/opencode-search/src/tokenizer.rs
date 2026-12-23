//! Document and query analysis shared by the in-memory and SQLite clients.

use std::ops::{ControlFlow, Range};

use crate::SearchFold;
#[cfg(not(target_arch = "wasm32"))]
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Document,
    Query,
}

#[derive(Debug)]
pub struct Token {
    pub text: String,
    pub bytes: Range<usize>,
    /// Alternative spelling at the previous token's position, not another word.
    pub colocated: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Separator,
    Word,
    Ideographic,
    SoutheastAsian,
}

fn class(c: char) -> Class {
    match c as u32 {
        0x3040..=0x312f
        | 0x31a0..=0x31bf
        | 0x3400..=0x4dbf
        | 0x4e00..=0x9fff
        | 0xac00..=0xd7af
        | 0xf900..=0xfaff
        | 0xff66..=0xff9f
        | 0x20000..=0x323af => Class::Ideographic,
        0xe00..=0xeff | 0x1000..=0x109f | 0x1780..=0x17ff if c.is_alphabetic() => {
            Class::SoutheastAsian
        }
        _ if c.is_alphanumeric() => Class::Word,
        _ => Class::Separator,
    }
}

/// Scans an ASCII alphanumeric run from `start`, returning `(end, has_upper, has_digit)`.
#[inline]
fn scan_ascii_word(bytes: &[u8], start: usize) -> (usize, bool, bool) {
    let mut end = start;
    let mut has_upper = false;
    let mut has_digit = false;
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_lowercase() {
            end += 1;
        } else if b.is_ascii_uppercase() {
            has_upper = true;
            end += 1;
        } else if b.is_ascii_digit() {
            has_digit = true;
            end += 1;
        } else {
            break;
        }
    }
    (end, has_upper, has_digit)
}

#[inline]
fn emit_ascii_slice<F>(
    text: &str,
    bytes: Range<usize>,
    colocated: bool,
    scratch: &mut String,
    emit: &mut F,
) -> ControlFlow<()>
where
    F: FnMut(&str, Range<usize>, bool) -> ControlFlow<()> + ?Sized,
{
    let slice = &text[bytes.clone()];
    if slice.as_bytes().iter().any(u8::is_ascii_uppercase) {
        scratch.clear();
        scratch.push_str(slice);
        scratch.make_ascii_lowercase();
        emit(scratch.as_str(), bytes, colocated)
    } else {
        emit(slice, bytes, colocated)
    }
}

fn emit_ascii_word<F>(
    text: &str,
    range: Range<usize>,
    mode: Mode,
    has_upper: bool,
    scratch: &mut String,
    emit: &mut F,
) -> ControlFlow<()>
where
    F: FnMut(&str, Range<usize>, bool) -> ControlFlow<()> + ?Sized,
{
    let mut token = |bytes: Range<usize>, colocated: bool| {
        if has_upper {
            emit_ascii_slice(text, bytes, colocated, scratch, emit)
        } else {
            let slice = &text[bytes.clone()];
            emit(slice, bytes, colocated)
        }
    };
    let bytes = text.as_bytes();
    let Range { start, end } = range;
    let mut part = start;
    for i in (start + 1)..end {
        let prev = bytes[i - 1];
        let c = bytes[i];
        if prev.is_ascii_digit() != c.is_ascii_digit()
            || (c.is_ascii_uppercase()
                && (prev.is_ascii_lowercase()
                    || (prev.is_ascii_uppercase()
                        && i + 1 < end
                        && bytes[i + 1].is_ascii_lowercase())))
        {
            token(part..i, false)?;
            if part == start && mode == Mode::Document {
                token(start..end, true)?;
            }
            part = i;
        }
    }
    token(part..end, false)
}

#[inline]
fn emit_folded<F>(
    text: &str,
    bytes: Range<usize>,
    colocated: bool,
    scratch: &mut String,
    emit: &mut F,
) -> ControlFlow<()>
where
    F: FnMut(&str, Range<usize>, bool) -> ControlFlow<()> + ?Sized,
{
    let slice = &text[bytes.clone()];
    if slice.is_ascii() {
        emit_ascii_slice(text, bytes, colocated, scratch, emit)
    } else {
        let value = SearchFold::default().fold(slice);
        if value.is_empty() {
            ControlFlow::Continue(())
        } else {
            emit(&value, bytes, colocated)
        }
    }
}

fn tokenize_ascii<F>(text: &str, mode: Mode, emit: &mut F) -> ControlFlow<()>
where
    F: FnMut(&str, Range<usize>, bool) -> ControlFlow<()> + ?Sized,
{
    let bytes = text.as_bytes();
    let mut scratch = String::new();
    let mut pos = 0;
    while pos < bytes.len() {
        if !bytes[pos].is_ascii_alphanumeric() {
            pos += 1;
            continue;
        }
        let (end, has_upper, has_digit) = scan_ascii_word(bytes, pos);
        if has_upper || has_digit {
            emit_ascii_word(text, pos..end, mode, has_upper, &mut scratch, emit)?;
        } else {
            emit(&text[pos..end], pos..end, false)?;
        }
        pos = end;
    }
    ControlFlow::Continue(())
}

pub(crate) type Emit<'a> = dyn FnMut(&str, Range<usize>, bool) -> ControlFlow<()> + 'a;

#[cfg(target_arch = "wasm32")]
pub(crate) type UnicodeFn =
    for<'s, 'r, 'e> fn(&'s str, Mode, &'r mut Emit<'e>, crate::GraphemeVisitor) -> ControlFlow<()>;

#[cold]
#[inline(never)]
fn tokenize_unicode_cold(text: &str, mode: Mode, emit: &mut Emit<'_>) -> ControlFlow<()> {
    #[cfg(target_arch = "wasm32")]
    {
        match crate::unicode_ops() {
            Some(ops) => (ops.tokenize)(text, mode, emit, ops.for_each_grapheme),
            None => tokenize_unicode_fallback(text, mode, emit),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        tokenize_unicode_impl(text, mode, emit)
    }
}

#[cfg(target_arch = "wasm32")]
fn tokenize_unicode_fallback(text: &str, mode: Mode, emit: &mut Emit<'_>) -> ControlFlow<()> {
    let mut scratch = String::new();
    let mut chars = text.char_indices().peekable();
    let mut emit_lower = |range: Range<usize>, colocated: bool| {
        let slice = &text[range.clone()];
        if slice.is_ascii() {
            emit_ascii_slice(text, range, colocated, &mut scratch, emit)
        } else {
            scratch.clear();
            scratch.extend(slice.chars().flat_map(char::to_lowercase));
            emit(scratch.as_str(), range, colocated)
        }
    };
    while let Some((start, first)) = chars.next() {
        if !first.is_alphanumeric() {
            continue;
        }
        let mut part = start;
        let mut prev = first;
        let mut end = start + first.len_utf8();
        while let Some(&(p, c)) = chars.peek() {
            if !c.is_alphanumeric() {
                break;
            }
            let after = p + c.len_utf8();
            if prev.is_numeric() != c.is_numeric()
                || (c.is_uppercase()
                    && (prev.is_lowercase()
                        || (prev.is_uppercase()
                            && text[after..].chars().next().is_some_and(char::is_lowercase))))
            {
                emit_lower(part..p, false)?;
                if part == start && mode == Mode::Document {
                    let mut run_end = after;
                    for (rp, rc) in text[after..].char_indices() {
                        if !rc.is_alphanumeric() {
                            break;
                        }
                        run_end = after + rp + rc.len_utf8();
                    }
                    emit_lower(start..run_end, true)?;
                }
                part = p;
            }
            chars.next();
            prev = c;
            end = after;
        }
        emit_lower(part..end, false)?;
    }
    ControlFlow::Continue(())
}

#[inline]
fn emit_unicode_run(
    text: &str,
    run: &[(usize, char)],
    kind: Class,
    end: usize,
    mode: Mode,
    scratch: &mut String,
    emit: &mut Emit<'_>,
) -> ControlFlow<()> {
    if kind != Class::Word {
        for (i, (p, _)) in run.iter().enumerate() {
            if i + 1 < run.len() || mode == Mode::Document || run.len() == 1 {
                let span = *p..run.get(i + 2).map_or(end, |r| r.0);
                emit_folded(text, span, false, scratch, emit)?;
            }
        }
        return ControlFlow::Continue(());
    }
    let start = run[0].0;
    let mut part = start;
    for i in 1..run.len() {
        let (p, c) = run[i];
        let prev = run[i - 1].1;
        if prev.is_numeric() != c.is_numeric()
            || (c.is_uppercase()
                && (prev.is_lowercase()
                    || (prev.is_uppercase()
                        && run.get(i + 1).is_some_and(|r| r.1.is_lowercase()))))
        {
            emit_folded(text, part..p, false, scratch, emit)?;
            if part == start && mode == Mode::Document {
                emit_folded(text, start..end, true, scratch, emit)?;
            }
            part = p;
        }
    }
    emit_folded(text, part..end, false, scratch, emit)
}

#[cfg_attr(target_arch = "wasm32", inline(never))]
pub(crate) fn tokenize_unicode_impl(
    text: &str,
    mode: Mode,
    emit: &mut Emit<'_>,
    #[cfg(target_arch = "wasm32")] graphemes: crate::GraphemeVisitor,
) -> ControlFlow<()> {
    let bytes = text.as_bytes();
    let mut scratch = String::new();
    // One run buffer for the whole text, cleared per non-ASCII-bounded run.
    let mut run: Vec<(usize, char)> = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        // Skip ASCII separators only when the next byte is also ASCII (or EOF),
        // keeping trailing combining or spacing marks attached to their base byte.
        while pos < bytes.len()
            && bytes[pos].is_ascii()
            && !bytes[pos].is_ascii_alphanumeric()
            && (pos + 1 == bytes.len() || bytes[pos + 1].is_ascii())
        {
            pos += 1;
        }
        if pos == bytes.len() {
            break;
        }
        if bytes[pos].is_ascii_alphanumeric() {
            let (end, has_upper, has_digit) = scan_ascii_word(bytes, pos);
            if end == bytes.len() || bytes[end].is_ascii() {
                if has_upper || has_digit {
                    emit_ascii_word(text, pos..end, mode, has_upper, &mut scratch, emit)?;
                } else {
                    emit(&text[pos..end], pos..end, false)?;
                }
                pos = end;
                continue;
            }
        }
        let base = pos;
        pos = text.len();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut clusters = text[base..].grapheme_indices(true).peekable();
            while let Some((rel_start, g)) = clusters.next() {
                let first = g.chars().next().unwrap_or(' ');
                let kind = class(first);
                if kind != Class::Separator {
                    let start = base + rel_start;
                    run.clear();
                    run.push((start, first));
                    while let Some(&(rel_p, cluster)) = clusters.peek() {
                        let c = cluster.chars().next().unwrap_or(' ');
                        if class(c) != kind {
                            break;
                        }
                        clusters.next();
                        run.push((base + rel_p, c));
                    }
                    let end = clusters.peek().map_or(text.len(), |r| base + r.0);
                    emit_unicode_run(text, &run, kind, end, mode, &mut scratch, emit)?;
                }
                // Resume the ASCII fast path once UAX #29 stops at an ASCII byte:
                // no ASCII byte continues a GB9c/GB11/GB12-13 chain across a boundary.
                if let Some(&(rel_next, _)) = clusters.peek()
                    && bytes[base + rel_next].is_ascii()
                {
                    pos = base + rel_next;
                    break;
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let mut run_kind = Class::Separator;
            let mut flow = ControlFlow::Continue(());
            crate::visit_graphemes(graphemes, &text[base..], |rel, g| {
                let abs = base + rel;
                let c = g.chars().next().unwrap_or(' ');
                let kind = class(c);
                if !run.is_empty() {
                    if kind == run_kind {
                        run.push((abs, c));
                        return true;
                    }
                    if emit_unicode_run(text, &run, run_kind, abs, mode, &mut scratch, emit)
                        .is_break()
                    {
                        flow = ControlFlow::Break(());
                        return false;
                    }
                    run.clear();
                }
                // Resume the ASCII fast path once UAX #29 stops at an ASCII byte:
                // no ASCII byte continues a GB9c/GB11/GB12-13 chain across a boundary.
                if rel > 0 && bytes[abs].is_ascii() {
                    pos = abs;
                    return false;
                }
                if kind != Class::Separator {
                    run_kind = kind;
                    run.push((abs, c));
                }
                true
            });
            flow?;
            if !run.is_empty() {
                emit_unicode_run(text, &run, run_kind, pos, mode, &mut scratch, emit)?;
                run.clear();
            }
        }
    }
    ControlFlow::Continue(())
}

/// Like [`tokenize_borrowed`], stopping as soon as `emit` returns [`ControlFlow::Break`].
#[inline]
pub fn try_tokenize_borrowed(
    text: &str,
    mode: Mode,
    mut emit: impl FnMut(&str, Range<usize>, bool) -> ControlFlow<()>,
) -> ControlFlow<()> {
    if text.is_ascii() {
        tokenize_ascii(text, mode, &mut emit)
    } else {
        tokenize_unicode_cold(text, mode, &mut emit)
    }
}

/// Streams folded tokens for `text` without allocating a [`Token`] per word.
///
/// Already-lowercase ASCII slices borrow directly from `text`; uppercase ASCII
/// tokens reuse one scratch buffer, so callers keeping a token past the callback
/// must copy it.
#[inline]
pub fn tokenize_borrowed(text: &str, mode: Mode, mut emit: impl FnMut(&str, Range<usize>, bool)) {
    match try_tokenize_borrowed(text, mode, |value, bytes, colocated| {
        emit(value, bytes, colocated);
        ControlFlow::Continue(())
    }) {
        ControlFlow::Continue(()) | ControlFlow::Break(()) => {}
    }
}

pub fn tokenize(text: &str, mode: Mode, mut emit: impl FnMut(Token)) {
    tokenize_borrowed(text, mode, |value, bytes, colocated| {
        emit(Token {
            bytes,
            text: value.to_owned(),
            colocated,
        });
    });
}

/// Quote the user's words rather than parse user input as FTS syntax. Keep the
/// original script runs intact so the FTS tokenizer sees a phrase of bigrams,
/// not a conjunction of disconnected overlapping tokens. Prefix only the unfinished word.
pub fn fts_query(raw: &str) -> Option<String> {
    let words: Vec<_> = raw
        .split_whitespace()
        .filter(|w| {
            try_tokenize_borrowed(w, Mode::Query, |_, _, _| ControlFlow::Break(())).is_break()
        })
        .collect();
    if words.is_empty() {
        return None;
    }
    // Each word quoted straight into one buffer (a `"` doubled), with no per-word strings.
    let mut out = String::with_capacity(raw.len() + 3 * words.len() + 1);
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push('"');
        for (j, piece) in w.split('"').enumerate() {
            if j > 0 {
                out.push_str("\"\"");
            }
            out.push_str(piece);
        }
        out.push('"');
    }
    if !raw.ends_with(char::is_whitespace) {
        out.push('*');
    }
    Some(out)
}
