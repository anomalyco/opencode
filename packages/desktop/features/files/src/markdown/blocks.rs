//! Top-level CommonMark/GFM line grouper and iterative AST layout, bidi, and plain-text helpers
//! for [`super::index`].

mod layout;

use std::ops::Range;

pub(super) use layout::{
    block_dir, block_min_height, collapsed_bottom, collapsed_top, count_sub_counters, unpad_inline,
};

#[derive(Clone, Copy)]
pub(super) struct LineMeta {
    pub start: usize,
    pub end: usize,
    pub first_non_ws: usize,
    pub trimmed_end: usize,
    pub indent: usize,
}

impl LineMeta {
    #[inline]
    pub(super) fn is_blank(&self) -> bool {
        self.first_non_ws >= self.trimmed_end
    }
}

pub(super) fn scan_lines(src: &str) -> Vec<LineMeta> {
    let mut out = Vec::with_capacity(src.len() / 40 + 16);
    let mut at = 0usize;
    for raw in src.split_inclusive('\n') {
        let start = at;
        let end = at + raw.len();
        at = end;
        let trimmed = raw.trim_end_matches(['\n', '\r']);
        let trimmed_end = start + trimmed.len();
        let mut indent = 0usize;
        let mut rel = 0usize;
        for &b in trimmed.as_bytes() {
            match b {
                b' ' => {
                    indent += 1;
                    rel += 1;
                }
                b'\t' => {
                    indent += 4 - (indent % 4);
                    rel += 1;
                }
                _ => break,
            }
        }
        out.push(LineMeta {
            start,
            end,
            first_non_ws: start + rel,
            trimmed_end,
            indent,
        });
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Bullet(u8),
    Ordered(u8),
}

pub(super) fn fence_open(rest: &str) -> Option<(u8, usize)> {
    let ch = *rest
        .as_bytes()
        .first()
        .filter(|&&b| b == b'`' || b == b'~')?;
    let run = rest.bytes().take_while(|&b| b == ch).count();
    if run < 3 || (ch == b'`' && rest[run..].as_bytes().contains(&b'`')) {
        return None;
    }
    Some((ch, run))
}

pub(super) fn is_fence_close(rest: &str, ch: u8, open_len: usize) -> bool {
    let run = rest.bytes().take_while(|&b| b == ch).count();
    run >= open_len && rest[run..].bytes().all(|b| b == b' ' || b == b'\t')
}

pub(super) fn is_atx_heading(rest: &str) -> bool {
    if !rest.starts_with('#') {
        return false;
    }
    let n = rest.bytes().take_while(|&b| b == b'#').count();
    n <= 6 && (rest.len() == n || matches!(rest.as_bytes()[n], b' ' | b'\t'))
}

fn is_setext_underline(rest: &str) -> bool {
    let Some(&ch) = rest.as_bytes().first().filter(|&&b| b == b'=' || b == b'-') else {
        return false;
    };
    let run = rest.bytes().take_while(|&b| b == ch).count();
    run >= 1 && rest[run..].bytes().all(|b| b == b' ' || b == b'\t')
}

fn is_thematic_break(rest: &str) -> bool {
    let Some(&ch) = rest
        .as_bytes()
        .first()
        .filter(|&&b| matches!(b, b'-' | b'*' | b'_'))
    else {
        return false;
    };
    let mut count = 0usize;
    for &b in rest.as_bytes() {
        if b == ch {
            count += 1;
        } else if b != b' ' && b != b'\t' {
            return false;
        }
    }
    count >= 3
}

fn list_marker(rest: &str, base_indent: usize) -> Option<(ListKind, usize)> {
    let bytes = rest.as_bytes();
    let &first = bytes.first()?;
    let (kind, after_idx) = if matches!(first, b'-' | b'*' | b'+') {
        (ListKind::Bullet(first), 1usize)
    } else if first.is_ascii_digit() {
        let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 9 {
            return None;
        }
        let &delim = bytes.get(digits)?;
        if delim != b'.' && delim != b')' {
            return None;
        }
        (ListKind::Ordered(delim), digits + 1)
    } else {
        return None;
    };
    let tail = &bytes[after_idx..];
    if tail.is_empty() {
        return Some((kind, base_indent + after_idx + 1));
    }
    if !matches!(tail[0], b' ' | b'\t') {
        return None;
    }
    let mut col = base_indent + after_idx;
    let start_col = col;
    for &b in tail {
        match b {
            b' ' => col += 1,
            b'\t' => col += 4 - (col % 4),
            _ => {
                let spaces = col - start_col;
                let content_col = if spaces >= 5 { start_col + 1 } else { col };
                return Some((kind, content_col));
            }
        }
    }
    Some((kind, start_col + 1))
}

fn list_can_interrupt_para(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    let after = if matches!(first, b'-' | b'*' | b'+') {
        1
    } else if first == b'1' && bytes.get(1).is_some_and(|&d| d == b'.' || d == b')') {
        2
    } else {
        return false;
    };
    let tail = &bytes[after..];
    matches!(tail.first(), Some(b' ' | b'\t')) && tail.iter().any(|&b| b != b' ' && b != b'\t')
}

/// Matches `rune-markdown/src/blocks/table.rs`'s `MAX_TABLE_COLUMNS`, single-backslash pipe
/// escape rule, and `parse_delimiter_row` / `split_table_row_counted` column counts (`1..=1024`).
const MAX_TABLE_COLUMNS: usize = 1024;

fn count_table_cols(rest: &str, require_pipe: bool, delimiter_only: bool) -> Option<u16> {
    let bytes = rest.as_bytes();
    if require_pipe
        && !bytes
            .iter()
            .enumerate()
            .any(|(i, &b)| b == b'|' && (i == 0 || bytes[i - 1] != b'\\'))
    {
        return None;
    }
    if delimiter_only && (!bytes.contains(&b'|') || !bytes.contains(&b'-')) {
        return None;
    }
    let trim = |mut a: usize, mut b: usize| {
        while a < b && matches!(bytes[a], b' ' | b'\t') {
            a += 1;
        }
        while b > a && matches!(bytes[b - 1], b' ' | b'\t') {
            b -= 1;
        }
        (a, b)
    };
    let (mut s, mut e) = trim(0, bytes.len());
    if s < e && bytes[s] == b'|' {
        s += 1;
    }
    if e > s && bytes[e - 1] == b'|' && !(e - 1 > s && bytes[e - 2] == b'\\') {
        e -= 1;
    }
    let is_delim_cell = |a: usize, b: usize| {
        let (cs, ce) = trim(a, b);
        if cs >= ce {
            return false;
        }
        let sl = &bytes[cs..ce];
        let left = usize::from(sl[0] == b':');
        let right = usize::from(sl.len() > 1 && sl[sl.len() - 1] == b':');
        left < sl.len() - right && sl[left..sl.len() - right].iter().all(|&b| b == b'-')
    };
    let mut cols = 1usize;
    let mut cell_start = s;
    for i in s..e {
        if bytes[i] == b'|' {
            if i > s && bytes[i - 1] == b'\\' {
                if delimiter_only {
                    return None;
                }
                continue;
            }
            if cols >= MAX_TABLE_COLUMNS || (delimiter_only && !is_delim_cell(cell_start, i)) {
                return None;
            }
            cols += 1;
            cell_start = i + 1;
        }
    }
    if delimiter_only && !is_delim_cell(cell_start, e) {
        return None;
    }
    u16::try_from(cols).ok()
}

fn starts_table(src: &str, lines: &[LineMeta], i: usize, require_pipe: bool) -> bool {
    if lines[i].indent >= 4
        || i + 1 >= lines.len()
        || lines[i + 1].is_blank()
        || lines[i + 1].indent >= 4
    {
        return false;
    }
    let header = &src[lines[i].first_non_ws..lines[i].trimmed_end];
    let delim = &src[lines[i + 1].first_non_ws..lines[i + 1].trimmed_end];
    count_table_cols(delim, false, true)
        .is_some_and(|cols| count_table_cols(header, require_pipe, false) == Some(cols))
}

pub(super) fn candidate_spans(src: &str, lines: &[LineMeta]) -> Vec<Range<usize>> {
    let mut out = Vec::with_capacity(lines.len() / 2 + 8);
    let mut i = 0usize;
    while i < lines.len() {
        if lines[i].is_blank() {
            i += 1;
            continue;
        }
        let start_i = i;
        let s0 = lines[i].start;
        let ind = lines[i].indent;
        let rest = &src[lines[i].first_non_ws..lines[i].trimmed_end];

        if ind < 4
            && let Some((ch, run)) = fence_open(rest)
        {
            i += 1;
            while i < lines.len() {
                let l = &lines[i];
                let r = &src[l.first_non_ws..l.trimmed_end];
                i += 1;
                if l.indent < 4 && is_fence_close(r, ch, run) {
                    break;
                }
            }
            out.push(s0..lines[i - 1].end);
            continue;
        }

        if ind < 4 && (is_atx_heading(rest) || is_thematic_break(rest)) {
            i += 1;
            out.push(s0..lines[start_i].end);
            continue;
        }

        if ind >= 4 {
            let mut last_code = i;
            i += 1;
            while i < lines.len() {
                if lines[i].is_blank() {
                    i += 1;
                } else if lines[i].indent >= 4 {
                    last_code = i;
                    i += 1;
                } else {
                    break;
                }
            }
            i = last_code + 1;
            out.push(s0..lines[last_code].end);
            continue;
        }

        if rest.starts_with('>') {
            i += 1;
            while i < lines.len() && !lines[i].is_blank() {
                let l = &lines[i];
                let r = &src[l.first_non_ws..l.trimmed_end];
                if l.indent < 4 && r.starts_with('>') {
                    i += 1;
                    continue;
                }
                if l.indent < 4
                    && (is_atx_heading(r)
                        || fence_open(r).is_some()
                        || is_thematic_break(r)
                        || list_marker(r, l.indent).is_some())
                {
                    break;
                }
                i += 1;
            }
            out.push(s0..lines[i - 1].end);
            continue;
        }

        if let Some((kind, mut content_col)) = list_marker(rest, ind) {
            let last_content = scan_list_end(src, lines, i, kind, &mut content_col);
            i = last_content + 1;
            out.push(s0..lines[last_content].end);
            continue;
        }

        if starts_table(src, lines, i, false) {
            i += 2;
            while i < lines.len() && !lines[i].is_blank() {
                let l = &lines[i];
                let r = &src[l.first_non_ws..l.trimmed_end];
                if l.indent < 4
                    && (is_atx_heading(r)
                        || fence_open(r).is_some()
                        || r.starts_with('>')
                        || is_thematic_break(r))
                {
                    break;
                }
                i += 1;
            }
            out.push(s0..lines[i - 1].end);
            continue;
        }

        i += 1;
        while i < lines.len() && !lines[i].is_blank() {
            let l = &lines[i];
            let r = &src[l.first_non_ws..l.trimmed_end];
            if l.indent < 4 {
                if is_setext_underline(r) {
                    i += 1;
                    break;
                }
                // Do not split before a non-interrupting list marker (e.g. `2. a | b`, `01. a | b`,
                // or empty `1.`/`-`): parsed standalone at line 334 and in `index.rs:463`, it would
                // become a list instead of a paragraph-interrupting table header.
                if is_atx_heading(r)
                    || fence_open(r).is_some()
                    || r.starts_with('>')
                    || is_thematic_break(r)
                    || list_can_interrupt_para(r)
                    || (list_marker(r, l.indent).is_none() && starts_table(src, lines, i, true))
                {
                    break;
                }
            }
            i += 1;
        }
        out.push(s0..lines[i - 1].end);
    }
    out
}

fn scan_list_end(
    src: &str,
    lines: &[LineMeta],
    start_i: usize,
    kind: ListKind,
    content_col: &mut usize,
) -> usize {
    let mut last_content = start_i;
    let mut in_fence: Option<(u8, usize)> = None;
    let mut i = start_i + 1;
    while i < lines.len() {
        let l = &lines[i];
        if l.is_blank() {
            if in_fence.is_some() {
                last_content = i;
                i += 1;
                continue;
            }
            let mut k = i + 1;
            while k < lines.len() && lines[k].is_blank() {
                k += 1;
            }
            if k >= lines.len() {
                break;
            }
            let nl = &lines[k];
            let nr = &src[nl.first_non_ws..nl.trimmed_end];
            if nl.indent >= *content_col {
                i = k;
                continue;
            }
            if nl.indent < 4
                && !is_thematic_break(nr)
                && let Some((nk, cc)) = list_marker(nr, nl.indent)
                && nk == kind
            {
                *content_col = cc;
                i = k;
                continue;
            }
            break;
        }
        let r = &src[l.first_non_ws..l.trimmed_end];
        if let Some((fch, flen)) = in_fence {
            if l.indent < *content_col + 4 && is_fence_close(r, fch, flen) {
                in_fence = None;
            }
            last_content = i;
            i += 1;
            continue;
        }
        if l.indent >= *content_col {
            if l.indent < *content_col + 4
                && let Some(spec) = fence_open(r)
            {
                in_fence = Some(spec);
            }
            last_content = i;
            i += 1;
            continue;
        }
        if l.indent < 4 {
            if is_thematic_break(r) {
                break;
            }
            if let Some((mk, cc)) = list_marker(r, l.indent) {
                if mk == kind {
                    *content_col = cc;
                    last_content = i;
                    i += 1;
                    continue;
                }
                break;
            }
            if is_atx_heading(r) || fence_open(r).is_some() || r.starts_with('>') {
                break;
            }
        }
        last_content = i;
        i += 1;
    }
    last_content
}

pub(super) fn scan_atx_or_setext_offsets(slice: &str, base_offset: usize) -> Vec<usize> {
    let lines = scan_lines(slice);
    let mut out = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut para_start: Option<usize> = None;
    for l in &lines {
        if l.is_blank() {
            para_start = None;
            continue;
        }
        let r = &slice[l.first_non_ws..l.trimmed_end];
        if let Some((ch, len)) = fence {
            if l.indent < 4 && is_fence_close(r, ch, len) {
                fence = None;
            }
            continue;
        }
        if l.indent < 4
            && let Some(spec) = fence_open(r)
        {
            fence = Some(spec);
            para_start = None;
            continue;
        }
        if l.indent < 4 && is_atx_heading(r) {
            out.push(base_offset + l.start);
            para_start = None;
            continue;
        }
        if l.indent < 4
            && is_setext_underline(r)
            && let Some(ps) = para_start.take()
        {
            out.push(base_offset + ps);
            continue;
        }
        let plain_para_line = l.indent < 4
            && !r.starts_with('>')
            && !is_thematic_break(r)
            && list_marker(r, l.indent).is_none();
        if !plain_para_line {
            para_start = None;
        } else if para_start.is_none() {
            para_start = Some(l.start);
        }
    }
    out
}
