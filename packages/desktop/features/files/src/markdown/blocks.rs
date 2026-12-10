//! Top-level CommonMark/GFM line grouper and iterative AST layout, bidi, and plain-text helpers
//! for [`super::index`].

use std::borrow::Cow;
use std::ops::Range;

use rune::Direction;
use rune_kit::markdown::{Block, Inline, Style, Table};

/// Inline-code padding and bidi isolate characters inserted into `Inline::text` by `rune-kit`.
const INLINE_PAD_CHARS: [char; 4] = ['\u{200b}', '\u{202f}', '\u{2066}', '\u{2069}'];

const LIST_GAP: f32 = 8.0;

pub(super) fn unpad_inline(text: &str) -> Cow<'_, str> {
    if !text.contains(INLINE_PAD_CHARS) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if !INLINE_PAD_CHARS.contains(&ch) {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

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

fn is_table_delimiter(rest: &str) -> bool {
    if !rest.contains('-') || !rest.contains('|') {
        return false;
    }
    let trimmed = rest.trim_matches(|c: char| c == ' ' || c == '\t');
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cols = 0usize;
    for cell in inner.split('|') {
        let c = cell.trim_matches(|ch: char| ch == ' ' || ch == '\t');
        let c = c.strip_prefix(':').unwrap_or(c);
        let c = c.strip_suffix(':').unwrap_or(c);
        if c.is_empty() || !c.bytes().all(|b| b == b'-') {
            return false;
        }
        cols += 1;
    }
    cols >= 1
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

        if rest.contains('|')
            && i + 1 < lines.len()
            && !lines[i + 1].is_blank()
            && lines[i + 1].indent < 4
            && is_table_delimiter(&src[lines[i + 1].first_non_ws..lines[i + 1].trimmed_end])
        {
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
                if is_atx_heading(r)
                    || fence_open(r).is_some()
                    || r.starts_with('>')
                    || is_thematic_break(r)
                    || list_can_interrupt_para(r)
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

// ── Iterative AST margins, bidi direction, counters, min heights & plain-text fallback ─────

fn own_margins(b: &Block, idx: usize, in_item: bool) -> (f32, f32) {
    match b {
        Block::Para(_) if in_item => {
            if idx == 0 {
                (0.0, 0.0)
            } else {
                (8.0, 12.0)
            }
        }
        Block::List { .. } if in_item => (4.0, 4.0),
        Block::Para(_) => (0.0, 12.0),
        Block::Heading(level, _) => match (*level).clamp(1, 4) {
            1 => (28.0, 12.0),
            2 => (24.0, 10.0),
            _ => (20.0, 8.0),
        },
        Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) => (12.0, 24.0),
        Block::List { .. } => (8.0, 12.0),
        Block::Quote(_) | Block::Table(_) => (16.0, 16.0),
        Block::Rule => (20.0, 20.0),
        Block::Image { .. } => (24.0, 24.0),
    }
}

pub(super) fn collapsed_top(mut b: &Block) -> f32 {
    let (mut i, mut in_item, mut top) = (0usize, false, 0.0f32);
    loop {
        top = top.max(own_margins(b, i, in_item).0);
        match b {
            Block::Quote(inner) => match inner.first() {
                Some(f) => (b, i, in_item) = (f, 0, false),
                None => return top,
            },
            Block::List { items, .. } => match items.first().and_then(|it| it.first()) {
                Some(f) => (b, i, in_item) = (f, 0, true),
                None => return top,
            },
            _ => return top,
        }
    }
}

pub(super) fn collapsed_bottom(mut b: &Block) -> f32 {
    let (mut i, mut in_item, mut bot) = (0usize, false, 0.0f32);
    loop {
        bot = bot.max(own_margins(b, i, in_item).1);
        match b {
            Block::Quote(inner) => match inner.last() {
                Some(l) => (b, i, in_item) = (l, inner.len() - 1, false),
                None => return bot,
            },
            Block::List { items, .. } => match items.last() {
                Some(item) => {
                    bot = bot.max(LIST_GAP);
                    match item.last() {
                        Some(l) => (b, i, in_item) = (l, item.len() - 1, true),
                        None => return bot,
                    }
                }
                None => return bot,
            },
            _ => return bot,
        }
    }
}

fn shows_address(inl: &Inline, a: usize, b: usize, url: &str) -> bool {
    let shown = inl.text.get(a..b).unwrap_or_default().trim();
    shown == url
        || ["http://", "https://", "www.", "file://", "mailto:"]
            .iter()
            .any(|p| shown.starts_with(p))
}

fn inline_dir(inl: &Inline) -> Option<Direction> {
    if !inl
        .text
        .bytes()
        .any(|b| b.is_ascii_alphabetic() || b >= 0x80)
    {
        return None;
    }
    let mut isolated: Vec<Range<usize>> = inl
        .spans
        .iter()
        .filter(|s| matches!(s.2, Style::Code | Style::CodePad | Style::Math))
        .map(|s| s.0 as usize..s.1 as usize)
        .collect();
    isolated.sort_unstable_by_key(|r| r.start);
    let mut units: Vec<Range<usize>> = Vec::with_capacity(isolated.len());
    for r in isolated {
        match units.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => units.push(r),
        }
    }
    for (a, b, url) in &inl.links {
        if shows_address(inl, *a, *b, url) && !units.iter().any(|r| r.start < *b && *a < r.end) {
            units.push(*a..*b);
        }
    }
    for r in rune::text::ltr_units(&inl.text) {
        if !units.iter().any(|o| o.start < r.end && r.start < o.end) {
            units.push(r);
        }
    }
    units.sort_unstable_by_key(|r| r.start);
    let mut at = 0usize;
    for r in units
        .into_iter()
        .chain(std::iter::once(inl.text.len()..inl.text.len()))
    {
        if let Some(d) = inl.text.get(at..r.start).and_then(Direction::of) {
            return Some(d);
        }
        at = at.max(r.end);
    }
    None
}

fn table_dir(t: &Table) -> Option<Direction> {
    t.head
        .iter()
        .chain(t.rows.iter().flatten())
        .find_map(inline_dir)
}

pub(super) fn block_dir(root: &Block) -> Option<Direction> {
    let mut stack = vec![std::slice::from_ref(root)];
    while let Some(slice) = stack.pop() {
        let Some((first, rest)) = slice.split_first() else {
            continue;
        };
        if !rest.is_empty() {
            stack.push(rest);
        }
        match first {
            Block::Para(inl) | Block::Heading(_, inl) => {
                if let Some(d) = inline_dir(inl) {
                    return Some(d);
                }
            }
            Block::Table(t) => {
                if let Some(d) = table_dir(t) {
                    return Some(d);
                }
            }
            Block::Quote(inner) if !inner.is_empty() => stack.push(inner),
            Block::List { items, .. } => {
                for item in items.iter().rev() {
                    if !item.is_empty() {
                        stack.push(item);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn count_sub_counters(blocks: &[Block]) -> (u32, u32, u32) {
    let (mut sources, mut diffs, mut tasks) = (0u32, 0u32, 0u32);
    let mut stack = vec![blocks];
    while let Some(slice) = stack.pop() {
        for b in slice {
            match b {
                Block::Code(_) | Block::Mermaid(_) => sources = sources.saturating_add(1),
                Block::Diff(_) => diffs = diffs.saturating_add(1),
                Block::Quote(inner) => stack.push(inner),
                Block::List { items, .. } => {
                    tasks = tasks.saturating_add(items.len() as u32);
                    for item in items {
                        stack.push(item);
                    }
                }
                _ => {}
            }
        }
    }
    (sources, diffs, tasks)
}

fn inline_min_lines(inl: &Inline, chars_per_line: usize) -> f32 {
    let mut lines = 0usize;
    for seg in inl.text.split('\n') {
        lines += (seg.chars().count() / chars_per_line.max(1)).max(1);
    }
    lines.max(1) as f32
}

pub(super) fn block_min_height(root: &Block) -> f32 {
    let mut total = 0.0f32;
    let mut stack = vec![std::slice::from_ref(root)];
    while let Some(slice) = stack.pop() {
        for b in slice {
            match b {
                Block::Para(inl) => total += inline_min_lines(inl, 120) * 22.4,
                Block::Heading(level, inl) => {
                    let lh = match (*level).clamp(1, 4) {
                        1 => 25.0,
                        2 => 22.5,
                        _ => 21.0,
                    };
                    total += inline_min_lines(inl, 96) * lh;
                }
                Block::Code(s) | Block::Diff(s) => {
                    let lines = s.bytes().filter(|&c| c == b'\n').count() + 1;
                    total += 25.0 + (lines as f32) * 20.0;
                }
                Block::Mermaid(_) => total += 48.0,
                Block::Table(t) => total += 32.0 + (t.rows.len() as f32) * 34.0,
                Block::Rule => total += 0.5,
                Block::Image { .. } => total += 24.0,
                Block::Quote(inner) => stack.push(inner),
                Block::List { items, .. } => {
                    total += (items.len().saturating_sub(1) as f32) * LIST_GAP;
                    for item in items {
                        stack.push(item);
                    }
                }
            }
        }
    }
    total.max(0.5)
}
