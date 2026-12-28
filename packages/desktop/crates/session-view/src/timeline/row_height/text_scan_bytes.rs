//! Single-pass byte and fence-line scanning primitives shared by `text_scan`.

use std::hash::{DefaultHasher, Hasher};

use super::text_scan::{
    FLAG_BARE_CR, FLAG_DISPLAY_MATH, FLAG_FENCE, FLAG_IMG, FLAG_INDENT_FENCE, FLAG_LINK, FLAG_MATH,
    FLAG_MERMAID, FLAG_PIPE, FLAG_SES, FLAG_SES_RAW, FLAG_TABLE, FLAG_TICK, FLAG_UI, FLAG_VIDEO,
    TextScan,
};

// Internal monotonic helper bits kept only in `IncrementalCursor::mono_flags`.
const MONO_INLINE_MATH: u16 = 1 << 12;
const MONO_MATH_WORD: u16 = 1 << 13;
const MONO_MERMAID_WORD: u16 = 1 << 14;

const PUBLIC_MONO_MASK: u16 = FLAG_UI
    | FLAG_FENCE
    | FLAG_IMG
    | FLAG_LINK
    | FLAG_SES
    | FLAG_TICK
    | FLAG_VIDEO
    | FLAG_PIPE
    | FLAG_INDENT_FENCE
    | FLAG_SES_RAW
    | FLAG_DISPLAY_MATH;

const _: () = {
    assert!(PUBLIC_MONO_MASK & FLAG_TABLE == 0);
    assert!(PUBLIC_MONO_MASK & FLAG_BARE_CR == 0);
    assert!(FLAG_TABLE & FLAG_BARE_CR == 0);
};

const SETTLED_MERMAID: u8 = 1 << 0;
const SETTLED_BARE_CR: u8 = 1 << 1;

/// Strictly forward `O(delta)` line state matching `group_hash::may_have_table`.
///
/// Starts at [`Self::Other`] at byte 0 so line 0 is skipped (a GFM delimiter row needs a header
/// line above it). Only completed lines latch into [`Self::Found`]; an unfinished trailing
/// [`Self::Both`] retracts to [`Self::Other`] if a non-delimiter byte arrives later.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TableState {
    Prefix,
    Colon,
    Pipe,
    Dash,
    Both,
    Other,
    Found,
}

const _: () = assert!(size_of::<TableState>() == 1);

impl TableState {
    #[inline]
    fn has_table(self) -> bool {
        matches!(self, Self::Found | Self::Both)
    }
}

/// Longest monotonic ASCII needle (`"session-raw:"`, 12 bytes) minus 1.
const MAX_OVERLAP: usize = 11;
// The overlap window must keep at least the prior trailing byte so split `\r\n` resolves.
const _: () = assert!(MAX_OVERLAP >= 1);

/// Byte lookup table marking every leading byte of a monotonic ASCII pattern in
/// [`scan_mono_bytes`] plus `b'\r'` for fused bare-CR detection.
static MONO_TRIGGER_LUT: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        t[b] = match b as u8 {
            b'|' | b'$' | b'`' | b'~' | b'\\' | b'!' | b':' | b'w' | b'&' | b's' | b'.' | b'l'
            | b'L' | b'm' | b'M' | b'\r' => 1,
            _ => 0,
        };
        b += 1;
    }
    t
};

/// Matches `str::hash` (`write(bytes)` followed by `0xff` terminator) without mutating the
/// streaming `DefaultHasher` state used for future appends.
#[inline]
fn finish_str_hash(hasher: &DefaultHasher) -> u64 {
    let mut done = hasher.clone();
    done.write_u8(0xff);
    done.finish()
}

#[inline]
fn finalize_flags(
    mono: u16,
    has_mermaid: bool,
    has_display_dollar: bool,
    has_math_fence: bool,
    has_table: bool,
    has_bare_cr: bool,
) -> u16 {
    let mut flags = mono & PUBLIC_MONO_MASK;
    if mono & MONO_INLINE_MATH != 0
        || (mono & FLAG_FENCE != 0 && mono & MONO_MATH_WORD != 0)
        || has_math_fence
    {
        flags |= FLAG_MATH;
    }
    if has_display_dollar || has_math_fence {
        flags |= FLAG_DISPLAY_MATH;
    }
    if has_mermaid {
        flags |= FLAG_MERMAID;
    }
    if has_table {
        flags |= FLAG_TABLE;
    }
    if has_bare_cr {
        flags |= FLAG_BARE_CR;
    }
    flags
}

#[inline]
fn matches_video_ext(tail: &[u8]) -> bool {
    if tail.len() < 3 {
        return false;
    }
    match tail[0].to_ascii_lowercase() {
        b'm' => {
            tail[1..3].eq_ignore_ascii_case(b"p4")
                || tail[1..3].eq_ignore_ascii_case(b"4v")
                || tail[1..3].eq_ignore_ascii_case(b"ov")
                || tail[1..3].eq_ignore_ascii_case(b"kv")
        }
        b'o' => tail[1..3].eq_ignore_ascii_case(b"gv"),
        b'w' => tail.len() >= 4 && tail[1..4].eq_ignore_ascii_case(b"ebm"),
        _ => false,
    }
}

/// Single-pass byte scan for all monotonic ASCII patterns plus bare CR (`\r` not followed by
/// `\n`; CRLF and a trailing `\r` at EOF do not latch). Safe on arbitrary byte slices because
/// every pattern consists strictly of 7-bit ASCII bytes (`< 0x80`), which never occur inside UTF-8
/// multi-byte sequences. Scans the full slice without returning early so the bare-CR flag covers
/// every byte.
fn scan_mono_bytes(bytes: &[u8]) -> (u16, bool) {
    let mut flags = 0u16;
    let mut has_bare_cr = false;
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        while i < len && MONO_TRIGGER_LUT[bytes[i] as usize] == 0 {
            i += 1;
        }
        if i >= len {
            break;
        }
        match bytes[i] {
            b'|' => flags |= FLAG_PIPE,
            b'$' => {
                flags |= MONO_INLINE_MATH;
                if i + 1 < len && bytes[i + 1] == b'$' {
                    flags |= FLAG_DISPLAY_MATH;
                }
            }
            b'`' => {
                flags |= FLAG_TICK;
                if i + 3 <= len && bytes[i + 1] == b'`' && bytes[i + 2] == b'`' {
                    flags |= FLAG_FENCE;
                    if i + 5 <= len && bytes[i + 3] == b'u' && bytes[i + 4] == b'i' {
                        flags |= FLAG_UI;
                    }
                }
            }
            b'~' => {
                if i + 3 <= len && bytes[i + 1] == b'~' && bytes[i + 2] == b'~' {
                    flags |= FLAG_FENCE;
                    if i + 5 <= len && bytes[i + 3] == b'u' && bytes[i + 4] == b'i' {
                        flags |= FLAG_UI;
                    }
                }
            }
            b'\\' => {
                if i + 1 < len {
                    match bytes[i + 1] {
                        b'(' => flags |= MONO_INLINE_MATH,
                        b'[' => flags |= MONO_INLINE_MATH | FLAG_DISPLAY_MATH,
                        _ => {}
                    }
                }
            }
            b'!' => {
                if i + 1 < len && bytes[i + 1] == b'[' {
                    flags |= FLAG_IMG;
                }
            }
            b':' => {
                if i + 3 <= len && bytes[i + 1] == b'/' && bytes[i + 2] == b'/' {
                    flags |= FLAG_LINK;
                }
            }
            b'w' => {
                if i + 4 <= len && &bytes[i + 1..i + 4] == b"ww." {
                    flags |= FLAG_LINK;
                }
            }
            // HTML entity-encoded link schemes such as `[docs](https&#58;//...)` or `&colon;`.
            b'&' => {
                if flags & FLAG_LINK == 0
                    && ((i + 2 <= len && bytes[i + 1] == b'#')
                        || (i + 7 <= len && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"colon;")))
                {
                    flags |= FLAG_LINK;
                }
            }
            b's' => {
                if i + 4 <= len && &bytes[i + 1..i + 4] == b"es_" {
                    flags |= FLAG_SES;
                } else if i + 12 <= len && &bytes[i + 1..i + 12] == b"ession-raw:" {
                    flags |= FLAG_SES_RAW;
                }
            }
            b'.' => {
                if flags & FLAG_VIDEO == 0 && matches_video_ext(&bytes[i + 1..]) {
                    flags |= FLAG_VIDEO;
                }
            }
            b'l' | b'L' => {
                if flags & MONO_MATH_WORD == 0
                    && i + 5 <= len
                    && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"atex")
                {
                    flags |= MONO_MATH_WORD;
                }
            }
            b'm' | b'M' => {
                if flags & MONO_MATH_WORD == 0
                    && i + 4 <= len
                    && bytes[i + 1..i + 4].eq_ignore_ascii_case(b"ath")
                {
                    flags |= MONO_MATH_WORD;
                }
                if flags & MONO_MERMAID_WORD == 0
                    && i + 7 <= len
                    && bytes[i + 1..i + 7].eq_ignore_ascii_case(b"ermaid")
                {
                    flags |= MONO_MERMAID_WORD;
                }
            }
            b'\r' => {
                if i + 1 < len && bytes[i + 1] != b'\n' {
                    has_bare_cr = true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    (flags, has_bare_cr)
}

fn strip_container_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix(['-', '*', '+'])
            .and_then(|r| r.strip_prefix([' ', '\t']))
        {
            line = rest;
            continue;
        }
        let digits = trimmed.trim_start_matches(|c: char| c.is_ascii_digit());
        if digits.len() < trimmed.len()
            && let Some(rest) = digits
                .strip_prefix(['.', ')'])
                .and_then(|r| r.strip_prefix([' ', '\t']))
        {
            line = rest;
            continue;
        }
        return trimmed;
    }
}

fn is_mermaid_fence_line(raw: &str) -> bool {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    let rest = strip_container_prefix(line);
    let Some(&mark) = rest.as_bytes().first() else {
        return false;
    };
    if mark != b'`' && mark != b'~' {
        return false;
    }
    let run = rest.bytes().take_while(|&b| b == mark).count();
    if run < 3 {
        return false;
    }
    let info = &rest[run..];
    if mark == b'`' && info.as_bytes().contains(&b'`') {
        return false;
    }
    let lang = info
        .trim_start_matches([' ', '\t'])
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()
        .unwrap_or("");
    lang.eq_ignore_ascii_case("mermaid")
}

fn is_indented_fence_line(raw: &str) -> bool {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    !(line.starts_with("```") || line.starts_with("~~~")) && {
        let rest = strip_container_prefix(line);
        rest.starts_with("```") || rest.starts_with("~~~")
    }
}

const LANG_NONE: u8 = 0;
const LANG_MATH: u8 = 1;
const LANG_LATEX: u8 = 2;
const LANG_ESCAPED: u8 = 3;

/// Strictly forward `O(delta)` line-prefix state for standalone `$` lines and `math`/`latex`
/// (plus entity/backslash-escaped) fence openers. Fits inside `IncrementalCursor`'s padding.
#[derive(Clone, Copy)]
pub(super) enum LineState {
    Prefix,
    NeedSpace,
    Digits,
    AfterDollar,
    FenceRun { mark: u8, count: u8 },
    FenceWs { backtick: bool },
    FenceLang { backtick: bool, kind: u8, pos: u8 },
    FenceMatched,
    Other,
}

#[inline]
fn fence_lang_complete(kind: u8, pos: u8) -> bool {
    matches!((kind, pos), (LANG_MATH, 4) | (LANG_LATEX, 5) | (LANG_ESCAPED, _))
}

#[inline]
fn start_fence_lang(backtick: bool, b: u8) -> LineState {
    let (kind, pos) = match b {
        b'm' | b'M' => (LANG_MATH, 1),
        b'l' | b'L' => (LANG_LATEX, 1),
        b'&' | b'\\' => (LANG_ESCAPED, 1),
        _ => (LANG_NONE, 0),
    };
    LineState::FenceLang { backtick, kind, pos }
}

/// Advances `state` strictly forward over `delta` (`O(delta)` worst case, never re-scanning an
/// unfinished line). Completed standalone `$` lines and `math`/`latex` fences latch into
/// `mono_flags`; trailing incomplete lines return `(trailing_dollar, trailing_math_fence)`.
fn advance_display_line(
    delta: &str,
    has_nl: bool,
    mono_flags: &mut u16,
    state: &mut LineState,
) -> (bool, bool) {
    if *mono_flags & FLAG_DISPLAY_MATH != 0 {
        return (false, false);
    }
    let bytes = delta.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        match *state {
            LineState::Other => match delta[i..].find('\n') {
                Some(rel) => {
                    i += rel + 1;
                    *state = LineState::Prefix;
                }
                None => break,
            },
            LineState::FenceMatched => match delta[i..].find(['`', '\n']) {
                Some(rel) => {
                    let hit = bytes[i + rel];
                    i += rel + 1;
                    if hit == b'\n' {
                        *mono_flags |= FLAG_DISPLAY_MATH | MONO_MATH_WORD;
                        return (false, false);
                    }
                    *state = LineState::Other;
                }
                None => break,
            },
            LineState::Prefix => {
                let b = bytes[i];
                if b < 0x80 {
                    i += 1;
                    *state = match b {
                        b'\n' | b' ' | b'\t' | b'>' => LineState::Prefix,
                        b'-' | b'*' | b'+' => LineState::NeedSpace,
                        b'0'..=b'9' => LineState::Digits,
                        b'$' => LineState::AfterDollar,
                        b'`' | b'~' => LineState::FenceRun { mark: b, count: 1 },
                        _ => LineState::Other,
                    };
                } else {
                    *state = LineState::Other;
                }
            }
            LineState::NeedSpace => {
                let b = bytes[i];
                if b < 0x80 {
                    i += 1;
                    *state = match b {
                        b'\n' | b' ' | b'\t' => LineState::Prefix,
                        _ => LineState::Other,
                    };
                } else {
                    *state = LineState::Other;
                }
            }
            LineState::Digits => {
                let b = bytes[i];
                if b < 0x80 {
                    i += 1;
                    *state = match b {
                        b'\n' => LineState::Prefix,
                        b'0'..=b'9' => LineState::Digits,
                        b'.' | b')' => LineState::NeedSpace,
                        _ => LineState::Other,
                    };
                } else {
                    *state = LineState::Other;
                }
            }
            LineState::AfterDollar => {
                let b = bytes[i];
                if b == b'\n' {
                    *mono_flags |= FLAG_DISPLAY_MATH;
                    return (false, false);
                } else if b < 0x80 {
                    i += 1;
                    if !(b as char).is_whitespace() {
                        *state = LineState::Other;
                    }
                } else if let Some(ch) = delta[i..].chars().next() {
                    i += ch.len_utf8();
                    if !ch.is_whitespace() {
                        *state = LineState::Other;
                    }
                } else {
                    break;
                }
            }
            LineState::FenceRun { mark, count } => {
                let b = bytes[i];
                if b == mark {
                    i += 1;
                    *state = LineState::FenceRun { mark, count: count.min(2) + 1 };
                } else if count >= 3 {
                    *state = LineState::FenceWs { backtick: mark == b'`' };
                } else if b == b'\n' {
                    i += 1;
                    *state = LineState::Prefix;
                } else {
                    *state = LineState::Other;
                }
            }
            LineState::FenceWs { backtick } => {
                let b = bytes[i];
                if b == b'\n' {
                    i += 1;
                    *state = LineState::Prefix;
                } else if b == b' ' || b == b'\t' {
                    i += 1;
                } else if backtick && b == b'`' {
                    i += 1;
                    *state = LineState::Other;
                } else if b < 0x80 {
                    i += 1;
                    *state = if (b as char).is_whitespace() || matches!(b, b',' | b'{') {
                        LineState::Other
                    } else {
                        start_fence_lang(backtick, b)
                    };
                } else if let Some(ch) = delta[i..].chars().next() {
                    i += ch.len_utf8();
                    *state = if ch.is_whitespace() {
                        LineState::Other
                    } else {
                        LineState::FenceLang { backtick, kind: LANG_NONE, pos: 0 }
                    };
                } else {
                    break;
                }
            }
            LineState::FenceLang { backtick, kind, pos } => {
                let b = bytes[i];
                if b == b'\n' {
                    i += 1;
                    if fence_lang_complete(kind, pos) {
                        *mono_flags |= FLAG_DISPLAY_MATH | MONO_MATH_WORD;
                        return (false, false);
                    }
                    *state = LineState::Prefix;
                } else if backtick && b == b'`' {
                    i += 1;
                    *state = LineState::Other;
                } else if b < 0x80 {
                    i += 1;
                    if (b as char).is_whitespace() || matches!(b, b',' | b'{') {
                        if fence_lang_complete(kind, pos) {
                            if !backtick {
                                *mono_flags |= FLAG_DISPLAY_MATH | MONO_MATH_WORD;
                                return (false, false);
                            }
                            *state = LineState::FenceMatched;
                        } else {
                            *state = LineState::Other;
                        }
                    } else if b == b'&' || b == b'\\' {
                        *state = LineState::FenceLang { backtick, kind: LANG_ESCAPED, pos: 1 };
                    } else {
                        let next_kind = match kind {
                            LANG_MATH if pos < 4 && b.eq_ignore_ascii_case(&b"math"[pos as usize]) => LANG_MATH,
                            LANG_LATEX if pos < 5 && b.eq_ignore_ascii_case(&b"latex"[pos as usize]) => LANG_LATEX,
                            LANG_ESCAPED => LANG_ESCAPED,
                            _ => LANG_NONE,
                        };
                        let next_pos = if matches!(next_kind, LANG_NONE | LANG_ESCAPED) { 0 } else { pos + 1 };
                        *state = LineState::FenceLang { backtick, kind: next_kind, pos: next_pos };
                    }
                } else if let Some(ch) = delta[i..].chars().next() {
                    i += ch.len_utf8();
                    if ch.is_whitespace() {
                        if fence_lang_complete(kind, pos) {
                            if !backtick {
                                *mono_flags |= FLAG_DISPLAY_MATH | MONO_MATH_WORD;
                                return (false, false);
                            }
                            *state = LineState::FenceMatched;
                        } else {
                            *state = LineState::Other;
                        }
                    } else if kind != LANG_ESCAPED {
                        *state = LineState::FenceLang { backtick, kind: LANG_NONE, pos: 0 };
                    }
                } else {
                    break;
                }
            }
        }
    }
    let trailing_dollar = has_nl && matches!(*state, LineState::AfterDollar);
    let trailing_math_fence = match *state {
        LineState::FenceMatched => true,
        LineState::FenceLang { kind, pos, .. } => fence_lang_complete(kind, pos),
        _ => false,
    };
    (trailing_dollar, trailing_math_fence)
}

/// Scans lines in `body[old_last_nl..]` for mermaid and indented fence openers, searching only the
/// newly appended slice `body[prev_len..]` for the latest `\n`.
fn scan_fence_lines(
    body: &str,
    old_last_nl: usize,
    prev_len: usize,
    mono_flags: &mut u16,
    settled_mermaid: &mut bool,
) -> (usize, bool) {
    let new_last_nl = body[prev_len..]
        .rfind('\n')
        .map_or(old_last_nl, |rel| prev_len + rel + 1);
    if *mono_flags & FLAG_FENCE == 0 {
        return (new_last_nl, false);
    }
    let want_mermaid = !*settled_mermaid && (*mono_flags & MONO_MERMAID_WORD != 0);
    let want_indent = *mono_flags & FLAG_INDENT_FENCE == 0;
    if !want_mermaid && !want_indent {
        return (new_last_nl, false);
    }
    if old_last_nl < new_last_nl {
        for line in body[old_last_nl..new_last_nl - 1].split('\n') {
            if !*settled_mermaid && want_mermaid && is_mermaid_fence_line(line) {
                *settled_mermaid = true;
            }
            if *mono_flags & FLAG_INDENT_FENCE == 0 && is_indented_fence_line(line) {
                *mono_flags |= FLAG_INDENT_FENCE;
            }
            if (*settled_mermaid || !want_mermaid) && *mono_flags & FLAG_INDENT_FENCE != 0 {
                break;
            }
        }
    }
    let tail = &body[new_last_nl..];
    let trailing_mermaid = if !tail.is_empty() {
        if *mono_flags & FLAG_INDENT_FENCE == 0 && is_indented_fence_line(tail) {
            *mono_flags |= FLAG_INDENT_FENCE;
        }
        !*settled_mermaid && want_mermaid && is_mermaid_fence_line(tail)
    } else {
        false
    };
    (new_last_nl, trailing_mermaid)
}

/// Strictly forward `O(delta)` GFM delimiter-line tracker matching `group_hash::may_have_table`
/// without re-scanning unfinished lines.
#[inline]
fn advance_table_state(delta: &[u8], state: &mut TableState) {
    let mut s = *state;
    if s == TableState::Found {
        return;
    }
    let mut i = 0usize;
    while i < delta.len() {
        if s == TableState::Other {
            let Some(rel) = memchr::memchr2(b'\n', b'\r', &delta[i..]) else {
                break;
            };
            i += rel + 1;
            s = TableState::Prefix;
            continue;
        }
        let b = delta[i];
        i += 1;
        s = match (s, b) {
            (TableState::Both, b'\n' | b'\r') => {
                *state = TableState::Found;
                return;
            }
            (_, b'\n' | b'\r') => TableState::Prefix,
            (_, b' ' | b'\t') => s,
            (TableState::Prefix, b'>') => TableState::Prefix,
            (TableState::Prefix, b':') => TableState::Colon,
            (_, b':') => s,
            (TableState::Prefix | TableState::Colon | TableState::Pipe, b'|') => TableState::Pipe,
            (TableState::Dash | TableState::Both, b'|') => TableState::Both,
            (TableState::Prefix | TableState::Colon | TableState::Dash, b'-') => TableState::Dash,
            (TableState::Pipe | TableState::Both, b'-') => TableState::Both,
            _ => TableState::Other,
        };
    }
    *state = s;
}

pub(super) fn compute_full_parts(
    body: &str,
) -> (TextScan, DefaultHasher, u16, u8, LineState, TableState, usize) {
    let (mut mono_flags, has_bare_cr) = scan_mono_bytes(body.as_bytes());
    let mut settled_mermaid = false;
    let mut line_state = LineState::Prefix;
    let (last_nl, trailing_mermaid) =
        scan_fence_lines(body, 0, 0, &mut mono_flags, &mut settled_mermaid);
    let settled_flags = if settled_mermaid { SETTLED_MERMAID } else { 0 }
        | if has_bare_cr { SETTLED_BARE_CR } else { 0 };
    let has_pipe = mono_flags & FLAG_PIPE != 0;
    let mut table_state = if has_pipe || last_nl == 0 {
        TableState::Other
    } else {
        TableState::Prefix
    };
    let table_slice = if has_pipe { body.as_bytes() } else { &body.as_bytes()[last_nl..] };
    advance_table_state(table_slice, &mut table_state);
    let (trailing_dollar, trailing_math_fence) =
        advance_display_line(body, last_nl > 0, &mut mono_flags, &mut line_state);
    let mut hasher = DefaultHasher::new();
    hasher.write(body.as_bytes());
    let scan = TextScan {
        flags: finalize_flags(
            mono_flags,
            settled_mermaid || trailing_mermaid,
            trailing_dollar,
            trailing_math_fence,
            table_state.has_table(),
            settled_flags & SETTLED_BARE_CR != 0,
        ),
        hash: finish_str_hash(&hasher),
    };
    (scan, hasher, mono_flags, settled_flags, line_state, table_state, last_nl)
}

#[inline]
pub(super) fn compute_full(body: &str) -> TextScan {
    compute_full_parts(body).0
}

/// Advances incremental state across `body[prev_len..]` and returns the updated `TextScan`.
#[allow(clippy::too_many_arguments)]
pub(super) fn advance_incremental(
    body: &str,
    prev_len: usize,
    hasher: &mut DefaultHasher,
    mono_flags: &mut u16,
    settled_flags: &mut u8,
    line_state: &mut LineState,
    table_state: &mut TableState,
    last_nl: &mut usize,
) -> TextScan {
    let delta = &body[prev_len..];
    if !delta.is_empty() {
        hasher.write(delta.as_bytes());
        let win_start = prev_len.saturating_sub(MAX_OVERLAP);
        let (delta_mono, delta_bare_cr) = scan_mono_bytes(&body.as_bytes()[win_start..]);
        *mono_flags |= delta_mono;
        if delta_bare_cr {
            *settled_flags |= SETTLED_BARE_CR;
        }
        advance_table_state(delta.as_bytes(), table_state);
    }
    let mut settled_mermaid = *settled_flags & SETTLED_MERMAID != 0;
    let (new_last_nl, trailing_mermaid) =
        scan_fence_lines(body, *last_nl, prev_len, mono_flags, &mut settled_mermaid);
    if settled_mermaid {
        *settled_flags |= SETTLED_MERMAID;
    }
    *last_nl = new_last_nl;
    let (trailing_dollar, trailing_math_fence) =
        advance_display_line(delta, new_last_nl > 0, mono_flags, line_state);
    TextScan {
        flags: finalize_flags(
            *mono_flags,
            settled_mermaid || trailing_mermaid,
            trailing_dollar,
            trailing_math_fence,
            table_state.has_table(),
            *settled_flags & SETTLED_BARE_CR != 0,
        ),
        hash: finish_str_hash(hasher),
    }
}
