//! GFM Markdown table readability pass for `TableLook::ConsoleV2`.
//!
//! Computes sorted, in-place byte edits directly against the raw source string (never rebuilding
//! full lines, so list/blockquote indentation and unchanged separators stay verbatim) with a
//! zero-allocation fast path when a reply has no table edits. Returning the edit table allows
//! callers to remap Find-in-page highlight byte ranges with zero drift:
//! - Binds `\u{00A0}` inside short plain-text header cells (`<= 16` visible chars) outside
//!   backtick code spans, HTML tags, and Markdown link targets so labels like `Avg work` stay on
//!   one line while longer headers wrap.
//! - Binds `\u{00A0}` between numeric values and engineering units in plain table cell text
//!   (outside backtick code spans, HTML tags, and links) so `224 MB` never splits across lines
//!   without polluting copied inline code or breaking `code_links`.
//! - Promotes plain unaligned (`---`) column separators to right-aligned (`---:`) when at least
//!   65 % of non-placeholder body cells match the numeric/metric grammar (reconciled idempotently
//!   once at least one completed body row is folded so numeric columns do not snap on stream end).

mod active_stream;
mod open_table;
mod stream_cache;

use std::ops::Range;

use open_table::{ColState, OpenTable, OpenTableInit, apply_sep_edits_at, fold_table_row};
pub(crate) use stream_cache::{StreamRole, TableCacheKey, cache_bytes, rest_trim, with_enhanced_tables};

pub(super) const UNITS: &[&str] = &[
    "KiB", "MiB", "GiB", "TiB", "KB", "MB", "GB", "TB", "ms", "µs", "us", "ns", "sec", "min",
    "hr", "px", "pt", "fps", "Hz",
];

/// A single in-place byte replacement applied to the original Markdown source.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Edit {
    pos: usize,
    old_len: usize,
    rep: &'static str,
}

/// Explicit prefix-monotonicity classification of an [`EnhancedView`] for verified-append
/// streaming (`rune_kit::markdown::StreamSourceKey`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamEditState {
    /// Zero edits applied; `text` is byte-for-byte identical to the raw input.
    Identity,
    /// All edits reside strictly inside the immutable settled prefix; subsequent appends under the
    /// same `edit_epoch` are guaranteed byte-for-byte prefix-monotonic.
    SettledPrefixOnly { edit_epoch: u64 },
    /// At least one edit resides in the unsettled tail (an open streaming table is still mutating
    /// header/separator/cell bytes in place) or no cached stream lineage is available.
    UnsettledOrUncached,
}

/// Borrowed view of enhanced Markdown plus the sorted edit list needed to remap byte-offset
/// highlights without allocating a fresh `String` per streamed token.
pub(crate) struct EnhancedView<'a> {
    pub text: &'a str,
    edits: &'a [Edit],
    stream_state: StreamEditState,
}

impl<'a> EnhancedView<'a> {
    pub(crate) const fn borrowed(text: &'a str) -> Self {
        Self { text, edits: &[], stream_state: StreamEditState::Identity }
    }

    const fn edited(text: &'a str, edits: &'a [Edit], stream_state: StreamEditState) -> Self {
        Self { text, edits, stream_state }
    }

    pub(crate) fn is_edited(&self) -> bool {
        !self.edits.is_empty()
    }

    pub(crate) fn stream_edit_state(&self) -> StreamEditState {
        self.stream_state
    }

    /// Remaps an original source byte range through the applied in-place edits.
    pub(crate) fn remap_range(&self, r: Range<usize>) -> Range<usize> {
        let start = remap_offset(r.start, self.edits, false);
        let end = remap_offset(r.end, self.edits, true);
        start..end.max(start)
    }
}

fn remap_offset(offset: usize, edits: &[Edit], is_end: bool) -> usize {
    let mut delta: isize = 0;
    for e in edits {
        let e_end = e.pos + e.old_len;
        if offset < e.pos || (is_end && offset == e.pos) {
            break;
        }
        if offset >= e_end {
            delta += e.rep.len() as isize - e.old_len as isize;
        } else {
            // Inside a replaced ASCII space (`' '` -> `'\u{00A0}'`).
            return ((e.pos as isize + delta) + if is_end { e.rep.len() as isize } else { 0 }) as usize;
        }
    }
    (offset as isize + delta).max(0) as usize
}

/// Explicit CommonMark 4.5 fenced code block state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FenceState {
    Open,
    InFence { ch: u8, len: usize },
}

fn step_fence(state: FenceState, content: &str) -> (FenceState, bool) {
    let b = content.as_bytes();
    let Some(&mark) = b.first() else {
        return (state, matches!(state, FenceState::InFence { .. }));
    };
    let run = b.iter().take_while(|&&c| c == mark).count();
    match state {
        FenceState::InFence { ch, len } => {
            let closes = mark == ch
                && run >= len
                && b[run..].iter().all(|c| c.is_ascii_whitespace());
            let next = if closes { FenceState::Open } else { state };
            (next, true)
        }
        FenceState::Open => {
            if (mark == b'`' || mark == b'~')
                && run >= 3
                && (mark == b'~' || !b[run..].contains(&b'`'))
            {
                (FenceState::InFence { ch: mark, len: run }, true)
            } else {
                (FenceState::Open, false)
            }
        }
    }
}

/// Explicit gate controlling whether `scan_from` may still advance the immutable settled prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SettleGate {
    Open,
    Frozen,
}

/// Whether short headers (`<= 16` chars) are glued with NBSP. `Optimal` disables this so its
/// breakpoint solver can wrap long headers over narrow data columns cleanly.
#[inline]
fn lock_short_headers() -> bool {
    opencode_ui::readability::table_columns() != opencode_ui::readability::TableColumns::Optimal
}

struct ScanArgs {
    streaming: bool,
    verified: bool,
    capture_open: bool,
    lock_headers: bool,
    start_cursor: usize,
    start_settled: usize,
    start_fence: FenceState,
    start_settled_edits: usize,
    start_validated: usize,
}

impl ScanArgs {
    const fn fresh(streaming: bool, verified: bool, capture_open: bool, lock_headers: bool) -> Self {
        Self {
            streaming,
            verified,
            capture_open,
            lock_headers,
            start_cursor: 0,
            start_settled: 0,
            start_fence: FenceState::Open,
            start_settled_edits: 0,
            start_validated: 0,
        }
    }
}

struct ScanStep {
    settled_cursor: usize,
    settled_fence: FenceState,
    settled_edits_len: usize,
    validated_through: usize,
    open_table: Option<OpenTable>,
}

fn extra_bytes(edits: &[Edit]) -> usize {
    edits.iter().map(|e| e.rep.len().saturating_sub(e.old_len)).sum()
}

fn append_edited_slice(out: &mut String, src: &str, range_start: usize, range_end: usize, edits: &[Edit]) {
    let mut last = range_start;
    for e in edits {
        if e.pos < last || e.pos > range_end {
            continue;
        }
        out.push_str(&src[last..e.pos]);
        out.push_str(e.rep);
        last = (e.pos + e.old_len).min(range_end);
    }
    if last < range_end {
        out.push_str(&src[last..range_end]);
    }
}

fn scan_from(src: &str, args: ScanArgs, edits: &mut Vec<Edit>) -> ScanStep {
    let mut fence = args.start_fence;
    let mut cursor = args.start_cursor;
    let mut settle = SettleGate::Open;
    let mut settled_cursor = args.start_settled;
    let mut settled_fence = args.start_fence;
    let mut settled_edits_len = args.start_settled_edits;
    // Furthest byte offset inspected as lookahead (disqualifying separator or table terminator).
    // In unverified mode, `settled_cursor` only advances once `cursor >= validated_through` so
    // replacing a lookahead line can never falsely match the retained prefix bytes. In verified
    // (append-only epoch) mode, a `\n`-terminated lookahead line is immutable as long as
    // `src.len() >= validated_through`, so `settled_cursor` may advance across consecutive pipe
    // lines without stalling while `validated_through` guards against shorter rewinds.
    let mut validated_through = args.start_validated.max(args.start_settled);
    let mut open_table: Option<OpenTable> = None;
    let mut sep_cells: Vec<Range<usize>> = Vec::new();
    let mut h_cells: Vec<Range<usize>> = Vec::new();
    let mut row_cells: Vec<Range<usize>> = Vec::new();

    while cursor < src.len() {
        let (h_start, h_end, h_next) = next_line(src, cursor);
        let line_has_nl = h_next > h_start && src.as_bytes()[h_next - 1] == b'\n';
        let h_line = &src[h_start..h_end];
        let (h_prefix, h_rest) = strip_container_prefix(h_line);
        let h_indent = leading_spaces(h_rest);
        let h_trimmed = &h_rest[h_indent.min(h_rest.len())..];
        let skip_line = match fence {
            FenceState::InFence { .. } => {
                // Only close on an actual fence line (never strip list markers inside code).
                fence = step_fence(fence, h_trimmed).0;
                true
            }
            FenceState::Open if h_prefix.is_empty() && h_indent >= 4 => true,
            FenceState::Open => {
                let (next_fence, opened) = step_fence(fence, strip_list_marker(h_trimmed));
                fence = next_fence;
                opened
            }
        };
        if skip_line {
            cursor = h_next;
            if settle == SettleGate::Open {
                if !line_has_nl {
                    settle = SettleGate::Frozen;
                } else if args.verified || cursor >= validated_through {
                    settled_cursor = cursor;
                    settled_fence = fence;
                    settled_edits_len = edits.len();
                    validated_through = validated_through.max(cursor);
                }
            }
            continue;
        }

        let h_has_pipe = contains_pipe(h_rest);
        let mut lookahead_pos: Option<usize> = None;
        if h_next < src.len() && h_has_pipe {
            let (s_start, s_end, s_next) = next_line(src, h_next);
            let s_line = &src[s_start..s_end];
            if let Some(s_body_off) = matching_prefix_offset(s_line, h_prefix, h_indent) {
                let s_body = &s_line[s_body_off..];
                if let Some(mut cols) = parse_sep_line(s_body, s_start + s_body_off, &mut sep_cells) {
                    let h_body_off = h_prefix.len() + h_indent;
                    cell_ranges_into(&h_line[h_body_off..], h_start + h_body_off, &mut h_cells);
                    if h_cells.len() == cols.len() {
                        let edits_before = edits.len();
                        let mut header_edits_len = 0usize;
                        let mut row_count = 0usize;
                        let mut nl_rows = 0usize;
                        let mut last_nl_start = s_next;
                        let mut last_nl_end = s_next;
                        let mut nl_scan_pos = s_next;
                        let mut prev_row: Option<(usize, usize)> = None;
                        let mut scan = s_next;
                        while scan < src.len() {
                            let (r_start, r_end, r_next) = next_line(src, scan);
                            let r_line = &src[r_start..r_end];
                            let Some(r_off) = matching_prefix_offset(r_line, h_prefix, h_indent) else {
                                break;
                            };
                            let r_body = r_line[r_off..].trim_end();
                            if r_body.is_empty() || !contains_pipe(r_body) || is_block_interrupt(r_body) {
                                break;
                            }
                            if row_count == 0 {
                                collect_header_edits(src, &h_cells, args.lock_headers, edits);
                                header_edits_len = edits.len() - edits_before;
                            }
                            if let Some((p_start, p_end)) = prev_row.take() {
                                fold_table_row(
                                    src,
                                    h_prefix,
                                    h_indent,
                                    p_start,
                                    p_end,
                                    &mut cols,
                                    edits,
                                    &mut row_cells,
                                );
                            }
                            if r_next > r_start && src.as_bytes()[r_next - 1] == b'\n' {
                                nl_rows += 1;
                                last_nl_start = r_start;
                                last_nl_end = r_end;
                                nl_scan_pos = r_next;
                            }
                            prev_row = Some((r_start, r_end));
                            row_count += 1;
                            scan = r_next;
                        }

                        if row_count > 0 {
                            let is_open_trailing = args.streaming && scan >= src.len();
                            let sep_edits_len = if !is_open_trailing {
                                if let Some((p_start, p_end)) = prev_row {
                                    fold_table_row(
                                        src,
                                        h_prefix,
                                        h_indent,
                                        p_start,
                                        p_end,
                                        &mut cols,
                                        edits,
                                        &mut row_cells,
                                    );
                                }
                                apply_sep_edits_at(&cols, edits_before + header_edits_len, edits)
                            } else if nl_rows >= 1 {
                                apply_sep_edits_at(&cols, edits_before + header_edits_len, edits)
                            } else {
                                0
                            };
                            cursor = scan;
                            if settle == SettleGate::Open {
                                // Require the `\n`-terminated line closing this table to be covered
                                // before settling past this table.
                                if let Some(term_end) = line_end_nl(src, scan) {
                                    validated_through = validated_through.max(term_end);
                                    if args.verified {
                                        settled_cursor = cursor;
                                        settled_fence = FenceState::Open;
                                        settled_edits_len = edits.len();
                                    }
                                } else {
                                    settle = SettleGate::Frozen;
                                    if args.capture_open && args.streaming && nl_rows >= 1 {
                                        open_table = Some(OpenTable::new(OpenTableInit {
                                            h_start,
                                            prefix_len: h_prefix.len(),
                                            indent: h_indent,
                                            base_edits_len: edits_before,
                                            header_edits_len,
                                            sep_edits_len,
                                            sep_applied: !is_open_trailing || nl_rows >= 1,
                                            cols,
                                            scan_pos: nl_scan_pos,
                                            last_row_start: last_nl_start,
                                            last_row_end: last_nl_end,
                                            last_row_included: !is_open_trailing
                                                || scan > nl_scan_pos,
                                        }));
                                        break;
                                    }
                                }
                            }
                            continue;
                        }
                        lookahead_pos = Some(s_next);
                    }
                }
            }
        }
        cursor = h_next;
        if settle == SettleGate::Open {
            if !line_has_nl {
                settle = SettleGate::Frozen;
            } else if h_has_pipe {
                let dep = lookahead_pos.unwrap_or(h_next);
                if let Some(dep_end) = line_end_nl(src, dep) {
                    validated_through = validated_through.max(dep_end);
                    if args.verified {
                        settled_cursor = cursor;
                        settled_fence = FenceState::Open;
                        settled_edits_len = edits.len();
                    }
                } else {
                    settle = SettleGate::Frozen;
                }
            } else if args.verified || cursor >= validated_through {
                settled_cursor = cursor;
                settled_fence = FenceState::Open;
                settled_edits_len = edits.len();
                validated_through = validated_through.max(cursor);
            }
        }
    }

    ScanStep { settled_cursor, settled_fence, settled_edits_len, validated_through, open_table }
}

#[inline]
pub(super) fn contains_pipe(s: &str) -> bool {
    memchr::memchr(b'|', s.as_bytes()).is_some()
}

pub(super) fn next_line(src: &str, start: usize) -> (usize, usize, usize) {
    match memchr::memchr(b'\n', &src.as_bytes()[start..]) {
        Some(rel) => {
            let nl = start + rel;
            let end = if nl > start && src.as_bytes()[nl - 1] == b'\r' { nl - 1 } else { nl };
            (start, end, nl + 1)
        }
        None => {
            let end = src.len();
            let trimmed = if end > start && src.as_bytes()[end - 1] == b'\r' { end - 1 } else { end };
            (start, trimmed, end)
        }
    }
}

pub(super) fn line_end_nl(src: &str, pos: usize) -> Option<usize> {
    if pos >= src.len() {
        return None;
    }
    let (start, _, next) = next_line(src, pos);
    (next > start && src.as_bytes()[next - 1] == b'\n').then_some(next)
}

/// Strips leading blockquote `>` prefixes (`> `, `>> `).
fn strip_container_prefix(line: &str) -> (&str, &str) {
    let b = line.as_bytes();
    let mut i = 0;
    loop {
        let sp = b[i..].iter().take_while(|&&c| c == b' ').count();
        if sp <= 3 && b.get(i + sp) == Some(&b'>') {
            i += sp + 1;
            if b.get(i) == Some(&b' ') {
                i += 1;
            }
        } else {
            break;
        }
    }
    (&line[..i], &line[i..])
}

/// Strips a single CommonMark list item marker (`- `, `* `, `+ `, `1. `, `1) `) so fences
/// opened on a list line (e.g. `- ````) are tracked accurately.
fn strip_list_marker(s: &str) -> &str {
    let b = s.as_bytes();
    let Some(&first) = b.first() else { return s };
    let after = match first {
        b'-' | b'*' | b'+' if matches!(b.get(1), Some(b' ' | b'\t')) => 2,
        b'0'..=b'9' => {
            let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
            if d <= 9 && matches!(b.get(d), Some(b'.' | b')')) && matches!(b.get(d + 1), Some(b' ' | b'\t')) {
                d + 2
            } else {
                return s;
            }
        }
        _ => return s,
    };
    s[after..].trim_start_matches([' ', '\t'])
}

fn leading_spaces(s: &str) -> usize {
    s.bytes().take_while(|&c| c == b' ').count()
}

pub(super) fn matching_prefix_offset(line: &str, expected_prefix: &str, expected_indent: usize) -> Option<usize> {
    let rest = line.strip_prefix(expected_prefix)?;
    let sp = leading_spaces(rest);
    if expected_prefix.is_empty() && expected_indent == 0 {
        // Plain top-level table: allow 0..=3 leading spaces per CommonMark.
        return (sp <= 3).then_some(sp);
    }
    // Nested inside list or blockquote: keep container indent matched.
    (sp >= expected_indent && sp - expected_indent <= 3).then_some(expected_prefix.len() + sp)
}

pub(super) fn is_block_interrupt(s: &str) -> bool {
    let b = s.as_bytes();
    let Some(&first) = b.first() else { return false };
    match first {
        b'#' => {
            let n = b.iter().take_while(|&&c| c == b'#').count();
            n <= 6 && matches!(b.get(n), None | Some(b' ' | b'\t'))
        }
        b'>' => true,
        b'-' | b'*' | b'+' => {
            matches!(b.get(1), Some(b' ' | b'\t'))
                || (b.iter().filter(|&&c| c == first).count() >= 3
                    && b.iter().all(|&c| c == first || c == b' ' || c == b'\t'))
        }
        b'_' => {
            b.iter().filter(|&&c| c == b'_').count() >= 3
                && b.iter().all(|&c| c == b'_' || c == b' ' || c == b'\t')
        }
        b'`' | b'~' => b.iter().take_while(|&&c| c == first).count() >= 3,
        b'0'..=b'9' => {
            let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
            d <= 9 && matches!(b.get(d), Some(b'.' | b')')) && matches!(b.get(d + 1), Some(b' ' | b'\t'))
        }
        _ => false,
    }
}

fn is_unescaped(bytes: &[u8], idx: usize) -> bool {
    let mut bs = 0usize;
    let mut k = idx;
    while k > 0 && bytes[k - 1] == b'\\' {
        bs += 1;
        k -= 1;
    }
    bs & 1 == 0
}

/// Splits a GFM table row into absolute byte ranges `(start..end)` per cell, respecting escaped
/// pipes (`\|` vs `\\|`) and inline backtick code spans.
pub(super) fn cell_ranges_into(row: &str, base: usize, out: &mut Vec<Range<usize>>) {
    out.clear();
    let trimmed = row.trim_end();
    let b = trimmed.as_bytes();
    let start_off = usize::from(b.first() == Some(&b'|'));
    let end_off = if b.len() > start_off && b[b.len() - 1] == b'|' && is_unescaped(b, b.len() - 1) {
        b.len() - 1
    } else {
        b.len()
    };
    let mut seg_start = start_off;
    let mut i = start_off;
    let mut code_ticks = 0usize;

    while i < end_off {
        if b[i] == b'`' && (code_ticks > 0 || is_unescaped(b, i)) {
            let run = b[i..end_off].iter().take_while(|&&c| c == b'`').count();
            if code_ticks == 0 {
                code_ticks = run;
            } else if run == code_ticks {
                code_ticks = 0;
            }
            i += run;
            continue;
        }
        if code_ticks == 0 && b[i] == b'|' && is_unescaped(b, i) {
            out.push(trim_range(trimmed, seg_start, i, base));
            seg_start = i + 1;
        }
        i += 1;
    }
    out.push(trim_range(trimmed, seg_start, end_off, base));
}

fn trim_range(s: &str, start: usize, end: usize, base: usize) -> Range<usize> {
    let slice = &s[start..end];
    let lead = slice.bytes().take_while(|c| matches!(c, b' ' | b'\t')).count();
    let trail = slice[lead..].bytes().rev().take_while(|c| matches!(c, b' ' | b'\t')).count();
    (base + start + lead)..(base + end - trail)
}

/// Returns one [`ColState`] per separator column if `line` is a valid GFM separator row with at
/// least 2 columns, reusing `cells` as scratch storage.
fn parse_sep_line(line: &str, base: usize, cells: &mut Vec<Range<usize>>) -> Option<Vec<ColState>> {
    let trimmed = line.trim_end();
    let tb = trimmed.as_bytes();
    if memchr::memchr(b'|', tb).is_none() || memchr::memchr(b'-', tb).is_none() {
        return None;
    }
    cell_ranges_into(trimmed, base, cells);
    if cells.len() < 2 {
        return None;
    }
    let mut out = Vec::with_capacity(cells.len());
    for r in &*cells {
        let rel = &trimmed[(r.start - base)..(r.end - base)];
        let left = rel.starts_with(':');
        let right = rel.ends_with(':');
        let inner = rel.strip_prefix(':').unwrap_or(rel);
        let inner = inner.strip_suffix(':').unwrap_or(inner);
        if inner.is_empty() || !inner.bytes().all(|c| c == b'-') {
            return None;
        }
        out.push(ColState::new(r.end, left || right));
    }
    Some(out)
}

/// Calls `f(abs_byte_index)` for every single ASCII `' '` inside `cell` that lies in plain text
/// (skipping backtick code spans, `<...>` HTML tags, Markdown link `](...)` targets, and runs of
/// multiple spaces).
#[inline(never)]
fn for_each_plain_space(src: &str, cell: Range<usize>, f: &mut dyn FnMut(usize)) {
    let s = &src[cell.clone()];
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'`' if is_unescaped(b, i) => {
                let run = b[i..].iter().take_while(|&&c| c == b'`').count();
                i += run;
                while i < b.len() {
                    if b[i] == b'`' {
                        let close = b[i..].iter().take_while(|&&c| c == b'`').count();
                        i += close;
                        if close == run {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'<' if is_unescaped(b, i) && b.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'/' | b'!')) => {
                i += 1;
                let mut quote = 0u8;
                while i < b.len() {
                    let c = b[i];
                    if quote != 0 {
                        if c == quote {
                            quote = 0;
                        }
                    } else if c == b'"' || c == b'\'' {
                        quote = c;
                    } else if c == b'>' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b']' if is_unescaped(b, i) && b.get(i + 1) == Some(&b'(') => {
                i += 2;
                let mut depth = 1usize;
                while i < b.len() && depth > 0 {
                    if b[i] == b'\\' {
                        i = (i + 2).min(b.len());
                        continue;
                    }
                    if b[i] == b'(' {
                        depth += 1;
                    } else if b[i] == b')' {
                        depth -= 1;
                    }
                    i += 1;
                }
            }
            b' ' => {
                let prev_space = i > 0 && b[i - 1] == b' ';
                let next_space = b.get(i + 1) == Some(&b' ');
                if !prev_space && !next_space && i > 0 && i + 1 < b.len() {
                    f(cell.start + i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
}

fn collect_header_edits(src: &str, cells: &[Range<usize>], lock_headers: bool, edits: &mut Vec<Edit>) {
    for r in cells {
        let cell = &src[r.clone()];
        let vis = if lock_headers { visible_len(cell) } else { 0 };
        if vis > 0 && vis <= 16 && memchr::memchr(b' ', cell.as_bytes()).is_some() {
            for_each_plain_space(src, r.clone(), &mut |pos| {
                edits.push(Edit { pos, old_len: 1, rep: "\u{00A0}" });
            });
        } else {
            collect_unit_edits(src, r.clone(), edits);
        }
    }
}

pub(super) fn collect_unit_edits(src: &str, cell: Range<usize>, edits: &mut Vec<Edit>) {
    if memchr::memchr(b' ', &src.as_bytes()[cell.clone()]).is_none() {
        return;
    }
    let bytes = src.as_bytes();
    for_each_plain_space(src, cell, &mut |pos| {
        if pos > 0 && bytes[pos - 1].is_ascii_digit() {
            let rest = &src[pos + 1..];
            if starts_with_unit(rest, &src[..pos]) {
                edits.push(Edit { pos, old_len: 1, rep: "\u{00A0}" });
            }
        }
    });
}

fn starts_with_unit(rest: &str, before: &str) -> bool {
    for unit in UNITS {
        if let Some(after) = rest.strip_prefix(unit)
            && after.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_')
        {
            return true;
        }
    }
    // Only bind bare `"s"` (seconds) after a decimal number (e.g. `1.21 s`, `0.6 s`) to avoid prose.
    if let Some(after) = rest.strip_prefix('s')
        && after.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_')
    {
        let num_start = before
            .bytes()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == b'.')
            .count();
        return before[before.len() - num_start..].contains('.');
    }
    false
}

fn visible_len(s: &str) -> usize {
    s.chars().filter(|c| !matches!(c, '`' | '*')).count()
}