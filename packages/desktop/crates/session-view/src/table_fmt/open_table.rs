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
            CellClass::TooLong => self.non_empty += 1,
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

    /// Reconciles the inserted `:` separator edits with the current `self.cols` numeric set,
    /// returning `true` only when the set of right-aligned columns actually changed.
    fn sync_sep_edits(&mut self, edits: &mut Vec<Edit>) -> bool {
        let insert_at = self.base_edits_len + self.header_edits_len;
        let cur = &edits[insert_at..insert_at + self.sep_edits_len];
        let want = self.cols.iter().filter(|c| c.is_numeric()).map(|c| c.dash_end());
        if self.sep_applied && cur.iter().map(|e| e.pos).eq(want) {
            return false;
        }
        let had = self.sep_edits_len;
        if had > 0 {
            edits.drain(insert_at..insert_at + had);
        }
        let count = apply_sep_edits_at(&self.cols, insert_at, edits);
        self.sep_edits_len = count;
        self.sep_applied = true;
        had > 0 || count > 0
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
            sep_changed |= self.sync_sep_edits(edits);
            return OpenAdvance::Closed { close_pos: self.scan_pos, sep_changed };
        }

        if self.scan_pos >= src.len() {
            sep_changed |= self.sync_sep_edits(edits);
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

        sep_changed |= self.sync_sep_edits(edits);
        if tail_is_row {
            return OpenAdvance::StillOpen { sep_changed };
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
    Numeric,
    Other,
}

const MAX_METRIC_CHARS: usize = 64;
const MAX_FALLBACK_CHARS: usize = 42;

/// Extra units from the optimal-table numeric grammar beyond [`UNITS`] (which stays focused on
/// NBSP gluing in `table_fmt.rs`). Matched ASCII case-insensitively.
const EXTRA_METRIC_UNITS: &[&str] = &[
    "%", "x", "k", "m", "g", "t", "s", "b", "h", "d", "khz", "mhz", "ghz", "tok/s", "req/s",
    "ops/s", "gb/s", "mb/s",
];

fn classify_cell(s: &str) -> CellClass {
    let trimmed = s.trim_matches(|c: char| matches!(c, '`' | '*') || c.is_whitespace());
    if trimmed.is_empty() {
        return CellClass::Empty;
    }
    let bytes = trimmed.as_bytes();
    if memchr::memchr3(b'`', b'*', b'[', bytes).is_none() && !trimmed.contains("~~") {
        if trimmed.chars().nth(MAX_METRIC_CHARS).is_some() {
            return CellClass::TooLong;
        }
        return classify_plain(trimmed);
    }
    // Strip inline code ticks, emphasis stars, `~~` strikethrough, and `[label](url)` link targets
    // into a stack buffer (zero heap allocation).
    let mut buf = [0u8; MAX_METRIC_CHARS * 4];
    let mut len = 0usize;
    let mut chars = 0usize;
    let mut tmp = [0u8; 4];
    let mut i = 0usize;
    while i < bytes.len() {
        if matches!(bytes[i], b'`' | b'*') {
            i += 1;
            continue;
        }
        if bytes[i] == b'~' && bytes.get(i + 1) == Some(&b'~') {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            i += 1;
            continue;
        }
        if bytes[i] == b']' && bytes.get(i + 1) == Some(&b'(') {
            if let Some(rel) = memchr::memchr(b')', &bytes[i + 2..]) {
                i += 2 + rel + 1;
                continue;
            }
        }
        let Some(ch) = trimmed[i..].chars().next() else { break };
        i += ch.len_utf8();
        if chars == MAX_METRIC_CHARS {
            return CellClass::TooLong;
        }
        let encoded = ch.encode_utf8(&mut tmp);
        buf[len..len + encoded.len()].copy_from_slice(encoded.as_bytes());
        len += encoded.len();
        chars += 1;
    }
    match std::str::from_utf8(&buf[..len]) {
        Ok(plain) => classify_plain(plain.trim()),
        Err(_) => CellClass::Other,
    }
}

fn is_placeholder(plain: &str) -> bool {
    if matches!(plain, "—" | "–" | "-" | "...") {
        return true;
    }
    ["n/a", "na", "never", "none", "not run", "skipped", "tbd"]
        .iter()
        .any(|kw| plain.eq_ignore_ascii_case(kw))
}

fn classify_plain(plain: &str) -> CellClass {
    if plain.is_empty() || is_placeholder(plain) {
        CellClass::Empty
    } else if is_strict_numeric_metric(plain) || is_compound_numeric_fallback(plain) {
        CellClass::Numeric
    } else {
        CellClass::Other
    }
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && matches!(b[4], b'-' | b'/')
        && b[7] == b[4]
        && (b.starts_with(b"19") || b.starts_with(b"20"))
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

/// Rejects version strings (`1.2.3`, `1.2.3-rc.1`) and 7–12 char hex SHAs (`3dc2009`) before the
/// digit-ratio fallback so identifiers stay start-aligned.
fn is_id_like(s: &str) -> bool {
    let b = s.as_bytes();
    if (7..=12).contains(&b.len())
        && b.iter().all(u8::is_ascii_hexdigit)
        && b.iter().any(u8::is_ascii_alphabetic)
    {
        return true;
    }
    // `X.Y.Z` (or `X.Y.Z-tag`) semver with >= 2 dots and no spaces.
    if !b.contains(&b' ') && b.iter().filter(|&&c| c == b'.').count() >= 2 {
        let core = s.split('-').next().unwrap_or(s);
        if core.split('.').all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit())) {
            return true;
        }
    }
    false
}

/// Matches the compound-metric fallback used by `TableShrink::Optimal` (e.g. `8:27`,
/// `0.87 ms (0.62 ms GPU)`, `2,403.3 / 0.31 ms (+60.1% vs base)`, `12:05 pm → 3:30 pm`).
fn is_compound_numeric_fallback(s: &str) -> bool {
    if is_iso_date(s) || is_id_like(s) || s.chars().count() > MAX_FALLBACK_CHARS {
        return false;
    }
    let mut chars = s.chars();
    let Some(mut first) = chars.next() else { return false };
    if matches!(first, '~' | '≈' | '<' | '>' | '≤' | '≥' | '±' | '+' | '-' | '−') {
        let Some(next) = chars.next() else { return false };
        first = next;
    }
    if matches!(first, '$' | '€' | '£' | '¥') {
        let Some(next) = chars.next() else { return false };
        first = next;
    }
    if !first.is_ascii_digit() {
        return false;
    }
    if s.split_whitespace().count() > 7 {
        return false;
    }
    let mut digits = 0usize;
    let mut letters = 0usize;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
        } else if ch.is_alphabetic() {
            letters += 1;
        }
    }
    digits >= 2 && digits * 100 >= letters * 65
}

/// Accepts compact numeric/metric values (`4,221`, `~2,074 (2.0k)`, `1,807–1,853 px`, `255 (35%)`,
/// `5.09–6.85 ms`, `-455 KiB / -148 KiB`, `±17 ms`, `¥1,200`, `2.06×`), rejecting prose
/// (`1. Clone repo`, `3 days ago`), ISO dates (`2026-12-08`), CLI flags (`-O2`, `--port 8080`),
/// HTML tags, and hex commit SHAs.
fn is_strict_numeric_metric(s: &str) -> bool {
    if is_iso_date(s) || s.starts_with("--") {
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
    if is_iso_date(main) {
        return false;
    }
    // Allow a single range/delta separator (`–`, `—`, `→`, `->`) between two numeric metrics.
    for sep in ["–", "—", "→", "->"] {
        if let Some((a, b)) = main.split_once(sep) {
            return is_simple_metric(a.trim()) && is_simple_metric(b.trim());
        }
    }
    // Allow an ASCII `-` range separator after a non-empty leading metric (e.g. `10-20 ms`,
    // `10 - 20`), without splitting a leading negative sign (`-5`) or ISO date.
    if let Some(pos) = main.as_bytes().iter().enumerate().skip(1).find_map(|(idx, &b)| {
        (b == b'-' && !matches!(main.as_bytes()[idx - 1], b'/' | b'~' | b'<' | b'>' | b'+' | b'-'))
            .then_some(idx)
    }) && is_simple_metric(main[..pos].trim())
        && is_simple_metric(main[pos + 1..].trim())
    {
        return true;
    }
    // Allow 2–3 slash-separated metrics/ratios (`9.0 / 10`, `162/187`, `-455 KiB / -148 KiB`,
    // `644.3 / 1,597.3 / 3,095.6`), rejecting `YYYY/MM/DD` dates.
    if main.contains('/') {
        let mut parts = main.split('/');
        let (Some(a), Some(b)) = (parts.next(), parts.next()) else { return false };
        let c = parts.next();
        if parts.next().is_none() {
            let at = a.trim();
            let is_date = c.is_some()
                && at.len() == 4
                && (at.starts_with("19") || at.starts_with("20"))
                && at.bytes().all(|x| x.is_ascii_digit());
            if !is_date
                && is_simple_metric(at)
                && is_simple_metric(b.trim())
                && c.is_none_or(|x| is_simple_metric(x.trim()))
            {
                return true;
            }
        }
    }
    is_simple_metric(main)
}

fn is_simple_metric(s: &str) -> bool {
    let mut rest = s.trim();
    if rest.is_empty() {
        return false;
    }
    // Optional prose qualifier before a metric (e.g. `over 55 s`, `under 10 ms`).
    for kw in ["over ", "under ", "about ", "up to "] {
        if rest.len() > kw.len() && rest.as_bytes()[..kw.len()].eq_ignore_ascii_case(kw.as_bytes()) {
            rest = rest[kw.len()..].trim_start();
            break;
        }
    }
    // Leading sign / comparator / currency prefixes (at most 2, e.g. `~+`, `+$`, `±$`).
    for _ in 0..2 {
        let mut chars = rest.chars();
        if let Some(c) = chars.next()
            && matches!(
                c,
                '+' | '-' | '−' | '±' | '~' | '≈' | '<' | '>' | '≤' | '≥' | '$' | '€' | '£' | '¥'
            )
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
    let mut dots = 0usize;
    while i < b.len() && (b[i].is_ascii_digit() || matches!(b[i], b',' | b'.' | b'_')) {
        if b[i] == b'.' {
            dots += 1;
        }
        i += 1;
    }
    // Reject trailing decimal dot like `1.` (`1. Clone repo`) and semver (`1.2.3`).
    if (i > 0 && b[i - 1] == b'.') || dots >= 2 {
        return false;
    }
    // Allow a trailing `+` on open-ended estimates like `150–400+ MB`.
    if i < b.len() && b[i] == b'+' {
        i += 1;
    }
    let suffix = rest[i..].trim_start();
    if suffix.is_empty() || suffix == "×" {
        return true;
    }
    EXTRA_METRIC_UNITS.iter().any(|u| suffix.eq_ignore_ascii_case(u))
        || UNITS.iter().any(|u| suffix.eq_ignore_ascii_case(u))
}
