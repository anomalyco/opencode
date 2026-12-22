//! Incremental column-metric classification and open-table checkpoint for streaming GFM tables.
//!
//! While a trailing GFM table is still streaming (or tentatively closed by an unterminated trailing
//! line), [`OpenTable`] remembers the table header/separator edit counts, incremental per-column
//! numeric statistics, and the byte offset immediately after the last `\n`-terminated body row so
//! subsequent appended tokens parse only newly arrived rows instead of rescanning the entire table.

use std::ops::Range;

use super::{
    Edit, UNITS, cell_ranges_into, collect_unit_edits, contains_pipe, is_block_interrupt,
    matching_prefix_offset, next_line,
};

/// Per-column incremental classifier for unaligned (`---`) separator columns.
#[derive(Clone, Copy)]
pub(super) struct ColState {
    dash_end: usize,
    rejected: bool,
    non_empty: usize,
    num_like: usize,
    has_digit: bool,
}

impl ColState {
    #[inline]
    pub(super) const fn new(dash_end: usize, explicit: bool) -> Self {
        Self { dash_end, rejected: explicit, non_empty: 0, num_like: 0, has_digit: false }
    }

    #[inline]
    pub(super) const fn dash_end(self) -> usize {
        self.dash_end
    }

    #[inline]
    pub(super) fn is_numeric(self) -> bool {
        !self.rejected
            && self.non_empty > 0
            && self.has_digit
            && self.num_like * 100 >= self.non_empty * 65
    }

    pub(super) fn push_cell(&mut self, cell: &str) {
        if self.rejected {
            return;
        }
        match classify_cell(cell) {
            CellClass::Empty => {}
            CellClass::TooLong => self.rejected = true,
            CellClass::NumLike => {
                self.non_empty += 1;
                self.num_like += 1;
            }
            CellClass::Numeric => {
                self.non_empty += 1;
                self.num_like += 1;
                self.has_digit = true;
            }
            CellClass::Other => {
                self.non_empty += 1;
            }
        }
    }
}

/// Folds one validated table body row (`r_start..r_end`, excluding `\r`/`\n`) into `cols` and
/// appends any numeric-unit NBSP edits into `edits`, reusing `scratch` for cell ranges.
#[allow(clippy::too_many_arguments)]
pub(super) fn fold_table_row(
    src: &str,
    prefix: &str,
    indent: usize,
    r_start: usize,
    r_end: usize,
    cols: &mut [ColState],
    edits: &mut Vec<Edit>,
    scratch: &mut Vec<Range<usize>>,
) {
    let r_line = &src[r_start..r_end];
    let Some(r_off) = matching_prefix_offset(r_line, prefix, indent) else {
        return;
    };
    let r_body = r_line[r_off..].trim_end();
    cell_ranges_into(r_body, r_start + r_off, scratch);
    for (ci, col) in cols.iter_mut().enumerate() {
        if !col.rejected
            && let Some(r) = scratch.get(ci)
        {
            col.push_cell(&src[r.clone()]);
        }
    }
    for cell in &*scratch {
        collect_unit_edits(src, cell.clone(), edits);
    }
}

/// Splices right-alignment (`:`) separator edits for numeric columns at `insert_at` and returns
/// the number of edits inserted.
pub(super) fn apply_sep_edits_at(
    cols: &[ColState],
    insert_at: usize,
    edits: &mut Vec<Edit>,
) -> usize {
    let count = cols.iter().filter(|c| c.is_numeric()).count();
    if count == 0 {
        return 0;
    }
    edits.reserve(count);
    edits.splice(
        insert_at..insert_at,
        cols.iter()
            .filter(|c| c.is_numeric())
            .map(|c| Edit { pos: c.dash_end(), old_len: 0, rep: ":" }),
    );
    count
}

/// Parameters constructing an [`OpenTable`] checkpoint after `scan_from` sees `>= 1` complete row.
pub(super) struct OpenTableInit {
    pub(super) h_start: usize,
    pub(super) prefix_len: usize,
    pub(super) indent: usize,
    pub(super) base_edits_len: usize,
    pub(super) header_edits_len: usize,
    pub(super) sep_edits_len: usize,
    pub(super) sep_applied: bool,
    pub(super) cols: Vec<ColState>,
    pub(super) scan_pos: usize,
    pub(super) last_row_start: usize,
    pub(super) last_row_end: usize,
    pub(super) last_row_included: bool,
}

/// Outcome of advancing an [`OpenTable`] against an extended source string.
pub(super) enum OpenAdvance {
    /// Table remains open at EOF or tentatively closed by an unterminated trailing line.
    /// `sep_changed` is `true` iff `:` separator edits were inserted or removed, invalidating any
    /// cached output bytes at or after `h_start`.
    StillOpen { sep_changed: bool },
    /// Table permanently closed at `close_pos` (followed by a `\n`-terminated non-row line or
    /// `!streaming`). All body-row and separator edits have already been written into `edits`.
    Closed { close_pos: usize, sep_changed: bool },
}

/// Incremental checkpoint for a trailing GFM table with at least one `\n`-terminated body row.
pub(super) struct OpenTable {
    h_start: usize,
    prefix_len: usize,
    indent: usize,
    base_edits_len: usize,
    header_edits_len: usize,
    sep_edits_len: usize,
    sep_applied: bool,
    cols: Vec<ColState>,
    /// Byte offset immediately after the last `\n`-terminated body row consumed.
    scan_pos: usize,
    /// Byte span (excluding `\r`/`\n`) of the last `\n`-terminated body row.
    last_row_start: usize,
    last_row_end: usize,
    /// Whether `last_row_start..last_row_end` has already been folded into `cols` and `edits`.
    last_row_included: bool,
}

impl OpenTable {
    pub(super) fn new(init: OpenTableInit) -> Self {
        Self {
            h_start: init.h_start,
            prefix_len: init.prefix_len,
            indent: init.indent,
            base_edits_len: init.base_edits_len,
            header_edits_len: init.header_edits_len,
            sep_edits_len: init.sep_edits_len,
            sep_applied: init.sep_applied,
            cols: init.cols,
            scan_pos: init.scan_pos,
            last_row_start: init.last_row_start,
            last_row_end: init.last_row_end,
            last_row_included: init.last_row_included,
        }
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.cols.capacity().saturating_mul(std::mem::size_of::<ColState>())
    }

    #[inline]
    pub(super) const fn scan_pos(&self) -> usize {
        self.scan_pos
    }

    /// Minimum `src.len()` required to reuse this checkpoint (when `last_row_included` is `true`,
    /// at least one byte existed after `scan_pos` to force `last_row` out of the unedited tail).
    #[inline]
    pub(super) const fn min_src_len(&self) -> usize {
        if self.last_row_included { self.scan_pos.saturating_add(1) } else { self.scan_pos }
    }

    /// End byte offset of the raw prefix whose edits are already finalized inside `edits`.
    /// Bytes at `committed_raw_end()..src.len()` currently carry zero edits.
    #[inline]
    pub(super) const fn committed_raw_end(&self) -> usize {
        if self.last_row_included { self.scan_pos } else { self.last_row_start }
    }

    fn apply_sep_edits(&mut self, edits: &mut Vec<Edit>) -> bool {
        self.sep_applied = true;
        let insert_at = self.base_edits_len + self.header_edits_len;
        let count = apply_sep_edits_at(&self.cols, insert_at, edits);
        self.sep_edits_len = count;
        count > 0
    }

    fn remove_sep_edits(&mut self, edits: &mut Vec<Edit>) -> bool {
        self.sep_applied = false;
        let had = self.sep_edits_len;
        if had == 0 {
            return false;
        }
        let insert_at = self.base_edits_len + self.header_edits_len;
        edits.drain(insert_at..insert_at + had);
        self.sep_edits_len = 0;
        true
    }

    /// Consumes newly arrived rows in `src[self.scan_pos..]` and keeps `edits` identical to a
    /// fresh `scan_from` pass over `src`.
    pub(super) fn advance(
        &mut self,
        src: &str,
        streaming: bool,
        edits: &mut Vec<Edit>,
    ) -> OpenAdvance {
        let prefix = &src[self.h_start..self.h_start + self.prefix_len];
        let mut scratch = Vec::new();
        let mut sep_changed = false;

        while self.scan_pos < src.len() {
            let (r_start, r_end, r_next) = next_line(src, self.scan_pos);
            let has_nl = r_next > r_start && src.as_bytes()[r_next - 1] == b'\n';
            let r_line = &src[r_start..r_end];
            let Some(r_off) = matching_prefix_offset(r_line, prefix, self.indent) else {
                break;
            };
            let r_body = r_line[r_off..].trim_end();
            if r_body.is_empty() || !contains_pipe(r_body) || is_block_interrupt(r_body) {
                break;
            }
            if !has_nl && streaming {
                break;
            }
            if !self.last_row_included {
                fold_table_row(
                    src,
                    prefix,
                    self.indent,
                    self.last_row_start,
                    self.last_row_end,
                    &mut self.cols,
                    edits,
                    &mut scratch,
                );
                self.last_row_included = true;
            }
            if self.sep_applied {
                sep_changed |= self.remove_sep_edits(edits);
            }
            self.last_row_start = r_start;
            self.last_row_end = r_end;
            self.scan_pos = r_next;
            self.last_row_included = false;
        }

        if !streaming {
            if !self.last_row_included {
                fold_table_row(
                    src,
                    prefix,
                    self.indent,
                    self.last_row_start,
                    self.last_row_end,
                    &mut self.cols,
                    edits,
                    &mut scratch,
                );
                self.last_row_included = true;
            }
            if !self.sep_applied {
                sep_changed |= self.apply_sep_edits(edits);
            }
            return OpenAdvance::Closed { close_pos: self.scan_pos, sep_changed };
        }

        if self.scan_pos >= src.len() {
            return OpenAdvance::StillOpen { sep_changed };
        }

        let (t_start, t_end, t_next) = next_line(src, self.scan_pos);
        let tail_has_nl = t_next > t_start && src.as_bytes()[t_next - 1] == b'\n';
        let t_line = &src[t_start..t_end];
        let tail_is_row = !tail_has_nl
            && matching_prefix_offset(t_line, prefix, self.indent).is_some_and(|off| {
                let body = t_line[off..].trim_end();
                !body.is_empty() && contains_pipe(body) && !is_block_interrupt(body)
            });

        if !self.last_row_included {
            fold_table_row(
                src,
                prefix,
                self.indent,
                self.last_row_start,
                self.last_row_end,
                &mut self.cols,
                edits,
                &mut scratch,
            );
            self.last_row_included = true;
        }

        if tail_is_row {
            if self.sep_applied {
                sep_changed |= self.remove_sep_edits(edits);
            }
            return OpenAdvance::StillOpen { sep_changed };
        }

        if !self.sep_applied {
            sep_changed |= self.apply_sep_edits(edits);
        }
        if tail_has_nl {
            OpenAdvance::Closed { close_pos: self.scan_pos, sep_changed }
        } else {
            OpenAdvance::StillOpen { sep_changed }
        }
    }
}

enum CellClass {
    Empty,
    TooLong,
    NumLike,
    Numeric,
    Other,
}

fn classify_cell(s: &str) -> CellClass {
    let trimmed = s.trim_matches(|c: char| matches!(c, '`' | '*') || c.is_whitespace());
    if trimmed.is_empty() {
        return CellClass::Empty;
    }
    if memchr::memchr2(b'`', b'*', trimmed.as_bytes()).is_none() {
        if trimmed.chars().nth(24).is_some() {
            return CellClass::TooLong;
        }
        return classify_plain(trimmed);
    }
    let mut buf = [0u8; 96];
    let mut len = 0usize;
    let mut chars = 0usize;
    let mut tmp = [0u8; 4];
    for ch in trimmed.chars() {
        if matches!(ch, '`' | '*') {
            continue;
        }
        if chars == 24 {
            return CellClass::TooLong;
        }
        let encoded = ch.encode_utf8(&mut tmp);
        buf[len..len + encoded.len()].copy_from_slice(encoded.as_bytes());
        len += encoded.len();
        chars += 1;
    }
    match std::str::from_utf8(&buf[..len]) {
        Ok(plain) => classify_plain(plain),
        Err(_) => CellClass::Other,
    }
}

fn classify_plain(plain: &str) -> CellClass {
    if matches!(plain, "—" | "–" | "-" | "n/a" | "N/A" | "never" | "none") {
        CellClass::NumLike
    } else if is_strict_numeric_metric(plain) {
        CellClass::Numeric
    } else {
        CellClass::Other
    }
}

/// Accepts compact numeric/metric values (`4,221`, `~2,074 (2.0k)`, `1,807–1,853 px`, `255 (35%)`,
/// `5.09–6.85 ms`, `-64%`, `$1.84`, `2.06×`), rejecting prose (`1. Clone repo`, `3 days ago`),
/// ISO dates (`2026-12-08`), CLI flags (`-O2`, `--port 8080`), HTML tags, and hex commit SHAs.
fn is_strict_numeric_metric(s: &str) -> bool {
    // Reject ISO-like dates or multi-hyphen tokens.
    if s.bytes().filter(|&b| b == b'-').count() >= 2 {
        return false;
    }
    // Strip an optional trailing parenthetical metric like ` (2.0k)` or ` (35%)`.
    let main = match s.strip_suffix(')') {
        Some(head) => match head.rsplit_once('(') {
            Some((left, inner)) if !inner.is_empty() && is_simple_metric(inner.trim()) => {
                left.trim_end()
            }
            _ => return false,
        },
        None => s,
    };
    // Allow a single range/delta separator (`–`, `→`, `->`, or `-` between two numeric metrics).
    for sep in ["–", "→", "->"] {
        if let Some((a, b)) = main.split_once(sep) {
            return is_simple_metric(a.trim()) && is_simple_metric(b.trim());
        }
    }
    is_simple_metric(main)
}

fn is_simple_metric(s: &str) -> bool {
    let mut rest = s.trim();
    if rest.is_empty() {
        return false;
    }
    // Leading sign / comparator / currency prefixes (at most 2, e.g. `~+` or `+$`).
    for _ in 0..2 {
        let mut chars = rest.chars();
        if let Some(c) = chars.next()
            && matches!(c, '+' | '-' | '−' | '~' | '≈' | '<' | '>' | '≤' | '≥' | '$' | '€' | '£')
        {
            rest = chars.as_str().trim_start();
        } else {
            break;
        }
    }
    let b = rest.as_bytes();
    if !b.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let mut i = 0;
    while i < b.len() && (b[i].is_ascii_digit() || matches!(b[i], b',' | b'.' | b'_')) {
        i += 1;
    }
    // Reject trailing decimal dot like `1.` (`1. Clone repo`).
    if i > 0 && b[i - 1] == b'.' {
        return false;
    }
    let suffix = rest[i..].trim_start();
    if suffix.is_empty() {
        return true;
    }
    matches!(suffix, "%" | "x" | "×" | "k" | "K" | "M" | "G" | "T" | "s" | "B")
        || UNITS.contains(&suffix)
}
