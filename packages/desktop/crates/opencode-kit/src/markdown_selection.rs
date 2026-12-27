//! Source-backed Markdown extraction for a rendered plain-text selection.
//!
//! Maps a plain-text selection back onto the originating Markdown source string so copying selected
//! prose, headings, lists, links, inline code, tables, or fenced code blocks preserves the
//! underlying Markdown syntax.

#![forbid(unsafe_code)]

use std::ops::Range;

#[derive(Clone, Copy)]
struct MappedChar {
    ch: char,
    src_start: usize,
    src_end: usize,
}

#[derive(Clone, Copy)]
struct SpanRecord {
    plain_start: usize,
    plain_end: usize,
    src_start: usize,
    src_end: usize,
}

#[derive(Default)]
struct Projection {
    chars: Vec<MappedChar>,
    spans: Vec<SpanRecord>,
}

impl Projection {
    fn push_raw_slice(&mut self, src: &str, base: usize) {
        for (rel, ch) in src.char_indices() {
            let s = base + rel;
            self.chars.push(MappedChar { ch, src_start: s, src_end: s + ch.len_utf8() });
        }
    }

    fn push_space_at(&mut self, src_pos: usize) {
        self.chars.push(MappedChar { ch: ' ', src_start: src_pos, src_end: src_pos });
    }
}

fn is_pad_or_bidi(ch: char) -> bool {
    matches!(ch, '\u{200A}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

fn normalize_plain(s: &str) -> Vec<char> {
    s.chars().filter(|&c| !is_pad_or_bidi(c)).collect()
}

fn strip_list_marker_prefix(s: &str) -> Option<&str> {
    let trimmed = s.trim_start_matches([' ', '\t']);
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            return Some(rest);
        }
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(after);
        }
    }
    None
}

fn fence_delimiter(trimmed: &str) -> Option<(u8, usize)> {
    let first = trimmed.as_bytes().first().copied()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = trimmed.bytes().take_while(|&b| b == first).count();
    (len >= 3).then_some((first, len))
}

fn is_table_separator(trimmed: &str) -> bool {
    trimmed.contains('|')
        && trimmed.contains('-')
        && trimmed.bytes().all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

fn scan_atx_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let hashes = bytes.iter().take_while(|&&b| b == b'#').count();
    if (1..=6).contains(&hashes) && bytes.get(hashes).is_some_and(|&b| b == b' ' || b == b'\t') {
        let mut idx = hashes;
        while bytes.get(idx).is_some_and(|&b| b == b' ' || b == b'\t') {
            idx += 1;
        }
        return idx;
    }
    0
}

fn scan_quote_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut idx = 0;
    loop {
        let mut probe = idx;
        while bytes.get(probe).is_some_and(|&b| b == b' ' || b == b'\t') {
            probe += 1;
        }
        if bytes.get(probe) != Some(&b'>') {
            break;
        }
        probe += 1;
        if bytes.get(probe).is_some_and(|&b| b == b' ' || b == b'\t') {
            probe += 1;
        }
        idx = probe;
    }
    idx
}

fn scan_list_prefix(line: &str) -> usize {
    let bytes = line.as_bytes();
    let mut idx = 0;
    while bytes.get(idx).is_some_and(|&b| b == b' ' || b == b'\t') {
        idx += 1;
    }
    let rest = &bytes[idx..];
    let after_marker = if rest.first().is_some_and(|&b| matches!(b, b'-' | b'*' | b'+'))
        && rest.get(1).is_some_and(|&b| b == b' ' || b == b'\t')
    {
        idx + 2
    } else {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0
            && rest.get(digits).is_some_and(|&b| b == b'.' || b == b')')
            && rest.get(digits + 1).is_some_and(|&b| b == b' ' || b == b'\t')
        {
            idx + digits + 2
        } else {
            return 0;
        }
    };
    let mut pos = after_marker;
    while bytes.get(pos).is_some_and(|&b| b == b' ' || b == b'\t') {
        pos += 1;
    }
    if bytes.get(pos..pos + 3).is_some_and(|t| t == b"[ ]" || t == b"[x]" || t == b"[X]")
        && bytes.get(pos + 3).is_some_and(|&b| b == b' ' || b == b'\t')
    {
        pos += 4;
        while bytes.get(pos).is_some_and(|&b| b == b' ' || b == b'\t') {
            pos += 1;
        }
    }
    pos
}

fn project_inline(line: &str, base: usize, proj: &mut Projection) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut delim_stack: Vec<(&'static str, usize, usize)> = Vec::new();
    let mut in_table_row = line.trim_start().starts_with('|');

    while i < line.len() {
        let b = bytes[i];
        // Escaped ASCII punctuation: skip '\'
        if b == b'\\' && i + 1 < line.len() && bytes[i + 1].is_ascii_punctuation() {
            let next_ch = line[i + 1..].chars().next().unwrap_or(' ');
            proj.chars.push(MappedChar {
                ch: next_ch,
                src_start: base + i,
                src_end: base + i + 1 + next_ch.len_utf8(),
            });
            i += 1 + next_ch.len_utf8();
            continue;
        }

        // Inline code: `...` or ``...``
        if b == b'`' {
            let tick_count = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            let search_from = i + tick_count;
            if let Some(rel_close) = find_closing_ticks(&bytes[search_from..], tick_count) {
                let inner_start = search_from;
                let inner_end = search_from + rel_close;
                let p_start = proj.chars.len();
                let inner = &line[inner_start..inner_end];
                let trimmed = inner.trim();
                let trim_off = inner.len() - inner.trim_start().len();
                proj.push_raw_slice(trimmed, base + inner_start + trim_off);
                let p_end = proj.chars.len();
                if p_end > p_start {
                    proj.spans.push(SpanRecord {
                        plain_start: p_start,
                        plain_end: p_end,
                        src_start: base + i,
                        src_end: base + inner_end + tick_count,
                    });
                }
                i = inner_end + tick_count;
                continue;
            }
        }

        // Image ![alt](url) or Link [label](url) / [label][ref]
        if (b == b'!' && bytes.get(i + 1) == Some(&b'[')) || b == b'[' {
            let is_img = b == b'!';
            let label_open = if is_img { i + 2 } else { i + 1 };
            if let Some((label_end, link_end)) = parse_bracket_link(line, label_open) {
                let p_start = proj.chars.len();
                project_inline(&line[label_open..label_end], base + label_open, proj);
                let p_end = proj.chars.len();
                if p_end > p_start {
                    proj.spans.push(SpanRecord {
                        plain_start: p_start,
                        plain_end: p_end,
                        src_start: base + i,
                        src_end: base + link_end,
                    });
                }
                i = link_end;
                continue;
            }
        }

        // Emphasis / Strong / Strikethrough delimiters (**, __, ~~, *, _)
        if let Some((tok, tlen)) = match_inline_delim(&bytes[i..]) {
            if let Some(pos) = delim_stack.iter().rposition(|(d, _, _)| *d == tok) {
                let (_, p_start, src_open) = delim_stack.remove(pos);
                let p_end = proj.chars.len();
                if p_end > p_start {
                    proj.spans.push(SpanRecord {
                        plain_start: p_start,
                        plain_end: p_end,
                        src_start: src_open,
                        src_end: base + i + tlen,
                    });
                }
                i += tlen;
                continue;
            }
            delim_stack.push((tok, proj.chars.len(), base + i));
            i += tlen;
            continue;
        }

        if in_table_row && b == b'|' {
            proj.push_space_at(base + i);
            i += 1;
            continue;
        }
        if !in_table_row && b == b'|' && line[i + 1..].contains('|') {
            in_table_row = true;
            proj.push_space_at(base + i);
            i += 1;
            continue;
        }

        let ch = line[i..].chars().next().unwrap_or(' ');
        if !is_pad_or_bidi(ch) {
            proj.chars.push(MappedChar {
                ch,
                src_start: base + i,
                src_end: base + i + ch.len_utf8(),
            });
        }
        i += ch.len_utf8();
    }
}

fn find_closing_ticks(bytes: &[u8], count: usize) -> Option<usize> {
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = bytes[i..].iter().take_while(|&&c| c == b'`').count();
            if run == count {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn parse_bracket_link(line: &str, label_start: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut depth = 1usize;
    let mut i = label_start;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            depth += 1;
        } else if bytes[i] == b']' {
            depth -= 1;
            if depth == 0 {
                break;
            }
        }
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    let label_end = i;
    let after = bytes.get(label_end + 1).copied()?;
    if after == b'(' {
        let mut pdepth = 1usize;
        let mut j = label_end + 2;
        while j < bytes.len() {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 2;
                continue;
            }
            if bytes[j] == b'(' {
                pdepth += 1;
            } else if bytes[j] == b')' {
                pdepth -= 1;
                if pdepth == 0 {
                    return Some((label_end, j + 1));
                }
            }
            j += 1;
        }
    } else if after == b'[' {
        let mut j = label_end + 2;
        while j < bytes.len() {
            if bytes[j] == b']' {
                return Some((label_end, j + 1));
            }
            j += 1;
        }
    }
    None
}

fn match_inline_delim(bytes: &[u8]) -> Option<(&'static str, usize)> {
    if bytes.starts_with(b"**") {
        return Some(("**", 2));
    }
    if bytes.starts_with(b"__") {
        return Some(("__", 2));
    }
    if bytes.starts_with(b"~~") {
        return Some(("~~", 2));
    }
    if bytes.first() == Some(&b'*') {
        return Some(("*", 1));
    }
    if bytes.first() == Some(&b'_') {
        return Some(("_", 1));
    }
    None
}

fn build_projection(raw_md: &str) -> Projection {
    let mut proj = Projection::default();
    let mut at = 0usize;
    let mut open_fence: Option<(u8, usize, usize, usize)> = None;

    for raw_line in raw_md.split_inclusive('\n') {
        let line_len = raw_line.len();
        let line_no_nl = raw_line.strip_suffix('\n').map_or(raw_line, |l| l.strip_suffix('\r').unwrap_or(l));
        let line_end_no_nl = at + line_no_nl.len();
        let trimmed = line_no_nl.trim();

        if let Some((f_ch, f_len, fence_src_start, fence_plain_start)) = open_fence {
            if fence_delimiter(trimmed).is_some_and(|(c, n)| c == f_ch && n >= f_len && trimmed.bytes().all(|b| b == c)) {
                let fence_plain_end = proj.chars.len();
                if fence_plain_end > fence_plain_start {
                    proj.spans.push(SpanRecord {
                        plain_start: fence_plain_start,
                        plain_end: fence_plain_end,
                        src_start: fence_src_start,
                        src_end: line_end_no_nl,
                    });
                }
                open_fence = None;
                at += line_len;
                continue;
            }
            proj.push_raw_slice(line_no_nl, at);
            if line_no_nl.len() < raw_line.len() {
                proj.push_raw_slice(&raw_line[line_no_nl.len()..], line_end_no_nl);
            }
            at += line_len;
            continue;
        }

        if let Some((f_ch, f_len)) = fence_delimiter(line_no_nl.trim_start()) {
            open_fence = Some((f_ch, f_len, at, proj.chars.len()));
            at += line_len;
            continue;
        }

        if is_table_separator(trimmed) {
            at += line_len;
            continue;
        }

        let mut prefix_len = scan_quote_prefix(line_no_nl);
        let after_quote = &line_no_nl[prefix_len..];
        let atx_len = scan_atx_prefix(after_quote);
        if atx_len > 0 {
            prefix_len += atx_len;
        } else {
            prefix_len += scan_list_prefix(after_quote);
        }

        let p_start = proj.chars.len();
        let content = &line_no_nl[prefix_len..];
        project_inline(content, at + prefix_len, &mut proj);
        let p_end = proj.chars.len();
        if prefix_len > 0 && p_end > p_start {
            proj.spans.push(SpanRecord {
                plain_start: p_start,
                plain_end: p_end,
                src_start: at,
                src_end: line_end_no_nl,
            });
        }
        if line_no_nl.len() < raw_line.len() {
            proj.push_raw_slice(&raw_line[line_no_nl.len()..], line_end_no_nl);
        }
        at += line_len;
    }

    if let Some((_, _, fence_src_start, fence_plain_start)) = open_fence {
        let fence_plain_end = proj.chars.len();
        if fence_plain_end > fence_plain_start {
            proj.spans.push(SpanRecord {
                plain_start: fence_plain_start,
                plain_end: fence_plain_end,
                src_start: fence_src_start,
                src_end: raw_md.len(),
            });
        }
    }

    proj
}

fn find_exact_match(proj: &[MappedChar], needle: &[char]) -> Option<Range<usize>> {
    if needle.is_empty() || proj.len() < needle.len() {
        return None;
    }
    for start in 0..=proj.len() - needle.len() {
        if proj[start..start + needle.len()].iter().zip(needle).all(|(m, &c)| m.ch == c) {
            return Some(start..start + needle.len());
        }
    }
    None
}

fn find_non_ws_match(proj: &[MappedChar], needle: &[char]) -> Option<Range<usize>> {
    let needle_nw: Vec<char> = needle.iter().copied().filter(|c| !c.is_whitespace()).collect();
    if needle_nw.is_empty() {
        return None;
    }
    let proj_nw: Vec<(usize, char)> = proj
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.ch.is_whitespace())
        .map(|(idx, m)| (idx, m.ch))
        .collect();
    if proj_nw.len() < needle_nw.len() {
        return None;
    }
    let is_word_boundary = |p_idx: usize, before: bool| -> bool {
        let adj = if before { p_idx.checked_sub(1) } else { Some(p_idx + 1) };
        match adj.and_then(|i| proj.get(i)) {
            None => true,
            Some(m) => !m.ch.is_alphanumeric(),
        }
    };

    let mut fallback: Option<Range<usize>> = None;
    for start in 0..=proj_nw.len() - needle_nw.len() {
        if proj_nw[start..start + needle_nw.len()]
            .iter()
            .zip(&needle_nw)
            .all(|((_, a), &b)| *a == b)
        {
            let p_start = proj_nw[start].0;
            let p_end = proj_nw[start + needle_nw.len() - 1].0 + 1;
            if is_word_boundary(p_start, true) && is_word_boundary(p_end - 1, false) {
                return Some(p_start..p_end);
            }
            if fallback.is_none() {
                fallback = Some(p_start..p_end);
            }
        }
    }
    fallback
}

/// Extracts the Markdown source corresponding to `selected_plain` inside `raw_md`, expanding
/// cleanly to enclose inline/block Markdown syntax whose rendered text is covered by the selection.
/// Falls back to `selected_plain` when no reliable alignment is found.
pub fn extract(raw_md: &str, selected_plain: &str) -> String {
    let trimmed_sel = selected_plain.trim();
    if trimmed_sel.is_empty() || raw_md.trim().is_empty() {
        return selected_plain.to_owned();
    }

    let proj = build_projection(raw_md);
    let needle = normalize_plain(trimmed_sel);
    let range = find_exact_match(&proj.chars, &needle)
        .or_else(|| find_non_ws_match(&proj.chars, &needle))
        .or_else(|| {
            let stripped = strip_list_marker_prefix(trimmed_sel)?;
            let sub = normalize_plain(stripped);
            find_exact_match(&proj.chars, &sub).or_else(|| find_non_ws_match(&proj.chars, &sub))
        });

    let Some(p_range) = range else {
        return selected_plain.to_owned();
    };
    if p_range.is_empty() || p_range.end > proj.chars.len() {
        return selected_plain.to_owned();
    }

    let mut src_start = proj.chars[p_range.start].src_start;
    let mut src_end = proj.chars[p_range.end - 1].src_end;

    // Expand over any formatting/link/heading/list/code-fence spans fully covered by the selection.
    let mut changed = true;
    while changed {
        changed = false;
        for span in &proj.spans {
            if p_range.start <= span.plain_start && p_range.end >= span.plain_end {
                if span.src_start < src_start {
                    src_start = span.src_start;
                    changed = true;
                }
                if span.src_end > src_end {
                    src_end = span.src_end;
                    changed = true;
                }
            }
        }
    }

    raw_md
        .get(src_start..src_end)
        .map(str::to_owned)
        .unwrap_or_else(|| selected_plain.to_owned())
}
