//! Pure CommonMark/GFM block-classification, margin, and hint helpers for [`super`].

use crate::style::MarkdownHints;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BlockKind {
    Para,
    Heading(u8),
    Code,
    List,
    Quote,
    Rule,
    Table,
    Image,
}

#[derive(Clone, Copy)]
pub(super) struct ListMarker<'a> {
    pub(super) col: usize,
    pub(super) after: &'a str,
    pub(super) kind: u8,
    pub(super) indented_code: bool,
    pub(super) can_interrupt_para: bool,
}

#[inline]
pub(super) fn table_margin() -> [f32; 2] {
    if opencode_ui::readability::table_look() == opencode_ui::readability::TableLook::LegacyTray {
        [12.0, 16.0]
    } else {
        [16.0, 16.0]
    }
}

/// Top/bottom margins matching `rune-kit-core/src/markdown/style.rs:244-249` and
/// `crates/opencode-ui/src/style.rs:438, 525`.
#[inline]
fn block_margins(kind: BlockKind, tbl: [f32; 2]) -> (f32, f32) {
    match kind {
        BlockKind::Para => (0.0, 12.0),
        BlockKind::Heading(1) => (28.0, 12.0),
        BlockKind::Heading(2) => (24.0, 10.0),
        BlockKind::Heading(_) => (20.0, 8.0),
        BlockKind::Code => (12.0, 24.0),
        BlockKind::List => (8.0, 12.0),
        BlockKind::Quote => (16.0, 16.0),
        BlockKind::Rule => (20.0, 20.0),
        BlockKind::Table => (tbl[0], tbl[1]),
        BlockKind::Image => (24.0, 24.0),
    }
}

/// Collapsed vertical margin at a top-level block seam, matching
/// `rune-kit-core/src/markdown/render/blocks/stack.rs:235-241` and `render.rs:198-238`.
#[inline]
pub(super) fn seam_margin(
    prev: BlockKind,
    prev_bottom: BlockKind,
    next: BlockKind,
    tbl: [f32; 2],
) -> f32 {
    let prev_mb = block_margins(prev, tbl)
        .1
        .max(block_margins(prev_bottom, tbl).1);
    let (next_mt, _) = block_margins(next, tbl);
    match next {
        BlockKind::Heading(_) | BlockKind::Rule | BlockKind::Image => next_mt.max(prev_mb),
        _ if matches!(prev, BlockKind::Heading(_)) => prev_mb,
        _ => next_mt.max(prev_mb),
    }
}

fn leading_indent_from(
    bytes: &[u8],
    mut i: usize,
    col: usize,
    partial_tab: usize,
) -> (usize, usize, usize) {
    let (mut cols, mut c) = (partial_tab, col + partial_tab);
    while i < bytes.len() {
        match bytes[i] {
            b' ' => {
                cols += 1;
                c += 1;
                i += 1;
            }
            b'\t' => {
                let step = 4 - (c % 4);
                cols += step;
                c += step;
                i += 1;
            }
            _ => break,
        }
    }
    (cols, i, c)
}

pub(super) fn leading_indent(line: &str) -> (usize, &str) {
    let (cols, i, _) = leading_indent_from(line.as_bytes(), 0, 0, 0);
    (cols, &line[i..])
}

/// Matches `rune-kit-core/src/markdown/parser/tags.rs:43-47`: fence info tags split at both
/// whitespace and commas (e.g. `diff,ignore` -> `"diff"`).
pub(super) fn fence_open(rest: &str) -> Option<(u8, usize, Option<&str>)> {
    let b = rest.as_bytes();
    let ch = *b.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = b.iter().take_while(|&&c| c == ch).count();
    if len < 3 || (ch == b'`' && b[len..].contains(&b'`')) {
        return None;
    }
    let lang = rest[len..]
        .trim_start_matches([' ', '\t'])
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()
        .filter(|s| !s.is_empty());
    Some((ch, len, lang))
}

pub(super) fn fence_close(rest: &str, ch: u8, len: usize) -> bool {
    let b = rest.as_bytes();
    let run = b.iter().take_while(|&&c| c == ch).count();
    run >= len && b[run..].iter().all(|&c| c == b' ' || c == b'\t')
}

pub(super) fn is_diff_lang(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| l.eq_ignore_ascii_case("diff") || l.eq_ignore_ascii_case("patch"))
}

pub(super) fn lang_range(
    line_start: usize,
    line: &str,
    lang: Option<&str>,
) -> Option<(usize, usize)> {
    lang.map(|s| {
        let start = line_start + (s.as_ptr() as usize - line.as_ptr() as usize);
        (start, start + s.len())
    })
}

pub(super) fn atx_heading_level(rest: &str) -> Option<u8> {
    let b = rest.as_bytes();
    let hashes = b.iter().take_while(|&&c| c == b'#').count();
    ((1..=6).contains(&hashes) && b.get(hashes).is_none_or(|&c| c == b' ' || c == b'\t'))
        .then_some(hashes.min(4) as u8)
}

pub(super) fn setext_level(rest: &str) -> Option<u8> {
    let b = rest.trim_end_matches([' ', '\t']).as_bytes();
    let ch = *b.first()?;
    ((ch == b'=' || ch == b'-') && b.iter().all(|&c| c == ch)).then_some(if ch == b'=' {
        1
    } else {
        2
    })
}

pub(super) fn is_thematic_break(rest: &str) -> bool {
    let (mut marker, mut count) = (0u8, 0usize);
    for &c in rest.as_bytes() {
        match c {
            b' ' | b'\t' => {}
            b'-' | b'*' | b'_' => {
                if marker == 0 {
                    marker = c;
                } else if c != marker {
                    return false;
                }
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

/// CommonMark §5.2 list marker (matching `pulldown-cmark`'s paragraph-interruption rule: only
/// non-empty unordered markers or `1.`/`1)` can interrupt an open paragraph).
pub(super) fn list_marker(line_indent: usize, rest: &str) -> Option<ListMarker<'_>> {
    let b = rest.as_bytes();
    let (marker_len, kind, ordered_one) = if let Some(&first) = b.first()
        && matches!(first, b'-' | b'*' | b'+')
        && b.get(1).is_none_or(|&c| c == b' ' || c == b'\t')
    {
        (1, first, true)
    } else {
        let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
        if (1..=9).contains(&digits)
            && let Some(&delim @ (b'.' | b')')) = b.get(digits)
            && b.get(digits + 1).is_none_or(|&c| c == b' ' || c == b'\t')
        {
            (digits + 1, delim, digits == 1 && b[0] == b'1')
        } else {
            return None;
        }
    };
    let (sp_cols, after_i, _) = leading_indent_from(b, marker_len, line_indent + marker_len, 0);
    let after = &rest[after_i..];
    let col = line_indent
        + marker_len
        + if after.is_empty() || sp_cols >= 5 {
            1
        } else {
            sp_cols
        };
    Some(ListMarker {
        col,
        after,
        kind,
        indented_code: !after.is_empty() && sp_cols >= 5,
        can_interrupt_para: !after.is_empty() && ordered_one,
    })
}

/// Strips up to `max_depth` CommonMark blockquote markers (`>`) using 4-column tab stops,
/// returning `(stripped_depth, inner_indent, inner_rest)` where `inner_indent` preserves the
/// remaining columns of a partially consumed tab after the final `>`.
pub(super) fn strip_blockquote_cols(line: &str, max_depth: usize) -> (usize, usize, &str) {
    let bytes = line.as_bytes();
    let (mut pos, mut col, mut partial_tab, mut depth) = (0usize, 0usize, 0usize, 0usize);
    while depth < max_depth {
        let (sp, i, c) = leading_indent_from(bytes, pos, col, partial_tab);
        if sp > 3 || i >= bytes.len() || bytes[i] != b'>' {
            return (depth, sp, &line[i..]);
        }
        depth += 1;
        pos = i + 1;
        col = c + 1;
        partial_tab = 0;
        if pos < bytes.len() {
            match bytes[pos] {
                b' ' => {
                    pos += 1;
                    col += 1;
                }
                b'\t' => {
                    partial_tab = 3 - (col % 4);
                    pos += 1;
                    col += 1;
                }
                _ => {}
            }
        }
    }
    let (inner_indent, i, _) = leading_indent_from(bytes, pos, col, partial_tab);
    (depth, inner_indent, &line[i..])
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

pub(super) fn table_delimiter_cols(rest: &str) -> Option<u16> {
    count_table_cols(rest, false, true)
}

pub(super) fn table_header_cols(rest: &str, require_pipe: bool) -> Option<u16> {
    count_table_cols(rest, require_pipe, false)
}

pub(super) fn table_pair_matches(header: &str, delim: &str, require_pipe: bool) -> bool {
    table_delimiter_cols(delim)
        .is_some_and(|cols| table_header_cols(header, require_pipe) == Some(cols))
}

pub(super) fn is_table_delimiter(rest: &str) -> bool {
    table_delimiter_cols(rest).is_some()
}

/// CommonMark §4.6 HTML block openers (including `<!--`, `<?`, `<!DOCTYPE`, `<![CDATA[`, and
/// container/raw tags that may span blank lines).
pub(super) fn starts_with_html_block(rest: &str) -> bool {
    if !rest.starts_with('<') {
        return false;
    }
    if rest.starts_with("<!") || rest.starts_with("<?") {
        return true;
    }
    let b = rest.as_bytes();
    const TAGS: &[&[u8]] = &[
        b"<pre",
        b"<script",
        b"<style",
        b"<textarea",
        b"<div",
        b"<table",
        b"<details",
    ];
    TAGS.iter().any(|tag| {
        b.len() >= tag.len()
            && b[..tag.len()].eq_ignore_ascii_case(tag)
            && b.get(tag.len())
                .is_none_or(|&c| matches!(c, b' ' | b'\t' | b'>' | b'/'))
    })
}

fn child_bottom_kind(inner: &str, next_is_table: bool) -> BlockKind {
    if inner.starts_with("![") {
        BlockKind::Image
    } else if is_thematic_break(inner) {
        BlockKind::Rule
    } else if is_table_delimiter(inner) || next_is_table {
        BlockKind::Table
    } else {
        BlockKind::Para
    }
}

pub(super) fn list_child_bottom(after: &str, next: Option<&str>) -> Option<BlockKind> {
    if starts_with_html_block(after) {
        return None;
    }
    if after.starts_with('>') {
        let (_, qi, qr) = strip_blockquote_cols(after, usize::MAX);
        if qi >= 4 || fence_open(qr).is_some() || starts_with_html_block(qr) {
            return None;
        }
        return Some(BlockKind::Quote);
    }
    let next_tbl = next.is_some_and(|l| {
        let (ni, nr) = leading_indent(l);
        ni <= 3 && is_table_delimiter(nr)
    });
    Some(child_bottom_kind(after, next_tbl))
}

pub(super) fn quote_child_bottom(
    rest: &str,
    next: Option<&str>,
    carry: Option<BlockKind>,
) -> BlockKind {
    let inner = strip_blockquote_cols(rest, usize::MAX).2;
    // Trailing empty `>` lines preserve the previous quoted block's bottom margin (e.g. 24 pt Code).
    if inner.is_empty() {
        return carry.unwrap_or(BlockKind::Para);
    }
    let next_tbl = next.is_some_and(|l| {
        let (_, ni, nr) = strip_blockquote_cols(l, usize::MAX);
        ni <= 3 && is_table_delimiter(nr)
    });
    child_bottom_kind(inner, next_tbl)
}

pub(super) fn nested_quote_bottom(
    rest: &str,
    next: Option<&str>,
    carry: Option<BlockKind>,
) -> BlockKind {
    let qb = quote_child_bottom(rest, next, carry);
    if block_margins(qb, [16.0, 16.0]).1 > 16.0 {
        qb
    } else {
        BlockKind::Quote
    }
}

fn is_plain_container_head(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with("![")
        && atx_heading_level(s).is_none()
        && !is_thematic_break(s)
        && list_marker(0, s).is_none()
        && !starts_with_html_block(s)
}

pub(super) fn is_plain_list_start(after: &str, next: Option<&str>) -> bool {
    is_plain_container_head(after)
        && !after.starts_with('>')
        && fence_open(after).is_none()
        && !next.is_some_and(|l| {
            let r = leading_indent(l).1;
            setext_level(r).is_some() || is_table_delimiter(r)
        })
}

pub(super) fn is_plain_quote_start(inner_rest: &str, next: Option<&str>) -> bool {
    is_plain_container_head(inner_rest)
        && !next.is_some_and(|l| {
            let (_, ni, nr) = strip_blockquote_cols(l, usize::MAX);
            ni <= 3 && setext_level(nr).is_some()
        })
}

pub(super) fn scan_hints(s: &str) -> MarkdownHints {
    let b = s.as_bytes();
    let has_img = s.contains("![");
    MarkdownHints {
        has_pipe: b.contains(&b'|'),
        has_img,
        has_link: has_img || b.contains(&b'[') || s.contains("://") || s.contains("www."),
        has_ses_raw: s.contains("session-raw:"),
        has_fence: s.contains("```") || s.contains("~~~"),
    }
}

/// First strong directional character on a prose line (matching Unicode UAX #9 P2/P3) plus whether
/// the line contains any RTL strong character.
pub(super) fn line_dir_and_rtl(s: &str) -> (Option<rune::Direction>, bool) {
    if s.is_ascii() {
        return (
            s.bytes()
                .any(|b| b.is_ascii_alphabetic())
                .then_some(rune::Direction::Ltr),
            false,
        );
    }
    let (mut first, mut has_rtl) = (None, false);
    for ch in s.chars() {
        let cp = ch as u32;
        if (0x0590..=0x08FF).contains(&cp) || (0xFB1D..=0xFEFC).contains(&cp) {
            has_rtl = true;
            if first.is_none() {
                first = Some(rune::Direction::Rtl);
            }
        } else if ch.is_alphabetic() && first.is_none() {
            first = Some(rune::Direction::Ltr);
        }
    }
    (first, has_rtl)
}

pub(super) fn merge(all: &mut MarkdownHints, add: MarkdownHints) {
    all.has_pipe |= add.has_pipe;
    all.has_img |= add.has_img;
    all.has_link |= add.has_link;
    all.has_ses_raw |= add.has_ses_raw;
    all.has_fence |= add.has_fence;
}

pub(super) fn clean(raw: &str) -> &str {
    let line = raw.strip_suffix('\n').unwrap_or(raw);
    line.strip_suffix('\r').unwrap_or(line)
}
