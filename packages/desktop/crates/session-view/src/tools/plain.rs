//! A tool's text as Desktop shows it: ANSI escapes stripped (`tools/ansi.ts`), line ends made
//! `\n`, URLs made links (`LinkedText`), and a one-line subtitle's whitespace collapsed.

use std::borrow::Cow;
use std::ops::Range;

use rune::{El, Link, LinkPaint, Span, Tx, text};

use crate::TimelineHost;
use crate::palette::Pal;

/// `text` without ANSI escapes, as Desktop's `stripAnsi` (ansi-regex 6.3) removes them: an OSC
/// sequence through its BEL, `ESC \` or 0x9c terminator, and CSI and related escapes. An `ESC ]`
/// whose terminator hasn't streamed in yet is only an escape, so the text after it stays.
pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    let Some(first) = find_ansi_start(text.as_bytes()) else {
        return Cow::Borrowed(text);
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..first]);
    let mut rest = &text[first..];
    loop {
        match escape_len(rest) {
            Some(n) => rest = &rest[n..],
            None => {
                let ch = rest.chars().next().map_or(1, char::len_utf8);
                out.push_str(&rest[..ch]);
                rest = &rest[ch..];
            }
        }
        let Some(at) = find_ansi_start(rest.as_bytes()) else {
            break;
        };
        out.push_str(&rest[..at]);
        rest = &rest[at..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Finds the next UTF-8 byte offset of `U+001B` (`0x1b`) or `U+009B` (`[0xc2, 0x9b]`) using SIMD.
#[inline]
fn find_ansi_start(bytes: &[u8]) -> Option<usize> {
    let mut pos = 0;
    while let Some(rel) = memchr::memchr2(0x1b, 0xc2, &bytes[pos..]) {
        let i = pos + rel;
        if bytes[i] == 0x1b || bytes.get(i + 1) == Some(&0x9b) {
            return Some(i);
        }
        pos = i + 1;
    }
    None
}

/// The byte length of the escape `s` starts with, if it is one.
fn escape_len(s: &str) -> Option<usize> {
    if let Some(payload) = s.strip_prefix("\u{1b}]") {
        let stop = payload.find(['\u{7}', '\u{1b}', '\u{9c}']);
        let end = stop.and_then(|i| {
            let t = &payload[i..];
            if t.starts_with('\u{7}') {
                Some(i + 1)
            } else if t.starts_with("\u{1b}\\") {
                Some(i + 2)
            } else if t.starts_with('\u{9c}') {
                Some(i + '\u{9c}'.len_utf8())
            } else {
                None
            }
        });
        if let Some(end) = end {
            return Some(2 + end);
        }
    }
    let lead = s.chars().next()?.len_utf8();
    let b = &s.as_bytes()[lead..];
    let mut i = b.iter().take_while(|c| b"[]()#;?".contains(c)).count();
    let start = i;
    // Parameters: up to four digits, then `;` or `:` and up to four digits, repeated.
    let digits = |from: usize| b[from..].iter().take(4).take_while(|c| c.is_ascii_digit()).count();
    let n = digits(i);
    if n > 0 {
        i += n;
        while i < b.len() && (b[i] == b';' || b[i] == b':') {
            i += 1;
            i += digits(i);
        }
    }
    let fin = |c: u8| c.is_ascii_digit() || matches!(c, b'A'..=b'P' | b'R'..=b'T' | b'Z' | b'c' | b'f'..=b'n' | b'q'..=b'u' | b'y' | b'=' | b'>' | b'<' | b'~');
    if b.get(i).is_some_and(|&c| fin(c)) {
        return Some(lead + i + 1);
    }
    // The pattern backtracks: a parameter's last digit can be the final byte.
    (i > start && b[i - 1].is_ascii_digit()).then_some(lead + i)
}

/// Normalizes `\r\n` and bare `\r` to `\n` in a single byte scan, borrowing with zero
/// allocations when no `\r` is present and using at most one allocation with bulk slice copies
/// otherwise.
fn normalize_newlines(s: &str) -> Cow<'_, str> {
    let Some(first_cr) = s.as_bytes().iter().position(|&b| b == b'\r') else {
        return Cow::Borrowed(s);
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(&s[..first_cr]);
    let mut rest = &s[first_cr..];
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\r')) {
            out.push('\n');
            rest = after;
            continue;
        }
        match rest.as_bytes().iter().position(|&b| b == b'\r') {
            Some(next_cr) => {
                out.push_str(&rest[..next_cr]);
                rest = &rest[next_cr..];
            }
            None => {
                out.push_str(rest);
                break;
            }
        }
    }
    Cow::Owned(out)
}

/// A shell's output as Desktop shows it: no ANSI escapes, `\n` line ends. Borrowed when there
/// is nothing to change.
pub fn clean(out: &str) -> Cow<'_, str> {
    match strip_ansi(out) {
        Cow::Borrowed(s) => normalize_newlines(s),
        Cow::Owned(s) => match normalize_newlines(&s) {
            Cow::Borrowed(_) => Cow::Owned(s),
            Cow::Owned(normalized) => Cow::Owned(normalized),
        },
    }
}

/// `s` on one line, collapsing runs of collapsible Unicode whitespace to single ASCII spaces
/// while preserving non-breaking and fixed-width spaces (`U+00A0`, `U+2007`, `U+202F`), matching
/// CSS `white-space: nowrap` for one-line trigger subtitles and args
/// (`packages/session-ui/src/components/basic-tool.css:107-110, 152-155`). Rune's `truncate_fade`
/// keeps hard line breaks, so uncollapsed multi-line text stacks past its fixed-height row and
/// paints over adjacent rows.
pub fn one_line(s: &str) -> String {
    rune::text::collapse_whitespace(s).into_owned()
}

pub use opencode_kit::model::one_line_prefix;

/// Like [`one_line`], reusing `s` without allocating when it is already a single normalized line.
pub fn one_line_owned(s: String) -> String {
    rune::text::collapse_whitespace_owned(s)
}

/// Characters that terminate a bare URL in prose: whitespace, control characters, ASCII
/// delimiters, CJK / fullwidth sentence punctuation and brackets, typographic quotes, guillemets,
/// horizontal ellipsis, and em dash. Stops before CJK punctuation (e.g. `https://example.com。下一句`)
/// while preserving non-ASCII IRI path characters (e.g. `https://zh.wikipedia.org/wiki/中文`).
fn url_stop(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '<' | '>'
                | '"'
                | '\''
                | '`'
                | '\u{00AB}'
                | '\u{00BB}'
                | '\u{2014}'
                | '\u{2018}'..='\u{201F}'
                | '\u{2026}'
                | '\u{2039}'
                | '\u{203A}'
                | '\u{3001}'
                | '\u{3002}'
                | '\u{3008}'..='\u{3011}'
                | '\u{3014}'..='\u{301F}'
                | '\u{FE50}'..='\u{FE6B}'
                | '\u{FF01}'..='\u{FF0F}'
                | '\u{FF1A}'..='\u{FF20}'
                | '\u{FF3B}'..='\u{FF40}'
                | '\u{FF5B}'..='\u{FF65}'
        )
}

/// Strips trailing ASCII sentence punctuation and unmatched closing brackets from a scanned URL.
fn trim_url_end(s: &str, scheme: usize) -> &str {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    // Lazily precount `(open_paren, close_paren, open_brack, close_brack)` once across
    // `bytes[scheme..end]` only when a trailing `)` or `]` is reached, keeping trimming `O(U)`.
    let mut counts: Option<(usize, usize, usize, usize)> = None;
    while end > scheme {
        match bytes[end - 1] {
            b',' | b'.' | b';' | b':' | b'!' | b'?' => end -= 1,
            b @ (b')' | b']') => {
                let c = counts.get_or_insert_with(|| {
                    let (mut op, mut cp, mut ob, mut cb) = (0usize, 0usize, 0usize, 0usize);
                    for &x in &bytes[scheme..end] {
                        match x {
                            b'(' => op += 1,
                            b')' => cp += 1,
                            b'[' => ob += 1,
                            b']' => cb += 1,
                            _ => {}
                        }
                    }
                    (op, cp, ob, cb)
                });
                let (open, close) = if b == b')' { (c.0, &mut c.1) } else { (c.2, &mut c.3) };
                if *close <= open {
                    break;
                }
                *close -= 1;
                end -= 1;
            }
            _ => break,
        }
    }
    &s[..end]
}

/// The byte ranges of the http(s) URLs in `text`, without the sentence punctuation or closing
/// brackets after them (Desktop's `packages/session-ui/src/components/link-segments.ts`, extended
/// to stop at CJK and fullwidth sentence punctuation).
pub fn urls(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("http").map(|i| from + i) {
        let tail = &text[at..];
        let scheme = if tail.starts_with("https://") { 8 } else if tail.starts_with("http://") { 7 } else { 0 };
        if scheme == 0 {
            from = at + 4;
            continue;
        }
        let end = tail.find(url_stop).unwrap_or(tail.len());
        let url = trim_url_end(&tail[..end], scheme);
        let rest = &url[scheme..];
        if !rest.is_empty() && !matches!(rest.as_bytes()[0], b'/' | b'?' | b'#' | b':') {
            out.push(at..at + url.len());
        }
        from = at + end.max(scheme);
    }
    out
}

/// `body` in `font` and `ink`, wrapping anywhere, its URLs underlined links that open in the
/// browser (`linked-text-link`: an underline at 40% of the text's colour, the base text colour
/// and a full underline under the pointer). The pointer keeps the arrow over them: official's is
/// a plain `<a>`, and `packages/ui/src/styles/base.css:84` gives every `a` `cursor: default`.
#[inline]
pub fn linked<S: TimelineHost>(p: &Pal, body: &str, font: rune::TextStyle, ink: rune::Color) -> El {
    let (t, has_links) = linked_face(p, body, font, ink);
    if !has_links {
        return t;
    }
    t
        .on_link(|s: &mut S, url: &str, tx: &mut Tx| {
            tx.instant();
            s.open_link(url, tx);
        })
        .on_link_secondary(|s: &mut S, url: &str, press, tx: &mut Tx| {
            let _ = s.reply_link_menu(url, press, tx);
        })
}

#[inline(never)]
fn linked_face(p: &Pal, body: &str, font: rune::TextStyle, ink: rune::Color) -> (El, bool) {
    let ranges = urls(body);
    let mut t = text(body).font(font).color(ink).wrap_anywhere();
    if ranges.is_empty() {
        return (t, false);
    }
    let spans: Vec<Span> = ranges.iter().map(|r| Span::new(r.start, r.end).underline(ink.alpha(0.4))).collect();
    t = t.spans(spans);
    for r in &ranges {
        let url = &body[r.clone()];
        t = t.link(Link::new(r.clone(), url).hover(LinkPaint::new().color(p.text).underline(p.text)).help(url));
    }
    (t.link_cursor(rune::Cursor::Default), true)
}

pub(crate) fn forget_viewable_sessions(session_ids: &[String]) {
    super::execute::forget_viewable_sessions(session_ids);
}

pub(crate) fn retain_viewable_sessions(keep_sessions: &[&str]) {
    super::execute::viewable_rest_trim(Some(keep_sessions));
}
