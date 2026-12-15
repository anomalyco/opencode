//! Markdown spans that mention highlighting and session-link rewriting must leave alone.

use std::ops::Range;

#[inline]
fn count_byte(b: &[u8], from: usize, to: usize, ch: u8) -> usize {
    b[from..to].iter().take_while(|&&c| c == ch).count()
}

#[inline]
fn skip_ws(b: &[u8], mut i: usize, to: usize) -> usize {
    while i < to && matches!(b[i], b' ' | b'\t' | b'\n' | b'\r') {
        i += 1;
    }
    i
}

/// Finds the end byte of a CommonMark inline backtick code span opening at `start` (`b[start] == b'`'`).
fn scan_code_span(b: &[u8], start: usize, to: usize) -> Option<usize> {
    let n = count_byte(b, start, to, b'`');
    let mut j = start + n;
    while j < to {
        if b[j] == b'`' {
            let m = count_byte(b, j, to, b'`');
            if m == n {
                return Some(j + m);
            }
            j += m;
        } else {
            j += 1;
        }
    }
    None
}

/// Finds the end byte of a CommonMark angle-bracket URI or email autolink opening at `start`.
fn scan_autolink(b: &[u8], start: usize, to: usize) -> Option<usize> {
    let j = start + 1;
    let mut end = j;
    while end < to {
        let c = b[end];
        if c == b'>' {
            break;
        }
        if c <= 0x20 || c == b'<' || c == 0x7f {
            return None;
        }
        end += 1;
    }
    if end >= to || end == j {
        return None;
    }
    let inner = &b[j..end];
    if let Some(colon) = inner.iter().position(|&c| c == b':')
        && (2..=32).contains(&colon)
        && inner[0].is_ascii_alphabetic()
        && inner[1..colon].iter().all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
    {
        return Some(end + 1);
    }
    if let Some(at) = inner.iter().position(|&c| c == b'@')
        && at > 0
        && at + 1 < inner.len()
        && !inner[at + 1..].contains(&b'@')
        && !inner[at + 1..].starts_with(b".")
        && !inner[at + 1..].ends_with(b".")
        && inner[at + 1..].iter().all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    {
        return Some(end + 1);
    }
    None
}

/// Finds the end byte of a CommonMark inline link `[label](dest "title")` opening at `start`,
/// supporting nested brackets, code spans/autolinks in `label`, `<dest>`, balanced parentheses in
/// `dest`, and optional quoted/parenthesized titles.
fn scan_link(b: &[u8], start: usize, to: usize) -> Option<usize> {
    let mut j = start + 1;
    let mut depth = 1usize;
    let mut close_b = None;
    while j < to {
        match b[j] {
            b'\\' if j + 1 < to && b[j + 1].is_ascii_punctuation() => j += 2,
            b'`' => j = scan_code_span(b, j, to).unwrap_or_else(|| j + count_byte(b, j, to, b'`')),
            b'<' => j = scan_autolink(b, j, to).unwrap_or(j + 1),
            b'[' => {
                depth += 1;
                j += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    close_b = Some(j);
                    break;
                }
                j += 1;
            }
            _ => j += 1,
        }
    }
    let close_b = close_b?;
    if b.get(close_b + 1) != Some(&b'(') || close_b + 1 >= to {
        return None;
    }
    let mut k = skip_ws(b, close_b + 2, to);
    if k < to && b[k] == b'<' {
        k += 1;
        while k < to && b[k] != b'>' {
            match b[k] {
                b'\\' if k + 1 < to && b[k + 1].is_ascii_punctuation() => k += 2,
                b'\n' | b'\r' | b'<' => return None,
                _ => k += 1,
            }
        }
        if k >= to {
            return None;
        }
        k += 1;
    } else {
        let mut parens = 0usize;
        while k < to {
            match b[k] {
                b'\\' if k + 1 < to && b[k + 1].is_ascii_punctuation() => k += 2,
                b'(' => {
                    parens += 1;
                    k += 1;
                }
                b')' => {
                    if parens == 0 {
                        return Some(k + 1);
                    }
                    parens -= 1;
                    k += 1;
                }
                c if c <= 0x20 || c == 0x7f => {
                    if parens != 0 {
                        return None;
                    }
                    break;
                }
                _ => k += 1,
            }
        }
    }
    k = skip_ws(b, k, to);
    if k < to && matches!(b[k], b'"' | b'\'' | b'(') {
        let close_q = if b[k] == b'(' { b')' } else { b[k] };
        k += 1;
        while k < to && b[k] != close_q {
            if b[k] == b'\\' && k + 1 < to && b[k + 1].is_ascii_punctuation() {
                k += 2;
            } else if close_q == b')' && b[k] == b'(' {
                return None;
            } else {
                k += 1;
            }
        }
        if k >= to {
            return None;
        }
        k = skip_ws(b, k + 1, to);
    }
    (k < to && b[k] == b')').then_some(k + 1)
}

fn scan_inline_protected(b: &[u8], from: usize, to: usize, out: &mut Vec<Range<usize>>) {
    let mut i = from;
    while i < to {
        let (found, fallback) = match b[i] {
            b'\\' if i + 1 < to && b[i + 1].is_ascii_punctuation() => { i += 2; continue; }
            b'`' => (scan_code_span(b, i, to), count_byte(b, i, to, b'`')),
            b'<' => (scan_autolink(b, i, to), 1),
            b'[' => (scan_link(b, i, to), 1),
            _ => { i += 1; continue; }
        };
        if let Some(end) = found { out.push(i..end); i = end; } else { i += fallback; }
    }
}

/// Byte spans in `src` occupied by fenced code blocks, inline backtick code spans (including
/// exact-length delimiters across single newlines within a paragraph), `[label](dest)` links,
/// and `<scheme:…>` / `<user@host>` angle-bracket autolinks.
pub(super) fn protected_spans(src: &str) -> Vec<Range<usize>> {
    let b = src.as_bytes();
    let (mut out, mut fence, mut para_start, mut line_start) = (Vec::new(), None::<(u8, usize, usize)>, None::<usize>, 0usize);
    let flush_para = |ps: &mut Option<usize>, end: usize, out: &mut Vec<Range<usize>>| {
        if let Some(start) = ps.take() { scan_inline_protected(b, start, end, out); }
    };
    for line in src.split_inclusive('\n') {
        let at = line_start;
        line_start += line.len();
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let bytes = trimmed.as_bytes();
        let run = |ch: u8| bytes.iter().take_while(|&&c| c == ch).count();
        if let Some((ch, n, start)) = fence {
            let m = run(ch);
            if indent < 4 && m >= n && trimmed[m..].trim().is_empty() {
                out.push(start..line_start);
                fence = None;
            }
            continue;
        }
        let (ticks, tildes) = (run(b'`'), run(b'~'));
        if indent < 4 && ((ticks >= 3 && !trimmed[ticks..].contains('`')) || tildes >= 3) {
            flush_para(&mut para_start, at, &mut out);
            fence = Some(if ticks >= 3 { (b'`', ticks, at) } else { (b'~', tildes, at) });
            continue;
        }
        if trimmed.trim().is_empty() {
            flush_para(&mut para_start, at, &mut out);
            continue;
        }
        // ATX headings (1..=6 `#` followed by whitespace or EOL) close at their line break, so
        // unclosed backticks inside one never span into the following paragraph.
        let hashes = run(b'#');
        if indent < 4 && (1..=6).contains(&hashes) && bytes.get(hashes).is_none_or(|&c| matches!(c, b' ' | b'\t' | b'\r' | b'\n')) {
            flush_para(&mut para_start, at, &mut out);
            scan_inline_protected(b, at, line_start, &mut out);
            continue;
        }
        para_start.get_or_insert(at);
    }
    if let Some((_, _, start)) = fence { out.push(start..src.len()); } else { flush_para(&mut para_start, src.len(), &mut out); }
    out
}
