//! Markdown-safe word-boundary snapping and next-reveal lookahead for [`super::Hold`].

/// Seeds the first displayable word of a freshly mounted live stream so `TurnText` never opens
/// as a `0`-byte empty top-padding box before glyphs appear.
pub(super) fn initial_stream_seed(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b'#' | b'-' | b'*' | b'+' | b'>' | b'0'..=b'9' | b'.' | b')') {
        i += 1;
    }
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let cap = (i + 18).min(bytes.len());
    while i < cap && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    while i < bytes.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    snap_stream_slice_with(text, i, false)
}

#[inline]
fn is_word_sep(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\t' | b'.' | b',' | b'!' | b'?' | b';' | b':' | b')' | b']')
}

/// Smallest byte offset in `(target + 1)..=text.len()` where `snap_stream_slice_with` advances
/// past `shown`, allowing sub-word frames to sleep straight to the next revealable boundary.
pub(super) fn next_reveal_offset(text: &str, target: usize, shown: usize, allow_partial_table: bool) -> usize {
    let len = text.len();
    if target >= len { return len; }
    let bytes = text.as_bytes();
    let mut k = target + 1;
    for _ in 0..4 {
        while k < len && !text.is_char_boundary(k) { k += 1; }
        if k >= len { return len; }
        let mut sep = None;
        let mut w = k;
        for _ in 0..16 {
            if w == 0 { break; }
            if is_word_sep(bytes[w - 1]) { sep = Some(w); break; }
            w -= 1;
        }
        let mut m = if let Some(j) = sep.filter(|&j| j < k) {
            let cap = (j + 16).min(len);
            let mut pos = k;
            while pos < cap && !bytes[pos].is_ascii_whitespace() && !is_word_sep(bytes[pos - 1]) { pos += 1; }
            while pos < len && !text.is_char_boundary(pos) { pos += 1; }
            pos
        } else { k };
        if m >= len || snap_stream_slice_with(text, m, allow_partial_table) > shown { return m.min(len); }
        if !allow_partial_table {
            let ls = text[..m].rfind('\n').map_or(0, |i| i + 1);
            if text[ls..m].trim_start().starts_with('|') {
                m = text[m..].find('\n').map_or(len, |off| m + off);
            }
        }
        k = m.saturating_add(1);
    }
    k.min(len)
}

/// Snaps `n` back to a clean word boundary and strips any dangling bare block marker (`1. `,
/// `- `, `### `, ``` ``` ```, `| ---`) or incomplete table row so a new block never mounts
/// half-empty. Inline delimiter closing (`**`, `` ` ``, `[label](url`) is handled by
/// `rune-kit::markdown::stream`.
pub(super) fn snap_stream_slice_with(text: &str, n: usize, allow_partial_table: bool) -> usize {
    let mut n = n.min(text.len());
    while n > 0 && !text.is_char_boundary(n) { n -= 1; }
    let bytes = text.as_bytes();
    if n < text.len() && !bytes.get(n).is_some_and(u8::is_ascii_whitespace) {
        let mut w = n;
        for _ in 0..16 {
            if w == 0 || is_word_sep(bytes[w - 1]) { break; }
            w -= 1;
        }
        if w > 0 && text.is_char_boundary(w) && (n - w) < 16 { n = w; }
    }
    // Hold back an incomplete trailing Markdown table row (`| ...` without its closing `\n`)
    // until either the row completes or `TABLE_HOLD_MAX_SECS` elapses.
    if !allow_partial_table {
        let cur_ls = text[..n].rfind('\n').map_or(0, |i| i + 1);
        if text[cur_ls..n].trim_start().starts_with('|') && (n - cur_ls) < 280 { n = cur_ls.saturating_sub(1); }
    }
    loop {
        let trimmed = text[..n].trim_end_matches([' ', '\t']);
        if trimmed.is_empty() { return 0; }
        let ls = trimmed.rfind('\n').map_or(0, |i| i + 1);
        let last = trimmed[ls..].trim();
        let drop_line = is_bare_block_prefix(last) || (!allow_partial_table && last.starts_with('|') && last.len() < 280 && (ls == 0 || {
            let before = trimmed[..ls - 1].trim_end_matches([' ', '\t']);
            let prev_ls = before.rfind('\n').map_or(0, |i| i + 1);
            !before[prev_ls..].trim().starts_with('|')
        }));
        if drop_line {
            if ls == 0 { return 0; }
            n = ls.saturating_sub(1);
            continue;
        }
        break;
    }
    n
}

fn is_bare_block_prefix(line: &str) -> bool {
    let stem = line.strip_suffix(['.', ')']).unwrap_or(line);
    line.is_empty()
        || line.bytes().all(|b| b == b'#')
        || line.bytes().all(|b| b == b'`')
        || line.bytes().all(|b| b == b'~')
        || matches!(line, "-" | "*" | "+" | ">" | "|" | "---" | "***" | "___")
        || (!stem.is_empty() && stem.len() <= 4 && stem.bytes().all(|b| b.is_ascii_digit()))
        || (line.starts_with('|') && line.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' ')))
        || ((line.starts_with("```") || line.starts_with("~~~")) && !line.contains(' '))
}
