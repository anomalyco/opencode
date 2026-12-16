//! Single-pass byte and fence-line scanning primitives shared by `text_scan`.

use std::hash::{DefaultHasher, Hasher};

use super::text_scan::{
    FLAG_DISPLAY_MATH, FLAG_FENCE, FLAG_IMG, FLAG_INDENT_FENCE, FLAG_LINK, FLAG_MATH,
    FLAG_MERMAID, FLAG_PIPE, FLAG_SES, FLAG_SES_RAW, FLAG_TICK, FLAG_UI, FLAG_VIDEO, TextScan,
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

/// Longest monotonic ASCII needle (`"session-raw:"`, 12 bytes) minus 1.
const MAX_OVERLAP: usize = 11;

/// Matches `str::hash` (`write(bytes)` followed by `0xff` terminator) without mutating the
/// streaming `DefaultHasher` state used for future appends.
#[inline]
fn finish_str_hash(hasher: &DefaultHasher) -> u64 {
    let mut done = hasher.clone();
    done.write_u8(0xff);
    done.finish()
}

#[inline]
fn finalize_flags(mono: u16, has_mermaid: bool, has_display_dollar: bool) -> u16 {
    let mut flags = mono & PUBLIC_MONO_MASK;
    let math_fence = mono & FLAG_FENCE != 0 && mono & MONO_MATH_WORD != 0;
    if mono & MONO_INLINE_MATH != 0 || math_fence {
        flags |= FLAG_MATH;
    }
    if math_fence || has_display_dollar {
        flags |= FLAG_DISPLAY_MATH;
    }
    if has_mermaid {
        flags |= FLAG_MERMAID;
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

/// Single-pass byte scan for all monotonic ASCII patterns. Safe on arbitrary byte slices because
/// every pattern consists strictly of 7-bit ASCII bytes (`< 0x80`), which never occur inside UTF-8
/// multi-byte sequences.
fn scan_mono_bytes(bytes: &[u8]) -> u16 {
    let mut flags = 0u16;
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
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
            _ => {}
        }
        i += 1;
    }
    flags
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

fn is_standalone_dollar_line(raw: &str) -> bool {
    let line = raw.strip_suffix('\r').unwrap_or(raw);
    strip_container_prefix(line)
        .strip_prefix('$')
        .is_some_and(|rest| rest.trim_start().is_empty())
}

/// Scans lines in `body[old_last_nl..]` for mermaid/indented fence openers and standalone `$`
/// display-math lines, searching only the newly appended slice `body[prev_len..]` for the
/// latest `\n`. Completed lines latch into `mono_flags`; the trailing incomplete line stays
/// non-monotonic so streaming `"$"` followed by `"5"` never sticks `FLAG_DISPLAY_MATH`.
fn scan_fence_lines(
    body: &str,
    old_last_nl: usize,
    prev_len: usize,
    mono_flags: &mut u16,
    settled_mermaid: &mut bool,
) -> (usize, bool, bool) {
    let new_last_nl = body[prev_len..]
        .rfind('\n')
        .map_or(old_last_nl, |rel| prev_len + rel + 1);
    let has_fence = *mono_flags & FLAG_FENCE != 0;
    let want_mermaid = has_fence && !*settled_mermaid && (*mono_flags & MONO_MERMAID_WORD != 0);
    let want_indent = has_fence && *mono_flags & FLAG_INDENT_FENCE == 0;
    let want_dollar = *mono_flags & FLAG_DISPLAY_MATH == 0 && *mono_flags & MONO_INLINE_MATH != 0;
    if !want_mermaid && !want_indent && !want_dollar {
        return (new_last_nl, false, false);
    }
    if old_last_nl < new_last_nl {
        for line in body[old_last_nl..new_last_nl - 1].split('\n') {
            if !*settled_mermaid && want_mermaid && is_mermaid_fence_line(line) {
                *settled_mermaid = true;
            }
            if want_indent && *mono_flags & FLAG_INDENT_FENCE == 0 && is_indented_fence_line(line) {
                *mono_flags |= FLAG_INDENT_FENCE;
            }
            if want_dollar && *mono_flags & FLAG_DISPLAY_MATH == 0 && is_standalone_dollar_line(line) {
                *mono_flags |= FLAG_DISPLAY_MATH;
            }
            if (*settled_mermaid || !want_mermaid)
                && (!want_indent || *mono_flags & FLAG_INDENT_FENCE != 0)
                && (!want_dollar || *mono_flags & FLAG_DISPLAY_MATH != 0)
            {
                break;
            }
        }
    }
    let tail = &body[new_last_nl..];
    let (trailing_mermaid, trailing_dollar) = if !tail.is_empty() {
        if want_indent && *mono_flags & FLAG_INDENT_FENCE == 0 && is_indented_fence_line(tail) {
            *mono_flags |= FLAG_INDENT_FENCE;
        }
        (
            !*settled_mermaid && want_mermaid && is_mermaid_fence_line(tail),
            want_dollar
                && new_last_nl > 0
                && *mono_flags & FLAG_DISPLAY_MATH == 0
                && is_standalone_dollar_line(tail),
        )
    } else {
        (false, false)
    };
    (new_last_nl, trailing_mermaid, trailing_dollar)
}

pub(super) fn compute_full_parts(body: &str) -> (TextScan, DefaultHasher, u16, bool, usize) {
    let mut mono_flags = scan_mono_bytes(body.as_bytes());
    let mut settled_mermaid = false;
    let (last_nl, trailing_mermaid, trailing_dollar) =
        scan_fence_lines(body, 0, 0, &mut mono_flags, &mut settled_mermaid);
    let mut hasher = DefaultHasher::new();
    hasher.write(body.as_bytes());
    let scan = TextScan {
        flags: finalize_flags(mono_flags, settled_mermaid || trailing_mermaid, trailing_dollar),
        hash: finish_str_hash(&hasher),
    };
    (scan, hasher, mono_flags, settled_mermaid, last_nl)
}

#[inline]
pub(super) fn compute_full(body: &str) -> TextScan {
    compute_full_parts(body).0
}

/// Advances incremental state across `body[prev_len..]` and returns the updated `TextScan`.
pub(super) fn advance_incremental(
    body: &str,
    prev_len: usize,
    hasher: &mut DefaultHasher,
    mono_flags: &mut u16,
    settled_mermaid: &mut bool,
    last_nl: &mut usize,
) -> TextScan {
    let delta = &body[prev_len..];
    if !delta.is_empty() {
        hasher.write(delta.as_bytes());
        let win_start = prev_len.saturating_sub(MAX_OVERLAP);
        *mono_flags |= scan_mono_bytes(&body.as_bytes()[win_start..]);
    }
    let (new_last_nl, trailing_mermaid, trailing_dollar) =
        scan_fence_lines(body, *last_nl, prev_len, mono_flags, settled_mermaid);
    *last_nl = new_last_nl;
    TextScan {
        flags: finalize_flags(*mono_flags, *settled_mermaid || trailing_mermaid, trailing_dollar),
        hash: finish_str_hash(hasher),
    }
}
